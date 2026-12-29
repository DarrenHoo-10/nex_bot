//! Bounded SQLite Online Backup API copying, post-backup watermark verification,
//! exact CDC table/trigger stripping on the new copy only (without `VACUUM`),
//! and closed offline integrity validation.
use super::{
    SnapshotError, SnapshotFileMeta,
    consistency::{is_busy_error, open_closed_immutable},
    paths::{check_no_sidecars, hash_closed_file, sync_file},
};
use crate::forward::Watermark;
use ring::digest::{Context, SHA256};
use rusqlite::{
    Connection, OpenFlags,
    backup::{Backup, StepResult},
};
use std::{
    path::Path,
    thread,
    time::{Duration, Instant},
};

const BACKUP_PAGES_PER_STEP: i32 = 512;
const BACKUP_RETRY_SLEEP: Duration = Duration::from_millis(25);
const BACKUP_MAX_DURATION: Duration = Duration::from_secs(120);
const BACKUP_MAX_CONSECUTIVE_BUSY: usize = 40;
const DEST_BUSY_TIMEOUT: Duration = Duration::from_secs(2);

const CDC_PREFIX: &str = "__nex_cdc_";
const CDC_META_TABLE: &str = "__nex_cdc_meta";
const CDC_EVENTS_TABLE: &str = "__nex_cdc_events";

// SQLite Backup increments the destination schema cookie independently of the
// source. Compare actual definitions, including all triggers, not the two cookies.
fn schema_digest(conn: &Connection) -> Result<[u8; 32], SnapshotError> {
    let mut hash = Context::new(&SHA256);
    let mut stmt = conn.prepare(
        "SELECT type, name, tbl_name, coalesce(sql, '') FROM main.sqlite_schema ORDER BY type, name",
    ).map_err(|_| SnapshotError::Integrity)?;
    let mut rows = stmt.query([]).map_err(|_| SnapshotError::Integrity)?;
    while let Some(row) = rows.next().map_err(|_| SnapshotError::Integrity)? {
        for index in 0..4 {
            let value: String = row.get(index).map_err(|_| SnapshotError::Integrity)?;
            hash.update(&(value.len() as u64).to_be_bytes());
            hash.update(value.as_bytes());
        }
    }
    hash.finish()
        .as_ref()
        .try_into()
        .map_err(|_| SnapshotError::Integrity)
}

/// Copies an already-pinned read-only source connection into a newly created
/// private destination file via SQLite's Online Backup API with bounded lock
/// waits and retries. Never checkpoints or modifies `src`.
pub(super) fn backup_database(
    src: &Connection,
    dst_path: &Path,
) -> Result<[u8; 32], SnapshotError> {
    let mut dst = Connection::open_with_flags(
        dst_path,
        OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_NO_MUTEX
            | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .map_err(|_| SnapshotError::Database)?;
    dst.busy_timeout(DEST_BUSY_TIMEOUT)
        .map_err(|_| SnapshotError::Database)?;
    dst.execute_batch(
        "PRAGMA trusted_schema = OFF; PRAGMA synchronous = FULL; PRAGMA fullfsync = ON;",
    )
    .map_err(|_| SnapshotError::Database)?;

    let backup = Backup::new(src, &mut dst).map_err(|e| {
        if is_busy_error(&e) {
            SnapshotError::Busy
        } else {
            SnapshotError::Database
        }
    })?;
    let deadline = Instant::now() + BACKUP_MAX_DURATION;
    let mut consecutive_busy = 0usize;
    loop {
        if Instant::now() > deadline {
            return Err(SnapshotError::Busy);
        }
        match backup.step(BACKUP_PAGES_PER_STEP) {
            Ok(StepResult::Done) => break,
            Ok(StepResult::More) => {
                consecutive_busy = 0;
            }
            Ok(StepResult::Busy | StepResult::Locked) => {
                consecutive_busy += 1;
                if consecutive_busy >= BACKUP_MAX_CONSECUTIVE_BUSY {
                    return Err(SnapshotError::Busy);
                }
                thread::sleep(BACKUP_RETRY_SLEEP);
            }
            Err(e) if is_busy_error(&e) => {
                consecutive_busy += 1;
                if consecutive_busy >= BACKUP_MAX_CONSECUTIVE_BUSY {
                    return Err(SnapshotError::Busy);
                }
                thread::sleep(BACKUP_RETRY_SLEEP);
            }
            Ok(_) | Err(_) => return Err(SnapshotError::Database),
        }
    }
    drop(backup);
    dst.close().map_err(|_| SnapshotError::Database)?;
    schema_digest(src)
}

fn quote_ident(name: &str) -> Result<String, SnapshotError> {
    if name.is_empty() || name.contains('\0') {
        return Err(SnapshotError::Integrity);
    }
    Ok(format!("\"{}\"", name.replace('"', "\"\"")))
}

/// Validates the copied database against the proven `expected` watermark, strips
/// ONLY exact `__nex_cdc_*` triggers and `__nex_cdc_meta` / `__nex_cdc_events`
/// tables without `VACUUM` (preserving implicit rowids and `sqlite_sequence`),
/// normalizes the new copy to `DELETE` journal mode (zero sidecars), checks
/// `PRAGMA integrity_check` and `PRAGMA foreign_key_check`, and verifies
/// immutable offline readability + SHA-256 digest.
pub(super) fn finalize_copy(
    dst_path: &Path,
    source_schema: [u8; 32],
    expected: &Watermark,
    child_core: bool,
) -> Result<SnapshotFileMeta, SnapshotError> {
    let (stripped_cdc_tables, stripped_cdc_triggers) = {
        let conn = Connection::open_with_flags(
            dst_path,
            OpenFlags::SQLITE_OPEN_READ_WRITE
                | OpenFlags::SQLITE_OPEN_NO_MUTEX
                | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )
        .map_err(|_| SnapshotError::Database)?;
        conn.busy_timeout(DEST_BUSY_TIMEOUT)
            .map_err(|_| SnapshotError::Database)?;
        conn.execute_batch(
            "PRAGMA trusted_schema = OFF; PRAGMA synchronous = FULL; PRAGMA fullfsync = ON; PRAGMA foreign_keys = OFF;",
        )
        .map_err(|_| SnapshotError::Database)?;

        conn.execute_batch("BEGIN IMMEDIATE;")
            .map_err(|_| SnapshotError::Database)?;
        let matches: bool = conn
            .query_row(
                "SELECT count(*) = 1 FROM main.__nex_cdc_meta WHERE id=1 AND version=1
             AND source=?1 AND workspace_key=?2 AND generation=?3 AND schema_version=?4
             AND head=?5 AND state='active'",
                rusqlite::params![
                    expected.source.name(),
                    expected.workspace_key,
                    expected.generation,
                    expected.schema_version,
                    expected.seq
                ],
                |r| r.get(0),
            )
            .map_err(|_| SnapshotError::Integrity)?;
        if !matches || schema_digest(&conn)? != source_schema {
            return Err(SnapshotError::Consistency);
        }

        let triggers: Vec<String> = {
            let mut stmt = conn
                .prepare(
                    "SELECT name FROM main.sqlite_master
                     WHERE type = 'trigger' AND name GLOB '__nex_cdc_*'
                     ORDER BY name",
                )
                .map_err(|_| SnapshotError::Database)?;
            let rows = stmt
                .query_map([], |r| r.get::<_, String>(0))
                .map_err(|_| SnapshotError::Database)?;
            rows.collect::<rusqlite::Result<Vec<_>>>()
                .map_err(|_| SnapshotError::Database)?
        };
        for trigger in &triggers {
            if !trigger.starts_with(CDC_PREFIX) {
                return Err(SnapshotError::Integrity);
            }
            let quoted = quote_ident(trigger)?;
            conn.execute_batch(&format!("DROP TRIGGER main.{quoted};"))
                .map_err(|_| SnapshotError::Database)?;
        }

        let mut stripped_tables = Vec::new();
        for table in [CDC_EVENTS_TABLE, CDC_META_TABLE] {
            let exists: bool = conn
                .prepare(
                    "SELECT 1 FROM pragma_table_list WHERE schema='main' AND type='table' AND name=?1",
                )
                .and_then(|mut s| s.exists([table]))
                .map_err(|_| SnapshotError::Database)?;
            if exists {
                let quoted = quote_ident(table)?;
                conn.execute_batch(&format!("DROP TABLE main.{quoted};"))
                    .map_err(|_| SnapshotError::Database)?;
                stripped_tables.push(table.to_owned());
            }
        }

        // Confirm zero CDC tables or triggers remain on the stripped copy.
        let leftover_cdc: i64 = conn
            .query_row(
                "SELECT count(*) FROM main.sqlite_master
                 WHERE type IN ('table', 'trigger') AND name GLOB '__nex_cdc_*'",
                [],
                |r| r.get(0),
            )
            .map_err(|_| SnapshotError::Database)?;
        if leftover_cdc != 0 {
            return Err(SnapshotError::Integrity);
        }
        if child_core {
            crate::forward::host_tables::complete_child_copy(&conn)
                .map_err(|_| SnapshotError::Integrity)?;
        }
        conn.execute_batch("COMMIT;")
            .map_err(|_| SnapshotError::Database)?;

        // 3. Normalize copy to DELETE journal mode so offline immutable readers
        //    never encounter -wal/-shm/-journal sidecars.
        conn.execute_batch(
            "PRAGMA main.wal_checkpoint(TRUNCATE); PRAGMA main.journal_mode = DELETE;",
        )
        .map_err(|_| SnapshotError::Database)?;
        let mode: String = conn
            .query_row("PRAGMA main.journal_mode", [], |r| r.get(0))
            .map_err(|_| SnapshotError::Database)?;
        if !mode.eq_ignore_ascii_case("delete") {
            return Err(SnapshotError::Integrity);
        }

        // 4. Integrity & foreign-key checks on the stripped copy.
        verify_integrity(&conn)?;
        conn.close().map_err(|_| SnapshotError::Database)?;
        (stripped_tables, triggers.len())
    };

    check_no_sidecars(dst_path)?;
    sync_file(dst_path)?;

    // 5. Verify the closed copy opens cleanly with immutable=1 (offline importer contract).
    {
        let offline = open_closed_immutable(dst_path)?;
        verify_integrity(&offline)?;
        offline.close().map_err(|_| SnapshotError::Integrity)?;
    }
    check_no_sidecars(dst_path)?;

    let (bytes, sha256) = hash_closed_file(dst_path)?;
    Ok(SnapshotFileMeta {
        filename: expected.source.filename().to_owned(),
        bytes,
        sha256,
        stripped_cdc_tables,
        stripped_cdc_triggers,
    })
}

fn verify_integrity(conn: &Connection) -> Result<(), SnapshotError> {
    let mut stmt = conn
        .prepare("PRAGMA main.integrity_check")
        .map_err(|_| SnapshotError::Integrity)?;
    let rows = stmt
        .query_map([], |r| r.get::<_, String>(0))
        .map_err(|_| SnapshotError::Integrity)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(|_| SnapshotError::Integrity)?;
    if rows.as_slice() != ["ok"] {
        return Err(SnapshotError::Integrity);
    }
    let broken_fk: bool = conn
        .prepare("PRAGMA main.foreign_key_check")
        .and_then(|mut s| s.exists([]))
        .map_err(|_| SnapshotError::Integrity)?;
    if broken_fk {
        return Err(SnapshotError::Integrity);
    }
    Ok(())
}
