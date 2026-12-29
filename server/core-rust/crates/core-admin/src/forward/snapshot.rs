//! Online dual-database (`core.db` + `runtime.db`) consistent snapshot capture
//! for forward-only migration (R448 A3).
//!
//! Guarantees:
//! - Read-only, non-immutable access to live SQLite databases (no WAL frame loss,
//!   no checkpointing or mutating the live databases, no write lock held on live DBs).
//! - Proves a common cross-database visible instant before invoking the consumer
//!   closure or copying via SQLite's Online Backup API, with bounded lock waits
//!   and bounded retries.
//! - Rejects unfinished forget/privacy logs, mid-window journal mutations, file
//!   swaps, spoofed/symlink paths, generation mismatches, and existing destinations.
//! - Strips only exact CDC tables/triggers from the new copies (never from live DBs),
//!   preserving implicit rowids and `sqlite_sequence` without `VACUUM`, verifies
//!   integrity, and publishes privately and atomically with `manifest.json`.
use super::{Checkpoint, Source};
use rusqlite::Connection;
use std::{fmt, path::Path};

mod consistency;
mod copy;
mod manifest;
mod paths;
#[cfg(test)]
mod tests;

pub use manifest::{
    ForgetJournalMeta, MANIFEST_FILENAME, MANIFEST_KIND, MANIFEST_VERSION, SnapshotFileMeta,
    SnapshotManifest,
};

pub(super) use consistency::open_closed_immutable;
pub(super) use paths::{
    FORGET_JOURNAL_NAME, PinnedFile, check_no_sidecars, hash_file, is_reparse_or_symlink,
    sha256_bytes,
};

/// Domain error for snapshot acquisition and capture.
///
/// Never embeds filesystem paths, SQL text, primary keys, credentials, or user
/// data so callers can safely log or surface error codes without leaking secrets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SnapshotError {
    InvalidInput,
    NotFound,
    Permission,
    Busy,
    Consistency,
    Watermark,
    UnfinishedPrivacy,
    Database,
    Integrity,
    Io,
    Consumer,
}

impl fmt::Display for SnapshotError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let message = match self {
            Self::InvalidInput => "invalid snapshot input or destination",
            Self::NotFound => "required snapshot source database not found",
            Self::Permission => "snapshot path permission or file type check failed",
            Self::Busy => "live database busy retry budget exhausted",
            Self::Consistency => "failed to prove consistent cross-database snapshot window",
            Self::Watermark => "source database CDC watermark validation failed",
            Self::UnfinishedPrivacy => "unfinished privacy or forget log blocks snapshot",
            Self::Database => "sqlite snapshot operation failed",
            Self::Integrity => "snapshot copy integrity verification failed",
            Self::Io => "snapshot filesystem operation failed",
            Self::Consumer => "snapshot consumer failed",
        };
        f.write_str(message)
    }
}

impl std::error::Error for SnapshotError {}

/// Acquires pinned read-only transactions on `core.db` and `runtime.db` at a
/// proven common visible instant, verifies CDC watermarks via `reader::watermark`
/// and privacy/forget-log safety, and invokes `work` at most once.
///
/// The closure receives `(&core_conn, &runtime_conn, &checkpoint)` in that exact
/// order. Both connections hold active read-only transactions for the duration of
/// `work` and are cleanly rolled back on return.
pub fn with_snapshot<T>(
    workspace_dir: &Path,
    workspace_key: &str,
    work: impl FnOnce(&Connection, &Connection, &Checkpoint) -> Result<T, SnapshotError>,
) -> Result<T, SnapshotError> {
    let ws = paths::WorkspacePaths::validate(workspace_dir, workspace_key)?;
    let window = consistency::acquire_consistent_window(&ws, workspace_key)?;
    let result = work(&window.core, &window.runtime, &window.checkpoint);
    let checked = window.verify_unchanged_after_copy(&ws);
    window.close();
    checked?;
    result
}

/// Captures a private, offline-importable dual-database snapshot (`core.db`,
/// `runtime.db`, and `manifest.json`) into a new, non-existing `destination`
/// directory without stopping Node, checkpointing live databases, or modifying
/// live source files.
pub fn capture(
    workspace_dir: &Path,
    destination: &Path,
    workspace_key: &str,
) -> Result<Checkpoint, SnapshotError> {
    capture_checked(workspace_dir, destination, workspace_key, |_, _, _| Ok(()))
}

pub(super) fn capture_checked(
    workspace_dir: &Path,
    destination: &Path,
    workspace_key: &str,
    check: impl Fn(&Connection, &Connection, &Checkpoint) -> Result<(), SnapshotError>,
) -> Result<Checkpoint, SnapshotError> {
    capture_checked_with_artifact(workspace_dir, destination, workspace_key, check, |_, _| {
        Ok(None)
    })
    .map(|(checkpoint, _)| checkpoint)
}

fn valid_artifact_filename(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
        && !name.starts_with('.')
        && !matches!(
            name,
            "core.db" | "runtime.db" | manifest::MANIFEST_FILENAME | paths::FORGET_JOURNAL_NAME
        )
        && !name.ends_with("-wal")
        && !name.ends_with("-shm")
        && !name.ends_with("-journal")
}

pub(super) fn capture_checked_with_artifact(
    workspace_dir: &Path,
    destination: &Path,
    workspace_key: &str,
    check: impl Fn(&Connection, &Connection, &Checkpoint) -> Result<(), SnapshotError>,
    artifact: impl FnOnce(
        &SnapshotManifest,
        &str,
    ) -> Result<Option<(&'static str, Vec<u8>)>, SnapshotError>,
) -> Result<(Checkpoint, SnapshotManifest), SnapshotError> {
    let ws = paths::WorkspacePaths::validate(workspace_dir, workspace_key)?;
    let staging = paths::StagingDir::prepare(&ws, destination)?;
    let tmp_core = staging.create_private_file(Source::Core.filename())?;
    let tmp_runtime = staging.create_private_file(Source::Runtime.filename())?;

    let window = consistency::acquire_consistent_window(&ws, workspace_key)?;
    check(&window.core, &window.runtime, &window.checkpoint)?;
    let checkpoint = window.checkpoint.clone();
    let journal_meta = window.journal.meta();
    staging.copy_journal(&ws.forget_journal, &window.journal)?;

    let core_schema = copy::backup_database(&window.core, &tmp_core)?;
    let runtime_schema = copy::backup_database(&window.runtime, &tmp_runtime)?;
    window.verify_unchanged_after_copy(&ws)?;
    window.close();

    let child = ws
        .dir
        .ends_with(Path::new("account-workspaces").join(workspace_key));
    let core_file = copy::finalize_copy(&tmp_core, core_schema, &checkpoint.core, child)?;
    let runtime_file =
        copy::finalize_copy(&tmp_runtime, runtime_schema, &checkpoint.runtime, false)?;

    let manifest = SnapshotManifest::new(
        workspace_key,
        checkpoint.clone(),
        core_file,
        runtime_file,
        journal_meta,
    )?;
    let (_, manifest_sha256) = manifest::write_manifest(&staging, &manifest)?;
    if let Some((name, bytes)) = artifact(&manifest, &manifest_sha256)? {
        if !valid_artifact_filename(name) {
            return Err(SnapshotError::InvalidInput);
        }
        staging.write_private_bytes(name, &bytes)?;
    }
    // A long integrity check can outlive the source's capture authorization.
    let current = consistency::acquire_consistent_window(&ws, workspace_key)?;
    if !current.checkpoint.core.same_stream(&checkpoint.core)
        || !current.checkpoint.runtime.same_stream(&checkpoint.runtime)
        || current.checkpoint.core.seq < checkpoint.core.seq
        || current.checkpoint.runtime.seq < checkpoint.runtime.seq
        || current.journal.meta() != manifest.forget_journal
    {
        return Err(SnapshotError::Consistency);
    }
    check(&current.core, &current.runtime, &current.checkpoint)?;
    current.verify_unchanged_after_copy(&ws)?;
    current.close();
    staging.publish()?;
    Ok((checkpoint, manifest))
}
