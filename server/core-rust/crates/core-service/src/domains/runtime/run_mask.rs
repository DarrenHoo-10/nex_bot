//! Per-run monotonic vault mask state (`runMask`) and streaming masker wiring.
//!
//! Mirrors Node Core `server/personal-os/runtime.ts` (`runMask`, `pushStreamDelta`,
//! `flushStreamMasker`): once a run starts, every vault secret observed at start
//! or added/rotated mid-run stays masked for the rest of the run across live
//! `TextDelta` streaming, tool results, checkpoints, compaction, and final
//! persistence—even if the secret is deleted or rotated before the run ends.
use core_domain::{
    CoreError, Result,
    access::{EffectKey, WorkspaceId},
    domains::{
        conversations::Pending,
        runtime::{
            Authorization, Candidate, Dependencies, Intent, Operation, Outbound, Permit, Retention,
            Run, RunOptions, TaskModel, TaskModels, ToolRecheck, ToolResultMask,
            media::mask_media_value,
        },
        vault::{Masks, OwnedStreamMasker, VaultKey},
    },
    ports::Call,
    session::v1::{Event, Snapshot},
};
use core_store::{
    domains::runtime::{Ports, RuntimeWatch},
    postgres::{PgTx, PgWrite},
};
use core_wire::runner::v1::{Compact, Content, HandoverInfo, Purpose, ToolResult};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use zeroize::Zeroizing;

struct RunMaskInner {
    snapshot: Option<Arc<Masks>>,
    masks: Arc<Masks>,
}

/// Monotonic per-run vault mask accumulator. Never removes previously seen
/// secrets; dropped and zeroized when the run exits.
pub(super) struct RunMasks {
    state: Mutex<RunMaskInner>,
    pub(super) cancelled: CancellationToken,
    generation: i64,
}

impl RunMasks {
    #[cfg(test)]
    pub(super) fn new() -> Self {
        Self::for_generation(0)
    }

    fn for_generation(generation: i64) -> Self {
        Self {
            generation,
            cancelled: CancellationToken::new(),
            state: Mutex::new(RunMaskInner {
                snapshot: None,
                masks: Arc::new(Masks::default()),
            }),
        }
    }

    pub(super) fn current(&self) -> Arc<Masks> {
        self.state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .masks
            .clone()
    }

    /// VaultKey caches committed snapshots by workspace, cut and epoch.
    /// Retain the union for this run, including keys since rotated away.
    async fn snapshot<M: Send>(
        &self,
        tx: &mut PgTx<M>,
        key: &VaultKey,
    ) -> Result<(i64, Arc<Masks>)> {
        let (epoch, latest) = tx.vault_mask_snapshot(key).await?;
        let mut guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
        if !guard
            .snapshot
            .as_ref()
            .is_some_and(|old| Arc::ptr_eq(old, &latest))
        {
            if guard.masks.is_empty() {
                guard.masks = latest.clone();
            } else if !latest.is_empty() {
                let mut next = (*guard.masks).clone();
                if next.merge(&latest) {
                    guard.masks = Arc::new(next);
                }
            }
            guard.snapshot = Some(latest);
        }
        Ok((epoch, guard.masks.clone()))
    }

    pub(super) async fn refresh<M: Send>(
        &self,
        tx: &mut PgTx<M>,
        key: &VaultKey,
    ) -> Result<Arc<Masks>> {
        Ok(self.snapshot(tx, key).await?.1)
    }

    pub(super) async fn checked(&self, tx: &mut PgWrite, key: &VaultKey) -> Result<Arc<Masks>> {
        let (epoch, masks) = self.snapshot(tx, key).await?;
        tx.check_vault_mask_epoch(epoch).await?;
        Ok(masks)
    }

    #[cfg(test)]
    pub(super) fn merge_for_test(&self, extra: &Masks) -> Arc<Masks> {
        let mut guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let mut next = (*guard.masks).clone();
        if next.merge(extra) {
            guard.masks = Arc::new(next);
        }
        guard.masks.clone()
    }
}

#[derive(Default)]
struct RegistryInner {
    by_run: HashMap<(WorkspaceId, String), Arc<RunMasks>>,
    by_task: HashMap<(WorkspaceId, String), (String, Arc<RunMasks>)>,
}

/// Shared registry of active runs' monotonic `RunMasks`, allowing both the
/// run driver (`dispatch`) and tool worker (`tools`) to share the exact same
/// monotonic mask set for an in-flight run.
#[derive(Default)]
pub(super) struct RunMaskRegistry {
    inner: Mutex<RegistryInner>,
}

impl RunMaskRegistry {
    pub(super) fn register(self: &Arc<Self>, wid: WorkspaceId, run: &Run) -> RunMaskGuard {
        let masks = Arc::new(RunMasks::for_generation(run.generation));
        let mut guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        let key = (wid, run.id.clone());
        if guard.by_run.contains_key(&key)
            || run.task.as_ref().is_some_and(|task| {
                guard
                    .by_task
                    .get(&(wid, task.clone()))
                    .is_some_and(|(_, old)| old.generation >= run.generation)
            })
        {
            masks.cancelled.cancel();
        } else {
            guard.by_run.insert(key, masks.clone());
            if let Some(task) = &run.task
                && let Some((_, prior)) = guard
                    .by_task
                    .insert((wid, task.clone()), (run.id.clone(), masks.clone()))
            {
                prior.cancelled.cancel();
            }
        }
        RunMaskGuard {
            registry: self.clone(),
            wid,
            run_id: run.id.clone(),
            task_id: run.task.clone(),
            masks,
        }
    }

    pub(super) fn has_workspace(&self, wid: WorkspaceId) -> bool {
        self.inner
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .by_run
            .keys()
            .any(|(w, _)| *w == wid)
    }

    pub(super) fn for_run(&self, wid: WorkspaceId, run_id: &str) -> Option<Arc<RunMasks>> {
        self.inner
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .by_run
            .get(&(wid, run_id.to_owned()))
            .cloned()
    }

    pub(super) fn for_task(&self, wid: WorkspaceId, task_id: &str) -> Option<Arc<RunMasks>> {
        self.inner
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .by_task
            .get(&(wid, task_id.to_owned()))
            .map(|(_, masks)| masks.clone())
    }
}

pub(super) struct RunMaskGuard {
    registry: Arc<RunMaskRegistry>,
    wid: WorkspaceId,
    run_id: String,
    task_id: Option<String>,
    masks: Arc<RunMasks>,
}

impl RunMaskGuard {
    pub(super) fn masks(&self) -> &Arc<RunMasks> {
        &self.masks
    }
}

impl Drop for RunMaskGuard {
    fn drop(&mut self) {
        self.masks.cancelled.cancel();
        let mut guard = self
            .registry
            .inner
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let run_key = (self.wid, self.run_id.clone());
        if !guard
            .by_run
            .get(&run_key)
            .is_some_and(|m| Arc::ptr_eq(m, &self.masks))
        {
            return;
        }
        guard.by_run.remove(&run_key);
        if let Some(task_id) = &self.task_id {
            let key = (self.wid, task_id.clone());
            if guard
                .by_task
                .get(&key)
                .is_some_and(|(id, _)| id == &self.run_id)
            {
                guard.by_task.remove(&key);
            }
        }
    }
}

/// Per-run streaming state tracking raw runner UTF-16 offset continuity and the
/// cross-chunk `OwnedStreamMasker` backed by the run's monotonic `RunMasks`.
pub(super) struct RunStream {
    pub(super) masks: Arc<RunMasks>,
    masker: OwnedStreamMasker,
    applied: Arc<Masks>,
    recent: Zeroizing<String>,
    echoed: Zeroizing<String>,
    raw_offset: u64,
    // UTF-16 on the wire; bytes only for the database append precondition.
    pub(super) visible_offset: u64,
    pub(super) saved_bytes: i64,
    pub(super) batch: String,
    pub(super) due: Option<Instant>,
    pub(super) watch: RuntimeWatch,
    pub(super) stamp: Option<u64>,
    pub(super) topic: Option<bool>,
    pub(super) revoked: CancellationToken,
}

impl RunStream {
    pub(super) fn new(masks: Arc<RunMasks>, wid: WorkspaceId, revoked: CancellationToken) -> Self {
        let initial = masks.current();
        Self {
            masks,
            masker: OwnedStreamMasker::new(initial.clone()),
            applied: initial,
            recent: Zeroizing::default(),
            echoed: Zeroizing::default(),
            raw_offset: 0,
            visible_offset: 0,
            saved_bytes: 0,
            batch: String::new(),
            due: None,
            watch: RuntimeWatch::new(wid),
            stamp: None,
            topic: None,
            revoked,
        }
    }

    pub(super) fn has_pending(&self) -> bool {
        self.masker.has_pending()
    }

    pub(super) fn check_raw_offset(&self, offset: u64) -> Result<()> {
        if offset != self.raw_offset {
            return Err(CoreError::Conflict);
        }
        Ok(())
    }

    pub(super) fn advance_raw_offset(&mut self, offset: u64, text: &str) -> Result<()> {
        self.check_raw_offset(offset)?;
        self.raw_offset = self
            .raw_offset
            .checked_add(text.encode_utf16().count() as u64)
            .ok_or(CoreError::Invalid)?;
        Ok(())
    }

    // A newly added key can start in text that was safe (and already
    // emitted) before rotation. Re-feed only that possible prefix, even
    // across a database batch boundary. Do not emit the prefix twice.
    fn rotate(&mut self, latest: Arc<Masks>) -> String {
        if Arc::ptr_eq(&self.applied, &latest) {
            return String::new();
        }
        self.applied = latest.clone();
        let held = self.masker.take_buffer();
        let fresh = held.strip_prefix(self.echoed.as_str()).unwrap_or(&held);
        self.masker = OwnedStreamMasker::new(latest);
        self.masker.push(&self.recent);
        let mut prefix = self.masker.take_buffer();
        self.echoed = prefix.clone();
        prefix.push_str(fresh);
        self.masker.push(&prefix)
    }

    fn release(&mut self, mut out: String) -> String {
        if !self.echoed.is_empty() && !out.is_empty() {
            let common: usize = self
                .echoed
                .chars()
                .zip(out.chars())
                .take_while(|(a, b)| a == b)
                .map(|(a, _)| a.len_utf8())
                .sum();
            self.echoed.drain(..common);
            out.drain(..common);
            if !out.is_empty() {
                self.echoed.clear();
            }
        }
        // A vault entry is at most 16 KiB. JSON escapes expand a byte
        // at most sixfold. Trim in blocks rather than shifting every frame.
        const WINDOW: usize = 6 * 16 * 1024;
        self.recent.push_str(&out);
        if self.recent.len() > WINDOW * 2 {
            let mut start = self.recent.len() - WINDOW;
            while !self.recent.is_char_boundary(start) {
                start -= 1;
            }
            self.recent.drain(..start);
        }
        out
    }

    pub(super) fn push_with_masks(&mut self, text: &str, latest: Arc<Masks>) -> String {
        let mut out = self.rotate(latest);
        out.push_str(&self.masker.push(text));
        self.release(out)
    }

    pub(super) fn flush_with_masks(&mut self, latest: Arc<Masks>) -> String {
        let mut out = self.rotate(latest);
        out.push_str(&self.masker.flush());
        self.release(out)
    }

    pub(super) fn discard(&mut self) {
        self.masker.discard();
        self.batch.clear();
        self.due = None;
    }
}

fn sanitize_snapshot_with_masks(delta: &mut Snapshot, masks: &Masks) -> Result<()> {
    for row in &mut delta.events {
        match &mut row.event {
            Event::Assistant { content }
            | Event::Notice { content, .. }
            | Event::Summary { content, .. }
            | Event::Excerpt { content, .. } => {
                for item in content {
                    match item {
                        Content::Text { text } => *text = masks.redact(text),
                        Content::ToolResult(r) => {
                            r.result = mask_media_value(&r.result, masks).0;
                        }
                        Content::ToolRequest(c)
                            if masks.contains(&json!(c.arguments).to_string()) =>
                        {
                            return Err(CoreError::Forbidden);
                        }
                        _ => (),
                    }
                }
            }
            Event::ToolResult(r) => {
                r.result = mask_media_value(&r.result, masks).0;
            }
            Event::ToolRequest(c) if masks.contains(&json!(c.arguments).to_string()) => {
                return Err(CoreError::Forbidden);
            }
            Event::Handover {
                summary, segments, ..
            } => {
                *summary = masks.redact(summary);
                for seg in segments {
                    seg.body = masks.redact(&seg.body);
                }
            }
            _ => (),
        }
    }
    Ok(())
}

/// Decorator over `Ports` for an active run, enforcing its monotonic `runMask`
/// across `visible`, `sanitize`, `mask_result`, `permit`, and `context`.
pub(super) struct RunMaskPorts {
    inner: Arc<Ports>,
    run_masks: Arc<RunMasks>,
    vault: Option<Arc<VaultKey>>,
}

impl RunMaskPorts {
    pub(super) fn new(
        inner: Arc<Ports>,
        run_masks: Arc<RunMasks>,
        vault: Option<Arc<VaultKey>>,
    ) -> Self {
        Self {
            inner,
            run_masks,
            vault,
        }
    }

    async fn masks_for(&self, tx: &mut PgWrite) -> Result<Arc<Masks>> {
        if let Some(key) = &self.vault {
            self.run_masks.checked(tx, key).await
        } else {
            Ok(self.run_masks.current())
        }
    }
}

impl TaskModels<PgWrite> for RunMaskPorts {
    fn task_model<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        bot: &'a str,
        task: &'a str,
        selection: &'a Value,
    ) -> Pending<'a, TaskModel> {
        self.inner.task_model(tx, bot, task, selection)
    }
}

impl ToolRecheck<PgWrite> for RunMaskPorts {
    fn recheck<'a>(&'a self, tx: &'a mut PgWrite, op: &'a Operation) -> Pending<'a, ()> {
        self.inner.recheck(tx, op)
    }
}

impl ToolResultMask<PgWrite> for RunMaskPorts {
    fn mask_result<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        id: &'a str,
        result: &'a mut ToolResult,
    ) -> Pending<'a, ()> {
        Box::pin(async move {
            if result.call_id != id {
                return Err(CoreError::Forbidden);
            }
            let masks = self.masks_for(tx).await?;
            if !masks.is_empty() {
                result.result = mask_media_value(&result.result, &masks).0;
            }
            self.inner.mask_result(tx, id, result).await
        })
    }
}

impl Dependencies<PgWrite> for RunMaskPorts {
    fn pairing_command(&self, wid: Uuid, run: &Run, call: &str, sealed: &str) -> Result<String> {
        self.inner.pairing_command(wid, run, call, sealed)
    }
    fn run_options<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        work: &'a Candidate,
    ) -> Pending<'a, RunOptions> {
        self.inner.run_options(tx, work)
    }
    fn permit<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        run: &'a Run,
        purpose: Purpose,
        model: &'a str,
        tokens: u32,
    ) -> Pending<'a, Permit> {
        Box::pin(async move {
            let mut permit = self.inner.permit(tx, run, purpose, model, tokens).await?;
            let masks = self.masks_for(tx).await?;
            if !masks.is_empty() {
                permit.prompt.profile = masks.mask_deep(&permit.prompt.profile).0;
                permit.prompt.peers = masks.mask_deep(&permit.prompt.peers).0;
                permit.prompt.peer_status = masks.mask_deep(&permit.prompt.peer_status).0;
                permit.prompt.skills = masks.mask_deep(&permit.prompt.skills).0;
                permit.prompt.devices = masks.mask_deep(&permit.prompt.devices).0;
                permit.prompt.connectors = masks.mask_deep(&permit.prompt.connectors).0;
                permit.prompt.topic_note = masks.redact(&permit.prompt.topic_note);
                permit.prompt.topic_volatile = masks.redact(&permit.prompt.topic_volatile);
                permit.prompt.memory = masks.redact(&permit.prompt.memory);
                permit.prompt.history = masks.redact(&permit.prompt.history);
                permit.prompt.finance_evidence = masks.redact(&permit.prompt.finance_evidence);
                permit.prompt.kept = masks.redact(&permit.prompt.kept);
            }
            Ok(permit)
        })
    }
    fn sanitize<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        run: &'a Run,
        delta: &'a mut Snapshot,
    ) -> Pending<'a, ()> {
        Box::pin(async move {
            self.inner.sanitize(tx, run, delta).await?;
            let masks = self.masks_for(tx).await?;
            if !masks.is_empty() {
                sanitize_snapshot_with_masks(delta, &masks)?;
            }
            Ok(())
        })
    }
    fn visible<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        run: &'a Run,
        text: &'a str,
    ) -> Pending<'a, String> {
        Box::pin(async move {
            let safe = self.inner.visible(tx, run, text).await?;
            let masks = self.masks_for(tx).await?;
            if masks.is_empty() {
                Ok(safe)
            } else {
                Ok(masks.redact(&safe))
            }
        })
    }
    fn authorize<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        run: &'a Run,
        intent: &'a Intent,
    ) -> Pending<'a, Authorization> {
        self.inner.authorize(tx, run, intent)
    }
    fn approval<'a>(&'a self, tx: &'a mut PgWrite, op: &'a Operation) -> Pending<'a, ()> {
        self.inner.approval(tx, op)
    }
    fn start_tool<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        op: &'a Operation,
        key: &'a EffectKey,
    ) -> Pending<'a, ()> {
        self.inner.start_tool(tx, op, key)
    }
    fn local<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        op: &'a Operation,
    ) -> Pending<'a, Option<ToolResult>> {
        self.inner.local(tx, op)
    }
    fn outbound<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        op: &'a Operation,
    ) -> Pending<'a, Option<Outbound>> {
        self.inner.outbound(tx, op)
    }
    fn dispatch<'a>(
        &'a self,
        op: &'a Operation,
        call: &'a Call,
    ) -> Pending<'a, core_domain::domains::runtime::Dispatch> {
        self.inner.dispatch(op, call)
    }
    fn media<'a>(
        &'a self,
        run: &'a Run,
        reference: &'a str,
        offset: u64,
        limit: u32,
        call: &'a Call,
    ) -> Pending<'a, (String, bool)> {
        self.inner.media(run, reference, offset, limit, call)
    }
    fn context<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        run: &'a Run,
        covered: &'a [String],
    ) -> Pending<'a, HandoverInfo> {
        Box::pin(async move {
            let mut info = self.inner.context(tx, run, covered).await?;
            let masks = self.masks_for(tx).await?;
            if !masks.is_empty() {
                if let Some(note) = &mut info.working_note {
                    *note = masks.redact(note);
                }
                for report in &mut info.job_reports {
                    report.title = masks.redact(&report.title);
                    report.summary = masks.redact(&report.summary);
                    if let Some(detail) = &mut report.detail {
                        *detail = masks.redact(detail);
                    }
                }
            }
            Ok(info)
        })
    }
    fn activate<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        run: &'a Run,
        compact: &'a Compact,
        summary: &'a str,
    ) -> Pending<'a, Option<String>> {
        self.inner.activate(tx, run, compact, summary)
    }
    fn ended<'a>(&'a self, tx: &'a mut PgWrite, task: &'a str, status: &'a str) -> Pending<'a, ()> {
        self.inner.ended(tx, task, status)
    }
    fn retention<'a>(&'a self, tx: &'a mut PgWrite, id: &'a str) -> Pending<'a, Retention> {
        self.inner.retention(tx, id)
    }
}

/// Decorator used by the tool worker (`tools` job) so local tool execution,
/// preparation failures, and outbound `ToolReceipt` registration all redact
/// tool results with the active run's monotonic `runMask` before persistence.
pub(super) struct ActiveToolPorts {
    inner: Arc<Ports>,
    registry: Arc<RunMaskRegistry>,
    wid: WorkspaceId,
    run_hint: Option<String>,
    vault: Option<Arc<VaultKey>>,
}

impl ActiveToolPorts {
    pub(super) fn new(
        inner: Arc<Ports>,
        registry: Arc<RunMaskRegistry>,
        wid: WorkspaceId,
        run_hint: Option<String>,
        vault: Option<Arc<VaultKey>>,
    ) -> Self {
        Self {
            inner,
            registry,
            wid,
            run_hint,
            vault,
        }
    }
}

impl TaskModels<PgWrite> for ActiveToolPorts {
    fn task_model<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        bot: &'a str,
        task: &'a str,
        selection: &'a Value,
    ) -> Pending<'a, TaskModel> {
        self.inner.task_model(tx, bot, task, selection)
    }
}

impl ToolRecheck<PgWrite> for ActiveToolPorts {
    fn recheck<'a>(&'a self, tx: &'a mut PgWrite, op: &'a Operation) -> Pending<'a, ()> {
        self.inner.recheck(tx, op)
    }
}

impl ToolResultMask<PgWrite> for ActiveToolPorts {
    fn mask_result<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        id: &'a str,
        result: &'a mut ToolResult,
    ) -> Pending<'a, ()> {
        Box::pin(async move {
            if result.call_id != id {
                return Err(CoreError::Forbidden);
            }
            let run_masks = match self
                .run_hint
                .as_deref()
                .and_then(|id| self.registry.for_run(self.wid, id))
            {
                Some(m) => Some(m),
                None if self.registry.has_workspace(self.wid) => tx
                    .tool_call_run_id(id)
                    .await?
                    .and_then(|run_id| self.registry.for_run(self.wid, &run_id)),
                None => None,
            };
            if let Some(run_masks) = run_masks {
                let masks = if let Some(key) = &self.vault {
                    run_masks.checked(tx, key).await?
                } else {
                    run_masks.current()
                };
                if !masks.is_empty() {
                    result.result = mask_media_value(&result.result, &masks).0;
                }
            }
            self.inner.mask_result(tx, id, result).await
        })
    }
}

impl Dependencies<PgWrite> for ActiveToolPorts {
    fn pairing_command(&self, wid: Uuid, run: &Run, call: &str, sealed: &str) -> Result<String> {
        self.inner.pairing_command(wid, run, call, sealed)
    }
    fn run_options<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        work: &'a Candidate,
    ) -> Pending<'a, RunOptions> {
        self.inner.run_options(tx, work)
    }
    fn permit<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        run: &'a Run,
        purpose: Purpose,
        model: &'a str,
        tokens: u32,
    ) -> Pending<'a, Permit> {
        self.inner.permit(tx, run, purpose, model, tokens)
    }
    fn sanitize<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        run: &'a Run,
        delta: &'a mut Snapshot,
    ) -> Pending<'a, ()> {
        self.inner.sanitize(tx, run, delta)
    }
    fn visible<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        run: &'a Run,
        text: &'a str,
    ) -> Pending<'a, String> {
        self.inner.visible(tx, run, text)
    }
    fn authorize<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        run: &'a Run,
        intent: &'a Intent,
    ) -> Pending<'a, Authorization> {
        self.inner.authorize(tx, run, intent)
    }
    fn approval<'a>(&'a self, tx: &'a mut PgWrite, op: &'a Operation) -> Pending<'a, ()> {
        self.inner.approval(tx, op)
    }
    fn start_tool<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        op: &'a Operation,
        key: &'a EffectKey,
    ) -> Pending<'a, ()> {
        self.inner.start_tool(tx, op, key)
    }
    fn local<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        op: &'a Operation,
    ) -> Pending<'a, Option<ToolResult>> {
        self.inner.local(tx, op)
    }
    fn outbound<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        op: &'a Operation,
    ) -> Pending<'a, Option<Outbound>> {
        self.inner.outbound(tx, op)
    }
    fn dispatch<'a>(
        &'a self,
        op: &'a Operation,
        call: &'a Call,
    ) -> Pending<'a, core_domain::domains::runtime::Dispatch> {
        self.inner.dispatch(op, call)
    }
    fn media<'a>(
        &'a self,
        run: &'a Run,
        reference: &'a str,
        offset: u64,
        limit: u32,
        call: &'a Call,
    ) -> Pending<'a, (String, bool)> {
        self.inner.media(run, reference, offset, limit, call)
    }
    fn context<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        run: &'a Run,
        covered: &'a [String],
    ) -> Pending<'a, HandoverInfo> {
        self.inner.context(tx, run, covered)
    }
    fn activate<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        run: &'a Run,
        compact: &'a Compact,
        summary: &'a str,
    ) -> Pending<'a, Option<String>> {
        self.inner.activate(tx, run, compact, summary)
    }
    fn ended<'a>(&'a self, tx: &'a mut PgWrite, task: &'a str, status: &'a str) -> Pending<'a, ()> {
        self.inner.ended(tx, task, status)
    }
    fn retention<'a>(&'a self, tx: &'a mut PgWrite, id: &'a str) -> Pending<'a, Retention> {
        self.inner.retention(tx, id)
    }
}
