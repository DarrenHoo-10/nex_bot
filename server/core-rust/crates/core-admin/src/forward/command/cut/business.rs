use super::*;
use crate::forward::{compare, devices, handover::DeviceAdmission};
use sqlx::PgPool;

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(super) struct Route {
    route_dir: PathBuf,
    relay_dir: PathBuf,
    approval_dir: Option<PathBuf>,
    edge_public_port: u16,
    email_hint_sha256: String,
}

impl Route {
    pub(super) fn validate(&self) -> Result<()> {
        directory(&self.route_dir)?;
        directory(&self.relay_dir)?;
        private(&self.relay_dir.join("account.sha256"), false).map_err(|_| Failure::Permission)?;
        let existing = routing::load_relay_collisions(Some(&self.relay_dir), &Default::default())?;
        if !routing::is_allowed_migrated_edge_port(self.edge_public_port)
            || !crate::forward::progress::valid_hex(&self.email_hint_sha256, 64)
            || existing.canary_email_sha256.as_ref() == Some(&self.email_hint_sha256)
            || existing
                .signup_email_sha256s
                .contains(&self.email_hint_sha256)
        {
            return Err(Failure::Conflict);
        }
        Ok(())
    }
}

pub(super) struct Business<'a> {
    pub config: &'a Cut,
    pub pool: &'a PgPool,
    pub row: &'a handover::HandoverSummary,
    pub sealed: &'a finalize::MaterializedEvidence,
    pub frozen: &'a handover::FrozenReceipt,
    pub evidence: &'a FrozenEvidence,
    pub reconciliation: &'a finalize::ShadowReconciliation,
    pub workspace: &'a Path,
    pub snapshot: &'a Path,
}

impl Business<'_> {
    fn report_path(&self) -> PathBuf {
        self.config
            .state
            .join(format!("{}.devices.json", self.config.binding.cut_id()))
    }

    fn recover(&self) -> Result<DeviceAdmission> {
        private(&self.report_path(), false).map_err(|_| Failure::Permission)?;
        DeviceAdmission::recover(
            &self.report_path(),
            &self.config.binding,
            self.row,
            self.sealed,
        )
    }

    pub(super) async fn readiness(&self) -> Result<devices::HandoffReport> {
        let c = self.config;
        let b = &c.binding;
        let proofs = routing::verify_handoff_proofs(&c.handoff_dir, &b.shadow)?;
        let marker = routing::verify_live_fence_marker(self.workspace, b)?;
        // Node signs .frozen only after the device server has closed, both DBs
        // have closed, and their final watermarks have been read back.
        let checked_at = SystemClock.now_ms();
        let socket = devices::SocketDrainProof::new(
            b,
            self.evidence,
            checked_at,
            snapshot::sha256_bytes(
                format!("nex-socket-drain-v1:{marker}:{}", proofs.frozen_sha256).as_bytes(),
            ),
        )?;
        let evidence = devices::DrainEvidence::from_verified_handoff(
            &proofs,
            self.evidence,
            b,
            Some(&socket),
            devices::ExternalExclusivity::from_verified_durable_fence(),
        )?;
        let seal = handover::build_business_seal_receipt(
            b,
            &c.target,
            self.sealed,
            self.frozen.checkpoint_summary(),
            checked_at,
        )?;
        if self.row.business_seal_digest.as_ref() != Some(&seal.seal_receipt_digest) {
            return Err(Failure::Integrity);
        }
        let req = devices::ShadowReadinessRequest {
            binding: b.clone(),
            frozen: self.evidence.clone(),
            seal,
            gateway_batch: self.sealed.public_proof.batch,
            gateway_source_hash: self.sealed.public_proof.source_hash.clone(),
            workspace_prepared_hash: self
                .sealed
                .primary_proof
                .prepared_hash
                .clone()
                .ok_or(Failure::Integrity)?,
            target_db: devices::BusinessDbPin::from_target_database(&c.target)?,
            issuer: core_domain::site::config::ISSUER.to_owned(),
            evidence,
        };
        let reader = Peers::business_reader(&c.target, self.pool).await?;
        let result = async {
            let db = devices::open_frozen_core_db(&self.snapshot.join("core.db"))?;
            devices::require_shadow_readiness(db, self.pool, Some(&reader), &req).await
        }
        .await;
        reader.close().await;
        result
    }

    pub(super) async fn activate(
        &self,
        journal: &mut HandoverStore,
        verify: impl Fn() -> Result<handover::FrozenReceipt>,
    ) -> Result<()> {
        let c = self.config;
        let devices = if self.row.phase == HandoverPhase::BusinessShadow {
            let report = self.readiness().await?;
            let admission = DeviceAdmission::checked(&report)?;
            let path = self.report_path();
            if files::armed(&path).map_err(|_| Failure::Permission)? {
                if files::hash(&path).map_err(|_| Failure::Integrity)? != admission.digest() {
                    return Err(Failure::Conflict);
                }
            } else {
                files::save(&path, &report).map_err(|_| Failure::Storage)?;
            }
            admission
        } else {
            self.recover()?
        };
        handover::activate_business_rust_active(
            journal,
            &handover::ActivateRustRequest {
                control_pool: self.pool,
                target: &c.target,
                binding: &c.binding,
                sealed: self.sealed,
                frozen: self.frozen,
                shadow_reconciliation: self.reconciliation,
                devices: &devices,
                expected_version: self.row.state_version,
                now_ms: SystemClock.now_ms(),
            },
            verify,
        )
        .await
        .map(drop)
    }

    pub(super) async fn route(
        &self,
        action: &str,
        secrets: &Secrets,
        key: &[u8; 32],
    ) -> Result<()> {
        let c = self.config;
        let b = &c.binding;
        let route = c.route.as_ref().ok_or(Failure::Invalid)?;
        route.validate()?;
        let devices = self.recover()?;
        let pools = c.peers.connect().await?;
        let view = shadow::read(&pools.shadow, &b.shadow).await;
        pools.close().await;
        let view = view?;
        let comparison = compare::compare_views(
            self.snapshot,
            &b.shadow,
            &self.frozen.checkpoint,
            &view,
            secrets,
            key,
        )?;
        let hints = routing::RoutingHints {
            email_hint_sha256: route.email_hint_sha256.clone(),
            phone_hint_sha256: None,
        };
        let inputs = routing::OfflineEvidenceBundle {
            binding: b,
            live_data_dir: &c.data,
            live_workspace_dir: self.workspace,
            handoff_dir: &c.handoff_dir,
            snapshot_dir: self.snapshot,
            route_dir: &route.route_dir,
            canary_relay_dir: Some(&route.relay_dir),
            handover_summary: self.row,
            sealed: self.sealed,
            shadow_view: &view,
            shadow_database_oid: c.peers.database_oid,
            shadow_database_name: &c.peers.database,
            devices: &devices,
            compare_report: &comparison,
            target: &c.target,
            edge_public_port: route.edge_public_port,
            hints: &hints,
            extra_collisions: &Default::default(),
        };
        match action {
            "stage-route" => routing::coordinate_stage(self.pool, &inputs)
                .await
                .map(drop),
            "publish-route" => routing::coordinate_publish_active(
                self.pool,
                &inputs,
                route.approval_dir.as_deref().ok_or(Failure::Permission)?,
            )
            .await
            .map(drop),
            _ => Err(Failure::Invalid),
        }
    }
}
