//! Operator-only, one step per invocation. Never starts G/W or publishes routes.
mod business;
use super::{
    Selection, private,
    sync::{directory, open_key},
};
use crate::{
    forward::{
        baseline,
        finalize::{self, FrozenEvidence, SourceScope},
        handover::{self, HandoverBinding, HandoverPhase, HandoverStore},
        peer::Peers,
        progress::{ProgressStore, SyncStatus},
        routing,
        schedule::{Clock, SystemClock},
        shadow, snapshot,
        wire::{Failure, Result},
    },
    import::Secrets,
    switch::files,
};
use serde::Deserialize;
use std::{
    fs::File,
    io::Read,
    path::{Path, PathBuf},
};

#[derive(Deserialize)]
#[serde(transparent)]
struct Request(#[serde(deserialize_with = "files::named")] Cut);

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Cut {
    version: u8,
    #[serde(default)]
    primary: bool,
    data: PathBuf,
    state: PathBuf,
    handoff_dir: PathBuf,
    stage_root: PathBuf,
    stickers: Option<PathBuf>,
    route: Option<business::Route>,
    #[serde(deserialize_with = "files::named")]
    binding: HandoverBinding,
    #[serde(deserialize_with = "files::named")]
    peers: Peers,
    #[serde(deserialize_with = "files::named")]
    target: finalize::TargetDatabase,
    #[serde(deserialize_with = "files::named")]
    keys: finalize::KeyMaterial,
}

fn verify_marker(workspace: &Path, binding: &HandoverBinding) -> Result<()> {
    let path = workspace.join(".nex-handoff-fence");
    private(&path, false).map_err(|_| Failure::Permission)?;
    let expected = format!(
        "nex-fence-v1 {} {} {} {} {}\n",
        binding.workspace_key(),
        binding.generation(),
        binding.shadow_wid(),
        binding.cut_id(),
        binding.cut_epoch()
    );
    let mut raw = Vec::new();
    File::open(path)
        .map_err(|_| Failure::Permission)?
        .take(513)
        .read_to_end(&mut raw)
        .map_err(|_| Failure::Storage)?;
    if raw != expected.as_bytes() {
        return Err(Failure::Binding);
    }
    Ok(())
}

pub(super) fn run(action: &str, path: &Path) -> Result<()> {
    if !cfg!(unix) {
        return Err(Failure::Permission);
    }
    directory(path.parent().ok_or(Failure::Invalid)?)?;
    private(path, false).map_err(|_| Failure::Permission)?;
    let Request(c) = files::json(path).map_err(|_| Failure::Invalid)?;
    let b = &c.binding;
    b.validate()?;
    c.target.validate(&b.shadow)?;
    if c.version != 1
        || c.target.database != format!("nexbot_{}", b.cut_id().simple())
        || c.target.edge_wid != b.business_edge_wid
        || c.target.app_wid != b.business_app_wid
        || c.target.shadow_database_oid != Some(c.peers.database_oid)
    {
        return Err(Failure::Binding);
    }
    if matches!(
        action,
        "prepare-cut" | "request-freeze" | "activate-business"
    ) {
        c.route.as_ref().ok_or(Failure::Invalid)?.validate()?;
    }
    directory(&c.data)?;
    for d in [&c.state, &c.handoff_dir, &c.stage_root] {
        directory(d)?;
        if d.starts_with(&c.data) || c.data.starts_with(d) {
            return Err(Failure::Permission);
        }
    }
    let lock = File::open(&c.state).map_err(|_| Failure::Permission)?;
    lock.try_lock().map_err(|_| Failure::Busy)?;
    let scope = if c.primary {
        private(&c.data.join(".nex-root-host-pin"), false).map_err(|_| Failure::Permission)?;
        SourceScope::Root
    } else {
        SourceScope::SubAccount
    };
    let staged_images = c
        .stage_root
        .join(b.cut_id().to_string())
        .join("primary/feishu-stickers");
    let stickers = if !matches!(
        action,
        "prepare-cut" | "request-freeze" | "seal-source" | "stage-import"
    ) {
        match staged_images.symlink_metadata() {
            Ok(_) => Some(staged_images.as_path()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(_) => return Err(Failure::Permission),
        }
    } else {
        c.stickers.as_deref()
    };
    super::configure_projection(stickers)?;
    let selection = Selection {
        version: 1,
        data: c.data.clone(),
        primary: c.primary,
        workspace_key: b.workspace_key().into(),
        generation: b.generation().into(),
        destination: None,
    };
    let workspace = selection
        .workspace()
        .map_err(baseline::map_snapshot_error)?;
    let live = snapshot::with_snapshot(&workspace, b.workspace_key(), |core, runtime, cp| {
        selection.verify(core, runtime, cp)?;
        Ok(cp.clone())
    })
    .map_err(baseline::map_snapshot_error)?;
    let progress_path = c.state.join("progress.db");
    private(&progress_path, false).map_err(|_| Failure::Permission)?;
    let progress = ProgressStore::open(&progress_path).map_err(|_| Failure::Storage)?;
    let local = progress
        .summary(b.workspace_key(), None)
        .map_err(|_| Failure::Conflict)?;
    if local.status != SyncStatus::Ready
        || local.needs_rebuild
        || local.in_flight_batch.is_some()
        || !local.baseline_confirmed
        || local.generation != b.generation()
        || local.target_wid != b.shadow_wid()
    {
        return Err(Failure::Conflict);
    }
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|_| Failure::Storage)?;
    let mut journal = HandoverStore::open(&c.state.join("handover.db"))?;
    let now = || SystemClock.now_ms();
    if matches!(action, "prepare-cut" | "request-freeze") {
        rt.block_on(finalize::precheck_target(&c.target, &b.shadow))?;
        let current = rt.block_on(async {
            let pools = c.peers.connect().await?;
            let result = shadow::read(&pools.shadow, &b.shadow).await;
            pools.close().await;
            result
        })?;
        if current.batch.checkpoint != live
            || Some(&current.proof.batch_id) != local.last_confirmed_batch_id.as_ref()
        {
            return Err(Failure::Conflict);
        }
        if action == "request-freeze" {
            let tmp = files::Temporary::dir(&c.state).map_err(|_| Failure::Storage)?;
            let copy = tmp.path().join("source");
            let captured = snapshot::capture_checked(
                &workspace,
                &copy,
                b.workspace_key(),
                |core, runtime, cp| selection.verify(core, runtime, cp),
            )
            .map_err(baseline::map_snapshot_error)?;
            if captured != live {
                return Err(Failure::Busy);
            }
            finalize::preflight_copy(
                &copy,
                scope,
                b.workspace_key(),
                &c.keys,
                c.stickers.as_deref(),
            )?;
        }
        if action == "prepare-cut" {
            journal.prepare_cut(b, now())?;
        } else {
            let row = journal.summary(b.workspace_key(), Some(b.cut_id()))?;
            if row.business_edge_wid != b.business_edge_wid
                || row.business_app_wid != b.business_app_wid
                || row.shadow_wid != b.shadow_wid()
                || row.generation != b.generation()
                || row.cut_epoch != b.cut_epoch()
            {
                return Err(Failure::Binding);
            }
            handover::request_freeze(&mut journal, &c.handoff_dir, b, row.state_version, now())?;
        }
        return Ok(());
    }
    verify_marker(&workspace, b)?;
    let proofs = routing::verify_handoff_proofs(&c.handoff_dir, &b.shadow)?;
    let frozen = handover::read_and_verify_frozen(&c.handoff_dir, &b.shadow)?;
    if frozen.checkpoint != live
        || proofs.frozen.checkpoint != live
        || proofs.frozen_sha256 != frozen.receipt_digest
    {
        return Err(Failure::Conflict);
    }
    let mut row = journal.summary(b.workspace_key(), Some(b.cut_id()))?;
    if row.phase == HandoverPhase::FreezeRequested {
        let (_, next) =
            handover::receive_frozen(&mut journal, &c.handoff_dir, b, row.state_version, now())?;
        row = next;
    }
    let permitted = match action {
        "enter-business-shadow" => matches!(
            row.phase,
            HandoverPhase::BusinessSealed
                | HandoverPhase::BusinessShadowPending
                | HandoverPhase::BusinessShadow
        ),
        "check-devices" => row.phase == HandoverPhase::BusinessShadow,
        "activate-business" => matches!(
            row.phase,
            HandoverPhase::BusinessShadow | HandoverPhase::BusinessActivePending
        ),
        "verify-leases" | "stage-route" | "publish-route" => {
            row.phase == HandoverPhase::SingleWriterAdmitted
        }
        _ => {
            matches!(
                row.phase,
                HandoverPhase::FrozenVerified | HandoverPhase::ShadowReconciled
            ) || (row.phase == HandoverPhase::BusinessSealed && action == "verify-import")
        }
    };
    if !permitted || row.frozen_checkpoint != Some(frozen.checkpoint_summary()) {
        return Err(Failure::Conflict);
    }
    let snapshots = c.state.join("frozen");
    files::directory(&snapshots).map_err(|_| Failure::Permission)?;
    directory(&snapshots)?;
    let dir = snapshots.join(b.cut_id().to_string());
    if action == "seal-source"
        && !files::armed(&dir.join("manifest.json")).map_err(|_| Failure::Storage)?
    {
        handover::capture_frozen_source_snapshot(
            &workspace,
            &dir,
            &frozen,
            |core, runtime, cp| {
                selection
                    .verify(core, runtime, cp)
                    .map_err(baseline::map_snapshot_error)
            },
        )?;
    }
    let secrets = Secrets::load(&c.data, (!c.primary).then_some(b.workspace_key()))
        .map_err(|_| Failure::Permission)?;
    let key = open_key(
        &c.state
            .join("keys")
            .join(format!("{}.shadow", b.workspace_key())),
    )?;
    let verified = baseline::recover_for_scope(
        &dir,
        b.shadow.clone(),
        &secrets,
        crate::forward::progress::BatchKind::Baseline,
        None,
        &live,
        None,
        scope,
        |_, _, _| verify_marker(&workspace, b),
    )?;
    let digest = verified.plan_digest().to_owned();
    let evidence = FrozenEvidence {
        binding: b.shadow.clone(),
        checkpoint: live,
        frozen_at_ms: verified.manifest().captured_at_ms,
        frozen_receipt_sha256: frozen.receipt_digest.clone(),
    };
    verified.close()?;
    let (mut reconciliation, reconciled) = rt.block_on(async {
        let pools = c.peers.connect().await?;
        let result = handover::reconcile_frozen_with_shadow(
            &mut journal,
            &progress,
            &pools.shadow,
            &dir,
            &secrets,
            &key,
            b,
            row.state_version,
            now(),
        )
        .await;
        pools.close().await;
        result
    })?;
    reconciliation.expected_plan_digest = Some(digest);
    let verify_fence = || {
        verify_marker(&workspace, b)?;
        if routing::verify_handoff_proofs(&c.handoff_dir, &b.shadow)? != proofs {
            return Err(Failure::Conflict);
        }
        handover::read_and_verify_frozen(&c.handoff_dir, &b.shadow)
    };
    if verify_fence()? != frozen {
        return Err(Failure::Conflict);
    }
    let proof_path = c.state.join(format!("{}.sealed.json", b.cut_id()));
    match action {
        "seal-source" => Ok(()),
        "stage-import" => finalize::stage_workspace(&finalize::StageRequest {
            source_scope: scope,
            snapshot_dir: &dir,
            stage_root: &c.stage_root,
            frozen: &evidence,
            shadow: &reconciliation,
            target: &c.target,
            keys: &c.keys,
            feishu_stickers_dir: c.stickers.as_deref(),
        })
        .map(drop),
        "import-frozen" => rt
            .block_on(finalize::materialize(&finalize::MaterializeRequest {
                source_scope: scope,
                stage_root: &c.stage_root,
                frozen: &evidence,
                shadow: &reconciliation,
                target: &c.target,
                keys: &c.keys,
            }))
            .map(drop),
        "verify-import" => {
            let sealed = rt.block_on(handover::verify_business_seal(
                &mut journal,
                &finalize::VerifySealedRequest {
                    source_scope: scope,
                    stage_root: &c.stage_root,
                    frozen: &evidence,
                    shadow: &reconciliation,
                    target: &c.target,
                    keys: &c.keys,
                },
                b,
                reconciled.state_version,
                now(),
            ))?;
            if files::armed(&proof_path).map_err(|_| Failure::Permission)? {
                let prior: finalize::MaterializedEvidence =
                    files::json(&proof_path).map_err(|_| Failure::Integrity)?;
                if prior != sealed {
                    return Err(Failure::Conflict);
                }
                return Ok(());
            }
            files::save(&proof_path, &sealed).map_err(|_| Failure::Storage)
        }
        "enter-business-shadow"
        | "check-devices"
        | "activate-business"
        | "verify-leases"
        | "stage-route"
        | "publish-route" => rt.block_on(async {
            private(&proof_path, false).map_err(|_| Failure::Permission)?;
            let sealed: finalize::MaterializedEvidence =
                files::json(&proof_path).map_err(|_| Failure::Integrity)?;
            if sealed.source_scope != scope {
                return Err(Failure::Binding);
            }
            handover::validate_common_transition_evidence(
                &reconciled,
                b,
                &c.target,
                &sealed,
                &frozen,
                &reconciliation,
                now(),
            )?;
            let pool = finalize::open_controller(&c.target, &b.shadow).await?;
            let business = business::Business {
                config: &c,
                pool: &pool,
                row: &reconciled,
                sealed: &sealed,
                frozen: &frozen,
                evidence: &evidence,
                reconciliation: &reconciliation,
                workspace: &workspace,
                snapshot: &dir,
            };
            let result = match action {
                "check-devices" => business.readiness().await.map(drop),
                "activate-business" => business.activate(&mut journal, verify_fence).await,
                "stage-route" | "publish-route" => business.route(action, &secrets, &key).await,
                "enter-business-shadow" => handover::transition_business_to_shadow(
                    &mut journal,
                    &handover::ShadowTransitionRequest {
                        control_pool: &pool,
                        target: &c.target,
                        binding: b,
                        sealed: &sealed,
                        frozen: &frozen,
                        shadow_reconciliation: &reconciliation,
                        expected_version: reconciled.state_version,
                        now_ms: now(),
                    },
                    verify_fence,
                )
                .await
                .map(drop),
                "verify-leases" => handover::read_dual_rust_lease_proof(&pool, &c.target, b, now())
                    .await
                    .map(drop),
                _ => Err(Failure::Invalid),
            };
            pool.close().await;
            result
        }),
        _ => Err(Failure::Invalid),
    }
}
