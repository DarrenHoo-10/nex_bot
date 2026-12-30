//! Common cross-database visible window acquisition and unfinished privacy/forget
//! log verification for live `core.db` + `runtime.db` snapshots.
use super::{
    SnapshotError,
    paths::{JournalSnapshot, PinnedFile, WorkspacePaths, closed_immutable_uri},
};
use crate::forward::{Checkpoint, Source, reader};
use rusqlite::{Connection, ErrorCode, OpenFlags};
use std::{
    path::Path,
    thread,
    time::{Duration, Instant},
};

const BUSY_TIMEOUT: Duration = Duration::from_millis(250);
const MAX_WINDOW_ATTEMPTS: usize = 12;
const MAX_WINDOW_WAIT: Duration = Duration::from_secs(15);
const INITIAL_RETRY_DELAY: Duration = Duration::from_millis(15);
const MAX_RETRY_DELAY: Duration = Duration::from_millis(120);

#[derive(PartialEq, Eq)]
struct DbProbe {
    schema_version: i64,
    page_count: i64,
    freelist_count: i64,
    journal_mode: String,
    meta_generation: String,
    meta_head: i64,
    meta_floor: i64,
    meta_state: String,
    event_count: i64,
    event_max_seq: i64,
    forget_rule_count: i64,
    deletion_job_count: i64,
}

pub(super) struct SnapshotWindow {
    pub core: Connection,
    pub runtime: Connection,
    pub checkpoint: Checkpoint,
    pub journal: JournalSnapshot,
    core_pin: PinnedFile,
    runtime_pin: PinnedFile,
}

impl SnapshotWindow {
    /// Re-verifies that neither live file was swapped and `forget-journal.json`
    /// did not mutate during backup copying.
    pub(super) fn verify_unchanged_after_copy(
        &self,
        ws: &WorkspacePaths,
    ) -> Result<(), SnapshotError> {
        self.core_pin.verify_same_inode(&ws.core)?;
        self.runtime_pin.verify_same_inode(&ws.runtime)?;
        let journal_now = JournalSnapshot::probe(&ws.forget_journal)?;
        if journal_now != self.journal {
            return Err(SnapshotError::UnfinishedPrivacy);
        }
        Ok(())
    }

    pub(super) fn close(self) {
        let _ = self.core.execute_batch("ROLLBACK;");
        let _ = self.runtime.execute_batch("ROLLBACK;");
        let _ = self.core.close();
        let _ = self.runtime.close();
    }
}

pub(super) fn is_busy_error(err: &rusqlite::Error) -> bool {
    matches!(
        err.sqlite_error_code(),
        Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked)
    )
}

/// Opens a live SQLite database strictly read-only without `immutable=1`, so
/// uncheckpointed WAL frames remain visible and live databases are never modified.
pub(super) fn open_live_readonly(path: &Path) -> Result<Connection, SnapshotError> {
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_NO_MUTEX
            | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .map_err(|e| {
        if is_busy_error(&e) {
            SnapshotError::Busy
        } else {
            SnapshotError::Database
        }
    })?;
    conn.busy_timeout(BUSY_TIMEOUT)
        .map_err(|_| SnapshotError::Database)?;
    conn.execute_batch(
        "PRAGMA query_only = ON; PRAGMA trusted_schema = OFF; PRAGMA temp_store = MEMORY;",
    )
    .map_err(|e| {
        if is_busy_error(&e) {
            SnapshotError::Busy
        } else {
            SnapshotError::Database
        }
    })?;
    Ok(conn)
}

/// Opens a closed, private snapshot copy in immutable read-only mode (for post-copy
/// offline verification without creating any `-wal`/`-shm` sidecars).
pub(in crate::forward) fn open_closed_immutable(path: &Path) -> Result<Connection, SnapshotError> {
    let uri = closed_immutable_uri(path)?;
    let conn = Connection::open_with_flags(
        uri,
        OpenFlags::SQLITE_OPEN_URI
            | OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_NO_MUTEX
            | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .map_err(|_| SnapshotError::Integrity)?;
    conn.execute_batch("PRAGMA query_only = ON; PRAGMA trusted_schema = OFF;")
        .map_err(|_| SnapshotError::Integrity)?;
    Ok(conn)
}

fn has_table(conn: &Connection, name: &str) -> Result<bool, SnapshotError> {
    conn.prepare("SELECT 1 FROM pragma_table_list WHERE schema='main' AND type='table' AND name=?1")
        .and_then(|mut s| s.exists([name]))
        .map_err(map_sqlite_err)
}

fn map_sqlite_err(err: rusqlite::Error) -> SnapshotError {
    if is_busy_error(&err) {
        SnapshotError::Busy
    } else {
        SnapshotError::Database
    }
}

fn read_db_probe(conn: &Connection) -> Result<DbProbe, SnapshotError> {
    let schema_version: i64 = conn
        .query_row("PRAGMA main.schema_version", [], |r| r.get(0))
        .map_err(map_sqlite_err)?;
    let page_count: i64 = conn
        .query_row("PRAGMA main.page_count", [], |r| r.get(0))
        .map_err(map_sqlite_err)?;
    let freelist_count: i64 = conn
        .query_row("PRAGMA main.freelist_count", [], |r| r.get(0))
        .map_err(map_sqlite_err)?;
    let journal_mode: String = conn
        .query_row("PRAGMA main.journal_mode", [], |r| r.get(0))
        .map_err(map_sqlite_err)?;
    let (meta_generation, meta_head, meta_floor, meta_state): (String, i64, i64, String) = conn
        .query_row(
            "SELECT generation, head, floor, state FROM main.__nex_cdc_meta WHERE id = 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .map_err(map_sqlite_err)?;
    let (event_count, event_max_seq): (i64, i64) = conn
        .query_row(
            "SELECT count(*), coalesce(max(seq), 0) FROM main.__nex_cdc_events",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .map_err(map_sqlite_err)?;
    let forget_rule_count = if has_table(conn, "memory_forget_rules")? {
        conn.query_row("SELECT count(*) FROM main.memory_forget_rules", [], |r| {
            r.get(0)
        })
        .map_err(map_sqlite_err)?
    } else {
        0
    };
    let deletion_job_count = if has_table(conn, "message_deletion_jobs")? {
        conn.query_row("SELECT count(*) FROM main.message_deletion_jobs", [], |r| {
            r.get(0)
        })
        .map_err(map_sqlite_err)?
    } else {
        0
    };
    Ok(DbProbe {
        schema_version,
        page_count,
        freelist_count,
        journal_mode: journal_mode.to_ascii_lowercase(),
        meta_generation,
        meta_head,
        meta_floor,
        meta_state,
        event_count,
        event_max_seq,
        forget_rule_count,
        deletion_job_count,
    })
}

/// Verifies that no unfinished forget rules, unjournaled forget rules, pending
/// message deletions, pending projection cleanups, unfinished bot lifecycles,
/// or active privacy maintenance exist inside the pinned snapshot.
fn check_privacy_safe(
    conn: &Connection,
    source: Source,
    journal: &JournalSnapshot,
) -> Result<(), SnapshotError> {
    if has_table(conn, "memory_forget_rules")? {
        let total: i64 = conn
            .query_row("SELECT count(*) FROM main.memory_forget_rules", [], |r| {
                r.get(0)
            })
            .map_err(map_sqlite_err)?;
        let unfinished: i64 = conn
            .query_row(
                "SELECT count(*) FROM main.memory_forget_rules
                 WHERE status <> 'completed'
                    OR completed_at IS NULL
                    OR typeof(completed_at) <> 'integer'",
                [],
                |r| r.get(0),
            )
            .map_err(map_sqlite_err)?;
        if unfinished > 0 {
            return Err(SnapshotError::UnfinishedPrivacy);
        }
        // Aligns with offline importer (`import/privacy.rs`): a missing journal
        // is only consistent with zero forget rules in core.db.
        if source == Source::Core && total > 0 && (!journal.present || journal.bytes == 0) {
            return Err(SnapshotError::UnfinishedPrivacy);
        }
    }
    if has_table(conn, "message_deletion_jobs")? {
        let pending: i64 = conn
            .query_row(
                "SELECT count(*) FROM main.message_deletion_jobs WHERE completed_at IS NULL",
                [],
                |r| r.get(0),
            )
            .map_err(map_sqlite_err)?;
        if pending > 0 {
            return Err(SnapshotError::UnfinishedPrivacy);
        }
    }
    if has_table(conn, "group_projection_cleanup")? {
        let pending: i64 = conn
            .query_row(
                "SELECT count(*) FROM main.group_projection_cleanup",
                [],
                |r| r.get(0),
            )
            .map_err(map_sqlite_err)?;
        if pending > 0 {
            return Err(SnapshotError::UnfinishedPrivacy);
        }
    }
    if has_table(conn, "bot_lifecycle_operations")? {
        let pending: i64 = conn
            .query_row(
                "SELECT count(*) FROM main.bot_lifecycle_operations WHERE phase <> 'done'",
                [],
                |r| r.get(0),
            )
            .map_err(map_sqlite_err)?;
        if pending > 0 {
            return Err(SnapshotError::UnfinishedPrivacy);
        }
    }
    if has_table(conn, "bot_lifecycle_objects")? {
        let pending: i64 = conn
            .query_row("SELECT count(*) FROM main.bot_lifecycle_objects", [], |r| {
                r.get(0)
            })
            .map_err(map_sqlite_err)?;
        if pending > 0 {
            return Err(SnapshotError::UnfinishedPrivacy);
        }
    }
    if has_table(conn, "memory_privacy_maintenance")? {
        let active: i64 = conn
            .query_row(
                "SELECT count(*) FROM main.memory_privacy_maintenance
                 WHERE typeof(active) <> 'integer' OR active <> 0",
                [],
                |r| r.get(0),
            )
            .map_err(map_sqlite_err)?;
        if active > 0 {
            return Err(SnapshotError::UnfinishedPrivacy);
        }
    }
    Ok(())
}

enum AttemptOutcome {
    Proven(SnapshotWindow),
    Retry(SnapshotError),
}

fn try_acquire_once(
    ws: &WorkspacePaths,
    workspace_key: &str,
) -> Result<AttemptOutcome, SnapshotError> {
    let core_pin = PinnedFile::open(&ws.core)?;
    let runtime_pin = PinnedFile::open(&ws.runtime)?;
    if core_pin.same_identity(&runtime_pin) {
        return Err(SnapshotError::InvalidInput);
    }
    let journal_before = JournalSnapshot::probe(&ws.forget_journal)?;

    // 1. Open and pin core.db read snapshot first.
    let core = match open_live_readonly(&ws.core) {
        Ok(c) => c,
        Err(SnapshotError::Busy) => return Ok(AttemptOutcome::Retry(SnapshotError::Busy)),
        Err(e) => return Err(e),
    };
    core_pin.verify_same_inode(&ws.core)?;
    if let Err(e) = core.execute_batch("BEGIN DEFERRED;") {
        return if is_busy_error(&e) {
            Ok(AttemptOutcome::Retry(SnapshotError::Busy))
        } else {
            Err(SnapshotError::Database)
        };
    }
    // Acquire the read snapshot explicitly first so SQLITE_BUSY triggers a bounded retry.
    if let Err(e) = core.query_row("PRAGMA main.schema_version", [], |r| r.get::<_, i64>(0)) {
        return if is_busy_error(&e) {
            Ok(AttemptOutcome::Retry(SnapshotError::Busy))
        } else {
            Err(SnapshotError::Database)
        };
    }
    // `reader::watermark` executes reads inside the open transaction on the
    // already-fixed WAL/database read snapshot.
    let core_wm = match reader::watermark(&core, Source::Core, workspace_key) {
        Ok(wm) => wm,
        Err(reader::ReaderError::Busy) => return Ok(AttemptOutcome::Retry(SnapshotError::Busy)),
        Err(_) => return Err(SnapshotError::Watermark),
    };
    let core_probe = match read_db_probe(&core) {
        Ok(p) => p,
        Err(SnapshotError::Busy) => return Ok(AttemptOutcome::Retry(SnapshotError::Busy)),
        Err(e) => return Err(e),
    };

    // 2. Open and pin runtime.db read snapshot while core.db stays pinned.
    let runtime = match open_live_readonly(&ws.runtime) {
        Ok(c) => c,
        Err(SnapshotError::Busy) => return Ok(AttemptOutcome::Retry(SnapshotError::Busy)),
        Err(e) => return Err(e),
    };
    runtime_pin.verify_same_inode(&ws.runtime)?;
    if let Err(e) = runtime.execute_batch("BEGIN DEFERRED;") {
        return if is_busy_error(&e) {
            Ok(AttemptOutcome::Retry(SnapshotError::Busy))
        } else {
            Err(SnapshotError::Database)
        };
    }
    if let Err(e) = runtime.query_row("PRAGMA main.schema_version", [], |r| r.get::<_, i64>(0)) {
        return if is_busy_error(&e) {
            Ok(AttemptOutcome::Retry(SnapshotError::Busy))
        } else {
            Err(SnapshotError::Database)
        };
    }
    let runtime_wm = match reader::watermark(&runtime, Source::Runtime, workspace_key) {
        Ok(wm) => wm,
        Err(reader::ReaderError::Busy) => return Ok(AttemptOutcome::Retry(SnapshotError::Busy)),
        Err(_) => return Err(SnapshotError::Watermark),
    };
    let _runtime_probe = match read_db_probe(&runtime) {
        Ok(p) => p,
        Err(SnapshotError::Busy) => return Ok(AttemptOutcome::Retry(SnapshotError::Busy)),
        Err(e) => return Err(e),
    };

    let checkpoint = Checkpoint {
        core: core_wm.clone(),
        runtime: runtime_wm,
    };
    if !checkpoint.valid() {
        // Generation mismatch across core/runtime may occur mid-rotation; retry within budget.
        if checkpoint.core.valid()
            && checkpoint.runtime.valid()
            && checkpoint.core.workspace_key == checkpoint.runtime.workspace_key
            && checkpoint.core.generation != checkpoint.runtime.generation
        {
            return Ok(AttemptOutcome::Retry(SnapshotError::Consistency));
        }
        return Err(SnapshotError::Watermark);
    }

    // 3. Re-read core.db via a fresh short connection AFTER runtime.db is pinned
    // to prove core.db did not advance between pinning core and pinning runtime.
    core_pin.verify_same_inode(&ws.core)?;
    runtime_pin.verify_same_inode(&ws.runtime)?;
    let journal_after = JournalSnapshot::probe(&ws.forget_journal)?;
    if journal_before != journal_after {
        return Ok(AttemptOutcome::Retry(SnapshotError::UnfinishedPrivacy));
    }

    let core_verify = match open_live_readonly(&ws.core) {
        Ok(c) => c,
        Err(SnapshotError::Busy) => return Ok(AttemptOutcome::Retry(SnapshotError::Busy)),
        Err(e) => return Err(e),
    };
    if let Err(e) = core_verify.execute_batch("BEGIN DEFERRED;") {
        return if is_busy_error(&e) {
            Ok(AttemptOutcome::Retry(SnapshotError::Busy))
        } else {
            Err(SnapshotError::Database)
        };
    }
    if let Err(e) = core_verify.query_row("PRAGMA main.schema_version", [], |r| r.get::<_, i64>(0))
    {
        return if is_busy_error(&e) {
            Ok(AttemptOutcome::Retry(SnapshotError::Busy))
        } else {
            Err(SnapshotError::Database)
        };
    }
    let core_wm_after = match reader::watermark(&core_verify, Source::Core, workspace_key) {
        Ok(wm) => wm,
        Err(reader::ReaderError::Busy) => return Ok(AttemptOutcome::Retry(SnapshotError::Busy)),
        Err(_) => return Err(SnapshotError::Watermark),
    };
    let core_probe_after = match read_db_probe(&core_verify) {
        Ok(p) => p,
        Err(SnapshotError::Busy) => return Ok(AttemptOutcome::Retry(SnapshotError::Busy)),
        Err(e) => return Err(e),
    };
    let _ = core_verify.execute_batch("ROLLBACK;");
    let _ = core_verify.close();

    if core_wm != core_wm_after || core_probe != core_probe_after {
        return Ok(AttemptOutcome::Retry(SnapshotError::Consistency));
    }

    // 4. Verify unfinished privacy/forget-log safety inside the proven snapshots.
    check_privacy_safe(&core, Source::Core, &journal_after)?;
    check_privacy_safe(&runtime, Source::Runtime, &journal_after)?;

    Ok(AttemptOutcome::Proven(SnapshotWindow {
        core,
        runtime,
        checkpoint,
        journal: journal_after,
        core_pin,
        runtime_pin,
    }))
}

pub(super) fn acquire_consistent_window(
    ws: &WorkspacePaths,
    workspace_key: &str,
) -> Result<SnapshotWindow, SnapshotError> {
    let deadline = Instant::now() + MAX_WINDOW_WAIT;
    let mut delay = INITIAL_RETRY_DELAY;
    let mut last_retry_err = SnapshotError::Consistency;

    for attempt in 0..MAX_WINDOW_ATTEMPTS {
        match try_acquire_once(ws, workspace_key)? {
            AttemptOutcome::Proven(window) => return Ok(window),
            AttemptOutcome::Retry(err) => {
                last_retry_err = err;
                if attempt + 1 >= MAX_WINDOW_ATTEMPTS || Instant::now() >= deadline {
                    return Err(last_retry_err);
                }
                thread::sleep(delay);
                delay = (delay * 2).min(MAX_RETRY_DELAY);
            }
        }
    }
    Err(last_retry_err)
}
