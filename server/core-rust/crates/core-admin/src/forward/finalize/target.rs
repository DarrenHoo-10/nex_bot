//! Target PostgreSQL finalization driver (G/W one-shot materialization and
//! read-only sealed evidence readback).
//!
//! Strictly refuses non-Unix peer transport, shadow PG databases, reserved or
//! canary databases, leased/activated/already-sealed databases, and any
//! mismatch against `FrozenEvidence`, `ShadowReconciliation`, or `StageRecord`.

use super::{
    super::wire::{self, Binding, Failure},
    MaterializeRequest, MaterializedEvidence, TargetDatabase, VerifySealedRequest,
    map_import_error, stage,
};
use crate::import::commands::forward::{self as import_bridge, BridgeCluster, BridgeTarget};
use sqlx::PgPool;
use std::path::Path;

fn check_unix_peer_socket(socket_dir: &Path, port: u16) -> wire::Result<()> {
    if !cfg!(unix) || port == 0 {
        return Err(Failure::Permission);
    }
    super::super::baseline::validate_path_syntax(socket_dir)?;
    for ancestor in socket_dir.ancestors() {
        let meta = std::fs::symlink_metadata(ancestor).map_err(|_| Failure::Permission)?;
        if meta.file_type().is_symlink() {
            return Err(Failure::Permission);
        }
    }
    let dir_meta = std::fs::symlink_metadata(socket_dir).map_err(|_| Failure::Permission)?;
    if super::super::snapshot::is_reparse_or_symlink(&dir_meta) || !dir_meta.is_dir() {
        return Err(Failure::Permission);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::{FileTypeExt, MetadataExt};
        if dir_meta.mode() & 0o022 != 0 {
            return Err(Failure::Permission);
        }
        let sock_meta = std::fs::symlink_metadata(socket_dir.join(format!(".s.PGSQL.{port}")))
            .map_err(|_| Failure::Permission)?;
        if !sock_meta.file_type().is_socket() || dir_meta.uid() != sock_meta.uid() {
            return Err(Failure::Permission);
        }
    }
    Ok(())
}

fn build_bridge_target(target: &TargetDatabase, binding: &Binding) -> wire::Result<BridgeTarget> {
    if !binding.valid() || binding.cut_epoch <= 0 {
        return Err(Failure::Binding);
    }
    target.validate(binding)?;
    check_unix_peer_socket(&target.socket, target.port)?;
    Ok(BridgeTarget {
        cut_id: binding.cut_id,
        cut_epoch: binding.cut_epoch,
        edge_wid: target.edge_wid,
        app_wid: target.app_wid,
        shadow_wid: binding.target_wid,
        workspace_key: binding.workspace_key.clone(),
        pg_system_id: target.pg_system_id,
        database_oid: target.database_oid,
        shadow_database_oid: target.shadow_database_oid,
        cluster: BridgeCluster {
            socket: target.socket.clone(),
            port: target.port,
            database: target.database.clone(),
            role: target.controller_role.clone(),
        },
    })
}

pub(super) async fn precheck_target(
    target: &TargetDatabase,
    binding: &Binding,
) -> wire::Result<()> {
    let spec = build_bridge_target(target, binding)?;
    import_bridge::precheck_business_target(&spec)
        .await
        .map_err(map_import_error)
}

pub(super) async fn open_controller(
    target: &TargetDatabase,
    binding: &Binding,
) -> wire::Result<PgPool> {
    let spec = build_bridge_target(target, binding)?;
    import_bridge::open_business_controller(&spec)
        .await
        .map_err(map_import_error)
}

pub(super) async fn materialize(
    req: &MaterializeRequest<'_>,
) -> wire::Result<MaterializedEvidence> {
    let (record, bridge) = stage::load_verified_stage(
        req.stage_root,
        req.source_scope,
        req.frozen,
        req.shadow,
        req.target,
        req.keys,
    )?;
    check_unix_peer_socket(&req.target.socket, req.target.port)?;

    let (public_proof, primary_proof) = import_bridge::materialize_and_verify(&bridge)
        .await
        .map_err(map_import_error)?;
    verify_proof_bindings(&record, &public_proof, &primary_proof)?;

    Ok(MaterializedEvidence {
        source_scope: record.source_scope,
        cut_id: record.binding.cut_id,
        cut_epoch: record.binding.cut_epoch,
        edge_wid: record.edge_wid,
        app_wid: record.app_wid,
        shadow_wid: record.binding.target_wid,
        checkpoint: record.checkpoint,
        stage_digest: record.stage_digest,
        public_proof,
        primary_proof,
        activated: false,
    })
}

pub(super) async fn verify_sealed(
    req: &VerifySealedRequest<'_>,
) -> wire::Result<MaterializedEvidence> {
    let (record, bridge) = stage::load_verified_stage(
        req.stage_root,
        req.source_scope,
        req.frozen,
        req.shadow,
        req.target,
        req.keys,
    )?;
    check_unix_peer_socket(&req.target.socket, req.target.port)?;

    let (public_proof, primary_proof) = import_bridge::verify_sealed_only(&bridge)
        .await
        .map_err(map_import_error)?;
    verify_proof_bindings(&record, &public_proof, &primary_proof)?;

    Ok(MaterializedEvidence {
        source_scope: record.source_scope,
        cut_id: record.binding.cut_id,
        cut_epoch: record.binding.cut_epoch,
        edge_wid: record.edge_wid,
        app_wid: record.app_wid,
        shadow_wid: record.binding.target_wid,
        checkpoint: record.checkpoint,
        stage_digest: record.stage_digest,
        public_proof,
        primary_proof,
        activated: false,
    })
}

fn verify_proof_bindings(
    record: &stage::StageRecord,
    public_proof: &import_bridge::SealedScopeProof,
    primary_proof: &import_bridge::SealedScopeProof,
) -> wire::Result<()> {
    let ok = public_proof.sealed
        && primary_proof.sealed
        && public_proof.mismatches == 0
        && primary_proof.mismatches == 0
        && public_proof.ciphertext
        && primary_proof.ciphertext
        && public_proof.objects
        && primary_proof.objects
        && public_proof.projections
        && primary_proof.projections
        && public_proof.chains
        && primary_proof.chains
        && public_proof.tables == public_proof.verified_tables
        && primary_proof.tables == primary_proof.verified_tables
        && public_proof.cut_id == record.binding.cut_id
        && primary_proof.cut_id == record.binding.cut_id
        && public_proof.cut_epoch == record.binding.cut_epoch
        && primary_proof.cut_epoch == record.binding.cut_epoch
        && public_proof.wid == record.edge_wid
        && primary_proof.wid == record.app_wid
        && public_proof.snapshot == record.snapshot_manifest_sha256
        && primary_proof.snapshot == record.snapshot_manifest_sha256
        && public_proof.source_hash == record.public_source_hash
        && primary_proof.source_hash == record.primary_source_hash
        && public_proof.prepared_hash.is_none()
        && primary_proof.prepared_hash.is_some();
    if !ok {
        return Err(Failure::Integrity);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use uuid::Uuid;

    fn sample_binding() -> Binding {
        Binding {
            workspace_key: "a".repeat(64),
            generation: "b".repeat(32),
            target_wid: Uuid::new_v4(),
            cut_id: Uuid::new_v4(),
            cut_epoch: 1,
        }
    }

    fn sample_target(socket: PathBuf, binding: &Binding) -> TargetDatabase {
        TargetDatabase {
            socket,
            port: 55432,
            database: format!("nexbot_{}", binding.cut_id.simple()),
            database_oid: 20001,
            pg_system_id: 987_654_321,
            controller_role: "nex_controller".to_owned(),
            edge_wid: Uuid::new_v4(),
            app_wid: Uuid::new_v4(),
            shadow_database_oid: Some(10001),
            release: "c".repeat(64),
        }
    }

    #[test]
    fn build_bridge_target_rejects_zero_epoch_shadow_db_and_invalid_socket() {
        let binding = sample_binding();
        let dir = std::env::temp_dir()
            .canonicalize()
            .unwrap_or_else(|_| std::env::temp_dir());
        let mut zero_epoch = binding.clone();
        zero_epoch.cut_epoch = 0;
        let target = sample_target(dir.clone(), &binding);
        assert_eq!(
            build_bridge_target(&target, &zero_epoch).err(),
            Some(Failure::Binding)
        );

        let mut shadow_name = target.clone();
        shadow_name.database = format!("nex_forward_{}", binding.target_wid.simple());
        assert_eq!(
            build_bridge_target(&shadow_name, &binding).err(),
            Some(Failure::Binding)
        );

        let mut same_oid = target.clone();
        same_oid.shadow_database_oid = Some(same_oid.database_oid);
        assert_eq!(
            build_bridge_target(&same_oid, &binding).err(),
            Some(Failure::Binding)
        );

        let mut missing_sock = target;
        missing_sock.socket = dir.join(format!("missing-pg-sock-{}", Uuid::new_v4()));
        assert_eq!(
            build_bridge_target(&missing_sock, &binding).err(),
            Some(Failure::Permission)
        );
    }
}
