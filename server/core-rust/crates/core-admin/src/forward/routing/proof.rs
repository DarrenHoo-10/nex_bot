use super::{
    MAX_CLOCK_SKEW_MS, MAX_PROOF_AGE_MS, MAX_SAFE_INT, MIGRATED_EDGE_PORT_MAX,
    MIGRATED_EDGE_PORT_MIN, MIN_LEASE_REMAINING_MS,
    handoff::{VerifiedHandoff, sha256_hex},
};
use crate::forward::{
    Checkpoint,
    progress::{derive_workspace_key, valid_hex},
    wire::{Binding, Failure, Result},
};
use core_domain::site::config::ISSUER;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use uuid::Uuid;

/// Official identity verified against the User Center (`issuer + subject`).
/// Plaintext `subject` is verified to derive `binding.workspace_key` and is
/// never written into the emitted route manifest or logs.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct IdentityProof {
    pub issuer: String,
    pub subject: String,
}

/// Real Node-side durable freeze and drain proof.
/// Per contract, signed `.frozen` alone is insufficient: persistent fence and
/// zero in-flight/unknown/active-device drain must both be proven.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct NodeFreezeAttestation {
    pub fence_durable: bool,
    pub fence_persisted_before_bg_start: bool,
    pub admitted_new_writes_stopped: bool,
    pub in_flight_tasks: u64,
    pub in_flight_outbox: u64,
    pub unknown_effects: u64,
    pub active_device_sessions: u64,
    pub final_capture_checkpoint: Checkpoint,
    pub source_snapshot_digest: String,
    pub verified_at_ms: i64,
}

/// Final shadow commit & audit proof matching the frozen watermarks.
/// The shadow database (`1001_forward_shadow.sql` with `forward_pin`) can
/// never be activated directly (`shadow_activation_permitted` MUST be `false`).
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct ShadowFinalProof {
    pub batch_id: String,
    pub target_commit_receipt: String,
    pub payload_digest: String,
    pub final_checkpoint: Checkpoint,
    pub shadow_activation_permitted: bool,
}

/// Proof of the separate clean business PostgreSQL database, real business
/// `edge_wid`/`app_wid` (distinct from shadow `target_wid`), sealed offline
/// import, verified assets, disabled shared features, and dedicated loopback port.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct BusinessTargetProof {
    pub database_name: String,
    pub shadow_database_name: String,
    pub pg_system_id: i64,
    pub database_oid: i64,
    pub edge_wid: Uuid,
    pub app_wid: Uuid,
    pub workspace_core_id: String,
    pub import_seal_digest: String,
    pub import_sealed: bool,
    pub import_roles_revoked: bool,
    pub asset_manifest_sha256: String,
    pub assets_verified: bool,
    pub final_checkpoint: Checkpoint,
    pub shared_feishu_disabled: bool,
    pub stock_disabled: bool,
    pub auto_summary_disabled: bool,
    pub edge_public_port: u16,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub(crate) enum LeasePhase {
    Importing,
    NodeActive,
    RustActive,
    Frozen,
}

/// Proof that both business G (`edge_wid`) and business W (`app_wid`) hold
/// verified unique active `RUST_ACTIVE` leases for this exact `(cut_id, cut_epoch)`.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct RustLeaseProof {
    pub edge_wid: Uuid,
    pub app_wid: Uuid,
    pub cut_id: Uuid,
    pub cut_epoch: i64,
    pub edge_phase: LeasePhase,
    pub app_phase: LeasePhase,
    pub edge_owner_boot: Uuid,
    pub app_owner_boot: Uuid,
    pub edge_lease_until_ms: i64,
    pub app_lease_until_ms: i64,
    pub unique_active_lease_verified: bool,
    pub verified_at_ms: i64,
}

/// Pre-cutover acceptance gate proof provided by coordinator/verification pipeline.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct AcceptanceGateProof {
    pub full_audit_passed: bool,
    pub isolation_verified: bool,
    pub device_handoff_ready: bool,
    pub private_feishu_checked: bool,
    pub rollback_not_invoked: bool,
    pub acceptance_digest: String,
    pub verified_at_ms: i64,
}

/// Non-authoritative login-start routing hints (SHA-256 digests only; never
/// plaintext PII and never authorization).
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct RoutingHints {
    pub email_hint_sha256: String,
    pub phone_hint_sha256: Option<String>,
}

/// Existing `nxc1` single-account canary, `nxc2` signup cohort, and reserved
/// ports that the migrated formal account must never collide with or override.
#[derive(Clone, Default, PartialEq, Eq)]
pub(crate) struct ExistingRoutesCollisionSet {
    pub canary_email_sha256: Option<String>,
    pub canary_phone_sha256: Option<String>,
    pub signup_email_sha256s: BTreeSet<String>,
    pub reserved_ports: BTreeSet<u16>,
}

/// Explicit operator authorization required to emit an `active` route manifest.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct ExplicitSwitchApproval {
    pub confirmed_by_operator: bool,
    pub approval_token_sha256: String,
    pub approved_at_ms: i64,
}

/// Complete coordinator input for evaluating single-account cutover admission.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct AdmissionInput {
    pub binding: Binding,
    pub identity: IdentityProof,
    pub handoff: VerifiedHandoff,
    pub node_freeze: NodeFreezeAttestation,
    pub shadow_final: ShadowFinalProof,
    pub business_target: BusinessTargetProof,
    pub rust_lease: RustLeaseProof,
    pub acceptance: AcceptanceGateProof,
    pub hints: RoutingHints,
    pub collisions: ExistingRoutesCollisionSet,
    pub now_ms: i64,
}

/// Validated, secret-free admission result ready for offline manifest emission.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct VerifiedAdmission {
    pub workspace_key: String,
    pub generation: String,
    pub shadow_wid: Uuid,
    pub edge_wid: Uuid,
    pub app_wid: Uuid,
    pub cut_id: Uuid,
    pub cut_epoch: i64,
    pub checkpoint: Checkpoint,
    pub edge_public_port: u16,
    pub workspace_core_id: String,
    pub email_hint_sha256: String,
    pub phone_hint_sha256: Option<String>,
    pub request_proof_sha256: String,
    pub frozen_proof_sha256: String,
    pub source_snapshot_digest: String,
    pub shadow_batch_id: String,
    pub shadow_commit_receipt: String,
    pub import_seal_digest: String,
    pub asset_manifest_sha256: String,
    pub lease_proof_digest: String,
    pub acceptance_digest: String,
    pub now_ms: i64,
}

pub(crate) fn is_allowed_migrated_edge_port(port: u16) -> bool {
    (MIGRATED_EDGE_PORT_MIN..=MIGRATED_EDGE_PORT_MAX).contains(&port)
}

pub(super) fn valid_workspace_core_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value.trim() == value
        && value != "personal"
        && !value.chars().any(char::is_control)
}

fn valid_business_db_name(name: &str) -> bool {
    name.strip_prefix("nexbot_")
        .is_some_and(|hex| valid_hex(hex, 32))
}

pub(super) fn valid_timestamp(ts_ms: i64) -> bool {
    (1..=MAX_SAFE_INT).contains(&ts_ms)
}

pub(super) fn is_fresh(observed_ms: i64, now_ms: i64) -> bool {
    if !valid_timestamp(observed_ms) || !valid_timestamp(now_ms) {
        return false;
    }
    observed_ms <= now_ms.saturating_add(MAX_CLOCK_SKEW_MS)
        && now_ms.saturating_sub(observed_ms) <= MAX_PROOF_AGE_MS
}

fn compute_lease_proof_digest(lease: &RustLeaseProof) -> String {
    let payload = format!(
        "nex-rust-lease-v1|{}|{}|{}|{}|{}|{}|{}|{}|{}",
        lease.edge_wid,
        lease.app_wid,
        lease.cut_id,
        lease.cut_epoch,
        lease.edge_owner_boot,
        lease.app_owner_boot,
        lease.edge_lease_until_ms,
        lease.app_lease_until_ms,
        lease.verified_at_ms,
    );
    sha256_hex(payload.as_bytes())
}

/// Validates all migration admission prerequisites before generating any routing
/// manifest. Fails closed on any missing, stale, inconsistent, unsealed,
/// unactivated-lease, shadow-leaking, or route-colliding evidence.
pub(crate) fn evaluate_admission(input: &AdmissionInput) -> Result<VerifiedAdmission> {
    if !valid_timestamp(input.now_ms) {
        return Err(Failure::Invalid);
    }
    if !input.binding.valid() || !(1..=MAX_SAFE_INT).contains(&input.binding.cut_epoch) {
        return Err(Failure::Binding);
    }

    // 1. Official issuer + subject must deterministically derive workspaceKey.
    if input.identity.issuer != ISSUER {
        return Err(Failure::Permission);
    }
    let derived_key = derive_workspace_key(&input.identity.issuer, &input.identity.subject)
        .map_err(|_| Failure::Permission)?;
    if derived_key != input.binding.workspace_key {
        return Err(Failure::Binding);
    }

    // 2. Signed handoff proofs (.request + .frozen) must match the binding.
    let h = &input.handoff;
    if !valid_hex(&h.request_sha256, 64)
        || !valid_hex(&h.frozen_sha256, 64)
        || h.request.workspace_key != input.binding.workspace_key
        || h.request.generation != input.binding.generation
        || h.request.shadow_wid != input.binding.target_wid
        || h.request.cut_id != input.binding.cut_id
        || h.request.cut_epoch != input.binding.cut_epoch
        || h.frozen.workspace_key != input.binding.workspace_key
        || h.frozen.generation != input.binding.generation
        || h.frozen.shadow_wid != input.binding.target_wid
        || h.frozen.cut_id != input.binding.cut_id
        || h.frozen.cut_epoch != input.binding.cut_epoch
        || !input.binding.matches(&h.frozen.checkpoint)
    {
        return Err(Failure::Binding);
    }
    let final_cp = &h.frozen.checkpoint;

    // 3. Durable Node freeze + zero in-flight / unknown / active-device drain.
    let nf = &input.node_freeze;
    if !nf.fence_durable
        || !nf.fence_persisted_before_bg_start
        || !nf.admitted_new_writes_stopped
        || nf.in_flight_tasks != 0
        || nf.in_flight_outbox != 0
        || nf.unknown_effects != 0
        || nf.active_device_sessions != 0
    {
        return Err(Failure::Conflict);
    }
    if nf.final_capture_checkpoint != *final_cp || !valid_hex(&nf.source_snapshot_digest, 64) {
        return Err(Failure::Integrity);
    }
    if !is_fresh(nf.verified_at_ms, input.now_ms) {
        return Err(Failure::Conflict);
    }

    // 4. Final shadow commit & audit must match frozen watermarks and stay unactivated.
    let sf = &input.shadow_final;
    if sf.shadow_activation_permitted {
        return Err(Failure::Permission);
    }
    if !valid_hex(&sf.batch_id, 64)
        || !valid_hex(&sf.target_commit_receipt, 64)
        || !valid_hex(&sf.payload_digest, 64)
        || sf.final_checkpoint != *final_cp
    {
        return Err(Failure::Integrity);
    }

    // 5. Separate clean business PG, real business edge_wid/app_wid, sealed import & assets.
    let bt = &input.business_target;
    if !valid_business_db_name(&bt.database_name)
        || bt.shadow_database_name.trim().is_empty()
        || bt.database_name == bt.shadow_database_name
        || bt.pg_system_id == 0
        || bt.database_oid <= 0
        || !valid_workspace_core_id(&bt.workspace_core_id)
    {
        return Err(Failure::Invalid);
    }
    if bt.edge_wid.is_nil()
        || bt.app_wid.is_nil()
        || bt.edge_wid == bt.app_wid
        || bt.edge_wid == input.binding.target_wid
        || bt.app_wid == input.binding.target_wid
        || bt.edge_wid == input.binding.cut_id
        || bt.app_wid == input.binding.cut_id
        || input.binding.target_wid == input.binding.cut_id
    {
        return Err(Failure::Binding);
    }
    if !bt.import_sealed
        || !bt.import_roles_revoked
        || !valid_hex(&bt.import_seal_digest, 64)
        || !bt.assets_verified
        || !valid_hex(&bt.asset_manifest_sha256, 64)
        || bt.final_checkpoint != *final_cp
    {
        return Err(Failure::Integrity);
    }
    if !bt.shared_feishu_disabled || !bt.stock_disabled || !bt.auto_summary_disabled {
        return Err(Failure::Permission);
    }
    if !is_allowed_migrated_edge_port(bt.edge_public_port)
        || input
            .collisions
            .reserved_ports
            .contains(&bt.edge_public_port)
    {
        return Err(Failure::Conflict);
    }

    // 6. Active unique Rust lease (`RUST_ACTIVE`) on both real business edge_wid and app_wid.
    let rl = &input.rust_lease;
    if rl.edge_wid != bt.edge_wid
        || rl.app_wid != bt.app_wid
        || rl.cut_id != input.binding.cut_id
        || rl.cut_epoch != input.binding.cut_epoch
    {
        return Err(Failure::Binding);
    }
    if rl.edge_phase != LeasePhase::RustActive
        || rl.app_phase != LeasePhase::RustActive
        || rl.edge_owner_boot.is_nil()
        || rl.app_owner_boot.is_nil()
        || !rl.unique_active_lease_verified
        || !is_fresh(rl.verified_at_ms, input.now_ms)
        || !valid_timestamp(rl.edge_lease_until_ms)
        || !valid_timestamp(rl.app_lease_until_ms)
    {
        return Err(Failure::Conflict);
    }
    let min_until = input
        .now_ms
        .max(rl.verified_at_ms)
        .saturating_add(MIN_LEASE_REMAINING_MS);
    if rl.edge_lease_until_ms < min_until || rl.app_lease_until_ms < min_until {
        return Err(Failure::Conflict);
    }

    // 7. Full acceptance gate must have passed cleanly.
    let acc = &input.acceptance;
    if !acc.full_audit_passed
        || !acc.isolation_verified
        || !acc.device_handoff_ready
        || !acc.private_feishu_checked
        || !acc.rollback_not_invoked
        || !valid_hex(&acc.acceptance_digest, 64)
        || !is_fresh(acc.verified_at_ms, input.now_ms)
    {
        return Err(Failure::Conflict);
    }

    // 8. Validate routing hints and guarantee zero collision with nxc1 / nxc2.
    if !valid_hex(&input.hints.email_hint_sha256, 64) {
        return Err(Failure::Invalid);
    }
    if let Some(phone) = &input.hints.phone_hint_sha256
        && (!valid_hex(phone, 64) || phone == &input.hints.email_hint_sha256)
    {
        return Err(Failure::Invalid);
    }
    if let Some(c_email) = &input.collisions.canary_email_sha256 {
        if !valid_hex(c_email, 64) {
            return Err(Failure::Invalid);
        }
        if c_email == &input.hints.email_hint_sha256 {
            return Err(Failure::Conflict);
        }
    }
    if let Some(c_phone) = &input.collisions.canary_phone_sha256 {
        if !valid_hex(c_phone, 64) {
            return Err(Failure::Invalid);
        }
        if input.hints.phone_hint_sha256.as_deref() == Some(c_phone.as_str()) {
            return Err(Failure::Conflict);
        }
    }
    for signup_email in &input.collisions.signup_email_sha256s {
        if !valid_hex(signup_email, 64) {
            return Err(Failure::Invalid);
        }
        if signup_email == &input.hints.email_hint_sha256 {
            return Err(Failure::Conflict);
        }
    }

    Ok(VerifiedAdmission {
        workspace_key: input.binding.workspace_key.clone(),
        generation: input.binding.generation.clone(),
        shadow_wid: input.binding.target_wid,
        edge_wid: bt.edge_wid,
        app_wid: bt.app_wid,
        cut_id: input.binding.cut_id,
        cut_epoch: input.binding.cut_epoch,
        checkpoint: final_cp.clone(),
        edge_public_port: bt.edge_public_port,
        workspace_core_id: bt.workspace_core_id.clone(),
        email_hint_sha256: input.hints.email_hint_sha256.clone(),
        phone_hint_sha256: input.hints.phone_hint_sha256.clone(),
        request_proof_sha256: h.request_sha256.clone(),
        frozen_proof_sha256: h.frozen_sha256.clone(),
        source_snapshot_digest: nf.source_snapshot_digest.clone(),
        shadow_batch_id: sf.batch_id.clone(),
        shadow_commit_receipt: sf.target_commit_receipt.clone(),
        import_seal_digest: bt.import_seal_digest.clone(),
        asset_manifest_sha256: bt.asset_manifest_sha256.clone(),
        lease_proof_digest: compute_lease_proof_digest(rl),
        acceptance_digest: acc.acceptance_digest.clone(),
        now_ms: input.now_ms,
    })
}

pub(super) fn validate_explicit_approval(
    approval: &ExplicitSwitchApproval,
    now_ms: i64,
) -> Result<()> {
    if !approval.confirmed_by_operator
        || !valid_hex(&approval.approval_token_sha256, 64)
        || !is_fresh(approval.approved_at_ms, now_ms)
    {
        return Err(Failure::Permission);
    }
    Ok(())
}
