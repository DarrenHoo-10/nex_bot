use super::super::{
    Checkpoint,
    audit::{self, AuditScope},
    baseline, compare, finalize,
    progress::{CheckpointSummary, ProgressStore, SyncStatus},
    reader, shadow, target,
    wire::{Failure, Result},
};
use super::{
    store::HandoverStore,
    types::{
        FrozenReceipt, HandoverBinding, HandoverPhase, HandoverSummary, ShadowReconcileReceipt,
        sha256_hex,
    },
};
use crate::import::Secrets;
use sqlx::PgPool;
use std::path::Path;

/// Captures a fresh offline full snapshot from the already-frozen source
/// workspace and verifies that its dual-database checkpoint matches the
/// signed `FrozenReceipt` byte-for-byte.
pub(crate) fn capture_frozen_source_snapshot(
    workspace_dir: &Path,
    destination: &Path,
    frozen: &FrozenReceipt,
    check: impl Fn(&rusqlite::Connection, &rusqlite::Connection, &Checkpoint) -> Result<()>,
) -> Result<Checkpoint> {
    if !frozen.binding.matches(&frozen.checkpoint) {
        return Err(Failure::Binding);
    }
    let request = baseline::CaptureRequest {
        workspace_dir,
        destination,
        binding: frozen.binding.clone(),
        prior: None,
        consume_options: reader::ConsumeOptions::default(),
        observed_at_ms: None,
    };
    let outcome = baseline::capture(&request, |core, runtime, cp| {
        if cp != &frozen.checkpoint {
            return Err(Failure::Conflict);
        }
        check(core, runtime, cp)
    })?;
    match outcome {
        baseline::CaptureOutcome::Captured(image) if image.checkpoint == frozen.checkpoint => {
            Ok(image.checkpoint)
        }
        _ => Err(Failure::Conflict),
    }
}

/// Independently reconciles the verified frozen checkpoint recorded in
/// `HandoverStore` against ALL four authoritative sources (never trusting local
/// `ProgressStore` alone and never trusting caller booleans):
/// 1. Local `ProgressStore` confirmed checkpoint and clean ready state.
/// 2. Live read-only PG shadow view (`forward::shadow::read`).
/// 3. Live independent PG commit receipt lookup (`forward::target::lookup`).
/// 4. Full offline snapshot recomputation & shadow block authentication
///    (`forward::audit::verify`).
///
/// Advances `HandoverStore` from `FrozenVerified` to `ShadowReconciled` via CAS.
/// Shadow reconciliation NEVER grants `app.*` business write authority.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn reconcile_frozen_with_shadow(
    store: &mut HandoverStore,
    progress: &ProgressStore,
    shadow_pool: &PgPool,
    frozen_snapshot_dir: &Path,
    secrets: &Secrets,
    shadow_key: &[u8; 32],
    binding: &HandoverBinding,
    expected_version: i64,
    now_ms: i64,
) -> Result<(finalize::ShadowReconciliation, HandoverSummary)> {
    binding.validate()?;
    if expected_version <= 0 || now_ms <= 0 {
        return Err(Failure::Invalid);
    }

    let current = store.summary(binding.workspace_key(), Some(binding.cut_id()))?;
    if current.state_version != expected_version {
        return Err(Failure::Conflict);
    }
    if !matches!(
        current.phase,
        HandoverPhase::FrozenVerified
            | HandoverPhase::ShadowReconciled
            | HandoverPhase::BusinessSealed
            | HandoverPhase::BusinessShadowPending
            | HandoverPhase::BusinessShadow
            | HandoverPhase::BusinessActivePending
            | HandoverPhase::SingleWriterAdmitted
    ) {
        return Err(Failure::Conflict);
    }
    if current.generation != binding.generation()
        || current.shadow_wid != binding.shadow_wid()
        || current.business_app_wid != binding.business_app_wid
        || current.business_edge_wid != binding.business_edge_wid
        || current.cut_epoch != binding.cut_epoch()
    {
        return Err(Failure::Binding);
    }
    let frozen_cp = current.frozen_checkpoint.ok_or(Failure::Integrity)?;

    // 1. Verify local ProgressStore matches frozen checkpoint cleanly.
    let prog = progress
        .summary(binding.workspace_key(), Some(binding.generation()))
        .map_err(|_| Failure::Conflict)?;
    if prog.target_wid != binding.shadow_wid()
        || !prog.baseline_confirmed
        || prog.needs_rebuild
        || prog.in_flight_batch.is_some()
        || prog.status != SyncStatus::Ready
        || prog.confirmed_checkpoint != Some(frozen_cp)
    {
        return Err(Failure::Conflict);
    }
    let expected_batch_id = prog.last_confirmed_batch_id.ok_or(Failure::Conflict)?;

    // 2. Read live PG shadow view under the read-only shadow principal.
    let view = shadow::read(shadow_pool, &binding.shadow).await?;
    let view_cp = CheckpointSummary {
        core_schema_version: view.batch.checkpoint.core.schema_version,
        core_seq: view.batch.checkpoint.core.seq,
        runtime_schema_version: view.batch.checkpoint.runtime.schema_version,
        runtime_seq: view.batch.checkpoint.runtime.seq,
    };
    if view.batch.binding != binding.shadow
        || view_cp != frozen_cp
        || view.proof.batch_id != expected_batch_id
        || view.proof.workspace_key != binding.workspace_key()
        || view.proof.generation != binding.generation()
        || view.proof.target_wid != binding.shadow_wid()
        || view.proof.target_checkpoint != view.batch.checkpoint
    {
        return Err(Failure::Integrity);
    }

    // 3. Independent PG receipt lookup for exact batch equality.
    let looked_up = target::lookup(shadow_pool, &view.batch)
        .await?
        .ok_or(Failure::UnknownCommit)?;
    if looked_up.batch_id != view.proof.batch_id
        || looked_up.target_commit_receipt != view.proof.target_commit_receipt
        || looked_up.payload_digest != view.proof.payload_digest
        || looked_up.committed_at_ms != view.proof.committed_at_ms
        || looked_up.target_checkpoint != view.batch.checkpoint
    {
        return Err(Failure::Integrity);
    }

    let comparison = compare::compare_views(
        frozen_snapshot_dir,
        &binding.shadow,
        &view.batch.checkpoint,
        &view,
        secrets,
        shadow_key,
    )?;
    if !comparison.matched || !comparison.diffs.is_empty() {
        return Err(Failure::Integrity);
    }
    let batch = view.batch;
    drop(view.blocks);
    // 4. Independent full-snapshot audit against the frozen offline snapshot.
    let audit_summary = audit::verify(
        shadow_pool,
        frozen_snapshot_dir,
        &batch,
        &looked_up,
        secrets,
        shadow_key,
    )
    .await?;
    if audit_summary.scope != AuditScope::ShadowOnly
        || audit_summary.app_activation_permitted
        || audit_summary.core_schema_version != frozen_cp.core_schema_version
        || audit_summary.core_seq != frozen_cp.core_seq
        || audit_summary.runtime_schema_version != frozen_cp.runtime_schema_version
        || audit_summary.runtime_seq != frozen_cp.runtime_seq
    {
        return Err(Failure::Integrity);
    }

    let reconciliation =
        finalize::ShadowReconciliation::from_audit(&batch, &looked_up, &audit_summary, None)?;
    let receipt = ShadowReconcileReceipt {
        workspace_key: binding.workspace_key().to_owned(),
        generation: binding.generation().to_owned(),
        shadow_wid: binding.shadow_wid(),
        cut_id: binding.cut_id(),
        cut_epoch: binding.cut_epoch(),
        batch_id: looked_up.batch_id,
        commit_receipt_digest: sha256_hex(looked_up.target_commit_receipt.as_bytes()),
        full_projection_digest: audit_summary.full_projection_digest,
        checkpoint: frozen_cp,
        scope: audit_summary.scope,
        reconciled_at_ms: now_ms,
    };
    let summary = store.record_shadow_reconciled(binding, &receipt, expected_version, now_ms)?;
    Ok((reconciliation, summary))
}
