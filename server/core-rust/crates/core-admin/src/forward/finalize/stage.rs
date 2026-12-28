//! Offline source inspection and private first-cut staging builder.
//!
//! Converts a verified, frozen, shadow-reconciled private snapshot directory
//! into the exact `stage_root/<cut_id>/{primary,public}` directory layout
//! required by `import::commands` (`manifest.json`, `edge-primary.sqlite`,
//! `edge-routes.sqlite`, `inputs.json`, optional `forget-journal.json` and
//! `feishu-stickers/`) plus a cryptographically bound `finalize-stage.json`.

use super::{
    super::{
        Checkpoint, Source, baseline, progress,
        snapshot::{self, FORGET_JOURNAL_NAME, PinnedFile},
        wire::{self, Binding, Failure},
    },
    InspectRequest, KeyMaterial, SourceInspection, SourceScope, StageRequest, TargetDatabase,
    load_verified_secrets, map_import_error, scope,
};
use crate::{
    import::commands::forward::{self as import_bridge, BridgeCluster, BridgeCut},
    mapping::identity::directory::{Frozen as DirectoryFrozen, prepare_stopped_directory},
    switch::files,
};
use core_domain::{
    domains::{feishu::image_digest, identity::Key as RoutingKey},
    site::config::ISSUER,
};
use ring::digest::{Context, SHA256};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fmt::Write,
    fs::{self, File, OpenOptions},
    io::{self, Read, Write as IoWrite},
    path::{Path, PathBuf},
};
use uuid::Uuid;

pub(crate) const STAGE_RECORD_FILENAME: &str = "finalize-stage.json";
pub(crate) const STAGE_RECORD_VERSION: u32 = 1;
const STAGE_DIGEST_DOMAIN: &[u8] = b"nex.forward.finalize.stage.v1\0";
const MAX_STICKER_BYTES: u64 = 10 * 1024 * 1024;
const MAX_STAGE_RECORD_BYTES: u64 = 1024 * 1024;

#[derive(Deserialize)]
#[serde(transparent)]
struct NamedStageRecord(#[serde(deserialize_with = "files::named")] StageRecord);

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct StageRecord {
    pub version: u32,
    pub source_scope: SourceScope,
    pub binding: Binding,
    pub checkpoint: Checkpoint,
    pub frozen_at_ms: i64,
    pub frozen_receipt_sha256: String,
    pub shadow_batch_id: String,
    pub shadow_commit_receipt: String,
    pub shadow_projection_digest: String,
    pub edge_wid: Uuid,
    pub app_wid: Uuid,
    pub release: String,
    pub snapshot_manifest_sha256: String,
    pub primary_source_hash: String,
    pub public_source_hash: String,
    pub plan_digest: String,
    pub forget_journal_present: bool,
    pub stage_digest: String,
}

impl StageRecord {
    pub(crate) fn compute_digest(&self) -> wire::Result<String> {
        let mut ctx = Context::new(&SHA256);
        ctx.update(STAGE_DIGEST_DOMAIN);
        ctx.update(&self.version.to_be_bytes());
        hash_str(
            &mut ctx,
            match self.source_scope {
                SourceScope::SubAccount => "sub_account",
                SourceScope::Root => "root",
            },
        );
        hash_str(&mut ctx, &self.binding.workspace_key);
        hash_str(&mut ctx, &self.binding.generation);
        ctx.update(self.binding.target_wid.as_bytes());
        ctx.update(self.binding.cut_id.as_bytes());
        ctx.update(&self.binding.cut_epoch.to_be_bytes());
        hash_str(&mut ctx, &self.checkpoint.core.workspace_key);
        hash_str(&mut ctx, &self.checkpoint.core.generation);
        ctx.update(&self.checkpoint.core.schema_version.to_be_bytes());
        ctx.update(&self.checkpoint.core.seq.to_be_bytes());
        ctx.update(&self.checkpoint.runtime.schema_version.to_be_bytes());
        ctx.update(&self.checkpoint.runtime.seq.to_be_bytes());
        ctx.update(&self.frozen_at_ms.to_be_bytes());
        hash_str(&mut ctx, &self.frozen_receipt_sha256);
        hash_str(&mut ctx, &self.shadow_batch_id);
        hash_str(&mut ctx, &self.shadow_commit_receipt);
        hash_str(&mut ctx, &self.shadow_projection_digest);
        ctx.update(self.edge_wid.as_bytes());
        ctx.update(self.app_wid.as_bytes());
        hash_str(&mut ctx, &self.release);
        hash_str(&mut ctx, &self.snapshot_manifest_sha256);
        hash_str(&mut ctx, &self.primary_source_hash);
        hash_str(&mut ctx, &self.public_source_hash);
        hash_str(&mut ctx, &self.plan_digest);
        ctx.update(&[u8::from(self.forget_journal_present)]);
        let digest = ctx.finish();
        let mut hex = String::with_capacity(64);
        for b in digest.as_ref() {
            write!(hex, "{b:02x}").map_err(|_| Failure::Integrity)?;
        }
        Ok(hex)
    }

    pub(super) fn verify(
        &self,
        source_scope: SourceScope,
        frozen: &super::FrozenEvidence,
        shadow: &super::ShadowReconciliation,
        target: &TargetDatabase,
    ) -> wire::Result<()> {
        if self.version != STAGE_RECORD_VERSION
            || self.source_scope != source_scope
            || self.binding != frozen.binding
            || self.checkpoint != frozen.checkpoint
            || self.frozen_at_ms != frozen.frozen_at_ms
            || self.frozen_receipt_sha256 != frozen.frozen_receipt_sha256
            || self.shadow_batch_id != shadow.batch_id
            || self.shadow_commit_receipt != shadow.target_commit_receipt
            || self.shadow_projection_digest != shadow.full_projection_digest
            || self.edge_wid != target.edge_wid
            || self.app_wid != target.app_wid
            || self.release != target.release
            || !progress::valid_hex(&self.snapshot_manifest_sha256, 64)
            || !progress::valid_hex(&self.primary_source_hash, 64)
            || !progress::valid_hex(&self.public_source_hash, 64)
            || !progress::valid_hex(&self.plan_digest, 64)
            || !progress::valid_hex(&self.stage_digest, 64)
        {
            return Err(Failure::Binding);
        }
        if let Some(expected_plan) = &shadow.expected_plan_digest
            && &self.plan_digest != expected_plan
        {
            return Err(Failure::Integrity);
        }
        if self.stage_digest != self.compute_digest()? {
            return Err(Failure::Integrity);
        }
        Ok(())
    }
}

/// Output of offline [`super::stage_workspace`].
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct StagedCut {
    pub batch_root: PathBuf,
    pub record: StageRecord,
    pub inspection: SourceInspection,
}

#[derive(Serialize)]
struct FirstCutManifest {
    cut: Uuid,
    epoch: i64,
    release: String,
    kind: &'static str,
    entries: BTreeMap<String, String>,
    sizes: BTreeMap<String, u64>,
}

#[derive(Serialize)]
struct PublicInputsPin {
    cut_id: Uuid,
    cut_epoch: i64,
    edge: Uuid,
    snapshot: String,
    identity: String,
    routes: String,
}

/// Reject known import blockers before asking Node to retire the workspace.
/// This disposable copy carries no freeze or admission authority.
pub(crate) fn preflight_copy(
    dir: &Path,
    scope: SourceScope,
    workspace_key: &str,
    keys: &KeyMaterial,
    stickers: Option<&Path>,
) -> wire::Result<()> {
    let secrets = load_verified_secrets(keys, scope, workspace_key)?;
    let routing = super::read_private_32_byte_key(&keys.routing_key_path)?;
    if *routing == *super::read_private_32_byte_key(&keys.vault_root_key_path)? {
        return Err(Failure::Permission);
    }
    let core = dir.join("core.db");
    let db = snapshot::open_closed_immutable(&core).map_err(baseline::map_snapshot_error)?;
    scope::check_purity_wire(&db, scope, workspace_key)?;
    if let Some(path) = stickers {
        baseline::validate_path_syntax(path)?;
        baseline::check_private_path(path, true)?;
    }
    let assets = scope::verify_feishu_sticker_assets(&db, stickers)?;
    if let Some(path) = stickers {
        verify_sticker_files_on_disk(path, &assets)?;
    }
    db.close().map_err(|_| Failure::Source)?;
    let journal = dir.join(FORGET_JOURNAL_NAME);
    let present = files::armed(&journal).map_err(|_| Failure::Permission)?;
    import_bridge::run_offline_preflight(
        &core,
        &dir.join("runtime.db"),
        present.then_some(journal.as_path()),
        &secrets,
    )
    .map_err(map_import_error)
}

pub(super) fn inspect_source(req: &InspectRequest<'_>) -> wire::Result<SourceInspection> {
    req.shadow.validate_matches(req.frozen)?;
    let secrets = load_verified_secrets(
        req.keys,
        req.source_scope,
        &req.frozen.binding.workspace_key,
    )?;
    if let Some(stickers_dir) = req.feishu_stickers_dir {
        baseline::validate_path_syntax(stickers_dir)?;
        baseline::check_private_path(stickers_dir, true)?;
    }

    let mut purity: Option<scope::PurityStats> = None;
    let mut sticker_assets: Vec<(String, String)> = Vec::new();
    let verified = baseline::recover(
        req.snapshot_dir,
        req.frozen.binding.clone(),
        &secrets,
        // The sealed source is always a fresh full backup, even if the last
        // verified PG receipt names only the changed projections.
        crate::forward::progress::BatchKind::Baseline,
        None,
        &req.frozen.checkpoint,
        req.shadow.expected_plan_digest.as_deref(),
        |core, _runtime, _cp| {
            let stats = scope::check_purity_wire(
                core,
                req.source_scope,
                &req.frozen.binding.workspace_key,
            )?;
            let assets = scope::verify_feishu_sticker_assets(core, req.feishu_stickers_dir)?;
            purity = Some(stats);
            sticker_assets = assets;
            Ok(())
        },
    )?;

    if let Some(stickers_dir) = req.feishu_stickers_dir {
        verify_sticker_files_on_disk(stickers_dir, &sticker_assets)?;
    }

    let core_path = verified.core_path().to_path_buf();
    let runtime_path = verified.runtime_path().to_path_buf();
    let core_sha256 = verified.manifest().core_file.sha256.clone();
    let runtime_sha256 = verified.manifest().runtime_file.sha256.clone();
    let journal_present = verified.manifest().forget_journal.present;
    let journal_sha256 = verified.manifest().forget_journal.sha256.clone();
    let journal_path = journal_present.then(|| verified.dir().join(FORGET_JOURNAL_NAME));
    let plan_digest = verified.plan_digest().to_owned();
    let checkpoint = verified.checkpoint().clone();

    verified.reverify_unchanged()?;
    verified.close()?;

    // Run full offline preflight blocker scan (states, channels, receipts,
    // ciphertexts, orphan FKs, canonical JSON, forget journal).
    import_bridge::run_offline_preflight(
        &core_path,
        &runtime_path,
        journal_path.as_deref(),
        &secrets,
    )
    .map_err(map_import_error)?;

    let stats = purity.ok_or(Failure::Integrity)?;
    Ok(SourceInspection {
        source_scope: req.source_scope,
        checkpoint,
        plan_digest,
        core_sha256,
        runtime_sha256,
        forget_journal_present: journal_present,
        forget_journal_sha256: journal_sha256,
        feishu_sticker_files: sticker_assets.len(),
        private_feishu_apps: stats.private_feishu_apps,
        pending_approvals: stats.pending_approvals,
    })
}

pub(super) fn stage_workspace(req: &StageRequest<'_>) -> wire::Result<StagedCut> {
    req.shadow.validate_matches(req.frozen)?;
    req.target.validate(&req.frozen.binding)?;
    baseline::validate_path_syntax(req.stage_root)?;
    baseline::check_private_path(req.stage_root, true)?;
    let stage_root = req
        .stage_root
        .canonicalize()
        .map_err(|_| Failure::Permission)?;

    // Reject overlapping stage_root and snapshot_dir.
    baseline::validate_path_syntax(req.snapshot_dir)?;
    baseline::check_private_path(req.snapshot_dir, true)?;
    let snap_dir = req
        .snapshot_dir
        .canonicalize()
        .map_err(|_| Failure::Permission)?;
    if stage_root == snap_dir
        || stage_root.starts_with(&snap_dir)
        || snap_dir.starts_with(&stage_root)
    {
        return Err(Failure::Invalid);
    }

    // Destination `<stage_root>/<cut_id>` must not already exist.
    let batch_root = stage_root.join(req.frozen.binding.cut_id.to_string());
    match fs::symlink_metadata(&batch_root) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        _ => return Err(Failure::Conflict),
    }

    // 1. Full offline inspection + single-account purity + preflight blockers.
    let inspection = inspect_source(&InspectRequest {
        source_scope: req.source_scope,
        snapshot_dir: &snap_dir,
        frozen: req.frozen,
        shadow: req.shadow,
        keys: req.keys,
        feishu_stickers_dir: req.feishu_stickers_dir,
    })?;

    // 2. Pin source files and load routing key before copying into temporary staging.
    let routing_key_bytes = super::read_private_32_byte_key(&req.keys.routing_key_path)?;
    let routing_key = RoutingKey::new(&*routing_key_bytes).map_err(|_| Failure::Permission)?;

    let src_core = snap_dir.join(Source::Core.filename());
    let src_runtime = snap_dir.join(Source::Runtime.filename());
    let src_journal = snap_dir.join(FORGET_JOURNAL_NAME);
    let src_core_pin = PinnedFile::open(&src_core).map_err(baseline::map_snapshot_error)?;
    let src_runtime_pin = PinnedFile::open(&src_runtime).map_err(baseline::map_snapshot_error)?;
    let src_journal_pin = if inspection.forget_journal_present {
        Some(PinnedFile::open(&src_journal).map_err(baseline::map_snapshot_error)?)
    } else {
        None
    };

    // 3. Build inside a private temporary directory, then atomically rename into `<cut_id>`.
    let temp_root = stage_root.join(format!(".nex-finalize-stage-{}", Uuid::new_v4()));
    let mut temp_guard = TempDirGuard::create(&temp_root)?;
    let primary_dir = temp_root.join("primary");
    let public_dir = temp_root.join("public");
    create_private_dir(&primary_dir)?;
    create_private_dir(&public_dir)?;

    let dst_core = primary_dir.join(Source::Core.filename());
    let dst_runtime = primary_dir.join(Source::Runtime.filename());
    let (core_bytes, core_sha) = copy_pinned_private(&src_core_pin, &dst_core)?;
    let (runtime_bytes, runtime_sha) = copy_pinned_private(&src_runtime_pin, &dst_runtime)?;
    if core_sha != inspection.core_sha256 || runtime_sha != inspection.runtime_sha256 {
        return Err(Failure::Integrity);
    }

    let mut entries = BTreeMap::new();
    let mut sizes = BTreeMap::new();
    entries.insert("core.db".to_owned(), core_sha);
    sizes.insert("core.db".to_owned(), core_bytes);
    entries.insert("runtime.db".to_owned(), runtime_sha);
    sizes.insert("runtime.db".to_owned(), runtime_bytes);

    if let Some(ref j_pin) = src_journal_pin {
        let dst_journal = primary_dir.join(FORGET_JOURNAL_NAME);
        let (j_bytes, j_sha) = copy_pinned_private(j_pin, &dst_journal)?;
        if inspection.forget_journal_sha256.as_deref() != Some(j_sha.as_str()) {
            return Err(Failure::Integrity);
        }
        entries.insert(FORGET_JOURNAL_NAME.to_owned(), j_sha);
        sizes.insert(FORGET_JOURNAL_NAME.to_owned(), j_bytes);
    }

    // Copy verified Feishu sticker images if referenced.
    if inspection.feishu_sticker_files > 0 {
        let stickers_src = req.feishu_stickers_dir.ok_or(Failure::Source)?;
        let stickers_dst = primary_dir.join("feishu-stickers");
        create_private_dir(&stickers_dst)?;
        let core_ro =
            snapshot::open_closed_immutable(&dst_core).map_err(baseline::map_snapshot_error)?;
        let assets = scope::verify_feishu_sticker_assets(&core_ro, Some(stickers_src))?;
        let _ = core_ro.close();
        stage_sticker_files(stickers_src, &stickers_dst, &assets)?;
        sync_dir(&stickers_dst)?;
    }

    let manifest = FirstCutManifest {
        cut: req.frozen.binding.cut_id,
        epoch: req.frozen.binding.cut_epoch,
        release: req.target.release.clone(),
        kind: "primary",
        entries,
        sizes,
    };
    let mut manifest_bytes = serde_json::to_vec_pretty(&manifest).map_err(|_| Failure::Storage)?;
    manifest_bytes.push(b'\n');
    let snapshot_manifest_sha256 = snapshot::sha256_bytes(&manifest_bytes);
    write_private_file(&primary_dir.join("manifest.json"), &manifest_bytes)?;
    sync_dir(&primary_dir)?;

    // 4. Build single-account G directory (`edge-primary.sqlite` + `edge-routes.sqlite`)
    //    with `legacy = &[]` so ZERO other Node accounts enter this target PG.
    let primary_frozen = DirectoryFrozen {
        path: &dst_core,
        target: req.target.app_wid,
        account: &req.frozen.binding.workspace_key,
    };
    let prepared_dir = prepare_stopped_directory(
        &public_dir,
        &primary_frozen,
        &[],
        &[],
        ISSUER,
        req.frozen.frozen_at_ms,
        &routing_key,
    )
    .map_err(map_import_error)?;
    if prepared_dir.counts.sessions != 0 {
        return Err(Failure::Integrity);
    }

    let (primary_source_hash, _) =
        import_bridge::source_pair_digest(&[dst_core.clone(), dst_runtime.clone()])
            .map_err(map_import_error)?;
    let (public_source_hash, public_hashes) = import_bridge::source_pair_digest(&[
        prepared_dir.primary.clone(),
        prepared_dir.directory.clone(),
    ])
    .map_err(map_import_error)?;

    let public_pin = PublicInputsPin {
        cut_id: req.frozen.binding.cut_id,
        cut_epoch: req.frozen.binding.cut_epoch,
        edge: req.target.edge_wid,
        snapshot: snapshot_manifest_sha256.clone(),
        identity: public_hashes[0].clone(),
        routes: public_hashes[1].clone(),
    };
    let mut public_pin_bytes =
        serde_json::to_vec_pretty(&public_pin).map_err(|_| Failure::Storage)?;
    public_pin_bytes.push(b'\n');
    write_private_file(&public_dir.join("inputs.json"), &public_pin_bytes)?;
    sync_dir(&public_dir)?;

    // 5. Re-verify source files did not change during staging copy.
    src_core_pin
        .verify_unchanged(&src_core)
        .map_err(|_| Failure::Integrity)?;
    src_runtime_pin
        .verify_unchanged(&src_runtime)
        .map_err(|_| Failure::Integrity)?;
    if let Some(ref j_pin) = src_journal_pin {
        j_pin
            .verify_unchanged(&src_journal)
            .map_err(|_| Failure::Integrity)?;
    }

    // 6. Write cryptographically bound `finalize-stage.json` and publish atomically.
    let mut record = StageRecord {
        version: STAGE_RECORD_VERSION,
        source_scope: req.source_scope,
        binding: req.frozen.binding.clone(),
        checkpoint: req.frozen.checkpoint.clone(),
        frozen_at_ms: req.frozen.frozen_at_ms,
        frozen_receipt_sha256: req.frozen.frozen_receipt_sha256.clone(),
        shadow_batch_id: req.shadow.batch_id.clone(),
        shadow_commit_receipt: req.shadow.target_commit_receipt.clone(),
        shadow_projection_digest: req.shadow.full_projection_digest.clone(),
        edge_wid: req.target.edge_wid,
        app_wid: req.target.app_wid,
        release: req.target.release.clone(),
        snapshot_manifest_sha256,
        primary_source_hash,
        public_source_hash,
        plan_digest: inspection.plan_digest.clone(),
        forget_journal_present: inspection.forget_journal_present,
        stage_digest: String::new(),
    };
    record.stage_digest = record.compute_digest()?;
    record.verify(req.source_scope, req.frozen, req.shadow, req.target)?;

    let mut record_bytes = serde_json::to_vec_pretty(&record).map_err(|_| Failure::Storage)?;
    record_bytes.push(b'\n');
    write_private_file(&temp_root.join(STAGE_RECORD_FILENAME), &record_bytes)?;
    sync_dir(&temp_root)?;

    fs::rename(&temp_root, &batch_root).map_err(|e| {
        if e.kind() == io::ErrorKind::AlreadyExists {
            Failure::Conflict
        } else {
            Failure::Storage
        }
    })?;
    temp_guard.disarm();
    sync_dir(&stage_root)?;

    // 7. Validate the published staged directory through the exact first-cut loader.
    let bridge = build_bridge_cut(&stage_root, &batch_root, &record, req.target, req.keys);
    import_bridge::validate_staged_public(&bridge).map_err(map_import_error)?;

    Ok(StagedCut {
        batch_root,
        record,
        inspection,
    })
}

pub(super) fn load_verified_stage(
    stage_root: &Path,
    source_scope: SourceScope,
    frozen: &super::FrozenEvidence,
    shadow: &super::ShadowReconciliation,
    target: &TargetDatabase,
    keys: &KeyMaterial,
) -> wire::Result<(StageRecord, BridgeCut)> {
    shadow.validate_matches(frozen)?;
    target.validate(&frozen.binding)?;
    baseline::validate_path_syntax(stage_root)?;
    baseline::check_private_path(stage_root, true)?;
    let root = stage_root.canonicalize().map_err(|_| Failure::Permission)?;
    let batch_root = root.join(frozen.binding.cut_id.to_string());
    baseline::check_private_path(&batch_root, true)?;

    let record_path = batch_root.join(STAGE_RECORD_FILENAME);
    baseline::check_private_path(&record_path, false)?;
    let pin = PinnedFile::open(&record_path).map_err(baseline::map_snapshot_error)?;
    if pin.len() == 0 || pin.len() > MAX_STAGE_RECORD_BYTES {
        return Err(Failure::Capacity);
    }
    let mut bytes = Vec::with_capacity(usize::try_from(pin.len()).map_err(|_| Failure::Capacity)?);
    pin.file()
        .take(MAX_STAGE_RECORD_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| Failure::Storage)?;
    pin.verify_unchanged(&record_path)
        .map_err(|_| Failure::Integrity)?;
    let NamedStageRecord(record) =
        serde_json::from_slice(&bytes).map_err(|_| Failure::Integrity)?;
    record.verify(source_scope, frozen, shadow, target)?;

    let bridge = build_bridge_cut(&root, &batch_root, &record, target, keys);
    import_bridge::validate_staged_public(&bridge).map_err(map_import_error)?;
    Ok((record, bridge))
}

fn build_bridge_cut(
    root: &Path,
    batch_root: &Path,
    record: &StageRecord,
    target: &TargetDatabase,
    keys: &KeyMaterial,
) -> BridgeCut {
    BridgeCut {
        root: root.to_path_buf(),
        batch_root: batch_root.to_path_buf(),
        cut_id: record.binding.cut_id,
        cut_epoch: record.binding.cut_epoch,
        edge_wid: target.edge_wid,
        app_wid: target.app_wid,
        shadow_wid: record.binding.target_wid,
        workspace_key: record.binding.workspace_key.clone(),
        derived_key: record.source_scope == SourceScope::SubAccount,
        issuer: ISSUER.to_owned(),
        release: target.release.clone(),
        pg_system_id: target.pg_system_id,
        database_oid: target.database_oid,
        shadow_database_oid: target.shadow_database_oid,
        snapshot: record.snapshot_manifest_sha256.clone(),
        public_source_hash: record.public_source_hash.clone(),
        primary_source_hash: record.primary_source_hash.clone(),
        vault_root_key_path: keys.vault_root_key_path.clone(),
        edge_root_key_path: keys.edge_root_key_path.clone(),
        cluster: BridgeCluster {
            socket: target.socket.clone(),
            port: target.port,
            database: target.database.clone(),
            role: target.controller_role.clone(),
        },
    }
}

fn verify_sticker_files_on_disk(dir: &Path, assets: &[(String, String)]) -> wire::Result<()> {
    for (file, expected_digest) in assets {
        let path = dir.join(file);
        baseline::check_private_path(&path, false)?;
        let pin = PinnedFile::open(&path).map_err(baseline::map_snapshot_error)?;
        if pin.len() == 0 || pin.len() > MAX_STICKER_BYTES {
            return Err(Failure::Integrity);
        }
        let mut bytes =
            Vec::with_capacity(usize::try_from(pin.len()).map_err(|_| Failure::Capacity)?);
        pin.file()
            .take(MAX_STICKER_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| Failure::Source)?;
        pin.verify_unchanged(&path)
            .map_err(|_| Failure::Integrity)?;
        if bytes.is_empty()
            || u64::try_from(bytes.len()).is_ok_and(|n| n > MAX_STICKER_BYTES)
            || image_digest(&bytes) != *expected_digest
        {
            return Err(Failure::Integrity);
        }
    }
    Ok(())
}

fn stage_sticker_files(
    src_dir: &Path,
    dst_dir: &Path,
    assets: &[(String, String)],
) -> wire::Result<()> {
    for (file, expected_digest) in assets {
        let src_path = src_dir.join(file);
        let dst_path = dst_dir.join(file);
        if dst_path.exists() {
            continue;
        }
        baseline::check_private_path(&src_path, false)?;
        let pin = PinnedFile::open(&src_path).map_err(baseline::map_snapshot_error)?;
        if pin.len() == 0 || pin.len() > MAX_STICKER_BYTES {
            return Err(Failure::Integrity);
        }
        let mut bytes =
            Vec::with_capacity(usize::try_from(pin.len()).map_err(|_| Failure::Capacity)?);
        pin.file()
            .take(MAX_STICKER_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| Failure::Source)?;
        pin.verify_unchanged(&src_path)
            .map_err(|_| Failure::Integrity)?;
        if bytes.is_empty()
            || u64::try_from(bytes.len()).is_ok_and(|n| n > MAX_STICKER_BYTES)
            || image_digest(&bytes) != *expected_digest
        {
            return Err(Failure::Integrity);
        }
        write_private_file(&dst_path, &bytes)?;
    }
    Ok(())
}

fn copy_pinned_private(src: &PinnedFile, dst: &Path) -> wire::Result<(u64, String)> {
    let mut out = create_private_new_file(dst)?;
    let mut ctx = Context::new(&SHA256);
    let mut buf = [0u8; 65536];
    let mut total: u64 = 0;
    let mut reader = src.file();
    loop {
        let n = reader.read(&mut buf).map_err(|_| Failure::Storage)?;
        if n == 0 {
            break;
        }
        out.write_all(&buf[..n]).map_err(|_| Failure::Storage)?;
        ctx.update(&buf[..n]);
        total = total.checked_add(n as u64).ok_or(Failure::Capacity)?;
    }
    out.sync_all().map_err(|_| Failure::Storage)?;
    drop(out);
    if total != src.len() {
        return Err(Failure::Integrity);
    }
    let mut hex = String::with_capacity(64);
    for b in ctx.finish().as_ref() {
        write!(hex, "{b:02x}").map_err(|_| Failure::Integrity)?;
    }
    Ok((total, hex))
}

fn create_private_dir(path: &Path) -> wire::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        fs::DirBuilder::new()
            .mode(0o700)
            .create(path)
            .map_err(|_| Failure::Storage)?;
    }
    #[cfg(not(unix))]
    {
        fs::create_dir(path).map_err(|_| Failure::Storage)?;
    }
    Ok(())
}

fn create_private_new_file(path: &Path) -> wire::Result<File> {
    let mut opts = OpenOptions::new();
    opts.read(true).write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    opts.open(path).map_err(|_| Failure::Storage)
}

fn write_private_file(path: &Path, bytes: &[u8]) -> wire::Result<()> {
    let mut file = create_private_new_file(path)?;
    file.write_all(bytes).map_err(|_| Failure::Storage)?;
    file.sync_all().map_err(|_| Failure::Storage)?;
    Ok(())
}

#[cfg(unix)]
fn sync_dir(dir: &Path) -> wire::Result<()> {
    File::open(dir)
        .and_then(|f| f.sync_all())
        .map_err(|_| Failure::Storage)
}

#[cfg(not(unix))]
fn sync_dir(_dir: &Path) -> wire::Result<()> {
    Ok(())
}

fn hash_str(ctx: &mut Context, value: &str) {
    ctx.update(&(value.len() as u64).to_be_bytes());
    ctx.update(value.as_bytes());
}

struct TempDirGuard {
    path: PathBuf,
    armed: bool,
}

impl TempDirGuard {
    fn create(path: &Path) -> wire::Result<Self> {
        create_private_dir(path)?;
        Ok(Self {
            path: path.to_path_buf(),
            armed: true,
        })
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        if self.armed {
            let _ = fs::remove_dir_all(&self.path);
        }
    }
}
