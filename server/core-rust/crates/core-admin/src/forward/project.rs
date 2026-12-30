//! Offline business projection builder and shadow block verifier (R449 B2a).
//!
//! Reads a verified offline dual-database snapshot (`core.db`, `runtime.db`,
//! `manifest.json`, and optional `forget-journal.json`), runs production
//! `import::source::Source` mappings, filters, ciphertext checks, and
//! privacy/authority guards, and seals deterministic, per-projection replacement
//! blocks with independent `WorkspaceCipher` encryption and keyed HMAC digests.
//!
//! No PostgreSQL I/O, network calls, or side effects occur here.

mod crypto;
mod deps;
mod evidence;
#[cfg(test)]
mod tests;

use super::{
    Source,
    catalog::{Catalog, CdcTablesPolicy},
    diag,
    snapshot::{MANIFEST_FILENAME, MANIFEST_VERSION, SnapshotManifest},
    wire::{self, Batch, Binding, Block, Failure},
};
use crate::import::{self, Error as ImportError, Mapping, Secrets, Value, forward as bridge};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

const MAX_MANIFEST_BYTES: usize = 1024 * 1024;
const SOURCE_PAGE_LIMIT: i64 = 256;

pub(crate) fn project(
    dir: &Path,
    batch: &Batch,
    dirty: Option<&BTreeSet<String>>,
    secrets: &Secrets,
    key: &[u8; 32],
) -> wire::Result<Vec<Block>> {
    validate_batch_inputs(batch, dirty)?;
    let pinned = pin_and_verify_snapshot_dir(dir, batch)?;

    let catalog = Catalog::production().map_err(|_| Failure::Schema)?;
    let (core_maps, runtime_maps) = bridge::production_tables().map_err(map_import_error)?;

    let core_path = dir.join(Source::Core.filename());
    let runtime_path = dir.join(Source::Runtime.filename());
    let core = bridge::OpenedSource::open(&core_path, &core_maps).map_err(map_import_error)?;
    let runtime =
        bridge::OpenedSource::open(&runtime_path, &runtime_maps).map_err(map_import_error)?;

    catalog
        .verify_connection(core.conn(), Source::Core, CdcTablesPolicy::Forbidden)
        .map_err(|_| Failure::Schema)?;
    catalog
        .verify_connection(runtime.conn(), Source::Runtime, CdcTablesPolicy::Forbidden)
        .map_err(|_| Failure::Schema)?;

    let guards =
        evidence::verify_workspace_guards(core.conn(), dir, &batch.binding.workspace_key, secrets)?;

    let plan = deps::resolve_plan(&catalog, core.conn(), &core_maps, dirty)?;

    let mut mapped_targets: BTreeMap<String, &Mapping> = BTreeMap::new();
    for m in &core_maps {
        if m.omitted() {
            continue;
        }
        let target = bridge::canonical_target(m).map_err(map_import_error)?;
        if plan.mappings.contains(&target) && mapped_targets.insert(target, m).is_some() {
            return Err(Failure::Schema);
        }
    }
    if mapped_targets.len() != plan.mappings.len() {
        return Err(Failure::Schema);
    }

    let mut sink = crypto::BatchSink::new(&batch.binding, key);

    let mut tasks: BTreeMap<String, ProjectionTask<'_>> = BTreeMap::new();
    for (target, m) in mapped_targets {
        tasks.insert(target, ProjectionTask::Mapping(m));
    }
    if plan.approval_proofs {
        tasks.insert(
            evidence::PROJECTION_APPROVAL_PROOFS.to_owned(),
            ProjectionTask::ApprovalProofs,
        );
    }
    if plan.pi_evidence {
        tasks.insert(
            evidence::PROJECTION_PI_CONTEXT_CHECKPOINTS.to_owned(),
            ProjectionTask::PiContextCheckpoints,
        );
        tasks.insert(
            evidence::PROJECTION_PI_CONVERSATION_HANDOVERS.to_owned(),
            ProjectionTask::PiConversationHandovers,
        );
        tasks.insert(
            evidence::PROJECTION_PI_PROJECTION_ENTRIES.to_owned(),
            ProjectionTask::PiProjectionEntries,
        );
        tasks.insert(
            evidence::PROJECTION_PI_PROJECTIONS.to_owned(),
            ProjectionTask::PiProjections,
        );
    }
    if plan.forget_journal {
        tasks.insert(
            evidence::PROJECTION_FORGET_JOURNAL.to_owned(),
            ProjectionTask::ForgetJournal,
        );
    }
    if plan.sequences {
        tasks.insert(
            evidence::PROJECTION_SEQUENCES.to_owned(),
            ProjectionTask::Sequences,
        );
    }
    if plan.stock_delegations {
        tasks.insert(
            evidence::PROJECTION_STOCK_DELEGATIONS.to_owned(),
            ProjectionTask::StockDelegations,
        );
    }

    for (projection, task) in tasks {
        let result = match task {
            ProjectionTask::Mapping(m) => {
                emit_mapping_projection(&mut sink, &projection, &core, m, secrets)
            }
            ProjectionTask::ApprovalProofs => {
                evidence::emit_approval_proofs(&mut sink, &guards.approvals)
            }
            ProjectionTask::PiContextCheckpoints => {
                evidence::emit_pi_context_checkpoints(&mut sink, core.conn())
            }
            ProjectionTask::PiConversationHandovers => {
                evidence::emit_pi_conversation_handovers(&mut sink, core.conn())
            }
            ProjectionTask::PiProjectionEntries => {
                evidence::emit_pi_projection_entries(&mut sink, runtime.conn())
            }
            ProjectionTask::PiProjections => {
                evidence::emit_pi_projections(&mut sink, runtime.conn())
            }
            ProjectionTask::ForgetJournal => {
                evidence::emit_forget_journal(&mut sink, &guards.forget_entries)
            }
            ProjectionTask::Sequences => {
                evidence::emit_sequences(&mut sink, &core, &core_maps)
            }
            ProjectionTask::StockDelegations => {
                evidence::emit_stock_delegations(&mut sink, &guards.stock_delegations)
            }
        };
        if let Err(err) = result {
            diag::emit(diag::Diagnostic {
                stage: "project.emit",
                failure: err,
                anomaly: None,
                kind: Some(batch.kind()),
                op: Some("PROJECT"),
                table: Some(&projection),
                sqlstate: None,
                detail: Some("projection_failed"),
            });
            return Err(err);
        }
    }

    pinned.recheck()?;
    let blocks = sink.finish()?;
    wire::payload_digest(&blocks)?;
    Ok(blocks)
}

pub(crate) use crypto::{ColumnMeta, DecodedBlock, TypedValue};

pub(crate) fn verify_block(binding: &Binding, block: &Block, key: &[u8; 32]) -> wire::Result<()> {
    crypto::verify_block(binding, block, key)
}

pub(crate) fn inspect_block<T>(
    binding: &Binding,
    block: &Block,
    key: &[u8; 32],
    visit: impl FnOnce(DecodedBlock<'_>) -> wire::Result<T>,
) -> wire::Result<T> {
    crypto::inspect_block(binding, block, key, visit)
}

enum ProjectionTask<'a> {
    Mapping(&'a Mapping),
    ApprovalProofs,
    PiContextCheckpoints,
    PiConversationHandovers,
    PiProjectionEntries,
    PiProjections,
    ForgetJournal,
    Sequences,
    StockDelegations,
}

fn validate_batch_inputs(batch: &Batch, dirty: Option<&BTreeSet<String>>) -> wire::Result<()> {
    if !batch.binding.matches(&batch.checkpoint) {
        return Err(Failure::Binding);
    }
    if let Some(base) = batch.base.as_ref()
        && !batch.checkpoint.advances(base)
    {
        return Err(Failure::Invalid);
    }
    if let Some(tables) = dirty {
        if batch.base.is_none() || tables.is_empty() {
            return Err(Failure::Invalid);
        }
    }
    Ok(())
}

struct PinnedSnapshot {
    manifest: bridge::PinnedFile,
    core: bridge::PinnedFile,
    runtime: bridge::PinnedFile,
    forget_journal: Option<bridge::PinnedFile>,
}

impl PinnedSnapshot {
    fn recheck(&self) -> wire::Result<()> {
        self.manifest.check().map_err(|_| Failure::Integrity)?;
        self.core.check().map_err(|_| Failure::Integrity)?;
        self.runtime.check().map_err(|_| Failure::Integrity)?;
        if let Some(journal) = &self.forget_journal {
            journal.check().map_err(|_| Failure::Integrity)?;
        }
        Ok(())
    }
}

fn pin_and_verify_snapshot_dir(dir: &Path, batch: &Batch) -> wire::Result<PinnedSnapshot> {
    let meta = std::fs::symlink_metadata(dir).map_err(|_| Failure::Source)?;
    if !meta.is_dir() {
        return Err(Failure::Source);
    }

    let manifest_pin =
        bridge::PinnedFile::open(&dir.join(MANIFEST_FILENAME)).map_err(|_| Failure::Source)?;
    let raw_manifest = manifest_pin
        .read_bounded(MAX_MANIFEST_BYTES)
        .map_err(|_| Failure::Source)?;
    let manifest: SnapshotManifest =
        serde_json::from_slice(&raw_manifest).map_err(|_| Failure::Integrity)?;

    if manifest.version != MANIFEST_VERSION
        || manifest.kind != "forward_sqlite_snapshot"
        || manifest.workspace_key != batch.binding.workspace_key
        || manifest.generation != batch.binding.generation
        || manifest.checkpoint != batch.checkpoint
        || manifest.core_file.filename != Source::Core.filename()
        || manifest.runtime_file.filename != Source::Runtime.filename()
    {
        return Err(Failure::Binding);
    }

    let core_pin = bridge::PinnedFile::open(&dir.join(Source::Core.filename()))
        .map_err(|_| Failure::Source)?;
    let (core_sha, core_len) = core_pin.sha256_and_len().map_err(|_| Failure::Integrity)?;
    if core_sha != manifest.core_file.sha256 || core_len != manifest.core_file.bytes {
        return Err(Failure::Integrity);
    }

    let runtime_pin = bridge::PinnedFile::open(&dir.join(Source::Runtime.filename()))
        .map_err(|_| Failure::Source)?;
    let (runtime_sha, runtime_len) = runtime_pin
        .sha256_and_len()
        .map_err(|_| Failure::Integrity)?;
    if runtime_sha != manifest.runtime_file.sha256 || runtime_len != manifest.runtime_file.bytes {
        return Err(Failure::Integrity);
    }

    let journal_path = dir.join("forget-journal.json");
    let forget_journal = if manifest.forget_journal.present {
        let Some(expected_sha) = manifest.forget_journal.sha256.as_deref() else {
            return Err(Failure::Integrity);
        };
        let pin = bridge::PinnedFile::open(&journal_path).map_err(|_| Failure::Privacy)?;
        let (actual_sha, _) = pin.sha256_and_len().map_err(|_| Failure::Privacy)?;
        if actual_sha != expected_sha {
            return Err(Failure::Privacy);
        }
        Some(pin)
    } else {
        match std::fs::symlink_metadata(&journal_path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            _ => return Err(Failure::Privacy),
        }
    };

    Ok(PinnedSnapshot {
        manifest: manifest_pin,
        core: core_pin,
        runtime: runtime_pin,
        forget_journal,
    })
}

fn emit_mapping_projection(
    sink: &mut crypto::BatchSink<'_>,
    projection: &str,
    source: &bridge::OpenedSource,
    mapping: &Mapping,
    secrets: &Secrets,
) -> wire::Result<()> {
    let columns: Vec<crypto::ColumnMeta> = mapping
        .columns
        .iter()
        .map(|c| crypto::ColumnMeta {
            name: c.target.to_owned(),
            kind: bridge::kind_tag(c.kind).to_owned(),
            encrypted: bridge::kind_encrypted(c.kind),
        })
        .collect();
    let check_user_pref_cipher = mapping.source == "user_preferences";
    let key_col = mapping.columns.iter().position(|c| c.target == "key");
    let value_col = mapping
        .columns
        .iter()
        .position(|c| c.target == "value_json");

    let mut builder = sink.begin_projection(projection, columns)?;
    let mut after: Vec<Value> = Vec::new();
    loop {
        let page = match source.page(mapping, &after, SOURCE_PAGE_LIMIT, secrets) {
            Ok(page) => page,
            Err(ImportError::InvalidSource { table, column })
                if column == "status" && is_live_running_usage(source.conn(), table) =>
            {
                diag::emit(diag::Diagnostic {
                    stage: "project.mapping",
                    failure: Failure::Busy,
                    anomaly: None,
                    kind: None,
                    op: Some("SELECT"),
                    table: Some(table),
                    sqlstate: None,
                    detail: Some("running_usage_in_flight"),
                });
                return Err(Failure::Busy);
            }
            Err(err) => {
                let failure = map_import_error(err);
                diag::emit(diag::Diagnostic {
                    stage: "project.mapping",
                    failure,
                    anomaly: None,
                    kind: None,
                    op: Some("SELECT"),
                    table: Some(mapping.source),
                    sqlstate: None,
                    detail: Some("source_page_failed"),
                });
                return Err(failure);
            }
        };
        if page.scanned == 0 {
            break;
        }
        for row in page.rows {
            if check_user_pref_cipher {
                verify_user_preference_ciphertext(&row, key_col, value_col, secrets)?;
            }
            let typed = row
                .iter()
                .zip(mapping.columns.iter())
                .map(|(v, col)| {
                    crypto::TypedValue::from_sqlite(v, col.kind == import::Kind::InternalI64)
                })
                .collect::<wire::Result<Vec<_>>>()?;
            builder.push_row(typed)?;
        }
        if page.last.is_empty() {
            return Err(Failure::Integrity);
        }
        after = page.last;
    }
    builder.finish()
}

fn verify_user_preference_ciphertext(
    row: &[Value],
    key_col: Option<usize>,
    value_col: Option<usize>,
    secrets: &Secrets,
) -> wire::Result<()> {
    let (Some(ki), Some(vi)) = (key_col, value_col) else {
        return Ok(());
    };
    if !matches!(row.get(ki), Some(Value::Text(k)) if k == "memory.reminders") {
        return Ok(());
    }
    let Some(Value::Text(raw)) = row.get(vi) else {
        return Err(Failure::Integrity);
    };
    let parsed: serde_json::Value = serde_json::from_str(raw).map_err(|_| Failure::Integrity)?;
    let Some(obj) = parsed.as_object() else {
        return Err(Failure::Integrity);
    };
    if let Some(enc) = obj.get("encryptedInterests").filter(|v| !v.is_null())
        && !enc
            .as_str()
            .is_some_and(|v| v.is_empty() || secrets.verify(v))
    {
        return Err(Failure::Integrity);
    }
    Ok(())
}

fn is_live_running_usage(conn: &rusqlite::Connection, table: &str) -> bool {
    if !matches!(
        table,
        "assistant_usage" | "auto_approval_usage" | "cli_next_step_usage"
    ) {
        return false;
    }
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_millis()).ok())
        .unwrap_or(0);
    let stale_cutoff = now_ms.saturating_sub(86_400_000);
    conn.query_row(
        &format!(
            "SELECT EXISTS(
                SELECT 1 FROM main.\"{table}\"
                WHERE status = 'running'
                  AND typeof(created_at) = 'integer'
                  AND created_at > 0
                  AND created_at > ?1
             )"
        ),
        [stale_cutoff],
        |r| r.get::<_, bool>(0),
    )
    .unwrap_or(false)
}

pub(super) fn map_import_error(err: ImportError) -> Failure {
    match err {
        ImportError::Source | ImportError::WalPresent => Failure::Source,
        ImportError::Unmapped | ImportError::Mapping => Failure::Schema,
        ImportError::Invalid | ImportError::InvalidSource { .. } => Failure::Integrity,
        ImportError::Integrity => Failure::Integrity,
        ImportError::Key => Failure::Permission,
        ImportError::Busy => Failure::Busy,
        ImportError::AlreadyRunning
        | ImportError::BatchConflict
        | ImportError::NewDatabaseRequired
        | ImportError::AlreadySealed
        | ImportError::Database
        | ImportError::Interrupted => Failure::Storage,
    }
}
