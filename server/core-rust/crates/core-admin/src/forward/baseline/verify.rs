//! Offline reopen and staging-recovery verification for private snapshots.
//!
//! Validates `manifest.json` and `baseline.json` (version, filenames, binding,
//! exact checkpoint, changed-table plan digest), exact SHA-256 and byte sizes,
//! absence of SQLite sidecars, strict private permissions and file inode
//! stability, catalog schema with `CdcTablesPolicy::Forbidden`, legacy offline
//! importer invariants, encrypted `forget-journal.json`, and workspace identity.
//! Never accesses PostgreSQL or `app.*`.

use super::{
    super::{
        Checkpoint, Source,
        catalog::{self, Catalog, CdcTablesPolicy},
        finalize::SourceScope,
        progress::{self, BatchKind, SourceObservation},
        snapshot::{self, PinnedFile, SnapshotManifest},
        wire::{self, Binding, Failure},
    },
    BASELINE_PLAN_FILENAME, BaselinePlan, ChangePlan, check_privacy_tables, check_private_path,
    map_catalog_error, map_snapshot_error, validate_path_syntax, verify_workspace_identity,
};
use crate::import::{self, Secrets};
use rusqlite::Connection;
use serde::Deserialize;
use std::{
    fs,
    io::{self, Read},
    path::{Path, PathBuf},
};

const MAX_MANIFEST_BYTES: u64 = 1024 * 1024;
const MAX_PLAN_BYTES: u64 = 4 * 1024 * 1024;
const MAX_LEGACY_SEQUENCE: i64 = 1_000_000_000_000;

#[derive(Deserialize)]
#[serde(transparent)]
struct NamedManifest(#[serde(deserialize_with = "crate::switch::files::named")] SnapshotManifest);

#[derive(Deserialize)]
#[serde(transparent)]
struct NamedPlan(#[serde(deserialize_with = "crate::switch::files::named")] BaselinePlan);

pub(crate) struct VerifyRequest<'a> {
    pub snapshot_dir: &'a Path,
    pub binding: Binding,
    pub secrets: &'a Secrets,
    /// Optional exact checkpoint expectation (for crash-recovery verification).
    pub expected_checkpoint: Option<&'a Checkpoint>,
    /// Optional batch kind expectation (`Baseline` vs `Incremental`).
    pub expected_kind: Option<BatchKind>,
    /// Optional prior checkpoint expectation: `Some(None)` requires `Baseline`,
    /// `Some(Some(cp))` requires exact `Incremental` prior.
    pub expected_prior: Option<Option<&'a Checkpoint>>,
    /// Optional saved `plan_digest` (64 lowercase hex) to prevent replacing
    /// `baseline.json` or its bound changed-table list during recovery.
    pub expected_plan_digest: Option<&'a str>,
    /// Optional source workspace scope (`Root` includes the 6 host tables;
    /// `SubAccount` omits them before `complete_child_copy`). When `None`,
    /// accepts either exact scope count (and requires all 6 host tables to be
    /// empty when matching the sub-account count).
    pub source_scope: Option<SourceScope>,
}

/// Verified offline snapshot package holding immutable read-transaction-pinned
/// SQLite connections and file-inode pins for TOCTOU-free downstream reads.
pub(crate) struct VerifiedSnapshot {
    dir: PathBuf,
    core_path: PathBuf,
    runtime_path: PathBuf,
    manifest_path: PathBuf,
    plan_path: PathBuf,
    journal_path: PathBuf,
    core: Connection,
    runtime: Connection,
    core_pin: PinnedFile,
    runtime_pin: PinnedFile,
    manifest_pin: PinnedFile,
    plan_pin: PinnedFile,
    journal_pin: Option<PinnedFile>,
    manifest: SnapshotManifest,
    plan: BaselinePlan,
}

impl VerifiedSnapshot {
    pub(crate) fn dir(&self) -> &Path {
        &self.dir
    }

    pub(crate) fn core_path(&self) -> &Path {
        &self.core_path
    }

    pub(crate) fn runtime_path(&self) -> &Path {
        &self.runtime_path
    }

    pub(crate) fn core(&self) -> &Connection {
        &self.core
    }

    pub(crate) fn runtime(&self) -> &Connection {
        &self.runtime
    }

    pub(crate) fn binding(&self) -> &Binding {
        &self.plan.binding
    }

    pub(crate) fn kind(&self) -> BatchKind {
        self.plan.kind
    }

    pub(crate) fn prior(&self) -> Option<&Checkpoint> {
        self.plan.prior.as_ref()
    }

    pub(crate) fn checkpoint(&self) -> &Checkpoint {
        &self.plan.checkpoint
    }

    pub(crate) fn observation(&self) -> SourceObservation {
        self.plan
            .observation
            .to_source_observation(&self.plan.binding)
    }

    pub(crate) fn manifest(&self) -> &SnapshotManifest {
        &self.manifest
    }

    pub(crate) fn plan(&self) -> &BaselinePlan {
        &self.plan
    }

    pub(crate) fn changed_tables(&self) -> &ChangePlan {
        &self.plan.changed_tables
    }

    pub(crate) fn plan_digest(&self) -> &str {
        &self.plan.plan_digest
    }

    /// Re-verifies directory permissions, pinned file identity/metadata,
    /// absence of SQLite sidecars, and `forget-journal.json` stability.
    pub(crate) fn reverify_unchanged(&self) -> wire::Result<()> {
        check_private_path(&self.dir, true)?;
        check_private_path(&self.core_path, false)?;
        check_private_path(&self.runtime_path, false)?;
        check_private_path(&self.manifest_path, false)?;
        check_private_path(&self.plan_path, false)?;
        self.core_pin
            .verify_unchanged(&self.core_path)
            .map_err(|_| Failure::Integrity)?;
        self.runtime_pin
            .verify_unchanged(&self.runtime_path)
            .map_err(|_| Failure::Integrity)?;
        self.manifest_pin
            .verify_unchanged(&self.manifest_path)
            .map_err(|_| Failure::Integrity)?;
        self.plan_pin
            .verify_unchanged(&self.plan_path)
            .map_err(|_| Failure::Integrity)?;
        match &self.journal_pin {
            Some(pin) => {
                check_private_path(&self.journal_path, false)?;
                pin.verify_unchanged(&self.journal_path)
                    .map_err(|_| Failure::Integrity)?;
            }
            None => ensure_absent(&self.journal_path)?,
        }
        snapshot::check_no_sidecars(&self.core_path).map_err(|_| Failure::Integrity)?;
        snapshot::check_no_sidecars(&self.runtime_path).map_err(|_| Failure::Integrity)?;
        Ok(())
    }

    /// Re-verifies file stability and cleanly closes both immutable read transactions.
    pub(crate) fn close(self) -> wire::Result<()> {
        let verified = self.reverify_unchanged();
        let _ = self.core.execute_batch("ROLLBACK;");
        let _ = self.runtime.execute_batch("ROLLBACK;");
        let core_closed = self.core.close();
        let runtime_closed = self.runtime.close();
        verified?;
        if core_closed.is_err() || runtime_closed.is_err() {
            return Err(Failure::Integrity);
        }
        Ok(())
    }
}

/// Offline reopen and full verification of a private staged snapshot directory.
pub(crate) fn verify(
    req: &VerifyRequest<'_>,
    check: impl FnOnce(&Connection, &Connection, &Checkpoint) -> wire::Result<()>,
) -> wire::Result<VerifiedSnapshot> {
    validate_request(req)?;
    validate_path_syntax(req.snapshot_dir)?;
    check_private_path(req.snapshot_dir, true)?;

    let dir = req
        .snapshot_dir
        .canonicalize()
        .map_err(|_| Failure::Permission)?;
    let journal_in_dir = audit_directory_entries(&dir)?;

    let core_path = dir.join(Source::Core.filename());
    let runtime_path = dir.join(Source::Runtime.filename());
    let manifest_path = dir.join(snapshot::MANIFEST_FILENAME);
    let plan_path = dir.join(BASELINE_PLAN_FILENAME);
    let journal_path = dir.join(snapshot::FORGET_JOURNAL_NAME);

    snapshot::check_no_sidecars(&core_path).map_err(|_| Failure::Integrity)?;
    snapshot::check_no_sidecars(&runtime_path).map_err(|_| Failure::Integrity)?;

    check_private_path(&core_path, false)?;
    check_private_path(&runtime_path, false)?;
    check_private_path(&manifest_path, false)?;
    check_private_path(&plan_path, false)?;

    let core_pin = PinnedFile::open(&core_path).map_err(map_snapshot_error)?;
    let runtime_pin = PinnedFile::open(&runtime_path).map_err(map_snapshot_error)?;
    let manifest_pin = PinnedFile::open(&manifest_path).map_err(map_snapshot_error)?;
    let plan_pin = PinnedFile::open(&plan_path).map_err(map_snapshot_error)?;
    let journal_pin = if journal_in_dir {
        check_private_path(&journal_path, false)?;
        Some(PinnedFile::open(&journal_path).map_err(map_snapshot_error)?)
    } else {
        ensure_absent(&journal_path)?;
        None
    };

    ensure_distinct_pins(&[
        Some(&core_pin),
        Some(&runtime_pin),
        Some(&manifest_pin),
        Some(&plan_pin),
        journal_pin.as_ref(),
    ])?;

    let catalog = Catalog::production().map_err(|e| map_catalog_error(&e))?;

    let manifest_bytes = read_bounded_bytes(&manifest_pin, MAX_MANIFEST_BYTES)?;
    let manifest_sha256 = snapshot::sha256_bytes(&manifest_bytes);
    let NamedManifest(manifest) =
        serde_json::from_slice(&manifest_bytes).map_err(|_| Failure::Integrity)?;
    let child_core_triggers = expected_core_cdc_triggers(&catalog, false)?;
    validate_manifest(
        &manifest,
        &req.binding,
        journal_in_dir,
        &catalog,
        req.source_scope,
    )?;

    let plan_bytes = read_bounded_bytes(&plan_pin, MAX_PLAN_BYTES)?;
    let NamedPlan(plan) = serde_json::from_slice(&plan_bytes).map_err(|_| Failure::Integrity)?;
    plan.verify(&req.binding, &manifest, &manifest_sha256, &catalog)?;

    if let Some(exp_cp) = req.expected_checkpoint
        && plan.checkpoint != *exp_cp
    {
        return Err(Failure::Conflict);
    }
    if let Some(exp_kind) = req.expected_kind
        && plan.kind != exp_kind
    {
        return Err(Failure::Conflict);
    }
    if let Some(exp_prior) = req.expected_prior
        && plan.prior.as_ref() != exp_prior
    {
        return Err(Failure::Conflict);
    }
    if let Some(exp_digest) = req.expected_plan_digest
        && plan.plan_digest != exp_digest
    {
        return Err(Failure::Integrity);
    }

    let (core_bytes, core_sha256) =
        snapshot::hash_file(core_pin.file()).map_err(map_snapshot_error)?;
    if core_bytes != manifest.core_file.bytes || core_sha256 != manifest.core_file.sha256 {
        return Err(Failure::Integrity);
    }
    let (runtime_bytes, runtime_sha256) =
        snapshot::hash_file(runtime_pin.file()).map_err(map_snapshot_error)?;
    if runtime_bytes != manifest.runtime_file.bytes
        || runtime_sha256 != manifest.runtime_file.sha256
    {
        return Err(Failure::Integrity);
    }
    if let Some(ref j_pin) = journal_pin {
        let (j_bytes, j_sha256) = snapshot::hash_file(j_pin.file()).map_err(map_snapshot_error)?;
        if j_bytes == 0 || manifest.forget_journal.sha256.as_deref() != Some(j_sha256.as_str()) {
            return Err(Failure::Integrity);
        }
    }

    let core = snapshot::open_closed_immutable(&core_path).map_err(map_snapshot_error)?;
    let runtime = snapshot::open_closed_immutable(&runtime_path).map_err(map_snapshot_error)?;
    core_pin
        .verify_unchanged(&core_path)
        .map_err(|_| Failure::Integrity)?;
    runtime_pin
        .verify_unchanged(&runtime_path)
        .map_err(|_| Failure::Integrity)?;

    core.execute_batch("BEGIN;")
        .map_err(|_| Failure::Integrity)?;
    runtime
        .execute_batch("BEGIN;")
        .map_err(|_| Failure::Integrity)?;

    verify_offline_database(&core, Source::Core, &catalog)?;
    if manifest.core_file.stripped_cdc_triggers == child_core_triggers
        && !super::super::host_tables::host_tables_empty(&core).map_err(|_| Failure::Integrity)?
    {
        return Err(Failure::Integrity);
    }
    verify_offline_database(&runtime, Source::Runtime, &catalog)?;
    verify_workspace_identity(&core, &req.binding.workspace_key)?;
    check_privacy_tables(&core, manifest.forget_journal.present)?;
    import::verify_forget_state(&core, &dir, Some(req.secrets)).map_err(|err| match err {
        import::Error::Key => Failure::Permission,
        _ => Failure::Privacy,
    })?;
    check(&core, &runtime, &plan.checkpoint)?;

    let verified = VerifiedSnapshot {
        dir,
        core_path,
        runtime_path,
        manifest_path,
        plan_path,
        journal_path,
        core,
        runtime,
        core_pin,
        runtime_pin,
        manifest_pin,
        plan_pin,
        journal_pin,
        manifest,
        plan,
    };
    verified.reverify_unchanged()?;
    Ok(verified)
}

/// Crash-recovery reopen of a previously staged snapshot directory.
/// Strictly binds `expected_kind`, `expected_prior`, `expected_checkpoint`,
/// and optional saved `expected_plan_digest`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn recover(
    snapshot_dir: &Path,
    binding: Binding,
    secrets: &Secrets,
    expected_kind: BatchKind,
    expected_prior: Option<&Checkpoint>,
    expected_checkpoint: &Checkpoint,
    expected_plan_digest: Option<&str>,
    check: impl FnOnce(&Connection, &Connection, &Checkpoint) -> wire::Result<()>,
) -> wire::Result<VerifiedSnapshot> {
    let req = VerifyRequest {
        snapshot_dir,
        binding,
        secrets,
        expected_checkpoint: Some(expected_checkpoint),
        expected_kind: Some(expected_kind),
        expected_prior: Some(expected_prior),
        expected_plan_digest,
        source_scope: None,
    };
    verify(&req, check)
}

/// Scope-bound variant of [`recover`] that enforces the exact CDC trigger
/// count for `SourceScope::Root` (with host tables) vs `SourceScope::SubAccount`
/// (without host tables).
#[allow(clippy::too_many_arguments)]
pub(crate) fn recover_for_scope(
    snapshot_dir: &Path,
    binding: Binding,
    secrets: &Secrets,
    expected_kind: BatchKind,
    expected_prior: Option<&Checkpoint>,
    expected_checkpoint: &Checkpoint,
    expected_plan_digest: Option<&str>,
    source_scope: SourceScope,
    check: impl FnOnce(&Connection, &Connection, &Checkpoint) -> wire::Result<()>,
) -> wire::Result<VerifiedSnapshot> {
    let req = VerifyRequest {
        snapshot_dir,
        binding,
        secrets,
        expected_checkpoint: Some(expected_checkpoint),
        expected_kind: Some(expected_kind),
        expected_prior: Some(expected_prior),
        expected_plan_digest,
        source_scope: Some(source_scope),
    };
    verify(&req, check)
}

fn validate_request(req: &VerifyRequest<'_>) -> wire::Result<()> {
    if !req.binding.valid() {
        return Err(Failure::Binding);
    }
    if let Some(exp_cp) = req.expected_checkpoint
        && !req.binding.matches(exp_cp)
    {
        return Err(Failure::Binding);
    }
    if let Some(Some(exp_prior)) = req.expected_prior
        && !req.binding.matches(exp_prior)
    {
        return Err(Failure::Binding);
    }
    if let Some(exp_digest) = req.expected_plan_digest
        && !progress::valid_hex(exp_digest, 64)
    {
        return Err(Failure::Invalid);
    }
    match (req.expected_kind, req.expected_prior) {
        (Some(BatchKind::Baseline), Some(Some(_))) | (Some(BatchKind::Incremental), Some(None)) => {
            return Err(Failure::Invalid);
        }
        _ => {}
    }
    if let (Some(exp_cp), Some(Some(exp_prior))) = (req.expected_checkpoint, req.expected_prior)
        && !exp_cp.advances(exp_prior)
    {
        return Err(Failure::Invalid);
    }
    Ok(())
}

fn audit_directory_entries(dir: &Path) -> wire::Result<bool> {
    let mut has_core = false;
    let mut has_runtime = false;
    let mut has_manifest = false;
    let mut has_plan = false;
    let mut has_journal = false;

    let entries = fs::read_dir(dir).map_err(|_| Failure::Permission)?;
    for entry in entries {
        let entry = entry.map_err(|_| Failure::Storage)?;
        let path = entry.path();
        let meta = fs::symlink_metadata(&path).map_err(|_| Failure::Permission)?;
        if snapshot::is_reparse_or_symlink(&meta) {
            return Err(Failure::Permission);
        }
        if !meta.is_file() {
            return Err(Failure::Integrity);
        }
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            return Err(Failure::Integrity);
        };
        match name.as_str() {
            "core.db" => has_core = true,
            "runtime.db" => has_runtime = true,
            snapshot::MANIFEST_FILENAME => has_manifest = true,
            BASELINE_PLAN_FILENAME => has_plan = true,
            snapshot::FORGET_JOURNAL_NAME => has_journal = true,
            _ => return Err(Failure::Integrity),
        }
    }
    if !has_core || !has_runtime || !has_manifest || !has_plan {
        return Err(Failure::Integrity);
    }
    Ok(has_journal)
}

fn ensure_absent(path: &Path) -> wire::Result<()> {
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        _ => Err(Failure::Integrity),
    }
}

fn ensure_distinct_pins(pins: &[Option<&PinnedFile>]) -> wire::Result<()> {
    let active: Vec<&PinnedFile> = pins.iter().flatten().copied().collect();
    for i in 0..active.len() {
        for j in (i + 1)..active.len() {
            if active[i].same_identity(active[j]) {
                return Err(Failure::Integrity);
            }
        }
    }
    Ok(())
}

fn read_bounded_bytes(pin: &PinnedFile, limit: u64) -> wire::Result<Vec<u8>> {
    if pin.len() == 0 || pin.len() > limit {
        return Err(Failure::Capacity);
    }
    let mut out = Vec::with_capacity(usize::try_from(pin.len()).map_err(|_| Failure::Capacity)?);
    pin.file()
        .take(limit.saturating_add(1))
        .read_to_end(&mut out)
        .map_err(|_| Failure::Storage)?;
    if out.is_empty() || u64::try_from(out.len()).is_ok_and(|n| n > limit) {
        return Err(Failure::Capacity);
    }
    Ok(out)
}

pub(crate) fn expected_core_cdc_triggers(
    catalog: &Catalog,
    includes_host_tables: bool,
) -> wire::Result<usize> {
    catalog
        .cdc_captured_tables(Source::Core)
        .into_iter()
        .filter(|table| includes_host_tables || !super::super::host_tables::host_only(table))
        .count()
        .checked_mul(3)
        .ok_or(Failure::Integrity)
}

fn validate_manifest(
    manifest: &SnapshotManifest,
    binding: &Binding,
    journal_in_dir: bool,
    catalog: &Catalog,
    source_scope: Option<SourceScope>,
) -> wire::Result<()> {
    if manifest.version != snapshot::MANIFEST_VERSION
        || manifest.kind != snapshot::MANIFEST_KIND
        || manifest.captured_at_ms <= 0
    {
        return Err(Failure::Integrity);
    }
    if !manifest.checkpoint.valid()
        || manifest.workspace_key != binding.workspace_key
        || manifest.generation != binding.generation
        || !binding.matches(&manifest.checkpoint)
    {
        return Err(Failure::Binding);
    }
    let expected_stripped = [catalog::CDC_EVENTS_TABLE, catalog::CDC_META_TABLE];
    let root_core_triggers = expected_core_cdc_triggers(catalog, true)?;
    let child_core_triggers = expected_core_cdc_triggers(catalog, false)?;
    let core_triggers_match = match source_scope {
        Some(SourceScope::Root) => manifest.core_file.stripped_cdc_triggers == root_core_triggers,
        Some(SourceScope::SubAccount) => {
            manifest.core_file.stripped_cdc_triggers == child_core_triggers
        }
        None => {
            manifest.core_file.stripped_cdc_triggers == root_core_triggers
                || manifest.core_file.stripped_cdc_triggers == child_core_triggers
        }
    };
    let expected_runtime_triggers = catalog
        .cdc_captured_tables(Source::Runtime)
        .len()
        .checked_mul(3)
        .ok_or(Failure::Integrity)?;
    if manifest.core_file.filename != Source::Core.filename()
        || manifest.runtime_file.filename != Source::Runtime.filename()
        || manifest.core_file.bytes == 0
        || manifest.runtime_file.bytes == 0
        || !progress::valid_hex(&manifest.core_file.sha256, 64)
        || !progress::valid_hex(&manifest.runtime_file.sha256, 64)
        || manifest
            .core_file
            .stripped_cdc_tables
            .iter()
            .map(String::as_str)
            .ne(expected_stripped)
        || manifest
            .runtime_file
            .stripped_cdc_tables
            .iter()
            .map(String::as_str)
            .ne(expected_stripped)
        || !core_triggers_match
        || manifest.runtime_file.stripped_cdc_triggers != expected_runtime_triggers
    {
        return Err(Failure::Integrity);
    }
    match (
        manifest.forget_journal.present,
        &manifest.forget_journal.sha256,
        journal_in_dir,
    ) {
        (true, Some(h), true) if progress::valid_hex(h, 64) => Ok(()),
        (false, None, false) => Ok(()),
        _ => Err(Failure::Integrity),
    }
}

fn verify_offline_database(
    conn: &Connection,
    source: Source,
    catalog: &Catalog,
) -> wire::Result<()> {
    let journal_mode: String = conn
        .query_row("PRAGMA main.journal_mode", [], |r| r.get(0))
        .map_err(|_| Failure::Integrity)?;
    if !journal_mode.eq_ignore_ascii_case("delete") {
        return Err(Failure::Integrity);
    }

    let mut integrity_stmt = conn
        .prepare("PRAGMA main.integrity_check")
        .map_err(|_| Failure::Integrity)?;
    let integrity_rows = integrity_stmt
        .query_map([], |r| r.get::<_, String>(0))
        .map_err(|_| Failure::Integrity)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(|_| Failure::Integrity)?;
    if integrity_rows.as_slice() != ["ok"] {
        return Err(Failure::Integrity);
    }

    let broken_fk: bool = conn
        .prepare("PRAGMA main.foreign_key_check")
        .and_then(|mut s| s.exists([]))
        .map_err(|_| Failure::Integrity)?;
    if broken_fk {
        return Err(Failure::Integrity);
    }

    catalog
        .verify_connection(conn, source, CdcTablesPolicy::Forbidden)
        .map_err(|e| map_catalog_error(&e))?;

    let residual_cdc: i64 = conn
        .query_row(
            "SELECT count(*) FROM main.sqlite_master WHERE name GLOB '__nex_cdc_*'",
            [],
            |r| r.get(0),
        )
        .map_err(|_| Failure::Integrity)?;
    if residual_cdc != 0 {
        return Err(Failure::Schema);
    }

    let has_sequence: bool = conn
        .prepare("SELECT 1 FROM main.sqlite_schema WHERE type='table' AND name='sqlite_sequence'")
        .and_then(|mut s| s.exists([]))
        .map_err(|_| Failure::Integrity)?;
    if has_sequence {
        let bad_sequence: i64 = conn
            .query_row(
                "SELECT count(*) FROM main.sqlite_sequence
                 WHERE typeof(seq) <> 'integer' OR seq < 0 OR seq >= ?1",
                [MAX_LEGACY_SEQUENCE],
                |r| r.get(0),
            )
            .map_err(|_| Failure::Integrity)?;
        if bad_sequence != 0 {
            return Err(Failure::Integrity);
        }
    }
    Ok(())
}
