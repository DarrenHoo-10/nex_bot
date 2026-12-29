use super::super::{
    devices::{self, ExternalDisposition},
    finalize,
    progress::CheckpointSummary,
    routing::{self, LeasePhase, RustLeaseProof},
    shadow::map_sqlx_error,
    wire::{Failure, Result},
};
use super::{
    store::HandoverStore,
    types::{
        ActivePhaseReceipt, BusinessSealReceipt, FrozenReceipt, HandoverBinding, HandoverPhase,
        HandoverSummary, PgDbIdentity, ShadowPhaseReceipt, sha256_hex,
    },
};
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

const LOCK_TIMEOUT_SQL: &str = "SET LOCAL lock_timeout = '2000ms'";
const STATEMENT_TIMEOUT_SQL: &str = "SET LOCAL statement_timeout = '10000ms'";
const SYNC_COMMIT_SQL: &str = "SET LOCAL synchronous_commit = 'on'";

/// Request for the trusted controller-only dual-WID `IMPORTING -> SHADOW`
/// transition on the dedicated single-account formal business PG database.
///
/// Never accepts deserialized boolean proofs: callers must supply the live
/// `verify_control_role`-verified controller pool, independently verified G/W
/// `MaterializedEvidence`, verified `FrozenReceipt`, verified
/// `ShadowReconciliation`, and a synchronous `Fn` callback that re-verifies
/// `<workspaceKey>.frozen` signature + persistent Node fence marker immediately
/// before transitioning PostgreSQL.
pub(crate) struct ShadowTransitionRequest<'a> {
    pub control_pool: &'a PgPool,
    pub target: &'a finalize::TargetDatabase,
    pub binding: &'a HandoverBinding,
    pub sealed: &'a finalize::MaterializedEvidence,
    pub frozen: &'a FrozenReceipt,
    pub shadow_reconciliation: &'a finalize::ShadowReconciliation,
    pub expected_version: i64,
    pub now_ms: i64,
}

/// Request for the explicit, independent controller-only dual-WID
/// `SHADOW -> RUST_ACTIVE` transition on the dedicated single-account formal
/// business PG database.
///
/// Requires the exact same trusted evidence plus a passing real
/// `devices::HandoffReport` proving zero dual-active external executors. Never
/// claims leases on behalf of G/W, never starts services, and never touches routes.
pub(crate) struct ActivateRustRequest<'a> {
    pub control_pool: &'a PgPool,
    pub target: &'a finalize::TargetDatabase,
    pub binding: &'a HandoverBinding,
    pub sealed: &'a finalize::MaterializedEvidence,
    pub frozen: &'a FrozenReceipt,
    pub shadow_reconciliation: &'a finalize::ShadowReconciliation,
    pub devices: &'a DeviceAdmission,
    pub expected_version: i64,
    pub now_ms: i64,
}

/// Reads the PostgreSQL database OID and cluster system identifier in a short
/// read-only query. Used to prove the business PG database is physically
/// distinct from the shadow PG database.
pub(crate) async fn read_pg_db_identity(pool: &PgPool) -> Result<PgDbIdentity> {
    let mut tx = pool.begin().await.map_err(map_sqlx_error)?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .execute(&mut *tx)
        .await
        .map_err(map_sqlx_error)?;
    sqlx::query(LOCK_TIMEOUT_SQL)
        .execute(&mut *tx)
        .await
        .map_err(map_sqlx_error)?;
    sqlx::query(STATEMENT_TIMEOUT_SQL)
        .execute(&mut *tx)
        .await
        .map_err(map_sqlx_error)?;
    let (_, id) = fetch_db_identity(&mut tx).await?;
    tx.commit().await.map_err(map_sqlx_error)?;
    Ok(id)
}

async fn fetch_db_identity(conn: &mut PgConnection) -> Result<(String, PgDbIdentity)> {
    let (db_name, oid, system_id): (String, i64, i64) = sqlx::query_as(
        "SELECT current_database()::text, d.oid::bigint,
                (SELECT system_identifier FROM pg_control_system())
         FROM pg_database d
         WHERE d.datname = current_database()",
    )
    .fetch_one(conn)
    .await
    .map_err(map_sqlx_error)?;
    let identity = PgDbIdentity {
        database_oid: oid,
        pg_system_id: system_id,
    };
    if db_name.is_empty() || !identity.valid() {
        return Err(Failure::Integrity);
    }
    Ok((db_name, identity))
}

async fn has_forward_pin(conn: &mut PgConnection, app_wid: Uuid, edge_wid: Uuid) -> Result<bool> {
    let table_exists: bool =
        sqlx::query_scalar("SELECT to_regclass('control.forward_pin') IS NOT NULL")
            .fetch_one(&mut *conn)
            .await
            .map_err(map_sqlx_error)?;
    if !table_exists {
        return Ok(false);
    }
    let pinned: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM control.forward_pin WHERE wid IN ($1, $2))
             OR EXISTS(SELECT 1 FROM control.forward_pin)",
    )
    .bind(app_wid)
    .bind(edge_wid)
    .fetch_one(conn)
    .await
    .map_err(map_sqlx_error)?;
    Ok(pinned)
}

fn map_commit_error(error: sqlx::Error) -> Failure {
    if error.as_database_error().is_some() {
        map_sqlx_error(error)
    } else {
        Failure::UnknownCommit
    }
}

pub(crate) fn build_business_seal_receipt(
    binding: &HandoverBinding,
    target: &finalize::TargetDatabase,
    sealed: &finalize::MaterializedEvidence,
    frozen_cp: CheckpointSummary,
    now_ms: i64,
) -> Result<BusinessSealReceipt> {
    let mapping = serde_json::to_vec(&(&target.release, sealed)).map_err(|_| Failure::Integrity)?;
    let mut receipt = BusinessSealReceipt {
        workspace_key: binding.workspace_key().to_owned(),
        generation: binding.generation().to_owned(),
        shadow_wid: binding.shadow_wid(),
        business_app_wid: binding.business_app_wid,
        business_edge_wid: binding.business_edge_wid,
        cut_id: binding.cut_id(),
        cut_epoch: binding.cut_epoch(),
        db_identity: PgDbIdentity {
            database_oid: target.database_oid,
            pg_system_id: target.pg_system_id,
        },
        sealed_batch_id: sealed.primary_proof.batch,
        snapshot_digest: sealed.primary_proof.snapshot.clone(),
        mapping_digest: sha256_hex(&mapping),
        frozen_checkpoint: frozen_cp,
        sealed_verified_at_ms: now_ms,
        seal_receipt_digest: String::new(),
    };
    receipt.seal_receipt_digest = receipt.compute_digest()?;
    Ok(receipt)
}

/// Both scopes must come from the importer’s independent PG and private receipt
/// readback. An application batch alone cannot prove the gateway was sealed.
pub(crate) async fn verify_business_seal(
    store: &mut HandoverStore,
    request: &super::super::finalize::VerifySealedRequest<'_>,
    binding: &HandoverBinding,
    expected_version: i64,
    now_ms: i64,
) -> Result<finalize::MaterializedEvidence> {
    binding.validate()?;
    let target = request.target;
    target.validate(&binding.shadow)?;
    request.shadow.validate_matches(request.frozen)?;
    let current = store.summary(binding.workspace_key(), Some(binding.cut_id()))?;
    if current.state_version != expected_version
        || !matches!(
            current.phase,
            HandoverPhase::ShadowReconciled | HandoverPhase::BusinessSealed
        )
        || request.frozen.binding != binding.shadow
        || target.app_wid != binding.business_app_wid
        || target.edge_wid != binding.business_edge_wid
        || target.shadow_database_oid.is_none()
        || current.shadow_batch_id.as_ref() != Some(&request.shadow.batch_id)
        || current.shadow_full_projection_digest.as_ref()
            != Some(&request.shadow.full_projection_digest)
    {
        return Err(Failure::Conflict);
    }
    let sealed = super::super::finalize::verify_sealed(request).await?;
    let cp = &sealed.checkpoint;
    let frozen_cp = CheckpointSummary {
        core_schema_version: cp.core.schema_version,
        core_seq: cp.core.seq,
        runtime_schema_version: cp.runtime.schema_version,
        runtime_seq: cp.runtime.seq,
    };
    if sealed.activated
        || sealed.checkpoint != request.frozen.checkpoint
        || current.frozen_checkpoint != Some(frozen_cp)
        || sealed.public_proof.batch.is_nil()
        || sealed.primary_proof.batch.is_nil()
        || sealed.public_proof.snapshot != sealed.primary_proof.snapshot
    {
        return Err(Failure::Integrity);
    }
    let receipt = build_business_seal_receipt(binding, target, &sealed, frozen_cp, now_ms)?;
    store.record_business_sealed(binding, &receipt, expected_version, now_ms)?;
    Ok(sealed)
}

pub(crate) fn validate_common_transition_evidence(
    current: &HandoverSummary,
    binding: &HandoverBinding,
    target: &finalize::TargetDatabase,
    sealed: &finalize::MaterializedEvidence,
    frozen: &FrozenReceipt,
    shadow: &finalize::ShadowReconciliation,
    now_ms: i64,
) -> Result<(String, PgDbIdentity)> {
    binding.validate()?;
    target.validate(&binding.shadow)?;
    if now_ms <= 0
        || target.app_wid != binding.business_app_wid
        || target.edge_wid != binding.business_edge_wid
        || target.shadow_database_oid.is_none()
        || target.shadow_database_oid == Some(target.database_oid)
    {
        return Err(Failure::Binding);
    }
    if frozen.binding != binding.shadow || !binding.shadow.matches(&frozen.checkpoint) {
        return Err(Failure::Binding);
    }
    let frozen_cp = frozen.checkpoint_summary();
    let frozen_ev = finalize::FrozenEvidence {
        binding: frozen.binding.clone(),
        checkpoint: frozen.checkpoint.clone(),
        frozen_at_ms: now_ms,
        frozen_receipt_sha256: frozen.receipt_digest.clone(),
    };
    shadow.validate_matches(&frozen_ev)?;

    // Verify both G (public_proof) and W (primary_proof) sealed proofs strictly.
    let pub_p = &sealed.public_proof;
    let pri_p = &sealed.primary_proof;
    let sealed_ok = !sealed.activated
        && sealed.cut_id == binding.cut_id()
        && sealed.cut_epoch == binding.cut_epoch()
        && sealed.edge_wid == binding.business_edge_wid
        && sealed.app_wid == binding.business_app_wid
        && sealed.shadow_wid == binding.shadow_wid()
        && sealed.checkpoint == frozen.checkpoint
        && pub_p.sealed
        && pri_p.sealed
        && pub_p.mismatches == 0
        && pri_p.mismatches == 0
        && pub_p.ciphertext
        && pri_p.ciphertext
        && pub_p.objects
        && pri_p.objects
        && pub_p.projections
        && pri_p.projections
        && pub_p.chains
        && pri_p.chains
        && pub_p.tables == pub_p.verified_tables
        && pri_p.tables == pri_p.verified_tables
        && pub_p.cut_id == binding.cut_id()
        && pri_p.cut_id == binding.cut_id()
        && pub_p.cut_epoch == binding.cut_epoch()
        && pri_p.cut_epoch == binding.cut_epoch()
        && pub_p.wid == binding.business_edge_wid
        && pri_p.wid == binding.business_app_wid
        && pub_p.prepared_hash.is_none()
        && pri_p.prepared_hash.is_some()
        && !pub_p.batch.is_nil()
        && !pri_p.batch.is_nil()
        && pub_p.snapshot == pri_p.snapshot;
    if !sealed_ok {
        return Err(Failure::Integrity);
    }

    let db_identity = PgDbIdentity {
        database_oid: target.database_oid,
        pg_system_id: target.pg_system_id,
    };
    let expected_seal = build_business_seal_receipt(binding, target, sealed, frozen_cp, now_ms)?;
    if current.generation != binding.generation()
        || current.shadow_wid != binding.shadow_wid()
        || current.business_app_wid != binding.business_app_wid
        || current.business_edge_wid != binding.business_edge_wid
        || current.cut_epoch != binding.cut_epoch()
        || current.frozen_checkpoint != Some(frozen_cp)
        || current.shadow_batch_id.as_deref() != Some(shadow.batch_id.as_str())
        || current.shadow_full_projection_digest.as_deref()
            != Some(shadow.full_projection_digest.as_str())
        || current.business_db_identity != Some(db_identity)
        || current.business_sealed_batch_id != Some(pri_p.batch)
        || current.business_seal_digest.as_deref()
            != Some(expected_seal.seal_receipt_digest.as_str())
    {
        return Err(Failure::Conflict);
    }
    Ok((expected_seal.seal_receipt_digest, db_identity))
}

pub(super) fn compute_shadow_phase_digest(
    binding: &HandoverBinding,
    db_identity: PgDbIdentity,
    sealed: &finalize::MaterializedEvidence,
    business_seal_digest: &str,
    frozen_receipt_digest: &str,
) -> Result<String> {
    let canonical = serde_json::json!([
        "nex-handover-shadow-v1",
        binding.workspace_key(),
        binding.generation(),
        binding.shadow_wid().hyphenated().to_string(),
        binding.business_edge_wid.hyphenated().to_string(),
        binding.business_app_wid.hyphenated().to_string(),
        binding.cut_id().hyphenated().to_string(),
        binding.cut_epoch(),
        db_identity.database_oid,
        db_identity.pg_system_id,
        sealed.public_proof.batch.hyphenated().to_string(),
        sealed.primary_proof.batch.hyphenated().to_string(),
        business_seal_digest,
        frozen_receipt_digest,
    ]);
    let bytes = serde_json::to_vec(&canonical).map_err(|_| Failure::Invalid)?;
    Ok(sha256_hex(&bytes))
}

pub(super) fn validate_devices_report_for_activation(
    report: &devices::HandoffReport,
) -> Result<String> {
    if !report.ready || !report.blockers.is_empty() {
        return Err(Failure::Conflict);
    }
    if !report.edge_verified || report.source.enrolling_devices != 0 {
        return Err(Failure::Conflict);
    }
    if report.target.connected_devices != 0
        || report.target.edge_stale_legacy_routes != 0
        || report.target.pending_receipt_reviews != 0
    {
        return Err(Failure::Conflict);
    }
    for surface in &report.external_surfaces {
        if surface.pending_count != 0
            || surface.disposition == ExternalDisposition::BlockedPendingWork
        {
            return Err(Failure::Conflict);
        }
        let forbidden_exec = matches!(
            surface.disposition,
            ExternalDisposition::KeepDisabled
                | ExternalDisposition::UnsupportedDisabled
                | ExternalDisposition::NotConfigured
        ) || matches!(
            surface.surface,
            "shared_feishu" | "stock" | "auto_summary" | "cli_auto_summary"
        );
        if forbidden_exec && surface.execution_allowed {
            return Err(Failure::Permission);
        }
    }
    let bytes = serde_json::to_vec(report).map_err(|_| Failure::Integrity)?;
    Ok(sha256_hex(&bytes))
}

/// Only a successful read-only device check, or its exact journal-bound
/// report after an activation intent, can cross the writer boundary.
pub(crate) struct DeviceAdmission(String);

impl DeviceAdmission {
    pub(crate) fn checked(report: &devices::HandoffReport) -> Result<Self> {
        validate_devices_report_for_activation(report).map(Self)
    }

    pub(crate) fn digest(&self) -> &str {
        &self.0
    }

    pub(crate) fn recover(
        path: &std::path::Path,
        binding: &HandoverBinding,
        summary: &HandoverSummary,
        sealed: &finalize::MaterializedEvidence,
    ) -> Result<Self> {
        if !matches!(
            summary.phase,
            HandoverPhase::BusinessActivePending | HandoverPhase::SingleWriterAdmitted
        ) {
            return Err(Failure::Conflict);
        }
        let digest = crate::switch::files::hash(path).map_err(|_| Failure::Integrity)?;
        let expected = compute_active_phase_digest(
            binding,
            summary.business_db_identity.ok_or(Failure::Binding)?,
            sealed,
            summary
                .business_seal_digest
                .as_deref()
                .ok_or(Failure::Binding)?,
            summary
                .shadow_phase_digest
                .as_deref()
                .ok_or(Failure::Binding)?,
            &digest,
        )?;
        if Some(&expected) != summary.active_phase_digest.as_ref() {
            return Err(Failure::Integrity);
        }
        Ok(Self(digest))
    }
}

pub(super) fn compute_active_phase_digest(
    binding: &HandoverBinding,
    db_identity: PgDbIdentity,
    sealed: &finalize::MaterializedEvidence,
    business_seal_digest: &str,
    shadow_phase_digest: &str,
    devices_report_digest: &str,
) -> Result<String> {
    let canonical = serde_json::json!([
        "nex-handover-rust-active-v1",
        binding.workspace_key(),
        binding.generation(),
        binding.shadow_wid().hyphenated().to_string(),
        binding.business_edge_wid.hyphenated().to_string(),
        binding.business_app_wid.hyphenated().to_string(),
        binding.cut_id().hyphenated().to_string(),
        binding.cut_epoch(),
        db_identity.database_oid,
        db_identity.pg_system_id,
        sealed.public_proof.batch.hyphenated().to_string(),
        sealed.primary_proof.batch.hyphenated().to_string(),
        business_seal_digest,
        shadow_phase_digest,
        devices_report_digest,
    ]);
    let bytes = serde_json::to_vec(&canonical).map_err(|_| Failure::Invalid)?;
    Ok(sha256_hex(&bytes))
}

struct LockedAuthorityRow {
    phase: String,
    cut_id: Uuid,
    cut_epoch: i64,
    epoch: i64,
    owner_boot: Option<Uuid>,
    has_first_write: bool,
}

impl LockedAuthorityRow {
    fn is_unclaimed_clean(&self, binding: &HandoverBinding) -> bool {
        self.cut_id == binding.cut_id()
            && self.cut_epoch == binding.cut_epoch()
            && self.epoch == 0
            && self.owner_boot.is_none()
            && !self.has_first_write
    }
}

async fn verify_dedicated_business_db_invariants(
    conn: &mut PgConnection,
    binding: &HandoverBinding,
    target: &finalize::TargetDatabase,
    sealed: &finalize::MaterializedEvidence,
) -> Result<()> {
    crate::import::commands::verify_control_role(&mut *conn)
        .await
        .map_err(finalize::map_import_error)?;

    let (db_name, identity) = fetch_db_identity(&mut *conn).await?;
    if db_name != target.database
        || db_name.starts_with("nex_forward_")
        || identity.database_oid != target.database_oid
        || identity.pg_system_id != target.pg_system_id
        || target.shadow_database_oid == Some(identity.database_oid)
    {
        return Err(Failure::Binding);
    }

    if has_forward_pin(
        &mut *conn,
        binding.business_app_wid,
        binding.business_edge_wid,
    )
    .await?
    {
        return Err(Failure::Binding);
    }

    // Must contain strictly the 2 dedicated active workspaces: edge + app.
    let workspaces: Vec<(Uuid, String, String)> =
        sqlx::query_as("SELECT wid, legacy_key, status FROM control.workspace ORDER BY wid ASC")
            .fetch_all(&mut *conn)
            .await
            .map_err(map_sqlx_error)?;
    if workspaces.len() != 2 {
        return Err(Failure::Binding);
    }
    let has_edge = workspaces
        .iter()
        .any(|(w, k, s)| *w == binding.business_edge_wid && k == "edge" && s == "active");
    let has_app = workspaces.iter().any(|(w, k, s)| {
        *w == binding.business_app_wid && k == binding.workspace_key() && s == "active"
    });
    if !has_edge || !has_app {
        return Err(Failure::Binding);
    }

    // Verify exact dual G/W sealed import_batch rows with zero loading or prior cuts.
    let batches: Vec<(Uuid, Uuid, String, Uuid, i64, String)> = sqlx::query_as(
        "SELECT wid, batch_id, encode(snapshot, 'hex'), cut_id, cut_epoch, state
         FROM control.import_batch
         ORDER BY wid ASC, batch_id ASC",
    )
    .fetch_all(&mut *conn)
    .await
    .map_err(map_sqlx_error)?;
    if batches.len() != 2 {
        return Err(Failure::Conflict);
    }
    let matches_public = batches.iter().any(|(w, b, snap, c, e, st)| {
        *w == binding.business_edge_wid
            && *b == sealed.public_proof.batch
            && *snap == sealed.public_proof.source_hash
            && *c == binding.cut_id()
            && *e == binding.cut_epoch()
            && st == "sealed"
    });
    let matches_primary = batches.iter().any(|(w, b, snap, c, e, st)| {
        *w == binding.business_app_wid
            && *b == sealed.primary_proof.batch
            && sealed.primary_proof.prepared_hash.as_ref() == Some(snap)
            && *c == binding.cut_id()
            && *e == binding.cut_epoch()
            && st == "sealed"
    });
    if !matches_public || !matches_primary {
        return Err(Failure::Conflict);
    }

    // Verify zero in-flight or unknown side effects in the dedicated business DB.
    let unsettled: i64 = sqlx::query_scalar(
        "SELECT
            (SELECT count(*) FROM app.tasks
             WHERE status IN ('queued', 'running', 'cancelling', 'needs_reconciliation'))
          + (SELECT count(*) FROM app.outbox
             WHERE state IN ('ready', 'claimed', 'sending', 'unknown'))
          + (SELECT count(*) FROM control.identity_effect
             WHERE state IN ('ready', 'sending', 'unknown'))",
    )
    .fetch_one(&mut *conn)
    .await
    .map_err(map_sqlx_error)?;
    if unsettled != 0 {
        return Err(Failure::Conflict);
    }

    Ok(())
}

async fn lock_dual_authority(
    conn: &mut PgConnection,
    binding: &HandoverBinding,
) -> Result<(LockedAuthorityRow, LockedAuthorityRow)> {
    let total_auth: i64 = sqlx::query_scalar("SELECT count(*) FROM control.authority")
        .fetch_one(&mut *conn)
        .await
        .map_err(map_sqlx_error)?;
    if total_auth != 2 {
        return Err(Failure::Binding);
    }
    let (w1, w2) = if binding.business_edge_wid < binding.business_app_wid {
        (binding.business_edge_wid, binding.business_app_wid)
    } else {
        (binding.business_app_wid, binding.business_edge_wid)
    };
    let rows: Vec<(Uuid, String, Uuid, i64, i64, Option<Uuid>, bool)> = sqlx::query_as(
        "SELECT wid, phase, cut_id, cut_epoch, epoch,
                owner_boot, first_write_at IS NOT NULL
         FROM control.authority
         WHERE wid IN ($1, $2)
         ORDER BY wid ASC
         FOR UPDATE",
    )
    .bind(w1)
    .bind(w2)
    .fetch_all(&mut *conn)
    .await
    .map_err(map_sqlx_error)?;
    if rows.len() != 2 {
        return Err(Failure::Binding);
    }
    let mut edge_row = None;
    let mut app_row = None;
    for (wid, phase, cut_id, cut_epoch, epoch, owner_boot, has_first_write) in rows {
        let item = LockedAuthorityRow {
            phase,
            cut_id,
            cut_epoch,
            epoch,
            owner_boot,
            has_first_write,
        };
        if wid == binding.business_edge_wid {
            edge_row = Some(item);
        } else if wid == binding.business_app_wid {
            app_row = Some(item);
        }
    }
    match (edge_row, app_row) {
        (Some(e), Some(a)) => Ok((e, a)),
        _ => Err(Failure::Binding),
    }
}

async fn readback_dual_phase(
    control_pool: &PgPool,
    binding: &HandoverBinding,
    target: &finalize::TargetDatabase,
    expected_phase: &str,
    require_unclaimed: bool,
) -> Result<()> {
    let mut tx = control_pool.begin().await.map_err(map_sqlx_error)?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .execute(&mut *tx)
        .await
        .map_err(map_sqlx_error)?;
    sqlx::query(LOCK_TIMEOUT_SQL)
        .execute(&mut *tx)
        .await
        .map_err(map_sqlx_error)?;
    sqlx::query(STATEMENT_TIMEOUT_SQL)
        .execute(&mut *tx)
        .await
        .map_err(map_sqlx_error)?;

    crate::import::commands::verify_control_role(&mut *tx)
        .await
        .map_err(finalize::map_import_error)?;
    let (db_name, identity) = fetch_db_identity(&mut *tx).await?;
    if db_name != target.database
        || identity.database_oid != target.database_oid
        || identity.pg_system_id != target.pg_system_id
    {
        return Err(Failure::Binding);
    }
    let rows: Vec<(Uuid, String, Uuid, i64, i64, Option<Uuid>, bool)> = sqlx::query_as(
        "SELECT wid, phase, cut_id, cut_epoch, epoch,
                owner_boot, first_write_at IS NOT NULL
         FROM control.authority
         WHERE wid IN ($1, $2)
         ORDER BY wid ASC",
    )
    .bind(binding.business_edge_wid)
    .bind(binding.business_app_wid)
    .fetch_all(&mut *tx)
    .await
    .map_err(map_sqlx_error)?;
    if rows.len() != 2 {
        return Err(Failure::Integrity);
    }
    for (_, phase, cut_id, cut_epoch, epoch, owner_boot, has_first_write) in rows {
        if phase != expected_phase || cut_id != binding.cut_id() || cut_epoch != binding.cut_epoch()
        {
            return Err(Failure::Integrity);
        }
        if require_unclaimed && (epoch != 0 || owner_boot.is_some() || has_first_write) {
            return Err(Failure::Integrity);
        }
    }
    if require_unclaimed {
        let any_lease: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM control.lease)")
            .fetch_one(&mut *tx)
            .await
            .map_err(map_sqlx_error)?;
        if any_lease {
            return Err(Failure::Integrity);
        }
    }
    tx.commit().await.map_err(map_sqlx_error)?;
    Ok(())
}

/// Atomically transitions BOTH business workspaces (`business_edge_wid` and
/// `business_app_wid`) from `IMPORTING` to `SHADOW` in one PostgreSQL
/// transaction using the `verify_control_role`-verified controller pool.
///
/// Protocol & crash-safety:
/// 1. Validates binding, dual sealed G/W proofs, physical DB identity,
///    journal phase (`BusinessSealed` / recovery `BusinessShadowPending` /
///    idempotent `BusinessShadow`), and invokes `verify_freeze_and_marker()`
///    synchronously before any DB write.
/// 2. Persists `BusinessShadowPending` into `HandoverStore` BEFORE committing
///    PostgreSQL so an ambiguous commit (`Failure::UnknownCommit`) or crash
///    never falsely advances and remains safely recoverable on retry.
/// 3. Locks both `control.authority` rows `FOR UPDATE` in ascending UUID order
///    and performs CAS `IMPORTING -> SHADOW`, then independently reads back
///    `SHADOW` in a fresh read-only transaction before committing `BusinessShadow`
///    in `HandoverStore`.
pub(crate) async fn transition_business_to_shadow<F>(
    store: &mut HandoverStore,
    req: &ShadowTransitionRequest<'_>,
    verify_freeze_and_marker: F,
) -> Result<(ShadowPhaseReceipt, HandoverSummary)>
where
    F: Fn() -> Result<FrozenReceipt>,
{
    if req.expected_version <= 0 || req.now_ms <= 0 {
        return Err(Failure::Invalid);
    }
    let current = store.summary(req.binding.workspace_key(), Some(req.binding.cut_id()))?;
    if current.state_version != req.expected_version {
        return Err(Failure::Conflict);
    }
    if !matches!(
        current.phase,
        HandoverPhase::BusinessSealed
            | HandoverPhase::BusinessShadowPending
            | HandoverPhase::BusinessShadow
    ) {
        return Err(Failure::Conflict);
    }

    let (business_seal_digest, db_identity) = validate_common_transition_evidence(
        &current,
        req.binding,
        req.target,
        req.sealed,
        req.frozen,
        req.shadow_reconciliation,
        req.now_ms,
    )?;

    // Live re-verification of signed `.frozen` and persistent Node fence marker.
    let fresh_frozen = verify_freeze_and_marker()?;
    if fresh_frozen != *req.frozen {
        return Err(Failure::Integrity);
    }

    let shadow_phase_digest = compute_shadow_phase_digest(
        req.binding,
        db_identity,
        req.sealed,
        &business_seal_digest,
        &fresh_frozen.receipt_digest,
    )?;

    if matches!(
        current.phase,
        HandoverPhase::BusinessShadowPending | HandoverPhase::BusinessShadow
    ) && current.shadow_phase_digest.as_deref() != Some(shadow_phase_digest.as_str())
    {
        return Err(Failure::Conflict);
    }

    // Persist monotonic journal intent BEFORE touching PostgreSQL.
    let working_version = if current.phase == HandoverPhase::BusinessSealed {
        let pending = store.record_business_shadow_pending(
            req.binding,
            &shadow_phase_digest,
            req.expected_version,
            req.now_ms,
        )?;
        pending.state_version
    } else {
        current.state_version
    };

    let mut tx = req.control_pool.begin().await.map_err(map_sqlx_error)?;
    sqlx::query(LOCK_TIMEOUT_SQL)
        .execute(&mut *tx)
        .await
        .map_err(map_sqlx_error)?;
    sqlx::query(STATEMENT_TIMEOUT_SQL)
        .execute(&mut *tx)
        .await
        .map_err(map_sqlx_error)?;
    sqlx::query(SYNC_COMMIT_SQL)
        .execute(&mut *tx)
        .await
        .map_err(map_sqlx_error)?;

    verify_dedicated_business_db_invariants(&mut *tx, req.binding, req.target, req.sealed).await?;
    let (edge_auth, app_auth) = lock_dual_authority(&mut *tx, req.binding).await?;
    let any_lease: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM control.lease)")
        .fetch_one(&mut *tx)
        .await
        .map_err(map_sqlx_error)?;
    if any_lease
        || !edge_auth.is_unclaimed_clean(req.binding)
        || !app_auth.is_unclaimed_clean(req.binding)
    {
        return Err(Failure::Conflict);
    }

    let already_in_shadow = match (edge_auth.phase.as_str(), app_auth.phase.as_str()) {
        ("IMPORTING", "IMPORTING") => {
            let (w1, w2) = if req.binding.business_edge_wid < req.binding.business_app_wid {
                (req.binding.business_edge_wid, req.binding.business_app_wid)
            } else {
                (req.binding.business_app_wid, req.binding.business_edge_wid)
            };
            let affected = sqlx::query(
                "UPDATE control.authority
                 SET phase = 'SHADOW'
                 WHERE wid IN ($1, $2)
                   AND phase = 'IMPORTING'
                   AND cut_id = $3
                   AND cut_epoch = $4
                   AND epoch = 0
                   AND owner_boot IS NULL
                   AND first_write_at IS NULL",
            )
            .bind(w1)
            .bind(w2)
            .bind(req.binding.cut_id())
            .bind(req.binding.cut_epoch())
            .execute(&mut *tx)
            .await
            .map_err(map_sqlx_error)?
            .rows_affected();
            if affected != 2 {
                return Err(Failure::Conflict);
            }
            tx.commit().await.map_err(map_commit_error)?;
            false
        }
        ("SHADOW", "SHADOW") => {
            tx.rollback().await.map_err(map_sqlx_error)?;
            true
        }
        _ => return Err(Failure::Conflict),
    };

    // Independent post-COMMIT read-only verification before advancing journal.
    readback_dual_phase(req.control_pool, req.binding, req.target, "SHADOW", true).await?;

    let summary = store.record_business_shadow_entered(
        req.binding,
        &shadow_phase_digest,
        working_version,
        req.now_ms,
    )?;

    Ok((
        ShadowPhaseReceipt {
            workspace_key: req.binding.workspace_key().to_owned(),
            generation: req.binding.generation().to_owned(),
            shadow_wid: req.binding.shadow_wid(),
            business_edge_wid: req.binding.business_edge_wid,
            business_app_wid: req.binding.business_app_wid,
            cut_id: req.binding.cut_id(),
            cut_epoch: req.binding.cut_epoch(),
            db_identity,
            public_batch_id: req.sealed.public_proof.batch,
            primary_batch_id: req.sealed.primary_proof.batch,
            business_seal_digest,
            frozen_receipt_digest: fresh_frozen.receipt_digest,
            shadow_phase_digest,
            already_in_shadow,
            transitioned_at_ms: req.now_ms,
        },
        summary,
    ))
}

/// Atomically transitions BOTH business workspaces (`business_edge_wid` and
/// `business_app_wid`) from `SHADOW` to `RUST_ACTIVE` in one PostgreSQL
/// transaction using the `verify_control_role`-verified controller pool.
///
/// Requires the exact same trusted seal/freeze/shadow evidence AND a passing
/// real `devices::HandoffReport` with zero dual-active external executors.
/// Never claims leases on behalf of G/W, never starts services, and never
/// publishes routing manifests.
pub(crate) async fn activate_business_rust_active<F>(
    store: &mut HandoverStore,
    req: &ActivateRustRequest<'_>,
    verify_freeze_and_marker: F,
) -> Result<(ActivePhaseReceipt, HandoverSummary)>
where
    F: Fn() -> Result<FrozenReceipt>,
{
    if req.expected_version <= 0 || req.now_ms <= 0 {
        return Err(Failure::Invalid);
    }
    let current = store.summary(req.binding.workspace_key(), Some(req.binding.cut_id()))?;
    if current.state_version != req.expected_version {
        return Err(Failure::Conflict);
    }
    if !matches!(
        current.phase,
        HandoverPhase::BusinessShadow
            | HandoverPhase::BusinessActivePending
            | HandoverPhase::SingleWriterAdmitted
    ) {
        return Err(Failure::Conflict);
    }

    let (business_seal_digest, db_identity) = validate_common_transition_evidence(
        &current,
        req.binding,
        req.target,
        req.sealed,
        req.frozen,
        req.shadow_reconciliation,
        req.now_ms,
    )?;

    let devices_report_digest = req.devices.digest();

    // Live re-verification of signed `.frozen` and persistent Node fence marker.
    let fresh_frozen = verify_freeze_and_marker()?;
    if fresh_frozen != *req.frozen {
        return Err(Failure::Integrity);
    }

    let expected_shadow_digest = compute_shadow_phase_digest(
        req.binding,
        db_identity,
        req.sealed,
        &business_seal_digest,
        &fresh_frozen.receipt_digest,
    )?;
    if current.shadow_phase_digest.as_deref() != Some(expected_shadow_digest.as_str()) {
        return Err(Failure::Conflict);
    }

    let active_phase_digest = compute_active_phase_digest(
        req.binding,
        db_identity,
        req.sealed,
        &business_seal_digest,
        &expected_shadow_digest,
        devices_report_digest,
    )?;

    if matches!(
        current.phase,
        HandoverPhase::BusinessActivePending | HandoverPhase::SingleWriterAdmitted
    ) && current.active_phase_digest.as_deref() != Some(active_phase_digest.as_str())
    {
        return Err(Failure::Conflict);
    }

    // Persist monotonic journal intent BEFORE touching PostgreSQL.
    let working_version = if current.phase == HandoverPhase::BusinessShadow {
        let pending = store.record_business_active_pending(
            req.binding,
            &active_phase_digest,
            req.expected_version,
            req.now_ms,
        )?;
        pending.state_version
    } else {
        current.state_version
    };

    let mut tx = req.control_pool.begin().await.map_err(map_sqlx_error)?;
    sqlx::query(LOCK_TIMEOUT_SQL)
        .execute(&mut *tx)
        .await
        .map_err(map_sqlx_error)?;
    sqlx::query(STATEMENT_TIMEOUT_SQL)
        .execute(&mut *tx)
        .await
        .map_err(map_sqlx_error)?;
    sqlx::query(SYNC_COMMIT_SQL)
        .execute(&mut *tx)
        .await
        .map_err(map_sqlx_error)?;

    verify_dedicated_business_db_invariants(&mut *tx, req.binding, req.target, req.sealed).await?;
    let (edge_auth, app_auth) = lock_dual_authority(&mut *tx, req.binding).await?;
    let any_lease: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM control.lease)")
        .fetch_one(&mut *tx)
        .await
        .map_err(map_sqlx_error)?;

    let (already_rust_active, require_unclaimed_readback, authority_epoch) =
        match (edge_auth.phase.as_str(), app_auth.phase.as_str()) {
            ("SHADOW", "SHADOW") => {
                if any_lease
                    || !edge_auth.is_unclaimed_clean(req.binding)
                    || !app_auth.is_unclaimed_clean(req.binding)
                {
                    return Err(Failure::Conflict);
                }
                let (w1, w2) = if req.binding.business_edge_wid < req.binding.business_app_wid {
                    (req.binding.business_edge_wid, req.binding.business_app_wid)
                } else {
                    (req.binding.business_app_wid, req.binding.business_edge_wid)
                };
                let affected = sqlx::query(
                    "UPDATE control.authority
                     SET phase = 'RUST_ACTIVE'
                     WHERE wid IN ($1, $2)
                       AND phase = 'SHADOW'
                       AND cut_id = $3
                       AND cut_epoch = $4
                       AND epoch = 0
                       AND owner_boot IS NULL
                           AND first_write_at IS NULL",
                )
                .bind(w1)
                .bind(w2)
                .bind(req.binding.cut_id())
                .bind(req.binding.cut_epoch())
                .execute(&mut *tx)
                .await
                .map_err(map_sqlx_error)?
                .rows_affected();
                if affected != 2 {
                    return Err(Failure::Conflict);
                }
                tx.commit().await.map_err(map_commit_error)?;
                (false, true, 0)
            }
            ("RUST_ACTIVE", "RUST_ACTIVE")
                if matches!(
                    current.phase,
                    HandoverPhase::BusinessActivePending | HandoverPhase::SingleWriterAdmitted
                ) && edge_auth.cut_id == req.binding.cut_id()
                    && edge_auth.cut_epoch == req.binding.cut_epoch()
                    && app_auth.cut_id == req.binding.cut_id()
                    && app_auth.cut_epoch == req.binding.cut_epoch() =>
            {
                let recorded_epoch = app_auth.epoch;
                tx.rollback().await.map_err(map_sqlx_error)?;
                (true, false, recorded_epoch)
            }
            _ => return Err(Failure::Conflict),
        };

    // Independent post-COMMIT read-only readback confirming both WIDs are RUST_ACTIVE.
    readback_dual_phase(
        req.control_pool,
        req.binding,
        req.target,
        "RUST_ACTIVE",
        require_unclaimed_readback,
    )
    .await?;

    let summary = store.record_business_active_entered(
        req.binding,
        authority_epoch,
        &active_phase_digest,
        working_version,
        req.now_ms,
    )?;

    Ok((
        ActivePhaseReceipt {
            workspace_key: req.binding.workspace_key().to_owned(),
            generation: req.binding.generation().to_owned(),
            shadow_wid: req.binding.shadow_wid(),
            business_edge_wid: req.binding.business_edge_wid,
            business_app_wid: req.binding.business_app_wid,
            cut_id: req.binding.cut_id(),
            cut_epoch: req.binding.cut_epoch(),
            db_identity,
            public_batch_id: req.sealed.public_proof.batch,
            primary_batch_id: req.sealed.primary_proof.batch,
            business_seal_digest,
            shadow_phase_digest: expected_shadow_digest,
            devices_report_digest: devices_report_digest.to_owned(),
            active_phase_digest,
            already_rust_active,
            transitioned_at_ms: req.now_ms,
        },
        summary,
    ))
}

#[derive(Clone, Debug)]
pub(super) struct LeaseReadbackRow {
    pub(super) wid: Uuid,
    pub(super) phase: String,
    pub(super) cut_id: Uuid,
    pub(super) cut_epoch: i64,
    pub(super) authority_epoch: i64,
    pub(super) owner_boot: Option<Uuid>,
    pub(super) lease_boot: Option<Uuid>,
    pub(super) lease_epoch: Option<i64>,
    pub(super) lease_until_ms: Option<i64>,
    pub(super) lease_active: bool,
}

pub(super) fn build_rust_lease_proof(
    binding: &HandoverBinding,
    rows: &[LeaseReadbackRow],
    total_authority_rows: i64,
    total_lease_rows: i64,
    active_lease_rows: i64,
    pg_now_ms: i64,
    caller_now_ms: i64,
) -> Result<RustLeaseProof> {
    binding.validate()?;
    if pg_now_ms <= 0 || caller_now_ms <= 0 {
        return Err(Failure::Invalid);
    }
    if (pg_now_ms - caller_now_ms).abs() > routing::MAX_CLOCK_SKEW_MS {
        return Err(Failure::Conflict);
    }
    if total_authority_rows != 2
        || total_lease_rows != 2
        || active_lease_rows != 2
        || rows.len() != 2
    {
        return Err(Failure::Conflict);
    }

    let edge = rows
        .iter()
        .find(|r| r.wid == binding.business_edge_wid)
        .ok_or(Failure::Binding)?;
    let app = rows
        .iter()
        .find(|r| r.wid == binding.business_app_wid)
        .ok_or(Failure::Binding)?;

    let validate_one = |row: &LeaseReadbackRow| -> Result<(Uuid, i64)> {
        if row.phase != "RUST_ACTIVE"
            || row.cut_id != binding.cut_id()
            || row.cut_epoch != binding.cut_epoch()
            || row.authority_epoch <= 0
            || !row.lease_active
        {
            return Err(Failure::Conflict);
        }
        let owner_boot = row.owner_boot.ok_or(Failure::Conflict)?;
        if owner_boot.is_nil()
            || row.lease_boot != Some(owner_boot)
            || row.lease_epoch != Some(row.authority_epoch)
        {
            return Err(Failure::Conflict);
        }
        let until_ms = row.lease_until_ms.ok_or(Failure::Conflict)?;
        let min_until = pg_now_ms
            .max(caller_now_ms)
            .saturating_add(routing::MIN_LEASE_REMAINING_MS);
        if until_ms <= pg_now_ms || until_ms < min_until {
            return Err(Failure::Conflict);
        }
        Ok((owner_boot, until_ms))
    };

    let (edge_owner_boot, edge_lease_until_ms) = validate_one(edge)?;
    let (app_owner_boot, app_lease_until_ms) = validate_one(app)?;

    Ok(RustLeaseProof {
        edge_wid: binding.business_edge_wid,
        app_wid: binding.business_app_wid,
        cut_id: binding.cut_id(),
        cut_epoch: binding.cut_epoch(),
        edge_phase: LeasePhase::RustActive,
        app_phase: LeasePhase::RustActive,
        edge_owner_boot,
        app_owner_boot,
        edge_lease_until_ms,
        app_lease_until_ms,
        unique_active_lease_verified: true,
        verified_at_ms: pg_now_ms,
    })
}

/// Independently reads back BOTH live `RUST_ACTIVE` leases (`business_edge_wid`
/// and `business_app_wid`) from the dedicated formal business PG database via
/// the `verify_control_role`-verified controller pool and produces a verified
/// `routing::RustLeaseProof`. Never claims, renews, or mutates any lease.
pub(crate) async fn read_dual_rust_lease_proof(
    control_pool: &PgPool,
    target: &finalize::TargetDatabase,
    binding: &HandoverBinding,
    now_ms: i64,
) -> Result<RustLeaseProof> {
    binding.validate()?;
    target.validate(&binding.shadow)?;
    if now_ms <= 0
        || target.app_wid != binding.business_app_wid
        || target.edge_wid != binding.business_edge_wid
        || target.shadow_database_oid.is_none()
        || target.shadow_database_oid == Some(target.database_oid)
    {
        return Err(Failure::Binding);
    }

    let mut tx = control_pool.begin().await.map_err(map_sqlx_error)?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .execute(&mut *tx)
        .await
        .map_err(map_sqlx_error)?;
    sqlx::query(LOCK_TIMEOUT_SQL)
        .execute(&mut *tx)
        .await
        .map_err(map_sqlx_error)?;
    sqlx::query(STATEMENT_TIMEOUT_SQL)
        .execute(&mut *tx)
        .await
        .map_err(map_sqlx_error)?;

    crate::import::commands::verify_control_role(&mut *tx)
        .await
        .map_err(finalize::map_import_error)?;

    let (db_name, identity) = fetch_db_identity(&mut *tx).await?;
    if db_name != target.database
        || db_name.starts_with("nex_forward_")
        || identity.database_oid != target.database_oid
        || identity.pg_system_id != target.pg_system_id
    {
        return Err(Failure::Binding);
    }

    if has_forward_pin(
        &mut *tx,
        binding.business_app_wid,
        binding.business_edge_wid,
    )
    .await?
    {
        return Err(Failure::Binding);
    }

    let workspaces: Vec<(Uuid, String, String)> =
        sqlx::query_as("SELECT wid, legacy_key, status FROM control.workspace ORDER BY wid ASC")
            .fetch_all(&mut *tx)
            .await
            .map_err(map_sqlx_error)?;
    if workspaces.len() != 2
        || !workspaces
            .iter()
            .any(|(w, k, s)| *w == binding.business_edge_wid && k == "edge" && s == "active")
        || !workspaces.iter().any(|(w, k, s)| {
            *w == binding.business_app_wid && k == binding.workspace_key() && s == "active"
        })
    {
        return Err(Failure::Binding);
    }

    let (total_authority_rows, total_lease_rows, active_lease_rows, pg_now_ms): (
        i64,
        i64,
        i64,
        i64,
    ) = sqlx::query_as(
        "SELECT
            (SELECT count(*) FROM control.authority),
            (SELECT count(*) FROM control.lease),
            (SELECT count(*) FROM control.lease WHERE lease_until > clock_timestamp()),
            floor(extract(epoch FROM clock_timestamp()) * 1000)::bigint",
    )
    .fetch_one(&mut *tx)
    .await
    .map_err(map_sqlx_error)?;

    #[allow(clippy::type_complexity)]
    let raw_rows: Vec<(
        Uuid,
        String,
        Uuid,
        i64,
        i64,
        Option<Uuid>,
        Option<Uuid>,
        Option<i64>,
        Option<i64>,
        bool,
    )> = sqlx::query_as(
        "SELECT a.wid, a.phase, a.cut_id, a.cut_epoch, a.epoch, a.owner_boot,
                l.boot, l.epoch,
                floor(extract(epoch FROM l.lease_until) * 1000)::bigint,
                coalesce(l.lease_until > clock_timestamp(), false)
         FROM control.authority a
         LEFT JOIN control.lease l ON l.wid = a.wid
         WHERE a.wid IN ($1, $2)
         ORDER BY a.wid ASC",
    )
    .bind(binding.business_edge_wid)
    .bind(binding.business_app_wid)
    .fetch_all(&mut *tx)
    .await
    .map_err(map_sqlx_error)?;

    tx.commit().await.map_err(map_sqlx_error)?;

    let rows: Vec<LeaseReadbackRow> = raw_rows
        .into_iter()
        .map(
            |(
                wid,
                phase,
                cut_id,
                cut_epoch,
                authority_epoch,
                owner_boot,
                lease_boot,
                lease_epoch,
                lease_until_ms,
                lease_active,
            )| LeaseReadbackRow {
                wid,
                phase,
                cut_id,
                cut_epoch,
                authority_epoch,
                owner_boot,
                lease_boot,
                lease_epoch,
                lease_until_ms,
                lease_active,
            },
        )
        .collect();

    build_rust_lease_proof(
        binding,
        &rows,
        total_authority_rows,
        total_lease_rows,
        active_lease_rows,
        pg_now_ms,
        now_ms,
    )
}
