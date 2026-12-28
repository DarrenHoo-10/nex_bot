use super::super::{
    Checkpoint,
    audit::AuditScope,
    progress::{CheckpointSummary, valid_hex},
    wire::{Binding, Failure, Result},
};
use ring::digest::{SHA256, digest};
use serde::{Deserialize, Serialize};
use std::fmt::{self, Write as _};
use uuid::Uuid;

pub(crate) const MAX_SAFE_JS_INT: i64 = 9_007_199_254_740_991;

pub(super) fn sha256_hex(bytes: &[u8]) -> String {
    let raw = digest(&SHA256, bytes);
    let mut out = String::with_capacity(64);
    for b in raw.as_ref() {
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

/// Complete binding for one single-account forward handover cut.
///
/// `shadow.target_wid` is strictly the isolated shadow PG workspace;
/// `business_app_wid` and `business_edge_wid` must be distinct, non-nil
/// workspaces in a dedicated fresh business PG database.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct HandoverBinding {
    pub(crate) shadow: Binding,
    pub(crate) business_app_wid: Uuid,
    pub(crate) business_edge_wid: Uuid,
}

impl fmt::Debug for HandoverBinding {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HandoverBinding")
            .field("workspace_key", &self.shadow.workspace_key)
            .field("generation", &self.shadow.generation)
            .field("shadow_wid", &self.shadow.target_wid)
            .field("business_app_wid", &self.business_app_wid)
            .field("business_edge_wid", &self.business_edge_wid)
            .field("cut_id", &self.shadow.cut_id)
            .field("cut_epoch", &self.shadow.cut_epoch)
            .finish()
    }
}

impl HandoverBinding {
    pub(crate) fn validate(&self) -> Result<()> {
        if !self.shadow.valid()
            || self.shadow.cut_epoch < 1
            || self.shadow.cut_epoch > MAX_SAFE_JS_INT
            || self.business_app_wid.is_nil()
            || self.business_edge_wid.is_nil()
        {
            return Err(Failure::Binding);
        }
        if self.shadow.target_wid == self.business_app_wid
            || self.shadow.target_wid == self.business_edge_wid
            || self.business_app_wid == self.business_edge_wid
        {
            return Err(Failure::Binding);
        }
        Ok(())
    }

    pub(crate) fn workspace_key(&self) -> &str {
        &self.shadow.workspace_key
    }

    pub(crate) fn generation(&self) -> &str {
        &self.shadow.generation
    }

    pub(crate) fn shadow_wid(&self) -> Uuid {
        self.shadow.target_wid
    }

    pub(crate) fn cut_id(&self) -> Uuid {
        self.shadow.cut_id
    }

    pub(crate) fn cut_epoch(&self) -> i64 {
        self.shadow.cut_epoch
    }
}

/// Strictly monotonic one-way handover phases. Never moves backward and never
/// auto-returns write authority to Node.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum HandoverPhase {
    Prepared,
    FreezeRequested,
    FrozenVerified,
    ShadowReconciled,
    BusinessSealed,
    BusinessShadowPending,
    BusinessShadow,
    BusinessActivePending,
    SingleWriterAdmitted,
    Blocked,
}

impl HandoverPhase {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Prepared => "prepared",
            Self::FreezeRequested => "freeze_requested",
            Self::FrozenVerified => "frozen_verified",
            Self::ShadowReconciled => "shadow_reconciled",
            Self::BusinessSealed => "business_sealed",
            Self::BusinessShadowPending => "business_shadow_pending",
            Self::BusinessShadow => "business_shadow",
            Self::BusinessActivePending => "business_active_pending",
            Self::SingleWriterAdmitted => "single_writer_admitted",
            Self::Blocked => "blocked",
        }
    }

    pub(super) fn parse(raw: &str) -> Result<Self> {
        match raw {
            "prepared" => Ok(Self::Prepared),
            "freeze_requested" => Ok(Self::FreezeRequested),
            "frozen_verified" => Ok(Self::FrozenVerified),
            "shadow_reconciled" => Ok(Self::ShadowReconciled),
            "business_sealed" => Ok(Self::BusinessSealed),
            "business_shadow_pending" => Ok(Self::BusinessShadowPending),
            "business_shadow" => Ok(Self::BusinessShadow),
            "business_active_pending" => Ok(Self::BusinessActivePending),
            "single_writer_admitted" => Ok(Self::SingleWriterAdmitted),
            "blocked" => Ok(Self::Blocked),
            _ => Err(Failure::Integrity),
        }
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct FreezeRequestRecord {
    pub(crate) binding: Binding,
    pub(crate) request_digest: String,
    pub(crate) idempotent_reuse: bool,
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct FrozenReceipt {
    pub(crate) binding: Binding,
    pub(crate) checkpoint: Checkpoint,
    pub(crate) receipt_digest: String,
}

impl fmt::Debug for FrozenReceipt {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FrozenReceipt")
            .field("workspace_key", &self.binding.workspace_key)
            .field("generation", &self.binding.generation)
            .field("cut_id", &self.binding.cut_id)
            .field("cut_epoch", &self.binding.cut_epoch)
            .field("checkpoint", &self.checkpoint)
            .finish_non_exhaustive()
    }
}

impl FrozenReceipt {
    pub(crate) fn checkpoint_summary(&self) -> CheckpointSummary {
        CheckpointSummary {
            core_schema_version: self.checkpoint.core.schema_version,
            core_seq: self.checkpoint.core.seq,
            runtime_schema_version: self.checkpoint.runtime.schema_version,
            runtime_seq: self.checkpoint.runtime.seq,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct ShadowReconcileReceipt {
    pub(crate) workspace_key: String,
    pub(crate) generation: String,
    pub(crate) shadow_wid: Uuid,
    pub(crate) cut_id: Uuid,
    pub(crate) cut_epoch: i64,
    pub(crate) batch_id: String,
    pub(crate) commit_receipt_digest: String,
    pub(crate) full_projection_digest: String,
    pub(crate) checkpoint: CheckpointSummary,
    pub(crate) scope: AuditScope,
    pub(crate) reconciled_at_ms: i64,
}

impl ShadowReconcileReceipt {
    pub(crate) fn validate(
        &self,
        binding: &HandoverBinding,
        frozen: CheckpointSummary,
    ) -> Result<()> {
        if self.workspace_key != binding.workspace_key()
            || self.generation != binding.generation()
            || self.shadow_wid != binding.shadow_wid()
            || self.cut_id != binding.cut_id()
            || self.cut_epoch != binding.cut_epoch()
            || !valid_hex(&self.batch_id, 64)
            || !valid_hex(&self.commit_receipt_digest, 64)
            || !valid_hex(&self.full_projection_digest, 64)
            || self.checkpoint != frozen
            || self.scope != AuditScope::ShadowOnly
            || self.reconciled_at_ms <= 0
        {
            return Err(Failure::Integrity);
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PgDbIdentity {
    pub(crate) database_oid: i64,
    pub(crate) pg_system_id: i64,
}

impl PgDbIdentity {
    pub(crate) fn valid(self) -> bool {
        self.database_oid > 0 && self.pg_system_id != 0
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct BusinessSealReceipt {
    pub(crate) workspace_key: String,
    pub(crate) generation: String,
    pub(crate) shadow_wid: Uuid,
    pub(crate) business_app_wid: Uuid,
    pub(crate) business_edge_wid: Uuid,
    pub(crate) cut_id: Uuid,
    pub(crate) cut_epoch: i64,
    pub(crate) db_identity: PgDbIdentity,
    pub(crate) sealed_batch_id: Uuid,
    pub(crate) snapshot_digest: String,
    pub(crate) mapping_digest: String,
    pub(crate) frozen_checkpoint: CheckpointSummary,
    pub(crate) sealed_verified_at_ms: i64,
    pub(crate) seal_receipt_digest: String,
}

impl BusinessSealReceipt {
    pub(super) fn compute_digest(&self) -> Result<String> {
        let canonical = serde_json::json!([
            1_u8,
            self.workspace_key,
            self.generation,
            self.shadow_wid.hyphenated().to_string(),
            self.business_app_wid.hyphenated().to_string(),
            self.business_edge_wid.hyphenated().to_string(),
            self.cut_id.hyphenated().to_string(),
            self.cut_epoch,
            self.db_identity.database_oid,
            self.db_identity.pg_system_id,
            self.sealed_batch_id.hyphenated().to_string(),
            self.snapshot_digest,
            self.mapping_digest,
            self.frozen_checkpoint.core_schema_version,
            self.frozen_checkpoint.core_seq,
            self.frozen_checkpoint.runtime_schema_version,
            self.frozen_checkpoint.runtime_seq,
        ]);
        let bytes = serde_json::to_vec(&canonical).map_err(|_| Failure::Invalid)?;
        Ok(sha256_hex(&bytes))
    }

    pub(crate) fn validate(
        &self,
        binding: &HandoverBinding,
        frozen: CheckpointSummary,
    ) -> Result<()> {
        if self.workspace_key != binding.workspace_key()
            || self.generation != binding.generation()
            || self.shadow_wid != binding.shadow_wid()
            || self.business_app_wid != binding.business_app_wid
            || self.business_edge_wid != binding.business_edge_wid
            || self.cut_id != binding.cut_id()
            || self.cut_epoch != binding.cut_epoch()
            || !self.db_identity.valid()
            || self.sealed_batch_id.is_nil()
            || !valid_hex(&self.snapshot_digest, 64)
            || !valid_hex(&self.mapping_digest, 64)
            || self.frozen_checkpoint != frozen
            || self.sealed_verified_at_ms <= 0
            || !valid_hex(&self.seal_receipt_digest, 64)
        {
            return Err(Failure::Integrity);
        }
        if self.compute_digest()? != self.seal_receipt_digest {
            return Err(Failure::Integrity);
        }
        Ok(())
    }
}

/// Output receipt proving both business `edge_wid` and `app_wid` atomically
/// transitioned `IMPORTING -> SHADOW` in the dedicated formal business PG DB
/// (read-only reconciliation phase; zero write authority).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct ShadowPhaseReceipt {
    pub(crate) workspace_key: String,
    pub(crate) generation: String,
    pub(crate) shadow_wid: Uuid,
    pub(crate) business_edge_wid: Uuid,
    pub(crate) business_app_wid: Uuid,
    pub(crate) cut_id: Uuid,
    pub(crate) cut_epoch: i64,
    pub(crate) db_identity: PgDbIdentity,
    pub(crate) public_batch_id: Uuid,
    pub(crate) primary_batch_id: Uuid,
    pub(crate) business_seal_digest: String,
    pub(crate) frozen_receipt_digest: String,
    pub(crate) shadow_phase_digest: String,
    pub(crate) already_in_shadow: bool,
    pub(crate) transitioned_at_ms: i64,
}

/// Output receipt proving both business `edge_wid` and `app_wid` atomically
/// transitioned `SHADOW -> RUST_ACTIVE` in the dedicated formal business PG DB
/// with zero pre-claimed leases (services claim their own leases after start).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct ActivePhaseReceipt {
    pub(crate) workspace_key: String,
    pub(crate) generation: String,
    pub(crate) shadow_wid: Uuid,
    pub(crate) business_edge_wid: Uuid,
    pub(crate) business_app_wid: Uuid,
    pub(crate) cut_id: Uuid,
    pub(crate) cut_epoch: i64,
    pub(crate) db_identity: PgDbIdentity,
    pub(crate) public_batch_id: Uuid,
    pub(crate) primary_batch_id: Uuid,
    pub(crate) business_seal_digest: String,
    pub(crate) shadow_phase_digest: String,
    pub(crate) devices_report_digest: String,
    pub(crate) active_phase_digest: String,
    pub(crate) already_rust_active: bool,
    pub(crate) transitioned_at_ms: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum RecoveryAction {
    AwaitFreezeRequest,
    VerifyFrozenOrKeepClosed,
    ReconcileFrozenShadow,
    VerifyBusinessSeal,
    EnterBusinessShadow,
    ReconcileBusinessShadow,
    ActivateBusinessRustActive,
    ReconcileBusinessActive,
    ReadDualRustLeases,
    InspectBlockedCut,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct RecoveryAssessment {
    pub(crate) phase: HandoverPhase,
    pub(crate) write_authority_permitted: bool,
    pub(crate) ambiguous: bool,
    pub(crate) action_required: RecoveryAction,
    pub(crate) summary: HandoverSummary,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum AuditEventCode {
    CutPrepared,
    FreezeRequested,
    FrozenVerified,
    ShadowReconciled,
    BusinessSealed,
    BusinessShadowPending,
    BusinessShadowEntered,
    BusinessActivePending,
    SingleWriterAdmitted,
    CutBlocked,
}

impl AuditEventCode {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::CutPrepared => "cut_prepared",
            Self::FreezeRequested => "freeze_requested",
            Self::FrozenVerified => "frozen_verified",
            Self::ShadowReconciled => "shadow_reconciled",
            Self::BusinessSealed => "business_sealed",
            Self::BusinessShadowPending => "business_shadow_pending",
            Self::BusinessShadowEntered => "business_shadow_entered",
            Self::BusinessActivePending => "business_active_pending",
            Self::SingleWriterAdmitted => "single_writer_admitted",
            Self::CutBlocked => "cut_blocked",
        }
    }

    pub(super) fn parse(raw: &str) -> Result<Self> {
        match raw {
            "cut_prepared" => Ok(Self::CutPrepared),
            "freeze_requested" => Ok(Self::FreezeRequested),
            "frozen_verified" => Ok(Self::FrozenVerified),
            "shadow_reconciled" => Ok(Self::ShadowReconciled),
            "business_sealed" => Ok(Self::BusinessSealed),
            "business_shadow_pending" => Ok(Self::BusinessShadowPending),
            "business_shadow_entered" => Ok(Self::BusinessShadowEntered),
            "business_active_pending" => Ok(Self::BusinessActivePending),
            "single_writer_admitted" => Ok(Self::SingleWriterAdmitted),
            "cut_blocked" => Ok(Self::CutBlocked),
            _ => Err(Failure::Integrity),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct HandoverAuditEntry {
    pub(crate) seq: i64,
    pub(crate) workspace_key: String,
    pub(crate) cut_id: Uuid,
    pub(crate) cut_epoch: i64,
    pub(crate) from_phase: Option<HandoverPhase>,
    pub(crate) to_phase: HandoverPhase,
    pub(crate) event: AuditEventCode,
    pub(crate) failure: Option<String>,
    pub(crate) digest_ref: Option<String>,
    pub(crate) at_ms: i64,
}

/// Sanitized, secret-free status summary for a handover cut.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct HandoverSummary {
    pub(crate) workspace_key: String,
    pub(crate) generation: String,
    pub(crate) shadow_wid: Uuid,
    pub(crate) business_app_wid: Uuid,
    pub(crate) business_edge_wid: Uuid,
    pub(crate) cut_id: Uuid,
    pub(crate) cut_epoch: i64,
    pub(crate) authority_epoch: i64,
    pub(crate) phase: HandoverPhase,
    pub(crate) state_version: i64,
    pub(crate) frozen_checkpoint: Option<CheckpointSummary>,
    pub(crate) shadow_batch_id: Option<String>,
    pub(crate) shadow_full_projection_digest: Option<String>,
    pub(crate) business_db_identity: Option<PgDbIdentity>,
    pub(crate) business_sealed_batch_id: Option<Uuid>,
    pub(crate) business_seal_digest: Option<String>,
    pub(crate) shadow_phase_digest: Option<String>,
    pub(crate) active_phase_digest: Option<String>,
    pub(crate) admission_digest: Option<String>,
    pub(crate) last_failure: Option<String>,
    pub(crate) updated_at_ms: i64,
}

pub(super) fn failure_code(failure: Failure) -> &'static str {
    match failure {
        Failure::Invalid => "invalid",
        Failure::Binding => "binding",
        Failure::Privacy => "privacy",
        Failure::Schema => "schema",
        Failure::Source => "source",
        Failure::Busy => "busy",
        Failure::Storage => "storage",
        Failure::Rebuild => "rebuild",
        Failure::Conflict => "conflict",
        Failure::Capacity => "capacity",
        Failure::Integrity => "integrity",
        Failure::UnknownCommit => "unknown_commit",
        Failure::Permission => "permission",
        Failure::Paused => "paused",
    }
}
