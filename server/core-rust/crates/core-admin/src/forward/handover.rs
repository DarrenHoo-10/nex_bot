//! D1+D2 single-account forward write-authority handover controller.
//!
//! Coordinates the trusted local private freeze request (`<workspaceKey>.request`),
//! verified frozen receipt (`<workspaceKey>.frozen`), persistent one-way handover
//! state machine, real frozen-vs-shadow reconciliation (`progress` + `shadow::read`
//! + `target::lookup` + `audit::verify`), independent business PG seal verification,
//! atomic dual-WID `IMPORTING -> SHADOW` and `SHADOW -> RUST_ACTIVE` transitions
//! over the `verify_control_role`-verified controller pool, and independent dual
//! lease readback producing `routing::RustLeaseProof`.
use super::wire::Result;
use std::path::Path;

mod authority;
mod protocol;
mod store;
#[cfg(test)]
mod tests;
mod types;
mod verify;

pub(crate) use authority::{
    ActivateRustRequest, DeviceAdmission, ShadowTransitionRequest, activate_business_rust_active,
    build_business_seal_receipt, read_dual_rust_lease_proof, read_pg_db_identity,
    transition_business_to_shadow, validate_common_transition_evidence, verify_business_seal,
};
pub(crate) use protocol::{
    format_freeze_request_line, parse_and_verify_frozen_bytes, read_and_verify_frozen,
    sign_freeze_request_bytes, write_freeze_request,
};
pub(crate) use store::HandoverStore;
pub(crate) use types::{
    ActivePhaseReceipt, AuditEventCode, BusinessSealReceipt, FreezeRequestRecord, FrozenReceipt,
    HandoverAuditEntry, HandoverBinding, HandoverPhase, HandoverSummary, MAX_SAFE_JS_INT,
    PgDbIdentity, RecoveryAction, RecoveryAssessment, ShadowPhaseReceipt, ShadowReconcileReceipt,
};
pub(crate) use verify::{capture_frozen_source_snapshot, reconcile_frozen_with_shadow};

/// Atomically writes the signed `<workspaceKey>.request` into `handoff_dir`
/// using `<workspaceKey>.handoff-key` and advances `HandoverStore` from
/// `Prepared` to `FreezeRequested` via CAS.
pub(crate) fn request_freeze(
    store: &mut HandoverStore,
    handoff_dir: &Path,
    binding: &HandoverBinding,
    expected_version: i64,
    now_ms: i64,
) -> Result<(FreezeRequestRecord, HandoverSummary)> {
    binding.validate()?;
    let current = store.summary(binding.workspace_key(), Some(binding.cut_id()))?;
    if current.state_version != expected_version {
        return Err(super::wire::Failure::Conflict);
    }
    if current.phase != HandoverPhase::Prepared && current.phase != HandoverPhase::FreezeRequested {
        return Err(super::wire::Failure::Conflict);
    }
    let req = write_freeze_request(handoff_dir, &binding.shadow)?;
    let summary =
        store.record_freeze_requested(binding, &req.request_digest, expected_version, now_ms)?;
    Ok((req, summary))
}

/// Reads and constant-time-verifies `<workspaceKey>.frozen` from `handoff_dir`
/// using `<workspaceKey>.handoff-key`, binds the final dual-database checkpoint
/// immutably in `HandoverStore`, and advances `FreezeRequested -> FrozenVerified`.
pub(crate) fn receive_frozen(
    store: &mut HandoverStore,
    handoff_dir: &Path,
    binding: &HandoverBinding,
    expected_version: i64,
    now_ms: i64,
) -> Result<(FrozenReceipt, HandoverSummary)> {
    binding.validate()?;
    let receipt = read_and_verify_frozen(handoff_dir, &binding.shadow)?;
    let summary = store.record_frozen_verified(binding, &receipt, expected_version, now_ms)?;
    Ok((receipt, summary))
}
