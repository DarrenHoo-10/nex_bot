//! Cryptographically bound snapshot plan (`baseline.json`) linking binding,
//! manifest/database digests, source observations, and changed-table scope to
//! prevent substitution across offline reopen or crash recovery.

use super::{
    super::{
        Checkpoint, Source, Watermark,
        catalog::Catalog,
        progress::{self, BatchKind, ObservedSource, SourceObservation, SourceState},
        reader::{self, ChangeBatch, SourceBatch},
        snapshot::{ForgetJournalMeta, SnapshotManifest},
        wire::{self, Binding, Failure},
    },
    map_reader_error,
};
use ring::digest::{Context, SHA256};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeSet, fmt::Write};

pub(crate) const BASELINE_PLAN_FILENAME: &str = "baseline.json";
pub(crate) const BASELINE_PLAN_VERSION: u32 = 1;
const PLAN_DIGEST_DOMAIN: &[u8] = b"nex.forward.baseline.plan.v1\0";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BoundObservation {
    pub observed_at_ms: i64,
    pub core: ObservedSource,
    pub runtime: ObservedSource,
}

impl BoundObservation {
    pub(crate) fn from_source_observation(obs: &SourceObservation) -> Self {
        Self {
            observed_at_ms: obs.observed_at_ms,
            core: obs.core,
            runtime: obs.runtime,
        }
    }

    pub(crate) fn to_source_observation(&self, binding: &Binding) -> SourceObservation {
        SourceObservation {
            workspace_key: binding.workspace_key.clone(),
            generation: binding.generation.clone(),
            core: self.core,
            runtime: self.runtime,
            observed_at_ms: self.observed_at_ms,
            expected_version: None,
        }
    }
}

/// Leak-free summary of one dirty business table within an incremental batch.
/// Contains only schema table names, operation counts, and CDC sequence bounds.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DirtyTableSummary {
    pub table: String,
    pub inserts: u64,
    pub updates: u64,
    pub deletes: u64,
    pub min_seq: i64,
    pub max_seq: i64,
}

impl DirtyTableSummary {
    pub(crate) fn total_ops(&self) -> Option<u64> {
        self.inserts
            .checked_add(self.updates)
            .and_then(|v| v.checked_add(self.deletes))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum ChangePlan {
    FullBaseline {
        core: Vec<String>,
        runtime: Vec<String>,
    },
    Incremental {
        core: Vec<DirtyTableSummary>,
        runtime: Vec<DirtyTableSummary>,
    },
}

impl ChangePlan {
    pub(crate) fn full_baseline(catalog: &Catalog) -> Self {
        let mut core: Vec<String> = catalog
            .cdc_captured_tables(Source::Core)
            .into_iter()
            .map(str::to_owned)
            .collect();
        core.sort();
        let mut runtime: Vec<String> = catalog
            .cdc_captured_tables(Source::Runtime)
            .into_iter()
            .map(str::to_owned)
            .collect();
        runtime.sort();
        Self::FullBaseline { core, runtime }
    }

    pub(crate) fn from_batch(batch: &ChangeBatch, catalog: &Catalog) -> wire::Result<Self> {
        let core = summarize_source_batch(&batch.core, catalog)?;
        let runtime = summarize_source_batch(&batch.runtime, catalog)?;
        Ok(Self::Incremental { core, runtime })
    }

    pub(crate) fn is_baseline(&self) -> bool {
        matches!(self, Self::FullBaseline { .. })
    }

    pub(crate) fn tables(&self, source: Source) -> BTreeSet<&str> {
        match (self, source) {
            (Self::FullBaseline { core, .. }, Source::Core) => {
                core.iter().map(String::as_str).collect()
            }
            (Self::FullBaseline { runtime, .. }, Source::Runtime) => {
                runtime.iter().map(String::as_str).collect()
            }
            (Self::Incremental { core, .. }, Source::Core) => {
                core.iter().map(|t| t.table.as_str()).collect()
            }
            (Self::Incremental { runtime, .. }, Source::Runtime) => {
                runtime.iter().map(|t| t.table.as_str()).collect()
            }
        }
    }

    pub(crate) fn contains(&self, source: Source, table: &str) -> bool {
        match (self, source) {
            (Self::FullBaseline { core, .. }, Source::Core) => {
                core.binary_search_by(|s| s.as_str().cmp(table)).is_ok()
            }
            (Self::FullBaseline { runtime, .. }, Source::Runtime) => {
                runtime.binary_search_by(|s| s.as_str().cmp(table)).is_ok()
            }
            (Self::Incremental { core, .. }, Source::Core) => core
                .binary_search_by(|s| s.table.as_str().cmp(table))
                .is_ok(),
            (Self::Incremental { runtime, .. }, Source::Runtime) => runtime
                .binary_search_by(|s| s.table.as_str().cmp(table))
                .is_ok(),
        }
    }

    pub(crate) fn is_empty(&self) -> bool {
        match self {
            Self::FullBaseline { core, runtime } => core.is_empty() && runtime.is_empty(),
            Self::Incremental { core, runtime } => core.is_empty() && runtime.is_empty(),
        }
    }
}

fn summarize_source_batch(
    batch: &SourceBatch,
    catalog: &Catalog,
) -> wire::Result<Vec<DirtyTableSummary>> {
    let known: BTreeSet<&str> = catalog
        .cdc_captured_tables(batch.source)
        .into_iter()
        .collect();
    let mut out = Vec::with_capacity(batch.tables.len());
    for (table, change) in &batch.tables {
        if !known.contains(table.as_str()) {
            return Err(Failure::Schema);
        }
        let summary = DirtyTableSummary {
            table: table.clone(),
            inserts: change.ops.inserts,
            updates: change.ops.updates,
            deletes: change.ops.deletes,
            min_seq: change.min_seq,
            max_seq: change.max_seq,
        };
        if summary.total_ops().is_none_or(|n| n == 0)
            || summary.min_seq <= batch.from_seq
            || summary.max_seq > batch.to_seq
            || summary.min_seq > summary.max_seq
        {
            return Err(Failure::Integrity);
        }
        out.push(summary);
    }
    Ok(out)
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BaselinePlan {
    pub version: u32,
    pub binding: Binding,
    pub kind: BatchKind,
    pub prior: Option<Checkpoint>,
    pub checkpoint: Checkpoint,
    pub manifest_sha256: String,
    pub core_bytes: u64,
    pub core_sha256: String,
    pub runtime_bytes: u64,
    pub runtime_sha256: String,
    pub forget_journal: ForgetJournalMeta,
    pub observation: BoundObservation,
    pub reader_batch_id: Option<String>,
    pub event_count: u64,
    pub changed_tables: ChangePlan,
    pub plan_digest: String,
}

impl BaselinePlan {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn build(
        binding: Binding,
        kind: BatchKind,
        prior: Option<Checkpoint>,
        checkpoint: Checkpoint,
        manifest: &SnapshotManifest,
        manifest_sha256: String,
        observation: &SourceObservation,
        reader_batch_id: Option<String>,
        event_count: u64,
        changed_tables: ChangePlan,
    ) -> wire::Result<Self> {
        let mut plan = Self {
            version: BASELINE_PLAN_VERSION,
            binding,
            kind,
            prior,
            checkpoint,
            manifest_sha256,
            core_bytes: manifest.core_file.bytes,
            core_sha256: manifest.core_file.sha256.clone(),
            runtime_bytes: manifest.runtime_file.bytes,
            runtime_sha256: manifest.runtime_file.sha256.clone(),
            forget_journal: manifest.forget_journal.clone(),
            observation: BoundObservation::from_source_observation(observation),
            reader_batch_id,
            event_count,
            changed_tables,
            plan_digest: String::new(),
        };
        plan.plan_digest = plan.compute_digest()?;
        Ok(plan)
    }

    pub(crate) fn compute_digest(&self) -> wire::Result<String> {
        let mut ctx = Context::new(&SHA256);
        ctx.update(PLAN_DIGEST_DOMAIN);
        ctx.update(&self.version.to_be_bytes());
        hash_binding(&mut ctx, &self.binding);
        hash_str(&mut ctx, self.kind.as_str());
        match &self.prior {
            None => ctx.update(&[0]),
            Some(cp) => {
                ctx.update(&[1]);
                hash_checkpoint(&mut ctx, cp);
            }
        }
        hash_checkpoint(&mut ctx, &self.checkpoint);
        hash_str(&mut ctx, &self.manifest_sha256);
        ctx.update(&self.core_bytes.to_be_bytes());
        hash_str(&mut ctx, &self.core_sha256);
        ctx.update(&self.runtime_bytes.to_be_bytes());
        hash_str(&mut ctx, &self.runtime_sha256);
        ctx.update(&[u8::from(self.forget_journal.present)]);
        match &self.forget_journal.sha256 {
            None => ctx.update(&[0]),
            Some(h) => {
                ctx.update(&[1]);
                hash_str(&mut ctx, h);
            }
        }
        ctx.update(&self.observation.observed_at_ms.to_be_bytes());
        hash_observed(&mut ctx, &self.observation.core);
        hash_observed(&mut ctx, &self.observation.runtime);
        match &self.reader_batch_id {
            None => ctx.update(&[0]),
            Some(id) => {
                ctx.update(&[1]);
                hash_str(&mut ctx, id);
            }
        }
        ctx.update(&self.event_count.to_be_bytes());
        match &self.changed_tables {
            ChangePlan::FullBaseline { core, runtime } => {
                ctx.update(&[0]);
                hash_str_list(&mut ctx, core);
                hash_str_list(&mut ctx, runtime);
            }
            ChangePlan::Incremental { core, runtime } => {
                ctx.update(&[1]);
                hash_dirty_list(&mut ctx, core);
                hash_dirty_list(&mut ctx, runtime);
            }
        }
        let digest = ctx.finish();
        let mut out = String::with_capacity(64);
        for b in digest.as_ref() {
            write!(out, "{b:02x}").map_err(|_| Failure::Integrity)?;
        }
        Ok(out)
    }

    pub(crate) fn verify(
        &self,
        expected_binding: &Binding,
        manifest: &SnapshotManifest,
        manifest_sha256: &str,
        catalog: &Catalog,
    ) -> wire::Result<()> {
        if self.version != BASELINE_PLAN_VERSION {
            return Err(Failure::Integrity);
        }
        if !expected_binding.valid() || !self.binding.valid() || self.binding != *expected_binding {
            return Err(Failure::Binding);
        }
        if !expected_binding.matches(&self.checkpoint) || self.checkpoint != manifest.checkpoint {
            return Err(Failure::Binding);
        }
        if !progress::valid_hex(manifest_sha256, 64)
            || self.manifest_sha256 != manifest_sha256
            || self.core_bytes != manifest.core_file.bytes
            || self.core_sha256 != manifest.core_file.sha256
            || self.runtime_bytes != manifest.runtime_file.bytes
            || self.runtime_sha256 != manifest.runtime_file.sha256
            || self.forget_journal != manifest.forget_journal
        {
            return Err(Failure::Integrity);
        }
        verify_bound_observation(&self.observation, &self.checkpoint)?;

        match (self.kind, &self.prior, &self.changed_tables) {
            (BatchKind::Baseline, None, ChangePlan::FullBaseline { core, runtime }) => {
                if self.reader_batch_id.is_some() || self.event_count != 0 {
                    return Err(Failure::Integrity);
                }
                let expected = ChangePlan::full_baseline(catalog);
                let ChangePlan::FullBaseline {
                    core: exp_core,
                    runtime: exp_runtime,
                } = expected
                else {
                    return Err(Failure::Integrity);
                };
                if core != &exp_core || runtime != &exp_runtime {
                    return Err(Failure::Schema);
                }
            }
            (BatchKind::Incremental, Some(prior), ChangePlan::Incremental { core, runtime }) => {
                if !expected_binding.matches(prior) || !self.checkpoint.advances(prior) {
                    return Err(Failure::Binding);
                }
                if prior.core.seq < self.observation.core.floor
                    || prior.runtime.seq < self.observation.runtime.floor
                {
                    return Err(Failure::Rebuild);
                }
                let expected_reader_id =
                    reader::batch_id(prior, &self.checkpoint).map_err(map_reader_error)?;
                if self.reader_batch_id.as_deref() != Some(expected_reader_id.as_str()) {
                    return Err(Failure::Integrity);
                }
                let core_events = verify_dirty_list(
                    Source::Core,
                    core,
                    prior.core.seq,
                    self.checkpoint.core.seq,
                    catalog,
                )?;
                let runtime_events = verify_dirty_list(
                    Source::Runtime,
                    runtime,
                    prior.runtime.seq,
                    self.checkpoint.runtime.seq,
                    catalog,
                )?;
                let total = core_events
                    .checked_add(runtime_events)
                    .ok_or(Failure::Integrity)?;
                if total == 0 || total != self.event_count {
                    return Err(Failure::Integrity);
                }
            }
            _ => return Err(Failure::Integrity),
        }

        if !progress::valid_hex(&self.plan_digest, 64) {
            return Err(Failure::Integrity);
        }
        let expected_digest = self.compute_digest()?;
        if self.plan_digest != expected_digest {
            return Err(Failure::Integrity);
        }
        Ok(())
    }
}

fn verify_bound_observation(obs: &BoundObservation, cp: &Checkpoint) -> wire::Result<()> {
    if obs.observed_at_ms <= 0 {
        return Err(Failure::Integrity);
    }
    for (observed, wm) in [(&obs.core, &cp.core), (&obs.runtime, &cp.runtime)] {
        if observed.state != SourceState::Active
            || observed.schema_version != wm.schema_version
            || observed.head != wm.seq
            || observed.floor < 0
            || observed.floor > observed.head
        {
            return Err(Failure::Integrity);
        }
    }
    Ok(())
}

fn verify_dirty_list(
    source: Source,
    entries: &[DirtyTableSummary],
    from_seq: i64,
    to_seq: i64,
    catalog: &Catalog,
) -> wire::Result<u64> {
    let delta = to_seq.checked_sub(from_seq).ok_or(Failure::Integrity)?;
    let expected_events = u64::try_from(delta).map_err(|_| Failure::Integrity)?;
    if expected_events == 0 {
        return if entries.is_empty() {
            Ok(0)
        } else {
            Err(Failure::Integrity)
        };
    }
    if entries.is_empty() {
        return Err(Failure::Integrity);
    }
    let known: BTreeSet<&str> = catalog.cdc_captured_tables(source).into_iter().collect();
    let mut prev: Option<&str> = None;
    let mut sum: u64 = 0;
    for entry in entries {
        if !known.contains(entry.table.as_str()) {
            return Err(Failure::Schema);
        }
        if prev.is_some_and(|p| p >= entry.table.as_str()) {
            return Err(Failure::Integrity);
        }
        let ops = entry.total_ops().ok_or(Failure::Integrity)?;
        if ops == 0
            || entry.min_seq <= from_seq
            || entry.max_seq > to_seq
            || entry.min_seq > entry.max_seq
        {
            return Err(Failure::Integrity);
        }
        sum = sum.checked_add(ops).ok_or(Failure::Integrity)?;
        prev = Some(entry.table.as_str());
    }
    if sum != expected_events {
        return Err(Failure::Integrity);
    }
    Ok(sum)
}

fn hash_str(ctx: &mut Context, value: &str) {
    ctx.update(&(value.len() as u64).to_be_bytes());
    ctx.update(value.as_bytes());
}

fn hash_binding(ctx: &mut Context, binding: &Binding) {
    hash_str(ctx, &binding.workspace_key);
    hash_str(ctx, &binding.generation);
    ctx.update(binding.target_wid.as_bytes());
    ctx.update(binding.cut_id.as_bytes());
    ctx.update(&binding.cut_epoch.to_be_bytes());
}

fn hash_watermark(ctx: &mut Context, wm: &Watermark) {
    hash_str(ctx, wm.source.name());
    hash_str(ctx, &wm.workspace_key);
    hash_str(ctx, &wm.generation);
    ctx.update(&wm.schema_version.to_be_bytes());
    ctx.update(&wm.seq.to_be_bytes());
}

fn hash_checkpoint(ctx: &mut Context, cp: &Checkpoint) {
    hash_watermark(ctx, &cp.core);
    hash_watermark(ctx, &cp.runtime);
}

fn hash_observed(ctx: &mut Context, obs: &ObservedSource) {
    ctx.update(&obs.schema_version.to_be_bytes());
    ctx.update(&obs.floor.to_be_bytes());
    ctx.update(&obs.head.to_be_bytes());
    hash_str(ctx, obs.state.as_str());
}

fn hash_str_list(ctx: &mut Context, items: &[String]) {
    ctx.update(&(items.len() as u64).to_be_bytes());
    for item in items {
        hash_str(ctx, item);
    }
}

fn hash_dirty_list(ctx: &mut Context, items: &[DirtyTableSummary]) {
    ctx.update(&(items.len() as u64).to_be_bytes());
    for item in items {
        hash_str(ctx, &item.table);
        ctx.update(&item.inserts.to_be_bytes());
        ctx.update(&item.updates.to_be_bytes());
        ctx.update(&item.deletes.to_be_bytes());
        ctx.update(&item.min_seq.to_be_bytes());
        ctx.update(&item.max_seq.to_be_bytes());
    }
}
