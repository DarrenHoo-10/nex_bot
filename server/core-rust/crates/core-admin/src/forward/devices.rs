//! D3 device, NexAgent (`cli_agent_*`), and external execution-authority
//! verification, dual-`SHADOW` formal business PG reconciliation/takeover
//! readiness, and controlled handoff between a single-account frozen SQLite
//! snapshot (`core.db`) and an independent formal business PostgreSQL target
//! (`app_wid` / `edge_wid`).
//!
//! All checks fail closed, never initiate outbound device/service traffic or
//! dispatch tasks, never mutate G/W routes or fake devices online, never bypass
//! PG leases/RLS/authority guards or expand `shadow`/`runtime`/`edge` grants,
//! never grant external channel exclusivity from JSON booleans, and never leak
//! raw identifiers, credentials, subjects, paths, SQL, or payloads in `Debug`,
//! reports, or errors.

use super::{
    finalize, handover, progress, routing,
    wire::{self, Failure},
};
use ring::digest::{Context, SHA256};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use std::{
    fmt::{self, Write},
    path::Path,
};
use uuid::Uuid;

mod shadow;
mod source;
mod target;
#[cfg(test)]
mod tests;

const RESERVED_BUSINESS_DBS: &[&str] = &[
    "postgres",
    "template0",
    "template1",
    "nex_core",
    "nex_drill",
];

/// Single-account formal business PG cutover scope.
/// `app_wid` MUST be the formal business workspace UUID (never a shadow wid).
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct HandoffScope {
    pub workspace_key: String,
    pub issuer: String,
    pub app_wid: Uuid,
    pub cut_id: Uuid,
    pub cut_epoch: i64,
    /// Boot UUID for `runtime` `check_read`, or `Uuid::nil()` when using a
    /// read-only `shadow` role on a `SHADOW`/`RUST_ACTIVE` business workspace.
    pub owner_boot: Uuid,
    pub at_ms: i64,
}

impl fmt::Debug for HandoffScope {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HandoffScope")
            .field("workspace_key", &"[redacted]")
            .field("issuer", &"[redacted]")
            .field("app_wid", &self.app_wid)
            .field("cut_id", &self.cut_id)
            .field("cut_epoch", &self.cut_epoch)
            .field("has_owner_boot", &(!self.owner_boot.is_nil()))
            .field("at_ms", &self.at_ms)
            .finish()
    }
}

impl HandoffScope {
    pub(crate) fn valid(&self) -> bool {
        progress::valid_hex(&self.workspace_key, 64)
            && valid_issuer(&self.issuer)
            && !self.app_wid.is_nil()
            && !self.cut_id.is_nil()
            && self.cut_epoch > 0
            && self.at_ms > 0
    }
}

/// Formal edge workspace (`G`) scope used to verify device route and identity
/// takeover on a `RUST_ACTIVE` gateway (`control.check_read` with `edge` role).
///
/// For the pre-activation `SHADOW` stage where BOTH `G` and `W` are in
/// `phase = 'SHADOW'` with no `owner_boot` and no lease, use
/// [`verify_shadow_readiness`] / [`require_shadow_readiness`] instead.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct EdgeScope {
    pub edge_wid: Uuid,
    pub cut_id: Uuid,
    pub cut_epoch: i64,
    pub owner_boot: Uuid,
}

impl fmt::Debug for EdgeScope {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EdgeScope")
            .field("edge_wid", &self.edge_wid)
            .field("cut_id", &self.cut_id)
            .field("cut_epoch", &self.cut_epoch)
            .field("has_owner_boot", &(!self.owner_boot.is_nil()))
            .finish()
    }
}

impl EdgeScope {
    pub(crate) fn valid_for(&self, app: &HandoffScope) -> bool {
        !self.edge_wid.is_nil()
            && self.edge_wid != app.app_wid
            && !self.cut_id.is_nil()
            && self.cut_epoch > 0
            && !self.owner_boot.is_nil()
    }
}

/// Active `RUST_ACTIVE` runtime lease credentials required for short protected
/// PostgreSQL write transactions (`control.bind_writer` / `control.validate`).
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct RuntimeLease {
    pub app_wid: Uuid,
    pub cut_id: Uuid,
    pub cut_epoch: i64,
    pub owner_boot: Uuid,
    pub owner_epoch: i64,
}

impl fmt::Debug for RuntimeLease {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RuntimeLease")
            .field("app_wid", &self.app_wid)
            .field("cut_id", &self.cut_id)
            .field("cut_epoch", &self.cut_epoch)
            .field("owner_epoch", &self.owner_epoch)
            .finish()
    }
}

impl RuntimeLease {
    pub(crate) fn valid(&self) -> bool {
        !self.app_wid.is_nil()
            && !self.cut_id.is_nil()
            && self.cut_epoch > 0
            && !self.owner_boot.is_nil()
            && self.owner_epoch > 0
    }
}

/// External execution remains blocked until a channel-specific proof exists.
#[derive(Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub(crate) struct ExternalExclusivity {
    routines: bool,
    private_feishu: bool,
    wecom: bool,
    apns: bool,
    connectors_oauth: bool,
}

impl fmt::Debug for ExternalExclusivity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ExternalExclusivity")
            .field("routines", &self.routines)
            .field("private_feishu", &self.private_feishu)
            .field("wecom", &self.wecom)
            .field("apns", &self.apns)
            .field("connectors_oauth", &self.connectors_oauth)
            .finish()
    }
}

impl ExternalExclusivity {
    /// Returns a fail-closed exclusivity state with zero external channels
    /// granted execution authority.
    pub(crate) const fn none() -> Self {
        Self {
            routines: false,
            private_feishu: false,
            wecom: false,
            apns: false,
            connectors_oauth: false,
        }
    }

    /// Exclusivity proven by a verified durable Node write fence + signed frozen
    /// receipt for a single migrated account (Node has closed the workspace and
    /// disconnected its routines, private Feishu clients, and connector monitors).
    pub(crate) const fn from_verified_durable_fence() -> Self {
        Self {
            routines: true,
            private_feishu: true,
            wecom: false,
            apns: false,
            connectors_oauth: true,
        }
    }

    pub(crate) const fn routines(&self) -> bool {
        self.routines
    }

    pub(crate) const fn private_feishu(&self) -> bool {
        self.private_feishu
    }

    pub(crate) const fn wecom(&self) -> bool {
        self.wecom
    }

    pub(crate) const fn apns(&self) -> bool {
        self.apns
    }

    pub(crate) const fn connectors_oauth(&self) -> bool {
        self.connectors_oauth
    }
}

/// Cryptographically bound attestation that old Node device WebSocket
/// connections for this exact frozen cut have been drained and fenced.
///
/// Intentionally NOT `Deserialize`: never constructed from an unverified JSON
/// boolean.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct SocketDrainProof {
    workspace_key: String,
    cut_id: Uuid,
    cut_epoch: i64,
    frozen_receipt_sha256: String,
    drained_at_ms: i64,
    drain_digest: String,
}

impl fmt::Debug for SocketDrainProof {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SocketDrainProof")
            .field("workspace_key", &"[redacted]")
            .field("cut_id", &self.cut_id)
            .field("cut_epoch", &self.cut_epoch)
            .field("drained_at_ms", &self.drained_at_ms)
            .finish_non_exhaustive()
    }
}

impl SocketDrainProof {
    pub(crate) fn new(
        binding: &handover::HandoverBinding,
        frozen: &finalize::FrozenEvidence,
        drained_at_ms: i64,
        drain_digest: String,
    ) -> wire::Result<Self> {
        binding.validate()?;
        frozen.validate()?;
        if frozen.binding != binding.shadow
            || drained_at_ms < frozen.frozen_at_ms
            || !progress::valid_hex(&drain_digest, 64)
        {
            return Err(Failure::Binding);
        }
        Ok(Self {
            workspace_key: binding.workspace_key().to_owned(),
            cut_id: binding.cut_id(),
            cut_epoch: binding.cut_epoch(),
            frozen_receipt_sha256: frozen.frozen_receipt_sha256.clone(),
            drained_at_ms,
            drain_digest,
        })
    }

    pub(crate) fn matches(
        &self,
        binding: &handover::HandoverBinding,
        frozen: &finalize::FrozenEvidence,
    ) -> wire::Result<()> {
        if self.workspace_key != binding.workspace_key()
            || self.cut_id != binding.cut_id()
            || self.cut_epoch != binding.cut_epoch()
            || self.frozen_receipt_sha256 != frozen.frozen_receipt_sha256
            || self.drained_at_ms < frozen.frozen_at_ms
            || !progress::valid_hex(&self.drain_digest, 64)
        {
            return Err(Failure::Binding);
        }
        Ok(())
    }
}

/// Verified evidence from the frozen fence, socket drain, and exclusive channel
/// takeover proofs.
///
/// Intentionally NOT `Deserialize`: never accepts bare JSON booleans.
#[derive(Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub(crate) struct DrainEvidence {
    frozen_fence_verified: bool,
    old_device_sockets_drained: bool,
    exclusivity: ExternalExclusivity,
}

impl fmt::Debug for DrainEvidence {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DrainEvidence")
            .field("frozen_fence_verified", &self.frozen_fence_verified)
            .field(
                "old_device_sockets_drained",
                &self.old_device_sockets_drained,
            )
            .field("exclusivity", &self.exclusivity)
            .finish()
    }
}

impl DrainEvidence {
    /// Fail-closed unverified evidence: freeze fence unverified, sockets not
    /// drained, and zero external channels granted exclusivity.
    pub(crate) const fn unverified() -> Self {
        Self {
            frozen_fence_verified: false,
            old_device_sockets_drained: false,
            exclusivity: ExternalExclusivity::none(),
        }
    }

    /// Constructs verified drain/freeze evidence strictly from a real
    /// HMAC-verified [`routing::VerifiedHandoff`], [`finalize::FrozenEvidence`],
    /// and [`handover::HandoverBinding`] (plus optional [`SocketDrainProof`]
    /// and verified [`ExternalExclusivity`]).
    ///
    /// If `socket_drain` is `None`, the returned evidence records
    /// `old_device_sockets_drained = false` so the read-only audit still runs
    /// and explicitly surfaces [`BlockerCode::OldConnectionsNotDrained`].
    pub(crate) fn from_verified_handoff(
        handoff: &routing::VerifiedHandoff,
        frozen: &finalize::FrozenEvidence,
        binding: &handover::HandoverBinding,
        socket_drain: Option<&SocketDrainProof>,
        exclusivity: ExternalExclusivity,
    ) -> wire::Result<Self> {
        binding.validate()?;
        frozen.validate()?;
        if frozen.binding != binding.shadow {
            return Err(Failure::Binding);
        }
        let req = &handoff.request;
        let frz = &handoff.frozen;
        if req.workspace_key != binding.workspace_key()
            || req.generation != binding.generation()
            || req.shadow_wid != binding.shadow_wid()
            || req.cut_id != binding.cut_id()
            || req.cut_epoch != binding.cut_epoch()
            || frz.workspace_key != binding.workspace_key()
            || frz.generation != binding.generation()
            || frz.shadow_wid != binding.shadow_wid()
            || frz.cut_id != binding.cut_id()
            || frz.cut_epoch != binding.cut_epoch()
            || frz.checkpoint != frozen.checkpoint
            || !progress::valid_hex(&handoff.request_sha256, 64)
            || handoff.frozen_sha256 != frozen.frozen_receipt_sha256
        {
            return Err(Failure::Binding);
        }
        let old_device_sockets_drained = match socket_drain {
            Some(proof) => {
                proof.matches(binding, frozen)?;
                true
            }
            None => false,
        };
        Ok(Self {
            frozen_fence_verified: true,
            old_device_sockets_drained,
            exclusivity,
        })
    }

    pub(crate) const fn frozen_fence_verified(&self) -> bool {
        self.frozen_fence_verified
    }

    pub(crate) const fn old_device_sockets_drained(&self) -> bool {
        self.old_device_sockets_drained
    }

    pub(crate) const fn exclusivity(&self) -> &ExternalExclusivity {
        &self.exclusivity
    }
}

/// Pinned identity of the dedicated formal business PostgreSQL database.
/// Explicitly rejects shadow (`nex_forward_*`), canary (`test_canary_*`),
/// reserved databases, or any DB sharing the shadow database OID.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct BusinessDbPin {
    pub database: String,
    pub database_oid: i64,
    pub pg_system_id: i64,
    pub shadow_database_oid: i64,
}

impl fmt::Debug for BusinessDbPin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BusinessDbPin")
            .field("database", &"[redacted]")
            .field("database_oid", &self.database_oid)
            .field("pg_system_id", &self.pg_system_id)
            .field(
                "distinct_from_shadow",
                &(self.database_oid != self.shadow_database_oid),
            )
            .finish()
    }
}

impl BusinessDbPin {
    pub(crate) fn from_target_database(target: &finalize::TargetDatabase) -> wire::Result<Self> {
        let shadow_database_oid = target.shadow_database_oid.ok_or(Failure::Binding)?;
        let pin = Self {
            database: target.database.clone(),
            database_oid: target.database_oid,
            pg_system_id: target.pg_system_id,
            shadow_database_oid,
        };
        pin.validate()?;
        Ok(pin)
    }

    pub(crate) fn db_identity(&self) -> handover::PgDbIdentity {
        handover::PgDbIdentity {
            database_oid: self.database_oid,
            pg_system_id: self.pg_system_id,
        }
    }

    pub(crate) fn validate(&self) -> wire::Result<()> {
        if !valid_pg_ident(&self.database)
            || is_forbidden_business_database(&self.database)
            || !(1..=i64::from(u32::MAX)).contains(&self.database_oid)
            || self.pg_system_id == 0
            || !(1..=i64::from(u32::MAX)).contains(&self.shadow_database_oid)
            || self.database_oid == self.shadow_database_oid
        {
            return Err(Failure::Binding);
        }
        Ok(())
    }
}

/// Complete trusted inputs for dual-`SHADOW` formal business PG read-only
/// device & external execution-authority reconciliation and takeover readiness.
#[derive(Clone)]
pub(crate) struct ShadowReadinessRequest {
    pub binding: handover::HandoverBinding,
    pub frozen: finalize::FrozenEvidence,
    pub seal: handover::BusinessSealReceipt,
    pub gateway_batch: Uuid,
    pub gateway_source_hash: String,
    pub workspace_prepared_hash: String,
    pub target_db: BusinessDbPin,
    pub issuer: String,
    pub evidence: DrainEvidence,
}

impl fmt::Debug for ShadowReadinessRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ShadowReadinessRequest")
            .field("business_app_wid", &self.binding.business_app_wid)
            .field("business_edge_wid", &self.binding.business_edge_wid)
            .field("cut_id", &self.binding.cut_id())
            .field("cut_epoch", &self.binding.cut_epoch())
            .field("target_db", &self.target_db)
            .field("issuer", &"[redacted]")
            .field("evidence", &self.evidence)
            .finish()
    }
}

impl ShadowReadinessRequest {
    pub(crate) fn validate(&self) -> wire::Result<()> {
        self.binding.validate()?;
        self.frozen.validate()?;
        if self.frozen.binding != self.binding.shadow {
            return Err(Failure::Binding);
        }
        let frozen_cp = progress::CheckpointSummary {
            core_schema_version: self.frozen.checkpoint.core.schema_version,
            core_seq: self.frozen.checkpoint.core.seq,
            runtime_schema_version: self.frozen.checkpoint.runtime.schema_version,
            runtime_seq: self.frozen.checkpoint.runtime.seq,
        };
        self.seal.validate(&self.binding, frozen_cp)?;
        if self.gateway_batch.is_nil()
            || !progress::valid_hex(&self.gateway_source_hash, 64)
            || !progress::valid_hex(&self.workspace_prepared_hash, 64)
        {
            return Err(Failure::Binding);
        }
        self.target_db.validate()?;
        if self.seal.db_identity != self.target_db.db_identity() {
            return Err(Failure::Binding);
        }
        if !valid_issuer(&self.issuer) {
            return Err(Failure::Invalid);
        }
        Ok(())
    }

    pub(crate) fn app_scope(&self) -> HandoffScope {
        HandoffScope {
            workspace_key: self.binding.workspace_key().to_owned(),
            issuer: self.issuer.clone(),
            app_wid: self.binding.business_app_wid,
            cut_id: self.binding.cut_id(),
            cut_epoch: self.binding.cut_epoch(),
            owner_boot: Uuid::nil(),
            at_ms: self.frozen.frozen_at_ms,
        }
    }
}

/// Policy controlling short-transaction quarantine on formal business PG.
/// Auto CLI session summaries (`cli_summary_settings`) are ALWAYS disabled per
/// contract; shared Feishu and Stock are never enabled.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct QuarantinePolicy {
    pub disable_routines: bool,
    pub disable_private_feishu: bool,
    pub disable_wecom: bool,
    pub disable_connector_monitors: bool,
    pub clear_device_connections: bool,
}

impl Default for QuarantinePolicy {
    fn default() -> Self {
        Self {
            disable_routines: true,
            disable_private_feishu: true,
            disable_wecom: true,
            disable_connector_monitors: true,
            clear_device_connections: true,
        }
    }
}

impl QuarantinePolicy {
    pub(crate) fn from_exclusivity(ex: &ExternalExclusivity) -> Self {
        Self {
            disable_routines: !ex.routines(),
            disable_private_feishu: !ex.private_feishu(),
            disable_wecom: !ex.wecom(),
            disable_connector_monitors: !ex.connectors_oauth(),
            clear_device_connections: true,
        }
    }
}

/// Query verifying that a live target device connection and (optionally) an
/// existing NexAgent session satisfy owner, credential generation, connection
/// generation, receipt, and approval preconditions.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct DeviceSessionQuery {
    pub device_id: String,
    pub credential_id: String,
    pub credential_generation: i64,
    pub connection: Uuid,
    pub session_key: Option<String>,
    pub at_ms: i64,
}

impl fmt::Debug for DeviceSessionQuery {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DeviceSessionQuery")
            .field("device_id", &"[redacted]")
            .field("credential_id", &"[redacted]")
            .field("credential_generation", &self.credential_generation)
            .field("has_connection", &(!self.connection.is_nil()))
            .field("has_session_key", &self.session_key.is_some())
            .field("at_ms", &self.at_ms)
            .finish()
    }
}

impl DeviceSessionQuery {
    fn valid(&self) -> bool {
        valid_id(&self.device_id)
            && valid_id(&self.credential_id)
            && self.credential_generation > 0
            && !self.connection.is_nil()
            && self.at_ms > 0
            && self.session_key.as_deref().is_none_or(valid_id)
    }
}

/// Closed blocker codes (safe for operator logs; never carry user payloads).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum BlockerCode {
    OwnerIdentityMismatch,
    MissingToolResultBodies,
    DeviceOwnerMismatch,
    ActiveDeviceCalls,
    ActiveDeviceResourceLeases,
    PendingDeviceEnrollments,
    UnstoppedAbandonedStarts,
    TargetDevicesAlreadyConnected,
    NonLegacyUnknownDeviceCalls,
    DeviceParityMismatch,
    CredentialParityMismatch,
    GrantParityMismatch,
    CallLedgerParityMismatch,
    AgentSessionOwnerMismatch,
    AgentPendingHandoff,
    AgentUnsettledOps,
    AgentUnsettledOutbox,
    AgentReadMailPending,
    AgentUnsettledSupervision,
    AgentOrphanApprovalRequest,
    AgentReceiptParityMismatch,
    PendingDeviceOutbox,
    OldConnectionsNotDrained,
    FrozenFenceNotVerified,
    EdgeIdentityMissing,
    EdgeDeviceRouteMissing,
    EdgeLegacyRouteStillActive,
    EdgePushOwnerMissing,
    PendingRoutines,
    PendingPrivateFeishu,
    PendingWecom,
    PendingOAuthOrConnectors,
    PendingOutboundDeliveries,
    UnsupportedSharedFeishuActive,
    UnsupportedAutoSummaryEnabled,
    AuthorityNotShadow,
    AuthorityCutMismatch,
    AuthorityAlreadyActiveOrWritten,
    ActiveOrStaleLeasePresent,
    ImportBatchNotSealed,
    RequiredPrincipalMissing,
    ReauthIdentityNotReady,
    PendingEdgeIdentityEffects,
    TargetTasksOrDeliveriesActive,
    TargetDispatchesPresent,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct HandoffBlocker {
    pub code: BlockerCode,
    pub surface: &'static str,
    pub count: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ExternalDisposition {
    NotConfigured,
    KeepDisabled,
    BlockedPendingWork,
    UnsupportedDisabled,
    ExclusiveReady,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ExternalSurfaceStatus {
    pub surface: &'static str,
    pub disposition: ExternalDisposition,
    pub configured_count: u64,
    pub pending_count: u64,
    pub execution_allowed: bool,
}

/// Redacted source-side counts and parity fingerprints from frozen `core.db`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct SourceSummary {
    pub bound_devices: u64,
    pub enrolling_devices: u64,
    pub revoked_devices: u64,
    pub active_credentials: u64,
    pub routable_credentials: u64,
    pub active_local_grants: u64,
    pub active_bot_grants: u64,
    pub terminal_device_calls: u64,
    pub unknown_device_calls: u64,
    pub superseded_receipts: u64,
    pub agent_sessions: u64,
    pub agent_sessions_needing_resync: u64,
    pub agent_terminal_ops: u64,
    pub agent_unknown_ops: u64,
    pub agent_send_receipts: u64,
    pub agent_pending_approvals: u64,
}

/// Redacted target-side counts from formal business PG `app_wid`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub(crate) struct TargetSummary {
    pub bound_devices: u64,
    pub connected_devices: u64,
    pub active_credentials: u64,
    pub active_local_grants: u64,
    pub active_bot_grants: u64,
    pub terminal_device_calls: u64,
    pub legacy_unknown_device_calls: u64,
    pub pending_receipt_reviews: u64,
    pub agent_sessions: u64,
    pub agent_terminal_ops: u64,
    pub agent_unknown_ops: u64,
    pub agent_send_receipts: u64,
    pub agent_pending_approvals: u64,
    pub edge_routed_devices: u64,
    pub edge_stale_legacy_routes: u64,
}

/// Redacted control-plane verification summary for dual-`SHADOW` formal
/// business PG readiness (no `owner_boot`, no `control.lease`, zero DML).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub(crate) struct ShadowControlSummary {
    pub dedicated_business_db_verified: bool,
    pub controller_role_verified: bool,
    pub app_verified_via_shadow_role: bool,
    pub edge_authority_shadow: bool,
    pub app_authority_shadow: bool,
    pub cut_and_epoch_matched: bool,
    pub zero_leases_and_owners: bool,
    pub edge_batch_sealed: bool,
    pub app_batch_sealed: bool,
    pub required_principals_present: bool,
}

impl ShadowControlSummary {
    pub(crate) const fn all_gates_passed(&self) -> bool {
        self.dedicated_business_db_verified
            && self.controller_role_verified
            && self.edge_authority_shadow
            && self.app_authority_shadow
            && self.cut_and_epoch_matched
            && self.zero_leases_and_owners
            && self.edge_batch_sealed
            && self.app_batch_sealed
            && self.required_principals_present
    }
}

/// Redacted verification summary confirming that existing devices can cleanly
/// re-authenticate through the original user center after cutover and resume
/// preserved NexAgent sessions and permissions without probing unmarked legacy
/// tokens or faking online state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub(crate) struct ReauthReadinessSummary {
    pub edge_identity_provider_ready: bool,
    pub edge_identity_route_ready: bool,
    pub app_owner_projection_ready: bool,
    pub bound_devices_offline: u64,
    pub android_devices_requiring_reauth: u64,
    pub devices_with_preserved_grants: u64,
    pub recoverable_agent_sessions: u64,
    pub agent_sessions_needing_resync: u64,
    pub preserved_send_receipts: u64,
    pub preserved_terminal_ops: u64,
    pub query_only_unknown_device_calls: u64,
    pub query_only_unknown_agent_ops: u64,
    pub pending_approvals: u64,
    pub legacy_unmarked_token_probe_forbidden: bool,
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct RoutableCredential {
    pub(crate) device_id: String,
    pub(crate) access_hash: Vec<u8>,
    pub(crate) version: i64,
    pub(crate) expires_at: i64,
}

impl fmt::Debug for RoutableCredential {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RoutableCredential")
            .field("device_id", &"[redacted]")
            .field("access_hash", &"[redacted]")
            .field("version", &self.version)
            .field("expires_at", &self.expires_at)
            .finish()
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct ParityDigests {
    pub(crate) devices: String,
    pub(crate) credentials: String,
    pub(crate) local_grants: String,
    pub(crate) bot_grants: String,
    pub(crate) device_calls: String,
    pub(crate) agent_sessions: String,
    pub(crate) agent_ops: String,
    pub(crate) agent_send_requests: String,
    pub(crate) agent_requests: String,
}

impl fmt::Debug for ParityDigests {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ParityDigests").finish_non_exhaustive()
    }
}

/// Complete frozen-source device & external execution audit result.
/// Retains verified subject and routable credential digests internally for
/// PG parity & edge routing checks without exposing them in `Serialize` or
/// `Debug`.
pub(crate) struct SourceDeviceAudit {
    pub summary: SourceSummary,
    pub external_surfaces: Vec<ExternalSurfaceStatus>,
    pub blockers: Vec<HandoffBlocker>,
    pub(crate) verified_subject: String,
    pub(crate) digests: ParityDigests,
    pub(crate) routable_credentials: Vec<RoutableCredential>,
    pub(crate) apns_token_hashes: Vec<String>,
}

impl fmt::Debug for SourceDeviceAudit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SourceDeviceAudit")
            .field("summary", &self.summary)
            .field("external_surfaces", &self.external_surfaces)
            .field("blockers", &self.blockers)
            .finish_non_exhaustive()
    }
}

/// Combined single-account frozen SQLite + formal PG handoff audit report.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct HandoffReport {
    pub ready: bool,
    pub edge_verified: bool,
    pub source: SourceSummary,
    pub target: TargetSummary,
    pub external_surfaces: Vec<ExternalSurfaceStatus>,
    pub blockers: Vec<HandoffBlocker>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shadow_control: Option<ShadowControlSummary>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reauth_readiness: Option<ReauthReadinessSummary>,
}

impl HandoffReport {
    pub(crate) fn has_blocker(&self, code: BlockerCode) -> bool {
        self.blockers.iter().any(|b| b.code == code)
    }
}

/// Counts of external executors quarantined during a short protected PG write.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub(crate) struct QuarantineReport {
    pub cleared_device_connections: u64,
    pub disabled_routines: u64,
    pub idled_private_feishu_apps: u64,
    pub disabled_wecom_apps: u64,
    pub disabled_connector_monitors: u64,
    pub disabled_cli_summaries: u64,
}

/// Target PG authority & receipt readiness check for a live device connection
/// and (optional) NexAgent session list/resume/send/approval operation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub(crate) struct AgentSessionAuthority {
    pub device_bound: bool,
    pub connection_matches: bool,
    pub credential_active: bool,
    pub session_exists: bool,
    pub session_needs_resync: bool,
    pub terminal_ops: u64,
    pub unknown_ops: u64,
    pub send_receipts: u64,
    pub pending_approvals: u64,
    pub unsettled_outbox: u64,
    pub can_list_and_query: bool,
    pub can_send_or_approve: bool,
}

/// Opens a closed, non-symlink frozen SQLite `core.db` snapshot strictly in
/// immutable read-only mode (rejecting any `-wal`/`-journal`/`-shm` sidecars).
pub(crate) fn open_frozen_core_db(path: &Path) -> wire::Result<Connection> {
    let meta = path.symlink_metadata().map_err(|_| Failure::Source)?;
    if !meta.is_file() {
        return Err(Failure::Source);
    }
    for ext in ["-wal", "-journal", "-shm"] {
        let mut sidecar = path.as_os_str().to_owned();
        sidecar.push(ext);
        if Path::new(&sidecar)
            .try_exists()
            .map_err(|_| Failure::Source)?
        {
            return Err(Failure::Source);
        }
    }
    let db = super::snapshot::open_closed_immutable(path).map_err(|_| Failure::Source)?;
    db.execute_batch("PRAGMA query_only = ON; PRAGMA trusted_schema = OFF;")
        .map_err(|_| Failure::Source)?;
    Ok(db)
}

/// Read-only inspection of a single-account frozen final SQLite `core.db`.
pub(crate) fn inspect_frozen_source(
    core_db: &Connection,
    scope: &HandoffScope,
    evidence: &DrainEvidence,
) -> wire::Result<SourceDeviceAudit> {
    if !scope.valid() {
        return Err(Failure::Invalid);
    }
    source::inspect(core_db, scope, evidence)
}

/// Read-only reconciliation and takeover readiness gate when BOTH formal
/// business PG workspaces (`business_edge_wid` = `G` and `business_app_wid` = `W`)
/// are in `phase = 'SHADOW'` with NO `owner_boot` and NO `control.lease`.
///
/// - Uses `app_shadow_pool` (unprivileged `NOBYPASSRLS` `shadow` role via
///   `control.allowed(app_wid, ARRAY['shadow'])` + `control.check_read` under
///   FORCE RLS) to verify `app.*` parity and zero active executors on `W` when
///   provided (strongly preferred).
/// - Uses `control_pool` strictly verified by
///   `crate::import::commands::verify_control_role` inside a single
///   `REPEATABLE READ, READ ONLY` transaction (zero DML, zero privilege
///   expansion on `shadow`/`runtime`/`edge`) to verify the dedicated business
///   database, exact dual-`wid` `SHADOW` authorities, matching `(cut_id,
///   cut_epoch)`, zero leases/owners, dual `sealed` import batches, `G`
///   identity/re-auth/route invariants, and zero shared-Feishu/legacy routes.
/// - Never mutates PG or SQLite, never sends device commands, never fakes
///   devices online, and never grants external exclusivity from JSON booleans.
pub(crate) async fn verify_shadow_readiness(
    core_db: Connection,
    control_pool: &PgPool,
    app_shadow_pool: Option<&PgPool>,
    request: &ShadowReadinessRequest,
) -> wire::Result<HandoffReport> {
    request.validate()?;
    let app_scope = request.app_scope();

    let source_audit = source::inspect(&core_db, &app_scope, &request.evidence)?;
    core_db.close().map_err(|_| Failure::Source)?;

    let mut blockers = source_audit.blockers.clone();
    let mut external_surfaces = source_audit.external_surfaces.clone();

    if !request.evidence.frozen_fence_verified() {
        push_blocker(
            &mut blockers,
            BlockerCode::FrozenFenceNotVerified,
            "freeze",
            1,
        );
    }
    if !request.evidence.old_device_sockets_drained() {
        push_blocker(
            &mut blockers,
            BlockerCode::OldConnectionsNotDrained,
            "devices",
            1,
        );
    }

    let outcome = shadow::verify_shadow_target(
        control_pool,
        app_shadow_pool,
        request,
        &source_audit,
        &mut blockers,
        &mut external_surfaces,
    )
    .await?;

    let ready = blockers.is_empty()
        && request.evidence.frozen_fence_verified()
        && request.evidence.old_device_sockets_drained()
        && outcome.shadow_control.all_gates_passed()
        && outcome.reauth_readiness.edge_identity_provider_ready
        && outcome.reauth_readiness.edge_identity_route_ready
        && outcome.reauth_readiness.app_owner_projection_ready;

    Ok(HandoffReport {
        ready,
        edge_verified: outcome.shadow_control.controller_role_verified
            && outcome.reauth_readiness.edge_identity_route_ready,
        source: source_audit.summary,
        target: outcome.target,
        external_surfaces,
        blockers,
        shadow_control: Some(outcome.shadow_control),
        reauth_readiness: Some(outcome.reauth_readiness),
    })
}

/// Fail-closed gate wrapper over [`verify_shadow_readiness`]. Returns
/// `Ok(report)` ONLY when `report.ready == true`; otherwise returns a typed
/// [`wire::Failure`].
pub(crate) async fn require_shadow_readiness(
    core_db: Connection,
    control_pool: &PgPool,
    app_shadow_pool: Option<&PgPool>,
    request: &ShadowReadinessRequest,
) -> wire::Result<HandoffReport> {
    let report = verify_shadow_readiness(core_db, control_pool, app_shadow_pool, request).await?;
    if report.ready {
        return Ok(report);
    }
    Err(classify_blockers(&report.blockers))
}

/// Full read-only verification comparing the frozen final SQLite `core.db`
/// against formal business PG `app_wid` (and optional `RUST_ACTIVE` `edge_wid`
/// routing). Never mutates SQLite or PostgreSQL and never infers readiness
/// from local device history alone.
///
/// For pre-activation dual-`SHADOW` readiness (when neither `G` nor `W` has an
/// `owner_boot` or lease), use [`verify_shadow_readiness`].
pub(crate) async fn verify_handoff(
    core_db: Connection,
    app_pool: &PgPool,
    edge_pool: Option<&PgPool>,
    scope: &HandoffScope,
    edge_scope: Option<&EdgeScope>,
    evidence: &DrainEvidence,
) -> wire::Result<HandoffReport> {
    if !scope.valid() {
        return Err(Failure::Invalid);
    }
    if edge_pool.is_some() != edge_scope.is_some() {
        return Err(Failure::Invalid);
    }
    if let Some(edge) = edge_scope
        && !edge.valid_for(scope)
    {
        return Err(Failure::Invalid);
    }

    let source_audit = source::inspect(&core_db, scope, evidence)?;
    core_db.close().map_err(|_| Failure::Source)?;
    let mut blockers = source_audit.blockers.clone();
    let mut external_surfaces = source_audit.external_surfaces.clone();

    if !evidence.frozen_fence_verified() {
        push_blocker(
            &mut blockers,
            BlockerCode::FrozenFenceNotVerified,
            "freeze",
            1,
        );
    }
    if !evidence.old_device_sockets_drained() {
        push_blocker(
            &mut blockers,
            BlockerCode::OldConnectionsNotDrained,
            "devices",
            1,
        );
    }

    let (mut target_summary, _) = target::verify_target_app(
        app_pool,
        scope,
        &source_audit,
        evidence,
        &mut blockers,
        &mut external_surfaces,
    )
    .await?;

    let edge_verified = match (edge_pool, edge_scope) {
        (Some(pool), Some(es)) => {
            target::verify_target_edge(
                pool,
                es,
                scope,
                &source_audit,
                evidence,
                &mut target_summary,
                &mut blockers,
                &mut external_surfaces,
            )
            .await?;
            true
        }
        (None, None) => {
            if !source_audit.routable_credentials.is_empty() {
                push_blocker(
                    &mut blockers,
                    BlockerCode::EdgeDeviceRouteMissing,
                    "edge_route",
                    source_audit.routable_credentials.len() as u64,
                );
            }
            if evidence.exclusivity().apns() && !source_audit.apns_token_hashes.is_empty() {
                push_blocker(
                    &mut blockers,
                    BlockerCode::EdgePushOwnerMissing,
                    "apns",
                    source_audit.apns_token_hashes.len() as u64,
                );
            }
            false
        }
        _ => return Err(Failure::Invalid),
    };

    let ready = blockers.is_empty()
        && evidence.frozen_fence_verified()
        && evidence.old_device_sockets_drained()
        && (edge_verified || source_audit.routable_credentials.is_empty());

    Ok(HandoffReport {
        ready,
        edge_verified,
        source: source_audit.summary,
        target: target_summary,
        external_surfaces,
        blockers,
        shadow_control: None,
        reauth_readiness: None,
    })
}

/// Fail-closed gate wrapper over [`verify_handoff`]. Returns `Ok(report)` ONLY
/// when `report.ready == true`; otherwise returns a typed `wire::Failure`.
pub(crate) async fn require_handoff_ready(
    core_db: Connection,
    app_pool: &PgPool,
    edge_pool: Option<&PgPool>,
    scope: &HandoffScope,
    edge_scope: Option<&EdgeScope>,
    evidence: &DrainEvidence,
) -> wire::Result<HandoffReport> {
    let report = verify_handoff(core_db, app_pool, edge_pool, scope, edge_scope, evidence).await?;
    if report.ready {
        return Ok(report);
    }
    Err(classify_blockers(&report.blockers))
}

/// Controlled short-transaction PostgreSQL write that clears stale device
/// connections and disables non-exclusive external executors (plus auto CLI
/// session summaries) strictly under `control.bind_writer` / `control.validate`
/// and FORCE RLS. Never dispatches tasks or touches remote services.
pub(crate) async fn quarantine_external_executors(
    runtime_pool: &PgPool,
    lease: &RuntimeLease,
    policy: &QuarantinePolicy,
) -> wire::Result<QuarantineReport> {
    if !lease.valid() {
        return Err(Failure::Invalid);
    }
    target::quarantine_external_executors(runtime_pool, lease, policy).await
}

/// Verifies device owner, bound credential generation, live target socket
/// generation, and existing NexAgent session receipt/approval continuity on
/// formal business PG under `control.check_read` and FORCE RLS.
pub(crate) async fn verify_agent_session_authority(
    app_pool: &PgPool,
    scope: &HandoffScope,
    query: &DeviceSessionQuery,
) -> wire::Result<AgentSessionAuthority> {
    if !scope.valid() || !query.valid() {
        return Err(Failure::Invalid);
    }
    target::verify_agent_session_authority(app_pool, scope, query).await
}

pub(crate) fn push_blocker(
    blockers: &mut Vec<HandoffBlocker>,
    code: BlockerCode,
    surface: &'static str,
    count: u64,
) {
    if count == 0 {
        return;
    }
    if let Some(existing) = blockers
        .iter_mut()
        .find(|item| item.code == code && item.surface == surface)
    {
        existing.count = existing.count.saturating_add(count);
    } else {
        blockers.push(HandoffBlocker {
            code,
            surface,
            count,
        });
    }
}

pub(crate) fn classify_blockers(blockers: &[HandoffBlocker]) -> Failure {
    for blocker in blockers {
        match blocker.code {
            BlockerCode::OwnerIdentityMismatch
            | BlockerCode::DeviceOwnerMismatch
            | BlockerCode::AgentSessionOwnerMismatch
            | BlockerCode::EdgeIdentityMissing
            | BlockerCode::ReauthIdentityNotReady
            | BlockerCode::AuthorityCutMismatch => return Failure::Binding,
            BlockerCode::MissingToolResultBodies
            | BlockerCode::DeviceParityMismatch
            | BlockerCode::CredentialParityMismatch
            | BlockerCode::GrantParityMismatch
            | BlockerCode::CallLedgerParityMismatch
            | BlockerCode::AgentReceiptParityMismatch
            | BlockerCode::NonLegacyUnknownDeviceCalls
            | BlockerCode::AgentOrphanApprovalRequest
            | BlockerCode::ImportBatchNotSealed => return Failure::Integrity,
            BlockerCode::UnsupportedSharedFeishuActive
            | BlockerCode::UnsupportedAutoSummaryEnabled => return Failure::Invalid,
            _ => {}
        }
    }
    Failure::Conflict
}

pub(crate) fn valid_id(value: &str) -> bool {
    !value.is_empty()
        && value.trim() == value
        && value.encode_utf16().count() <= 128
        && !value.chars().any(char::is_control)
}

pub(crate) fn valid_issuer(value: &str) -> bool {
    !value.trim().is_empty() && value.trim() == value && !value.chars().any(char::is_control)
}

pub(crate) fn valid_pg_ident(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 63
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

pub(crate) fn is_forbidden_business_database(name: &str) -> bool {
    name.starts_with("nex_forward_")
        || name.starts_with("test_canary_")
        || RESERVED_BUSINESS_DBS.contains(&name)
}

pub(crate) fn decode_hex_32(raw: &str) -> wire::Result<Vec<u8>> {
    if !progress::valid_hex(raw, 64) {
        return Err(Failure::Integrity);
    }
    let mut out = Vec::with_capacity(32);
    for i in (0..64).step_by(2) {
        let byte = u8::from_str_radix(&raw[i..i + 2], 16).map_err(|_| Failure::Integrity)?;
        out.push(byte);
    }
    Ok(out)
}

pub(crate) struct DigestBuilder {
    ctx: Context,
    count: u64,
}

impl DigestBuilder {
    pub(crate) fn new(domain_tag: &'static [u8]) -> Self {
        let mut ctx = Context::new(&SHA256);
        ctx.update(domain_tag);
        ctx.update(b"\0");
        Self { ctx, count: 0 }
    }

    pub(crate) fn record(&mut self, fields: &[&str]) {
        self.count += 1;
        self.ctx.update(&(fields.len() as u32).to_be_bytes());
        for field in fields {
            self.ctx.update(&(field.len() as u64).to_be_bytes());
            self.ctx.update(field.as_bytes());
        }
    }

    pub(crate) fn finish(mut self) -> wire::Result<String> {
        self.ctx.update(&self.count.to_be_bytes());
        let digest = self.ctx.finish();
        let mut hex = String::with_capacity(64);
        for b in digest.as_ref() {
            write!(hex, "{b:02x}").map_err(|_| Failure::Integrity)?;
        }
        Ok(hex)
    }
}
