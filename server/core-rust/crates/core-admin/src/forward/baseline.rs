//! Same-watermark online baseline/incremental snapshot capture and offline
//! reopen/recovery verification (R449 B1).
//!
//! Coordinates `snapshot::capture_checked` (pinning all CDC change planning and
//! `SourceObservation` collection strictly to the first read transaction),
//! binds the changed-table plan into an atomically published private artifact
//! (`baseline.json`), and re-verifies every offline copy before downstream
//! shadow projection (`B2`). Never accesses PostgreSQL or `app.*`.

mod capture;
mod plan;
#[cfg(test)]
mod tests;
mod verify;

use super::{
    Source,
    catalog::{Catalog, CatalogError},
    progress,
    reader::{KnownTables, ReaderError, RebuildReason, RejectReason},
    snapshot::{self, SnapshotError},
    wire::{self, Failure},
};
use crate::switch::files;
use core_domain::site::config::ISSUER;
use rusqlite::Connection;
use std::{
    fs,
    path::{Component, Path},
};

pub(crate) use capture::{CaptureOutcome, CaptureRequest, capture, read_observed_source};
#[cfg(test)]
use plan::DirtyTableSummary;
pub(crate) use plan::{BASELINE_PLAN_FILENAME, BaselinePlan, ChangePlan};
#[cfg(test)]
use verify::{VerifyRequest, expected_core_cdc_triggers, verify};
pub(crate) use verify::{recover, recover_for_scope};

/// Builds the exact CDC-captured business table allowlist from the forward catalog.
pub(crate) fn known_tables_from_catalog(catalog: &Catalog) -> KnownTables {
    KnownTables {
        core: catalog
            .cdc_captured_tables(Source::Core)
            .into_iter()
            .map(str::to_owned)
            .collect(),
        runtime: catalog
            .cdc_captured_tables(Source::Runtime)
            .into_iter()
            .map(str::to_owned)
            .collect(),
    }
}

/// Maps a `snapshot::SnapshotError` to the shared `wire::Failure` vocabulary.
pub(crate) fn map_snapshot_error(err: SnapshotError) -> Failure {
    match err {
        SnapshotError::InvalidInput => Failure::Invalid,
        SnapshotError::NotFound | SnapshotError::Database => Failure::Source,
        SnapshotError::Permission => Failure::Permission,
        SnapshotError::Busy => Failure::Busy,
        SnapshotError::Consistency => Failure::Conflict,
        SnapshotError::Watermark => Failure::Rebuild,
        SnapshotError::UnfinishedPrivacy => Failure::Privacy,
        SnapshotError::Integrity => Failure::Integrity,
        SnapshotError::Io => Failure::Storage,
        SnapshotError::Consumer => Failure::Integrity,
    }
}

/// Maps a `reader::ReaderError` to the shared `wire::Failure` vocabulary.
pub(crate) fn map_reader_error(err: ReaderError) -> Failure {
    match err {
        ReaderError::Busy => Failure::Busy,
        ReaderError::Rebuild(RebuildReason::StatePaused) => Failure::Paused,
        ReaderError::Rebuild(RebuildReason::WorkspaceMismatch) => Failure::Binding,
        ReaderError::Rebuild(_) => Failure::Rebuild,
        ReaderError::Rejected(RejectReason::BatchLimitExceeded) => Failure::Capacity,
        ReaderError::Rejected(RejectReason::UnknownTable) => Failure::Schema,
        ReaderError::Rejected(RejectReason::WorkspaceMismatch) => Failure::Binding,
        ReaderError::Rejected(
            RejectReason::SnapshotInconsistent | RejectReason::SnapshotNotInvoked,
        ) => Failure::Conflict,
        ReaderError::Rejected(RejectReason::SourceIo) => Failure::Source,
        ReaderError::Rejected(
            RejectReason::InvalidWorkspaceKey
            | RejectReason::InvalidCheckpoint
            | RejectReason::InvalidConfig
            | RejectReason::TransactionRequired
            | RejectReason::UnsupportedVersion,
        ) => Failure::Invalid,
    }
}

/// Maps a `catalog::CatalogError` to the shared `wire::Failure` vocabulary.
pub(crate) fn map_catalog_error(err: &CatalogError) -> Failure {
    match err {
        CatalogError::Busy => Failure::Busy,
        CatalogError::SourceQuery => Failure::Source,
        CatalogError::SchemaRejected(_)
        | CatalogError::InvalidCatalog(_)
        | CatalogError::IncompleteCatalog => Failure::Schema,
    }
}

pub(super) fn validate_path_syntax(path: &Path) -> wire::Result<()> {
    if path.as_os_str().is_empty() || !path.is_absolute() {
        return Err(Failure::Invalid);
    }
    if path.to_str().is_some_and(|s| s.contains('\0')) {
        return Err(Failure::Invalid);
    }
    for comp in path.components() {
        if matches!(comp, Component::ParentDir) {
            return Err(Failure::Invalid);
        }
    }
    Ok(())
}

pub(super) fn check_private_path(path: &Path, directory: bool) -> wire::Result<()> {
    files::private(path, directory).map_err(|_| Failure::Permission)?;
    let meta = fs::symlink_metadata(path).map_err(|_| Failure::Permission)?;
    if snapshot::is_reparse_or_symlink(&meta) {
        return Err(Failure::Permission);
    }
    if let Some(parent) = path.parent() {
        let parent_meta = fs::symlink_metadata(parent).map_err(|_| Failure::Permission)?;
        if snapshot::is_reparse_or_symlink(&parent_meta) || !parent_meta.is_dir() {
            return Err(Failure::Permission);
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let expected_mode = if directory { 0o700 } else { 0o600 };
        if meta.uid() != nix::unistd::geteuid().as_raw()
            || meta.mode() & 0o7777 != expected_mode
            || (!directory && meta.nlink() != 1)
        {
            return Err(Failure::Permission);
        }
    }
    Ok(())
}

pub(super) fn verify_workspace_identity(
    core: &Connection,
    expected_workspace_key: &str,
) -> wire::Result<()> {
    let subject: String = core
        .query_row(
            "SELECT e.subject FROM main.identity_provider p
             JOIN main.external_identities e ON e.id = p.external_identity_id
             WHERE p.id = 1 AND p.connected = 1 AND p.base_url = ?1
               AND e.issuer = ?1 AND e.status = 'active'
               AND (SELECT count(*) FROM main.external_identities WHERE status = 'active') = 1",
            [ISSUER],
            |row| row.get(0),
        )
        .map_err(|_| Failure::Binding)?;
    if progress::derive_workspace_key(ISSUER, &subject).as_deref() != Ok(expected_workspace_key) {
        return Err(Failure::Binding);
    }
    Ok(())
}

fn has_table(conn: &Connection, name: &str) -> wire::Result<bool> {
    conn.prepare("SELECT 1 FROM pragma_table_list WHERE schema='main' AND type='table' AND name=?1")
        .and_then(|mut s| s.exists([name]))
        .map_err(|_| Failure::Integrity)
}

pub(super) fn check_privacy_tables(core: &Connection, journal_present: bool) -> wire::Result<()> {
    if has_table(core, "memory_forget_rules")? {
        let total: i64 = core
            .query_row("SELECT count(*) FROM main.memory_forget_rules", [], |r| {
                r.get(0)
            })
            .map_err(|_| Failure::Integrity)?;
        let unfinished: i64 = core
            .query_row(
                "SELECT count(*) FROM main.memory_forget_rules
                 WHERE status <> 'completed'
                    OR completed_at IS NULL
                    OR typeof(completed_at) <> 'integer'",
                [],
                |r| r.get(0),
            )
            .map_err(|_| Failure::Integrity)?;
        if unfinished > 0 || (total > 0 && !journal_present) {
            return Err(Failure::Privacy);
        }
    }
    if has_table(core, "message_deletion_jobs")? {
        let pending: i64 = core
            .query_row(
                "SELECT count(*) FROM main.message_deletion_jobs WHERE completed_at IS NULL",
                [],
                |r| r.get(0),
            )
            .map_err(|_| Failure::Integrity)?;
        if pending > 0 {
            return Err(Failure::Privacy);
        }
    }
    if has_table(core, "group_projection_cleanup")? {
        let pending: i64 = core
            .query_row(
                "SELECT count(*) FROM main.group_projection_cleanup",
                [],
                |r| r.get(0),
            )
            .map_err(|_| Failure::Integrity)?;
        if pending > 0 {
            return Err(Failure::Privacy);
        }
    }
    if has_table(core, "bot_lifecycle_operations")? {
        let pending: i64 = core
            .query_row(
                "SELECT count(*) FROM main.bot_lifecycle_operations WHERE phase <> 'done'",
                [],
                |r| r.get(0),
            )
            .map_err(|_| Failure::Integrity)?;
        if pending > 0 {
            return Err(Failure::Privacy);
        }
    }
    if has_table(core, "bot_lifecycle_objects")? {
        let pending: i64 = core
            .query_row("SELECT count(*) FROM main.bot_lifecycle_objects", [], |r| {
                r.get(0)
            })
            .map_err(|_| Failure::Integrity)?;
        if pending > 0 {
            return Err(Failure::Privacy);
        }
    }
    if has_table(core, "memory_privacy_maintenance")? {
        let active: i64 = core
            .query_row(
                "SELECT count(*) FROM main.memory_privacy_maintenance
                 WHERE typeof(active) <> 'integer' OR active <> 0",
                [],
                |r| r.get(0),
            )
            .map_err(|_| Failure::Integrity)?;
        if active > 0 {
            return Err(Failure::Privacy);
        }
    }
    Ok(())
}
