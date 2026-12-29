//! Private local SQLite storage initialization and strict schema guard for
//! the forward-migration progress book.
use super::types::{ProgressError, Result};
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior};
use std::path::{Component, Path};

const SCHEMA_VERSION: i64 = 1;
const STORE_KIND: &str = "nex_forward_progress";

const DDL: &str = r#"
CREATE TABLE IF NOT EXISTS __nex_forward_progress_meta (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    version INTEGER NOT NULL CHECK (version = 1),
    kind TEXT NOT NULL CHECK (kind = 'nex_forward_progress')
) STRICT;

CREATE TABLE IF NOT EXISTS progress_streams (
    workspace_key TEXT NOT NULL CHECK (length(workspace_key) = 64),
    generation TEXT NOT NULL CHECK (length(generation) = 32),
    target_wid TEXT NOT NULL CHECK (length(target_wid) = 36),
    is_active INTEGER NOT NULL CHECK (is_active IN (0, 1)),
    status TEXT NOT NULL CHECK (status IN (
        'initialized', 'ready', 'batch_staged', 'retry_wait',
        'paused', 'needs_rebuild', 'superseded'
    )),
    state_version INTEGER NOT NULL CHECK (state_version >= 1),
    baseline_confirmed INTEGER NOT NULL DEFAULT 0 CHECK (baseline_confirmed IN (0, 1)),
    baseline_core_schema INTEGER,
    baseline_core_seq INTEGER,
    baseline_runtime_schema INTEGER,
    baseline_runtime_seq INTEGER,
    confirmed_core_schema INTEGER,
    confirmed_core_seq INTEGER,
    confirmed_runtime_schema INTEGER,
    confirmed_runtime_seq INTEGER,
    observed_core_schema INTEGER,
    observed_core_floor INTEGER,
    observed_core_head INTEGER,
    observed_core_state TEXT CHECK (
        observed_core_state IS NULL OR observed_core_state IN ('active', 'overflow', 'paused')
    ),
    observed_runtime_schema INTEGER,
    observed_runtime_floor INTEGER,
    observed_runtime_head INTEGER,
    observed_runtime_state TEXT CHECK (
        observed_runtime_state IS NULL OR observed_runtime_state IN ('active', 'overflow', 'paused')
    ),
    observed_at_ms INTEGER,
    active_batch_id TEXT,
    last_confirmed_batch_id TEXT,
    last_confirmed_receipt TEXT,
    last_confirmed_at_ms INTEGER,
    last_acked_batch_id TEXT,
    last_acked_at_ms INTEGER,
    confirmed_batches INTEGER NOT NULL DEFAULT 0 CHECK (confirmed_batches >= 0),
    retry_count INTEGER NOT NULL DEFAULT 0 CHECK (retry_count >= 0),
    next_retry_at_ms INTEGER,
    recovery_count INTEGER NOT NULL DEFAULT 0 CHECK (recovery_count >= 0),
    last_anomaly TEXT,
    created_at_ms INTEGER NOT NULL CHECK (created_at_ms > 0),
    updated_at_ms INTEGER NOT NULL CHECK (updated_at_ms > 0),
    PRIMARY KEY (workspace_key, generation),
    CHECK (
        (baseline_confirmed = 0
            AND baseline_core_schema IS NULL AND baseline_core_seq IS NULL
            AND baseline_runtime_schema IS NULL AND baseline_runtime_seq IS NULL
            AND confirmed_core_schema IS NULL AND confirmed_core_seq IS NULL
            AND confirmed_runtime_schema IS NULL AND confirmed_runtime_seq IS NULL)
        OR
        (baseline_confirmed = 1
            AND baseline_core_schema IS NOT NULL AND baseline_core_schema >= 0
            AND baseline_core_seq IS NOT NULL AND baseline_core_seq >= 0
            AND baseline_runtime_schema IS NOT NULL AND baseline_runtime_schema >= 0
            AND baseline_runtime_seq IS NOT NULL AND baseline_runtime_seq >= 0
            AND confirmed_core_schema IS NOT NULL AND confirmed_core_schema >= 0
            AND confirmed_core_seq IS NOT NULL AND confirmed_core_seq >= 0
            AND confirmed_runtime_schema IS NOT NULL AND confirmed_runtime_schema >= 0
            AND confirmed_runtime_seq IS NOT NULL AND confirmed_runtime_seq >= 0)
    )
) STRICT;

CREATE UNIQUE INDEX IF NOT EXISTS progress_streams_one_active_per_workspace
    ON progress_streams (workspace_key)
    WHERE is_active = 1;

CREATE UNIQUE INDEX IF NOT EXISTS progress_streams_unique_active_target_wid
    ON progress_streams (target_wid)
    WHERE is_active = 1;

CREATE TABLE IF NOT EXISTS progress_batches (
    batch_id TEXT PRIMARY KEY CHECK (length(batch_id) = 64),
    workspace_key TEXT NOT NULL CHECK (length(workspace_key) = 64),
    generation TEXT NOT NULL CHECK (length(generation) = 32),
    target_wid TEXT NOT NULL CHECK (length(target_wid) = 36),
    kind TEXT NOT NULL CHECK (kind IN ('baseline', 'incremental')),
    status TEXT NOT NULL CHECK (status IN (
        'staged', 'retry_wait', 'recovering', 'confirmed', 'abandoned'
    )),
    base_core_schema INTEGER,
    base_core_seq INTEGER,
    base_runtime_schema INTEGER,
    base_runtime_seq INTEGER,
    target_core_schema INTEGER NOT NULL CHECK (target_core_schema >= 0),
    target_core_seq INTEGER NOT NULL CHECK (target_core_seq >= 0),
    target_runtime_schema INTEGER NOT NULL CHECK (target_runtime_schema >= 0),
    target_runtime_seq INTEGER NOT NULL CHECK (target_runtime_seq >= 0),
    payload_digest TEXT NOT NULL CHECK (length(payload_digest) = 64),
    event_count INTEGER NOT NULL CHECK (event_count >= 0),
    attempts INTEGER NOT NULL DEFAULT 1 CHECK (attempts >= 1),
    target_commit_receipt TEXT CHECK (
        target_commit_receipt IS NULL OR length(target_commit_receipt) = 64
    ),
    last_anomaly TEXT,
    staged_at_ms INTEGER NOT NULL CHECK (staged_at_ms > 0),
    updated_at_ms INTEGER NOT NULL CHECK (updated_at_ms > 0),
    confirmed_at_ms INTEGER,
    FOREIGN KEY (workspace_key, generation)
        REFERENCES progress_streams (workspace_key, generation)
        ON DELETE RESTRICT
        ON UPDATE RESTRICT,
    CHECK (
        (kind = 'baseline'
            AND base_core_schema IS NULL AND base_core_seq IS NULL
            AND base_runtime_schema IS NULL AND base_runtime_seq IS NULL)
        OR
        (kind = 'incremental'
            AND base_core_schema IS NOT NULL AND base_core_schema >= 0
            AND base_core_seq IS NOT NULL AND base_core_seq >= 0
            AND base_runtime_schema IS NOT NULL AND base_runtime_schema >= 0
            AND base_runtime_seq IS NOT NULL AND base_runtime_seq >= 0)
    ),
    CHECK (
        (status = 'confirmed' AND target_commit_receipt IS NOT NULL AND confirmed_at_ms IS NOT NULL)
        OR
        (status <> 'confirmed' AND target_commit_receipt IS NULL AND confirmed_at_ms IS NULL)
    )
) STRICT;

CREATE INDEX IF NOT EXISTS progress_batches_by_stream
    ON progress_batches (workspace_key, generation, staged_at_ms);
"#;

fn check_private_path(path: &Path) -> Result<()> {
    if !path.is_absolute()
        || path
            .components()
            .any(|component| matches!(component, Component::ParentDir))
    {
        return Err(ProgressError::UnsafeStorage);
    }
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or(ProgressError::UnsafeStorage)?;
    let lower = name.to_ascii_lowercase();
    if lower.is_empty()
        || lower == "core.db"
        || lower == "runtime.db"
        || lower.starts_with("core.db-")
        || lower.starts_with("runtime.db-")
    {
        return Err(ProgressError::UnsafeStorage);
    }
    let parent = path.parent().ok_or(ProgressError::UnsafeStorage)?;
    let parent_meta = parent
        .symlink_metadata()
        .map_err(|_| ProgressError::UnsafeStorage)?;
    if parent_meta.file_type().is_symlink() || !parent_meta.is_dir() {
        return Err(ProgressError::UnsafeStorage);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if parent_meta.permissions().mode() & 0o077 != 0 {
            return Err(ProgressError::UnsafeStorage);
        }
    }
    match path.symlink_metadata() {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.is_file() {
                return Err(ProgressError::UnsafeStorage);
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                if meta.permissions().mode() & 0o077 != 0 {
                    return Err(ProgressError::UnsafeStorage);
                }
            }
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => return Err(ProgressError::UnsafeStorage),
    }
    Ok(())
}

fn reject_business_tables(conn: &Connection) -> Result<()> {
    let business: i64 = conn
        .query_row(
            "SELECT EXISTS(
                SELECT 1 FROM sqlite_master
                WHERE type = 'table'
                  AND (name IN ('workspaces', 'users', 'bots', 'conversations', 'tasks', '__nex_cdc_meta', '__nex_cdc_events')
                    OR name LIKE '__nex_cdc_%')
            )",
            [],
            |row| row.get(0),
        )
        .map_err(|_| ProgressError::StorageIo)?;
    if business != 0 {
        return Err(ProgressError::UnsafeStorage);
    }
    Ok(())
}

pub(super) fn configure_and_init(conn: &mut Connection, file_backed: bool) -> Result<()> {
    conn.busy_timeout(std::time::Duration::from_secs(5))
        .map_err(|_| ProgressError::StorageIo)?;
    let pragmas = if file_backed {
        "PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL; PRAGMA foreign_keys=ON; PRAGMA temp_store=MEMORY;"
    } else {
        "PRAGMA foreign_keys=ON; PRAGMA temp_store=MEMORY;"
    };
    conn.execute_batch(pragmas)
        .map_err(|_| ProgressError::StorageIo)?;

    reject_business_tables(conn)?;

    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|_| ProgressError::StorageIo)?;
    tx.execute_batch(DDL)
        .map_err(|_| ProgressError::StorageIo)?;
    ensure_ack_columns(&tx)?;
    let existing: Option<(i64, String)> = tx
        .query_row(
            "SELECT version, kind FROM __nex_forward_progress_meta WHERE id = 1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .map_err(|_| ProgressError::StorageIo)?;
    match existing {
        None => {
            tx.execute(
                "INSERT INTO __nex_forward_progress_meta (id, version, kind) VALUES (1, ?1, ?2)",
                rusqlite::params![SCHEMA_VERSION, STORE_KIND],
            )
            .map_err(|_| ProgressError::StorageIo)?;
        }
        Some((version, kind)) if version == SCHEMA_VERSION && kind == STORE_KIND => {}
        Some(_) => return Err(ProgressError::UnsafeStorage),
    }
    tx.commit().map_err(|_| ProgressError::StorageIo)?;
    Ok(())
}

fn ensure_ack_columns(tx: &rusqlite::Transaction<'_>) -> Result<()> {
    let mut stmt = tx
        .prepare("PRAGMA table_info(progress_streams)")
        .map_err(|_| ProgressError::StorageIo)?;
    let mut rows = stmt.query([]).map_err(|_| ProgressError::StorageIo)?;
    let mut has_acked_batch = false;
    let mut has_acked_at = false;
    while let Some(row) = rows.next().map_err(|_| ProgressError::StorageIo)? {
        let name: String = row.get(1).map_err(|_| ProgressError::UnsafeStorage)?;
        if name == "last_acked_batch_id" {
            has_acked_batch = true;
        } else if name == "last_acked_at_ms" {
            has_acked_at = true;
        }
    }
    drop(rows);
    drop(stmt);
    if !has_acked_batch {
        tx.execute(
            "ALTER TABLE progress_streams ADD COLUMN last_acked_batch_id TEXT",
            [],
        )
        .map_err(|_| ProgressError::StorageIo)?;
    }
    if !has_acked_at {
        tx.execute(
            "ALTER TABLE progress_streams ADD COLUMN last_acked_at_ms INTEGER",
            [],
        )
        .map_err(|_| ProgressError::StorageIo)?;
    }
    Ok(())
}

pub(super) fn open_private_db(path: &Path) -> Result<Connection> {
    check_private_path(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        if path.symlink_metadata().is_err() {
            match std::fs::OpenOptions::new()
                .create_new(true)
                .read(true)
                .write(true)
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW)
                .open(path)
            {
                Ok(file) => {
                    let meta = file.metadata().map_err(|_| ProgressError::UnsafeStorage)?;
                    if meta.permissions().mode() & 0o077 != 0 {
                        return Err(ProgressError::UnsafeStorage);
                    }
                }
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                    check_private_path(path)?;
                }
                Err(_) => return Err(ProgressError::UnsafeStorage),
            }
        }
    }
    let flags = OpenFlags::SQLITE_OPEN_READ_WRITE
        | OpenFlags::SQLITE_OPEN_CREATE
        | OpenFlags::SQLITE_OPEN_NO_MUTEX
        | OpenFlags::SQLITE_OPEN_NOFOLLOW;
    let mut conn =
        Connection::open_with_flags(path, flags).map_err(|_| ProgressError::StorageIo)?;
    configure_and_init(&mut conn, true)?;
    Ok(conn)
}

pub(super) fn open_memory_db() -> Result<Connection> {
    let mut conn = Connection::open_in_memory().map_err(|_| ProgressError::StorageIo)?;
    configure_and_init(&mut conn, false)?;
    Ok(conn)
}
