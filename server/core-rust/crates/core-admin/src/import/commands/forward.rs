//! Minimal safe bridge allowing `forward::finalize` (D2) to reuse the exact
//! first-cut `import::commands` machinery (`Registry::production`, `Prepared`,
//! `Plan::run_checked`, `Cut`, `Progress`, `approvals`, `receipts`, `stock`,
//! `verify_control_role`, and `preflight`) for a fresh single-account G/W
//! target PostgreSQL database without weakening any first-cut guard.

use super::{
    Action, Batch, CHUNK, Cut, Destination, ImportProof, Inputs, Layout, Prepared, Progress,
    Registry, Request,
    database::{self, Connector},
    mappings, preparation,
};
use crate::import::{Error, Plan, Result, Secrets, preflight, source, target};
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use std::path::{Path, PathBuf};
use uuid::Uuid;

#[derive(Clone)]
pub(crate) struct BridgeCluster {
    pub socket: PathBuf,
    pub port: u16,
    pub database: String,
    pub role: String,
}

#[derive(Clone)]
pub(crate) struct BridgeTarget {
    pub cut_id: Uuid,
    pub cut_epoch: i64,
    pub edge_wid: Uuid,
    pub app_wid: Uuid,
    pub shadow_wid: Uuid,
    pub workspace_key: String,
    pub pg_system_id: i64,
    pub database_oid: i64,
    pub shadow_database_oid: Option<i64>,
    pub cluster: BridgeCluster,
}

#[derive(Clone)]
pub(crate) struct BridgeCut {
    pub root: PathBuf,
    pub batch_root: PathBuf,
    pub cut_id: Uuid,
    pub cut_epoch: i64,
    pub edge_wid: Uuid,
    pub app_wid: Uuid,
    pub shadow_wid: Uuid,
    pub workspace_key: String,
    pub derived_key: bool,
    pub issuer: String,
    pub release: String,
    pub pg_system_id: i64,
    pub database_oid: i64,
    pub shadow_database_oid: Option<i64>,
    pub snapshot: String,
    pub public_source_hash: String,
    pub primary_source_hash: String,
    pub vault_root_key_path: PathBuf,
    pub edge_root_key_path: PathBuf,
    pub cluster: BridgeCluster,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SealedScopeProof {
    pub cut_id: Uuid,
    pub cut_epoch: i64,
    pub wid: Uuid,
    pub batch: Uuid,
    pub snapshot: String,
    pub source_hash: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prepared_hash: Option<String>,
    pub tables: u64,
    pub verified_tables: u64,
    pub sealed: bool,
    pub mismatches: u64,
    pub ciphertext: bool,
    pub objects: bool,
    pub projections: bool,
    pub chains: bool,
}

impl From<ImportProof> for SealedScopeProof {
    fn from(p: ImportProof) -> Self {
        Self {
            cut_id: p.cut_id,
            cut_epoch: p.cut_epoch,
            wid: p.wid,
            batch: p.batch,
            snapshot: p.snapshot,
            source_hash: p.source_hash,
            prepared_hash: p.prepared_hash,
            tables: p.tables,
            verified_tables: p.verified_tables,
            sealed: p.sealed,
            mismatches: p.mismatches,
            ciphertext: p.ciphertext,
            objects: p.objects,
            projections: p.projections,
            chains: p.chains,
        }
    }
}

/// Runs the full offline preflight blocker scan, catalog check, drained-channel
/// check, and device receipt summary check against a closed dual-DB snapshot.
pub(crate) fn run_offline_preflight(
    core: &Path,
    runtime: &Path,
    journal: Option<&Path>,
    secrets: &Secrets,
) -> Result<()> {
    preflight::verify_offline_blockers(core, runtime, journal, secrets)?;
    let registry = Registry::production()?;
    let db = source::Source::reader(core)?;
    registry.check_catalog(&db.0)?;
    preflight::channels::require_drained(&db.0)?;
    let _summary = preflight::receipt_summary(&db.0)?;
    Ok(())
}

/// Validates staged `public/edge-primary.sqlite` + `public/edge-routes.sqlite`
/// using the exact first-cut `mappings::check_directory` and file-pin checks.
pub(crate) fn validate_staged_public(cut: &BridgeCut) -> Result<()> {
    let (pub_req, pub_inputs) = Request::for_forward_finalize(Action::Public, cut)?;
    let _ = mappings::check_directory(&pub_inputs, pub_req.wid)?;
    let _ = Request::for_forward_finalize(Action::Primary, cut)?;
    Ok(())
}

/// Computes the combined first-cut source digest for a closed SQLite pair.
pub(crate) fn source_pair_digest(paths: &[PathBuf; 2]) -> Result<(String, [String; 2])> {
    super::contract::source_digest(paths)
}

fn reject_pg_env() -> Result<()> {
    if std::env::vars_os().any(|(k, _)| k.to_string_lossy().to_ascii_uppercase().starts_with("PG"))
    {
        return Err(Error::Invalid);
    }
    Ok(())
}

fn bridge_cluster(cluster: &BridgeCluster) -> super::contract::Cluster {
    super::contract::Cluster {
        socket: cluster.socket.clone(),
        port: cluster.port,
        database: cluster.database.clone(),
        role: cluster.role.clone(),
    }
}

fn target_check(spec: &BridgeTarget) -> database::BusinessTargetCheck<'_> {
    database::BusinessTargetCheck {
        database: &spec.cluster.database,
        database_oid: spec.database_oid,
        pg_system_id: spec.pg_system_id,
        controller_role: &spec.cluster.role,
        edge_wid: spec.edge_wid,
        app_wid: spec.app_wid,
        shadow_wid: spec.shadow_wid,
        shadow_database_oid: spec.shadow_database_oid,
        workspace_key: &spec.workspace_key,
        cut_id: spec.cut_id,
        cut_epoch: spec.cut_epoch,
    }
}

/// Opens and verifies a reusable controller `PgPool` for a compliant business
/// PostgreSQL database across post-provision stages (`IMPORTING`, `SHADOW`,
/// `RUST_ACTIVE`). Does not require `control.import_batch` to be empty.
pub(crate) async fn open_business_controller(spec: &BridgeTarget) -> Result<PgPool> {
    reject_pg_env()?;
    let registry = Registry::production()?;
    let cluster = bridge_cluster(&spec.cluster);
    let control = database::Peer
        .open(&cluster, &cluster.role, spec.database_oid)
        .await?;
    let verified = async {
        database::independent(&control, &registry).await?;
        let check = target_check(spec);
        database::verify_business_controller(&control, &check, false).await
    }
    .await;
    if let Err(err) = verified {
        control.close().await;
        return Err(err);
    }
    Ok(control)
}

/// Independent read-only pre-freeze preflight of a fresh, unactivated business
/// PostgreSQL target database, including both `import` roles (`edge_wid` and
/// `app_wid`) read-only permission and schema readiness checks.
pub(crate) async fn precheck_business_target(spec: &BridgeTarget) -> Result<()> {
    reject_pg_env()?;
    let registry = Registry::production()?;
    let _hooks = preparation::require(preparation::RELEASE)?;
    let cluster = bridge_cluster(&spec.cluster);
    let control = database::Peer
        .open(&cluster, &cluster.role, spec.database_oid)
        .await?;

    let result = async {
        database::independent(&control, &registry).await?;
        let check = target_check(spec);
        database::verify_business_controller(&control, &check, true).await?;

        for (action, wid) in [
            (Action::Public, spec.edge_wid),
            (Action::Primary, spec.app_wid),
        ] {
            let layout = registry.scope(action)?;
            let dst =
                Destination::open(&control, &cluster, spec.database_oid, wid, &database::Peer)
                    .await?;
            let checked = async {
                let local_session: bool = sqlx::query_scalar(
                    "SELECT inet_server_addr() IS NULL
                        AND session_user = current_user
                        AND NOT pg_is_in_recovery()",
                )
                .fetch_one(&dst.importer)
                .await?;
                if !local_session {
                    return Err(Error::Database);
                }
                dst.permissions(wid, layout).await
            }
            .await;
            dst.importer.close().await;
            checked?;
        }
        Ok(())
    }
    .await;

    control.close().await;
    result
}

/// Executes one-shot G (`edge_wid`) + W (`app_wid`) materialization against a
/// fresh, empty, non-shadow PostgreSQL database (or safely resumes W after
/// verifying an already-sealed G matching the exact same cut/mapping/receipt)
/// and immediately re-reads both sealed proofs from PostgreSQL and local receipts.
pub(crate) async fn materialize_and_verify(
    cut: &BridgeCut,
) -> Result<(SealedScopeProof, SealedScopeProof)> {
    reject_pg_env()?;
    let registry = Registry::production()?;
    let _hooks = preparation::require(preparation::RELEASE)?;

    let (pub_req, pub_inputs) = Request::for_forward_finalize(Action::Public, cut)?;
    let (pri_req, pri_inputs) = Request::for_forward_finalize(Action::Primary, cut)?;
    let _ = mappings::check_directory(&pub_inputs, cut.app_wid)?;

    let control = database::Peer
        .open(
            &pub_inputs.cluster,
            &pub_inputs.cluster.role,
            cut.database_oid,
        )
        .await?;

    let result = async {
        database::independent(&control, &registry).await?;

        // 1. Inspect G/W state: materialize & seal G, or verify an already-sealed
        //    G from an interrupted post-G / pre-W run before continuing solely to W.
        let pub_state = database::check_forward_finalize(
            &control,
            &pub_req,
            Action::Public,
            &pub_inputs.accounts,
            cut.shadow_wid,
            cut.shadow_database_oid,
            &cut.workspace_key,
            database::ForwardCheckMode::MaterializePublicOrResumeSealed,
        )
        .await?;
        let pub_layout = registry.scope(Action::Public)?;
        let public_proof = match pub_state {
            Batch::Sealed(pub_batch, pub_digest) => {
                verify_sealed_public_with_control(
                    &control,
                    &pub_req,
                    &pub_inputs,
                    pub_layout,
                    pub_batch,
                    &pub_digest,
                )
                .await?
            }
            pending => {
                let pub_dst = Destination::open(
                    &control,
                    &pub_inputs.cluster,
                    cut.database_oid,
                    cut.edge_wid,
                    &database::Peer,
                )
                .await?;
                let proof = async {
                    pub_dst.permissions(cut.edge_wid, pub_layout).await?;
                    check_source_ready(&pub_inputs, &registry)?;
                    pub_req.configure_feishu(Action::Public)?;
                    import_scope(
                        &pub_dst,
                        Action::Public,
                        &pub_req,
                        &pub_inputs,
                        pub_layout,
                        &registry,
                        None,
                        pending,
                        cut,
                    )
                    .await
                }
                .await;
                pub_dst.importer.close().await;
                proof?
            }
        };

        // 2. Materialize & seal W (app_wid). Requires G sealed + retired import_edge.
        let pri_state = database::check_forward_finalize(
            &control,
            &pri_req,
            Action::Primary,
            &pri_inputs.accounts,
            cut.shadow_wid,
            cut.shadow_database_oid,
            &cut.workspace_key,
            database::ForwardCheckMode::MaterializePrimary,
        )
        .await?;
        let pri_layout = registry.scope(Action::Primary)?;
        let pri_dst = Destination::open(
            &control,
            &pri_inputs.cluster,
            cut.database_oid,
            cut.app_wid,
            &database::Peer,
        )
        .await?;
        let primary_proof = async {
            pri_dst.permissions(cut.app_wid, pri_layout).await?;
            check_source_ready(&pri_inputs, &registry)?;
            pri_req.configure_feishu(Action::Primary)?;
            import_scope(
                &pri_dst,
                Action::Primary,
                &pri_req,
                &pri_inputs,
                pri_layout,
                &registry,
                preparation::RELEASE,
                pri_state,
                cut,
            )
            .await
        }
        .await;
        pri_dst.importer.close().await;
        let primary_proof = primary_proof?;

        // 3. Independently re-read both sealed proofs under the read-only controller.
        let (reread_public, reread_primary) = verify_sealed_with_control(
            &control,
            &pub_req,
            &pub_inputs,
            &pri_req,
            &pri_inputs,
            &registry,
            cut,
        )
        .await?;
        if reread_public != public_proof || reread_primary != primary_proof {
            return Err(Error::Integrity);
        }
        Ok((reread_public, reread_primary))
    }
    .await;

    control.close().await;
    result
}

/// Read-only verification and readback of sealed G + W evidence from an
/// already-materialized target PostgreSQL database and local HMAC receipts.
/// Never opens an importer login or mutates PostgreSQL.
pub(crate) async fn verify_sealed_only(
    cut: &BridgeCut,
) -> Result<(SealedScopeProof, SealedScopeProof)> {
    reject_pg_env()?;
    let registry = Registry::production()?;
    let (pub_req, pub_inputs) = Request::for_forward_finalize(Action::Public, cut)?;
    let (pri_req, pri_inputs) = Request::for_forward_finalize(Action::Primary, cut)?;
    let _ = mappings::check_directory(&pub_inputs, cut.app_wid)?;

    let control = database::Peer
        .open(
            &pub_inputs.cluster,
            &pub_inputs.cluster.role,
            cut.database_oid,
        )
        .await?;
    let result = verify_sealed_with_control(
        &control,
        &pub_req,
        &pub_inputs,
        &pri_req,
        &pri_inputs,
        &registry,
        cut,
    )
    .await;
    control.close().await;
    result
}

fn check_source_ready(inputs: &Inputs, registry: &Registry) -> Result<()> {
    let db = source::Source::reader(&inputs.paths[0])?;
    registry.check_catalog(&db.0)?;
    inputs.check_feishu(&db.0)?;
    preflight::channels::require_drained(&db.0)?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn import_scope(
    dst: &Destination,
    action: Action,
    req: &Request,
    inputs: &Inputs,
    layout: &Layout,
    registry: &Registry,
    hooks: Option<preparation::Hooks>,
    initial_state: Batch,
    cut: &BridgeCut,
) -> Result<SealedScopeProof> {
    if matches!(initial_state, Batch::Sealed(..)) {
        return Err(Error::AlreadySealed);
    }
    let wid = req.target(action);
    let version = req.mapping(action)?;
    let plan = Plan {
        wid,
        version: &version,
        chunk_size: CHUNK,
        secrets: Some(&inputs.secrets),
        seal: true,
    };
    let mut progress = Progress::new(req, action, layout, inputs)?;
    let prepared = Prepared::open(req, action, inputs, hooks)?;
    if action == Action::Primary {
        registry.check_names(&prepared.paths[0])?;
    }
    if matches!(&initial_state, Batch::Loading(_, digest) if *digest != prepared.hash) {
        return Err(Error::BatchConflict);
    }
    let files = layout.files(&prepared.paths);
    let cut_ctx = Cut {
        prepared: &prepared,
        progress: &mut progress,
        control: &dst.control,
    };
    let report = plan
        .run_checked(&dst.importer, &files, 300, Some(cut_ctx), |_| true)
        .await?;
    if !report.sealed
        || progress.saved != Some(report.batch)
        || matches!(initial_state, Batch::Loading(id, _) if id != report.batch)
    {
        return Err(Error::Integrity);
    }
    let readback_mode = if action == Action::Public {
        database::ForwardCheckMode::ReadSealedPublic
    } else {
        database::ForwardCheckMode::ReadSealedBoth
    };
    let Batch::Sealed(batch, digest) = database::check_forward_finalize(
        &dst.control,
        req,
        action,
        &inputs.accounts,
        cut.shadow_wid,
        cut.shadow_database_oid,
        &cut.workspace_key,
        readback_mode,
    )
    .await?
    else {
        return Err(Error::Integrity);
    };
    if batch != report.batch {
        return Err(Error::Integrity);
    }
    if let Some(frozen) = &progress.stock {
        frozen.replay(&dst.control, req, action, batch).await?;
    }
    Ok(progress.proof(batch, &digest)?.into())
}

async fn verify_sealed_public_with_control(
    control: &PgPool,
    pub_req: &Request,
    pub_inputs: &Inputs,
    pub_layout: &Layout,
    pub_batch: Uuid,
    pub_digest: &str,
) -> Result<SealedScopeProof> {
    let expected_sessions = mappings::check_directory(pub_inputs, pub_req.wid)?;
    let expected_mapping = format!("{}:{CHUNK}", pub_req.mapping(Action::Public)?);
    let mut tx = control.begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .execute(&mut *tx)
        .await?;
    sqlx::query("SET LOCAL row_security=off")
        .execute(&mut *tx)
        .await?;
    let sealed_row_ok: bool = sqlx::query_scalar(
        "SELECT EXISTS(
            SELECT 1 FROM control.import_batch
            WHERE wid = $1 AND batch_id = $2 AND state = 'sealed'
              AND cut_id = $3 AND cut_epoch = $4
              AND encode(snapshot, 'hex') = $5 AND mapping = $6
        )",
    )
    .bind(pub_req.edge)
    .bind(pub_batch)
    .bind(pub_req.cut_id)
    .bind(pub_req.cut_epoch)
    .bind(pub_digest)
    .bind(&expected_mapping)
    .fetch_one(&mut *tx)
    .await?;
    if !sealed_row_ok {
        return Err(Error::Integrity);
    }
    target::verify_frozen_sessions(&mut tx, pub_req.edge, pub_req.wid, &[], expected_sessions)
        .await?;
    tx.commit().await?;

    let pub_progress = Progress::new(pub_req, Action::Public, pub_layout, pub_inputs)?;
    if let Some(frozen) = &pub_progress.stock {
        frozen
            .replay(control, pub_req, Action::Public, pub_batch)
            .await?;
    }
    let pub_proof: SealedScopeProof = pub_progress.proof(pub_batch, pub_digest)?.into();
    if !pub_proof.sealed
        || pub_proof.mismatches != 0
        || pub_proof.tables != pub_proof.verified_tables
        || pub_proof.wid != pub_req.edge
        || pub_proof.batch != pub_batch
        || pub_proof.source_hash != pub_digest
        || pub_proof.prepared_hash.is_some()
    {
        return Err(Error::Integrity);
    }
    Ok(pub_proof)
}

async fn verify_sealed_with_control(
    control: &PgPool,
    pub_req: &Request,
    pub_inputs: &Inputs,
    pri_req: &Request,
    pri_inputs: &Inputs,
    registry: &Registry,
    cut: &BridgeCut,
) -> Result<(SealedScopeProof, SealedScopeProof)> {
    database::independent(control, registry).await?;
    let Batch::Sealed(pub_batch, pub_digest) = database::check_forward_finalize(
        control,
        pub_req,
        Action::Public,
        &pub_inputs.accounts,
        cut.shadow_wid,
        cut.shadow_database_oid,
        &cut.workspace_key,
        database::ForwardCheckMode::ReadSealedBoth,
    )
    .await?
    else {
        return Err(Error::Integrity);
    };
    let Batch::Sealed(pri_batch, pri_digest) = database::check_forward_finalize(
        control,
        pri_req,
        Action::Primary,
        &pri_inputs.accounts,
        cut.shadow_wid,
        cut.shadow_database_oid,
        &cut.workspace_key,
        database::ForwardCheckMode::ReadSealedBoth,
    )
    .await?
    else {
        return Err(Error::Integrity);
    };

    let pub_layout = registry.scope(Action::Public)?;
    let pub_proof = verify_sealed_public_with_control(
        control,
        pub_req,
        pub_inputs,
        pub_layout,
        pub_batch,
        &pub_digest,
    )
    .await?;

    let pri_layout = registry.scope(Action::Primary)?;
    let pri_progress = Progress::new(pri_req, Action::Primary, pri_layout, pri_inputs)?;
    if let Some(frozen) = &pri_progress.stock {
        frozen
            .replay(control, pri_req, Action::Primary, pri_batch)
            .await?;
    }
    let pri_proof: SealedScopeProof = pri_progress.proof(pri_batch, &pri_digest)?.into();

    if !pub_proof.sealed || !pri_proof.sealed {
        return Err(Error::Integrity);
    }
    Ok((pub_proof, pri_proof))
}
