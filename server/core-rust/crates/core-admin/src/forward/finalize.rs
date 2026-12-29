//! Single-account final offline materialization to a fresh, unactivated G/W
//! PostgreSQL target database (R450 D2).
//!
//! Bridges a verified, frozen, shadow-reconciled private SQLite snapshot
//! (`core.db` + `runtime.db` + optional encrypted `forget-journal.json`) into
//! the existing first-cut `import::commands` pipeline (`Registry::production`,
//! `Prepared` D26/D27/D04 preparers, `Plan`, D08 session rebuild, D09 approval
//! reconciliation, D21 empty Stock origin verification, HMAC local receipts,
//! and `control.finish_batch` sealing), then independently re-reads both sealed
//! proofs.
//!
//! Guarantees:
//! - Never activates G or W, never writes to `control.forward_*`, never accepts
//!   a shadow PG database, never overwrites an already-sealed, leased, canary,
//!   or non-empty business database.
//! - Explicitly distinguishes `SourceScope::SubAccount` (derived vault key) vs
//!   `SourceScope::Root` (root vault key) and refuses any multi-account or
//!   shared-channel contamination (other accounts' identities, sessions,
//!   logins, grants, devices, shared Feishu, Stock).
//! - Never logs or returns raw paths, SQL, keys, DB URLs, PKs, or business text.

mod scope;
mod stage;
mod target;
#[cfg(test)]
mod tests;

use super::{
    Checkpoint,
    audit::{AuditScope, AuditSummary},
    progress::{self, BatchKind, TargetCommitProof},
    wire::{self, Batch, Binding, Failure},
};
use crate::import::{Error as ImportError, Secrets, commands::forward::SealedScopeProof};
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use std::{
    fs::OpenOptions,
    io::Read,
    path::{Path, PathBuf},
};
use uuid::Uuid;
use zeroize::Zeroizing;

pub(crate) use scope::{SourceScope, UnsupportedReason};
pub(crate) use stage::{
    STAGE_RECORD_FILENAME, STAGE_RECORD_VERSION, StageRecord, StagedCut, preflight_copy,
};

/// Verified freeze proof supplied by the coordinator after validating
/// `<workspaceKey>.frozen`, persistent write fence, and drain on Node.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct FrozenEvidence {
    /// Forward binding whose `target_wid` is the shadow workspace ID (`shadow_wid`).
    pub binding: Binding,
    /// Exact dual-DB watermark recorded in `<workspaceKey>.frozen`.
    pub checkpoint: Checkpoint,
    /// Positive millisecond timestamp at which the frozen directory was anchored.
    pub frozen_at_ms: i64,
    /// 64-char lowercase hex SHA-256 of the verified `<workspaceKey>.frozen` file.
    pub frozen_receipt_sha256: String,
}

impl FrozenEvidence {
    pub(crate) fn validate(&self) -> wire::Result<()> {
        if !self.binding.valid()
            || self.binding.cut_epoch <= 0
            || !self.binding.matches(&self.checkpoint)
            || self.frozen_at_ms <= 0
            || !progress::valid_hex(&self.frozen_receipt_sha256, 64)
        {
            return Err(Failure::Binding);
        }
        Ok(())
    }
}

/// Verified shadow reconciliation proof at the exact same frozen watermark.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct ShadowReconciliation {
    pub binding: Binding,
    pub batch_kind: BatchKind,
    pub base_checkpoint: Option<Checkpoint>,
    pub checkpoint: Checkpoint,
    pub batch_id: String,
    pub target_commit_receipt: String,
    pub full_projection_digest: String,
    pub audit_scope: AuditScope,
    pub app_activation_permitted: bool,
    pub expected_plan_digest: Option<String>,
}

impl ShadowReconciliation {
    /// Constructs reconciliation input directly from `audit::verify`'s outputs.
    pub(crate) fn from_audit(
        batch: &Batch,
        proof: &TargetCommitProof,
        summary: &AuditSummary,
        expected_plan_digest: Option<String>,
    ) -> wire::Result<Self> {
        let batch_id = batch.id()?;
        if proof.batch_id != batch_id
            || proof.target_checkpoint != batch.checkpoint
            || proof.workspace_key != batch.binding.workspace_key
            || proof.generation != batch.binding.generation
            || proof.target_wid != batch.binding.target_wid
            || summary.scope != AuditScope::ShadowOnly
            || summary.app_activation_permitted
            || summary.core_schema_version != batch.checkpoint.core.schema_version
            || summary.runtime_schema_version != batch.checkpoint.runtime.schema_version
            || summary.core_seq != batch.checkpoint.core.seq
            || summary.runtime_seq != batch.checkpoint.runtime.seq
        {
            return Err(Failure::Binding);
        }
        Ok(Self {
            binding: batch.binding.clone(),
            batch_kind: batch.kind(),
            base_checkpoint: batch.base.clone(),
            checkpoint: batch.checkpoint.clone(),
            batch_id,
            target_commit_receipt: proof.target_commit_receipt.clone(),
            full_projection_digest: summary.full_projection_digest.clone(),
            audit_scope: summary.scope,
            app_activation_permitted: summary.app_activation_permitted,
            expected_plan_digest,
        })
    }

    pub(crate) fn validate_matches(&self, frozen: &FrozenEvidence) -> wire::Result<()> {
        frozen.validate()?;
        if self.binding != frozen.binding
            || self.checkpoint != frozen.checkpoint
            || self.audit_scope != AuditScope::ShadowOnly
            || self.app_activation_permitted
            || !progress::valid_hex(&self.batch_id, 64)
            || !progress::valid_hex(&self.target_commit_receipt, 64)
            || !progress::valid_hex(&self.full_projection_digest, 64)
            || self
                .expected_plan_digest
                .as_deref()
                .is_some_and(|d| !progress::valid_hex(d, 64))
        {
            return Err(Failure::Binding);
        }
        match (self.batch_kind, &self.base_checkpoint) {
            (BatchKind::Baseline, None) => Ok(()),
            (BatchKind::Incremental, Some(base))
                if self.binding.matches(base) && self.checkpoint.advances(base) =>
            {
                Ok(())
            }
            _ => Err(Failure::Invalid),
        }
    }
}

/// Private key file paths (all `0o600`, single-link, non-symlink, 32 raw bytes).
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct KeyMaterial {
    pub vault_root_key_path: PathBuf,
    pub edge_root_key_path: PathBuf,
    pub routing_key_path: PathBuf,
}

/// Target clean business PostgreSQL database specification (strictly separate
/// from the shadow PostgreSQL database and live canary/production databases).
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct TargetDatabase {
    pub socket: PathBuf,
    pub port: u16,
    pub database: String,
    pub database_oid: i64,
    pub pg_system_id: i64,
    pub controller_role: String,
    /// Fresh gateway (`G`) workspace ID (`legacy_key = 'edge'`).
    pub edge_wid: Uuid,
    /// Fresh workspace (`W`) ID (`legacy_key = binding.workspace_key`).
    pub app_wid: Uuid,
    /// Optional shadow PG `database_oid` to enforce `database_oid != shadow_database_oid`.
    pub shadow_database_oid: Option<i64>,
    /// 64-char lowercase hex release identifier bound into import mapping versions.
    pub release: String,
}

impl TargetDatabase {
    pub(crate) fn validate(&self, binding: &Binding) -> wire::Result<()> {
        if !binding.valid()
            || !self.socket.is_absolute()
            || self.port == 0
            || !valid_pg_ident(&self.database)
            || !valid_pg_ident(&self.controller_role)
            || !(1..=i64::from(u32::MAX)).contains(&self.database_oid)
            || self.pg_system_id == 0
            || self.edge_wid.is_nil()
            || self.app_wid.is_nil()
            || self.edge_wid == self.app_wid
            || self.edge_wid == binding.target_wid
            || self.app_wid == binding.target_wid
            || self.shadow_database_oid == Some(self.database_oid)
            || !progress::valid_hex(&self.release, 64)
            || is_forbidden_target_database(&self.database)
        {
            return Err(Failure::Binding);
        }
        Ok(())
    }
}

/// Request for pure offline source verification (no PostgreSQL connection).
pub(crate) struct InspectRequest<'a> {
    pub source_scope: SourceScope,
    pub snapshot_dir: &'a Path,
    pub frozen: &'a FrozenEvidence,
    pub shadow: &'a ShadowReconciliation,
    pub keys: &'a KeyMaterial,
    /// Optional private directory containing `feishu_stickers` image files.
    pub feishu_stickers_dir: Option<&'a Path>,
}

/// Low-sensitivity summary of an audited offline frozen snapshot.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SourceInspection {
    pub source_scope: SourceScope,
    pub checkpoint: Checkpoint,
    pub plan_digest: String,
    pub core_sha256: String,
    pub runtime_sha256: String,
    pub forget_journal_present: bool,
    pub forget_journal_sha256: Option<String>,
    pub feishu_sticker_files: usize,
    pub private_feishu_apps: u64,
    pub pending_approvals: u64,
}

/// Request for offline staging into a private first-cut `stage_root/<cut_id>` directory.
pub(crate) struct StageRequest<'a> {
    pub source_scope: SourceScope,
    pub snapshot_dir: &'a Path,
    /// Private `0o700` parent directory under which `<cut_id>/` will be created.
    pub stage_root: &'a Path,
    pub frozen: &'a FrozenEvidence,
    pub shadow: &'a ShadowReconciliation,
    pub target: &'a TargetDatabase,
    pub keys: &'a KeyMaterial,
    pub feishu_stickers_dir: Option<&'a Path>,
}

/// Request for one-shot G/W materialization and sealed evidence readback.
pub(crate) struct MaterializeRequest<'a> {
    pub source_scope: SourceScope,
    /// Private `0o700` parent directory containing `<cut_id>/` created by [`stage_workspace`].
    pub stage_root: &'a Path,
    pub frozen: &'a FrozenEvidence,
    pub shadow: &'a ShadowReconciliation,
    pub target: &'a TargetDatabase,
    pub keys: &'a KeyMaterial,
}

/// Request for read-only verification of already-sealed G/W evidence.
pub(crate) struct VerifySealedRequest<'a> {
    pub source_scope: SourceScope,
    pub stage_root: &'a Path,
    pub frozen: &'a FrozenEvidence,
    pub shadow: &'a ShadowReconciliation,
    pub target: &'a TargetDatabase,
    pub keys: &'a KeyMaterial,
}

/// Independently re-read, double-verified sealed G + W finalization evidence.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct MaterializedEvidence {
    pub source_scope: SourceScope,
    pub cut_id: Uuid,
    pub cut_epoch: i64,
    pub edge_wid: Uuid,
    pub app_wid: Uuid,
    pub shadow_wid: Uuid,
    pub checkpoint: Checkpoint,
    pub stage_digest: String,
    pub public_proof: SealedScopeProof,
    pub primary_proof: SealedScopeProof,
    /// Always `false`: D2 materializes and seals only; it never activates G or W.
    pub activated: bool,
}

/// Maps `import::Error` to the shared `wire::Failure` vocabulary.
pub(crate) fn map_import_error(err: ImportError) -> Failure {
    match err {
        ImportError::WalPresent | ImportError::Integrity => Failure::Integrity,
        ImportError::Unmapped | ImportError::Mapping | ImportError::InvalidSource { .. } => {
            Failure::Schema
        }
        ImportError::Invalid => Failure::Invalid,
        ImportError::AlreadyRunning | ImportError::Busy | ImportError::Interrupted => Failure::Busy,
        ImportError::BatchConflict
        | ImportError::NewDatabaseRequired
        | ImportError::AlreadySealed => Failure::Conflict,
        ImportError::Database => Failure::Storage,
        ImportError::Key => Failure::Permission,
        ImportError::Source => Failure::Source,
    }
}

/// Pure offline verification of the frozen, shadow-reconciled private snapshot
/// prior to staging or PostgreSQL access.
pub(crate) fn inspect_source(req: &InspectRequest<'_>) -> wire::Result<SourceInspection> {
    stage::inspect_source(req)
}

/// Pure offline staging of the verified frozen snapshot into `stage_root/<cut_id>`
/// (`primary/{core.db, runtime.db, [forget-journal.json], manifest.json}` +
/// `public/{edge-primary.sqlite, edge-routes.sqlite, inputs.json}` + `finalize-stage.json`).
pub(crate) fn stage_workspace(req: &StageRequest<'_>) -> wire::Result<StagedCut> {
    stage::stage_workspace(req)
}

/// Independent read-only preflight verification of a fresh, unactivated
/// business PostgreSQL target database prior to freezing Node.
pub(crate) async fn precheck_target(
    target: &TargetDatabase,
    binding: &Binding,
) -> wire::Result<()> {
    target::precheck_target(target, binding).await
}

/// Opens and verifies a reusable trusted controller `PgPool` for a compliant
/// single-account business PostgreSQL database across post-provision stages
/// (`IMPORTING`, `SHADOW`, `RUST_ACTIVE`) without requiring empty batches.
pub(crate) async fn open_controller(
    target: &TargetDatabase,
    binding: &Binding,
) -> wire::Result<PgPool> {
    target::open_controller(target, binding).await
}

/// Executes one-shot G (`edge_wid`) + W (`app_wid`) materialization into a fresh,
/// empty, non-shadow PostgreSQL database (or safely resumes W after re-verifying
/// an already-sealed G matching the exact same cut/mapping/receipt) and
/// immediately re-reads both sealed proofs.
pub(crate) async fn materialize(
    req: &MaterializeRequest<'_>,
) -> wire::Result<MaterializedEvidence> {
    target::materialize(req).await
}

/// Read-only verification and readback of sealed G + W evidence from PostgreSQL
/// and authenticated local HMAC receipts. Never opens an importer login or writes.
pub(crate) async fn verify_sealed(
    req: &VerifySealedRequest<'_>,
) -> wire::Result<MaterializedEvidence> {
    target::verify_sealed(req).await
}

pub(super) fn valid_pg_ident(s: &str) -> bool {
    (1..=63).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

pub(super) fn is_forbidden_target_database(name: &str) -> bool {
    name.starts_with("nex_forward_")
        || name.starts_with("test_canary_")
        || matches!(
            name,
            "postgres" | "template0" | "template1" | "nex_core" | "nex_drill"
        )
}

pub(super) fn load_verified_secrets(
    keys: &KeyMaterial,
    scope: SourceScope,
    workspace_key: &str,
) -> wire::Result<Secrets> {
    let vault_root = read_private_32_byte_key(&keys.vault_root_key_path)?;
    let edge_root = read_private_32_byte_key(&keys.edge_root_key_path)?;
    if *vault_root != *edge_root {
        return Err(Failure::Permission);
    }
    let derived_scope = match scope {
        SourceScope::SubAccount => Some(workspace_key),
        SourceScope::Root => None,
    };
    Secrets::from_root(&*vault_root, derived_scope).map_err(map_import_error)
}

pub(super) fn read_private_32_byte_key(path: &Path) -> wire::Result<Zeroizing<[u8; 32]>> {
    super::baseline::validate_path_syntax(path)?;
    super::baseline::check_private_path(path, false)?;
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        opts.custom_flags(0x0020_0000); // FILE_FLAG_OPEN_REPARSE_POINT
    }
    let mut file = opts.open(path).map_err(|_| Failure::Permission)?;
    let meta = file.metadata().map_err(|_| Failure::Permission)?;
    if !meta.is_file() || super::snapshot::is_reparse_or_symlink(&meta) || meta.len() != 32 {
        return Err(Failure::Permission);
    }
    let mut bytes = Zeroizing::new([0u8; 32]);
    file.read_exact(&mut *bytes)
        .map_err(|_| Failure::Permission)?;
    Ok(bytes)
}
