//! D2 single-account forward-migration routing handoff manifest & admission gate.
//!
//! Generates and verifies an offline, HMAC-authenticated private routing manifest
//! for a single migrated formal account without modifying live production configs,
//! legacy single-account canary (`nxc1`), invite-only signup slots (`nxc2`), or
//! unselected Node users.
//!
//! Coordinator call order:
//! 1. `verify_handoff_proofs` (verify signed `nex-freeze-v1` + `nex-frozen-v1` in trusted `handoff_dir`)
//! 2. `evaluate_admission` (verify identity `workspaceKey`, durable Node freeze + drain,
//!    final unactivated shadow audit, separate clean business PG + sealed import + assets,
//!    unique active `RUST_ACTIVE` lease on real `edge_wid`/`app_wid`, acceptance gate,
//!    and zero collision with `nxc1`/`nxc2`/reserved ports)
//! 3. Optional dry-run offline staging: `stage_manifest` (`state = "staged"`, gateway stays OFF)
//! 4. Explicit operator cutover only: `coordinate_publish_active` (`state = "active"`,
//!    requires `ExplicitSwitchApproval.confirmed_by_operator == true`)
//! 5. Verification before external reload: `verify_published_manifest`
//! 6. Emergency disable (forward-only, never auto-reopens Node): `revoke_manifest`

mod approval;
mod coordinate;
mod handoff;
mod manifest;
mod proof;

#[cfg(test)]
mod tests;

pub(crate) const PUBLIC_ORIGIN: &str = "https://bot.nexorai.com.cn";
pub(crate) const ROUTE_PREFIX: &str = "nxf1";
pub(crate) const MIGRATED_EDGE_PORT_MIN: u16 = 25101;
pub(crate) const MIGRATED_EDGE_PORT_MAX: u16 = 25999;
pub(crate) const MAX_SAFE_INT: i64 = 9_007_199_254_740_991;
pub(crate) const MAX_PROOF_AGE_MS: i64 = 120_000;
pub(crate) const MAX_CLOCK_SKEW_MS: i64 = 5_000;
pub(crate) const MAX_APPROVAL_TTL_MS: i64 = 900_000;
// Leases last 15s and are renewed every 5s; demanding the entire term
// would reject every observation made after the claim transaction.
pub(crate) const MIN_LEASE_REMAINING_MS: i64 = 10_000;

pub(crate) use approval::{
    APPROVAL_TAG, ApprovalTarget, OperatorApprovalRecord, parse_and_verify_approval_bytes,
    verify_operator_approval,
};
pub(crate) use coordinate::{
    ActiveAdmission, FORWARD_WORKSPACE_KEY_ENV, OfflineEvidenceBundle, StagedAdmission,
    VerificationBoundaries, coordinate_publish_active, coordinate_stage, load_relay_collisions,
    verify_frozen_snapshot_readonly, verify_live_fence_marker, verify_upstream_reports,
};
pub(crate) use handoff::{
    FreezeRequestRecord, FrozenProofRecord, VerifiedHandoff, parse_freeze_request,
    parse_frozen_proof, verify_handoff_bytes, verify_handoff_proofs,
};
#[cfg(test)]
pub(crate) use manifest::publish_active_manifest;
pub(crate) use manifest::{
    PublishedRoute, RouteManifest, RouteState, parse_and_verify_route_bytes, revoke_manifest,
    stage_manifest, verify_published_manifest,
};
pub(crate) use proof::{
    AcceptanceGateProof, AdmissionInput, BusinessTargetProof, ExistingRoutesCollisionSet,
    ExplicitSwitchApproval, IdentityProof, LeasePhase, NodeFreezeAttestation, RoutingHints,
    RustLeaseProof, ShadowFinalProof, VerifiedAdmission, evaluate_admission,
    is_allowed_migrated_edge_port,
};
