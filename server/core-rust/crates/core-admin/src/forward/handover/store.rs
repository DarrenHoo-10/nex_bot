use super::super::{
    progress::{CheckpointSummary, valid_hex},
    wire::{Failure, Result},
};
use super::types::{
    AuditEventCode, BusinessSealReceipt, FrozenReceipt, HandoverAuditEntry, HandoverBinding,
    HandoverPhase, HandoverSummary, PgDbIdentity, RecoveryAction, RecoveryAssessment,
    ShadowReconcileReceipt, failure_code,
};
use rusqlite::{
    Connection, OpenFlags, OptionalExtension, Row, Transaction, TransactionBehavior, params,
};
use std::path::{Component, Path};
use uuid::Uuid;

const SCHEMA_VERSION: i64 = 2;
const STORE_KIND: &str = "nex_forward_handover";

const DDL: &str = r#"
CREATE TABLE IF NOT EXISTS __nex_forward_handover_meta (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    version INTEGER NOT NULL CHECK (version IN (1, 2)),
    kind TEXT NOT NULL CHECK (kind = 'nex_forward_handover')
) STRICT;

CREATE TABLE IF NOT EXISTS handover_cuts (
    workspace_key TEXT NOT NULL CHECK (length(workspace_key) = 64),
    cut_id TEXT NOT NULL CHECK (length(cut_id) = 36),
    generation TEXT NOT NULL CHECK (length(generation) = 32),
    shadow_wid TEXT NOT NULL CHECK (length(shadow_wid) = 36),
    business_app_wid TEXT NOT NULL CHECK (length(business_app_wid) = 36),
    business_edge_wid TEXT NOT NULL CHECK (length(business_edge_wid) = 36),
    cut_epoch INTEGER NOT NULL CHECK (cut_epoch >= 1),
    authority_epoch INTEGER NOT NULL DEFAULT 0 CHECK (authority_epoch >= 0),
    is_active INTEGER NOT NULL CHECK (is_active IN (0, 1)),
    phase TEXT NOT NULL CHECK (phase IN (
        'prepared', 'freeze_requested', 'frozen_verified',
        'shadow_reconciled', 'business_sealed',
        'business_shadow_pending', 'business_shadow',
        'business_active_pending', 'single_writer_admitted', 'blocked'
    )),
    state_version INTEGER NOT NULL CHECK (state_version >= 1),
    request_digest TEXT CHECK (request_digest IS NULL OR length(request_digest) = 64),
    frozen_receipt_digest TEXT CHECK (frozen_receipt_digest IS NULL OR length(frozen_receipt_digest) = 64),
    frozen_core_schema INTEGER,
    frozen_core_seq INTEGER,
    frozen_runtime_schema INTEGER,
    frozen_runtime_seq INTEGER,
    shadow_batch_id TEXT CHECK (shadow_batch_id IS NULL OR length(shadow_batch_id) = 64),
    shadow_commit_receipt_digest TEXT CHECK (
        shadow_commit_receipt_digest IS NULL OR length(shadow_commit_receipt_digest) = 64
    ),
    shadow_full_projection_digest TEXT CHECK (
        shadow_full_projection_digest IS NULL OR length(shadow_full_projection_digest) = 64
    ),
    business_db_oid INTEGER,
    business_pg_system_id INTEGER,
    business_sealed_batch_id TEXT CHECK (
        business_sealed_batch_id IS NULL OR length(business_sealed_batch_id) = 36
    ),
    business_snapshot_digest TEXT CHECK (
        business_snapshot_digest IS NULL OR length(business_snapshot_digest) = 64
    ),
    business_mapping_digest TEXT CHECK (
        business_mapping_digest IS NULL OR length(business_mapping_digest) = 64
    ),
    business_seal_digest TEXT CHECK (
        business_seal_digest IS NULL OR length(business_seal_digest) = 64
    ),
    shadow_phase_digest TEXT CHECK (
        shadow_phase_digest IS NULL OR length(shadow_phase_digest) = 64
    ),
    active_phase_digest TEXT CHECK (
        active_phase_digest IS NULL OR length(active_phase_digest) = 64
    ),
    admission_digest TEXT CHECK (
        admission_digest IS NULL OR length(admission_digest) = 64
    ),
    last_failure TEXT,
    created_at_ms INTEGER NOT NULL CHECK (created_at_ms > 0),
    updated_at_ms INTEGER NOT NULL CHECK (updated_at_ms > 0),
    PRIMARY KEY (workspace_key, cut_id),
    CHECK (shadow_wid <> business_app_wid AND shadow_wid <> business_edge_wid AND business_app_wid <> business_edge_wid),
    CHECK (
        (frozen_receipt_digest IS NULL
            AND frozen_core_schema IS NULL AND frozen_core_seq IS NULL
            AND frozen_runtime_schema IS NULL AND frozen_runtime_seq IS NULL)
        OR
        (frozen_receipt_digest IS NOT NULL
            AND frozen_core_schema IS NOT NULL AND frozen_core_schema >= 0
            AND frozen_core_seq IS NOT NULL AND frozen_core_seq >= 0
            AND frozen_runtime_schema IS NOT NULL AND frozen_runtime_schema >= 0
            AND frozen_runtime_seq IS NOT NULL AND frozen_runtime_seq >= 0)
    )
) STRICT;

CREATE UNIQUE INDEX IF NOT EXISTS handover_cuts_one_active_per_workspace
    ON handover_cuts (workspace_key)
    WHERE is_active = 1;

CREATE UNIQUE INDEX IF NOT EXISTS handover_cuts_unique_active_shadow_wid
    ON handover_cuts (shadow_wid)
    WHERE is_active = 1;

CREATE UNIQUE INDEX IF NOT EXISTS handover_cuts_unique_active_business_app_wid
    ON handover_cuts (business_app_wid)
    WHERE is_active = 1;

CREATE TABLE IF NOT EXISTS handover_used_cuts (
    cut_id TEXT PRIMARY KEY CHECK (length(cut_id) = 36),
    workspace_key TEXT NOT NULL CHECK (length(workspace_key) = 64),
    generation TEXT NOT NULL CHECK (length(generation) = 32),
    cut_epoch INTEGER NOT NULL CHECK (cut_epoch >= 1),
    recorded_at_ms INTEGER NOT NULL CHECK (recorded_at_ms > 0)
) STRICT;

CREATE INDEX IF NOT EXISTS handover_used_cuts_by_workspace
    ON handover_used_cuts (workspace_key, cut_epoch DESC);

CREATE TABLE IF NOT EXISTS handover_audit_log (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    workspace_key TEXT NOT NULL CHECK (length(workspace_key) = 64),
    cut_id TEXT NOT NULL CHECK (length(cut_id) = 36),
    cut_epoch INTEGER NOT NULL CHECK (cut_epoch >= 1),
    from_phase TEXT,
    to_phase TEXT NOT NULL,
    event TEXT NOT NULL,
    failure TEXT,
    digest_ref TEXT CHECK (digest_ref IS NULL OR length(digest_ref) = 64),
    at_ms INTEGER NOT NULL CHECK (at_ms > 0)
) STRICT;

CREATE INDEX IF NOT EXISTS handover_audit_by_cut
    ON handover_audit_log (workspace_key, cut_id, seq);
"#;

fn check_private_db_path(path: &Path) -> Result<()> {
    if !path.is_absolute()
        || path
            .components()
            .any(|c| matches!(c, Component::ParentDir | Component::CurDir))
    {
        return Err(Failure::Permission);
    }
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or(Failure::Permission)?;
    let lower = name.to_ascii_lowercase();
    if lower.is_empty()
        || lower == "core.db"
        || lower == "runtime.db"
        || lower.starts_with("core.db-")
        || lower.starts_with("runtime.db-")
    {
        return Err(Failure::Permission);
    }
    let parent = path.parent().ok_or(Failure::Permission)?;
    let parent_meta = parent.symlink_metadata().map_err(|_| Failure::Permission)?;
    if parent_meta.file_type().is_symlink() || !parent_meta.is_dir() {
        return Err(Failure::Permission);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if parent_meta.permissions().mode() & 0o077 != 0 {
            return Err(Failure::Permission);
        }
    }
    match path.symlink_metadata() {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.is_file() {
                return Err(Failure::Permission);
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                if meta.permissions().mode() & 0o077 != 0 {
                    return Err(Failure::Permission);
                }
            }
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => return Err(Failure::Permission),
    }
    Ok(())
}

fn reject_foreign_tables(conn: &Connection) -> Result<()> {
    let foreign: i64 = conn
        .query_row(
            "SELECT EXISTS(
                SELECT 1 FROM sqlite_master
                WHERE type = 'table'
                  AND (name IN (
                        'workspaces', 'users', 'bots', 'conversations', 'tasks',
                        '__nex_cdc_meta', '__nex_cdc_events', '__nex_forward_progress_meta'
                      )
                    OR name LIKE '__nex_cdc_%')
            )",
            [],
            |row| row.get(0),
        )
        .map_err(|_| Failure::Storage)?;
    if foreign != 0 {
        return Err(Failure::Permission);
    }
    Ok(())
}

fn configure_and_init(conn: &mut Connection, file_backed: bool) -> Result<()> {
    conn.busy_timeout(std::time::Duration::from_secs(5))
        .map_err(|_| Failure::Storage)?;
    let pragmas = if file_backed {
        "PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL; PRAGMA foreign_keys=ON; PRAGMA temp_store=MEMORY;"
    } else {
        "PRAGMA foreign_keys=ON; PRAGMA temp_store=MEMORY;"
    };
    conn.execute_batch(pragmas).map_err(|_| Failure::Storage)?;
    reject_foreign_tables(conn)?;

    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|_| Failure::Storage)?;
    tx.execute_batch(DDL).map_err(|_| Failure::Storage)?;
    let existing: Option<(i64, String)> = tx
        .query_row(
            "SELECT version, kind FROM __nex_forward_handover_meta WHERE id = 1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .map_err(|_| Failure::Storage)?;
    match existing {
        None => {
            tx.execute(
                "INSERT INTO __nex_forward_handover_meta (id, version, kind) VALUES (1, ?1, ?2)",
                params![SCHEMA_VERSION, STORE_KIND],
            )
            .map_err(|_| Failure::Storage)?;
        }
        Some((1, k)) if k == STORE_KIND => {
            migrate_v1_to_v2(&tx)?;
        }
        Some((v, k)) if v == SCHEMA_VERSION && k == STORE_KIND => {}
        Some(_) => return Err(Failure::Permission),
    }
    tx.commit().map_err(|_| Failure::Storage)?;
    Ok(())
}

fn migrate_v1_to_v2(tx: &Transaction<'_>) -> Result<()> {
    tx.execute_batch(
        r#"
        DROP INDEX IF EXISTS handover_cuts_one_active_per_workspace;
        DROP INDEX IF EXISTS handover_cuts_unique_active_shadow_wid;
        DROP INDEX IF EXISTS handover_cuts_unique_active_business_app_wid;
        ALTER TABLE handover_cuts RENAME TO handover_cuts_v1;
        DROP TABLE __nex_forward_handover_meta;
        "#,
    )
    .map_err(|_| Failure::Storage)?;
    tx.execute_batch(DDL).map_err(|_| Failure::Storage)?;
    tx.execute_batch(
        r#"
        INSERT INTO handover_cuts (
            workspace_key, cut_id, generation, shadow_wid, business_app_wid, business_edge_wid,
            cut_epoch, authority_epoch, is_active, phase, state_version,
            request_digest, frozen_receipt_digest,
            frozen_core_schema, frozen_core_seq, frozen_runtime_schema, frozen_runtime_seq,
            shadow_batch_id, shadow_commit_receipt_digest, shadow_full_projection_digest,
            business_db_oid, business_pg_system_id, business_sealed_batch_id,
            business_snapshot_digest, business_mapping_digest, business_seal_digest,
            shadow_phase_digest, active_phase_digest, admission_digest,
            last_failure, created_at_ms, updated_at_ms
        )
        SELECT
            workspace_key, cut_id, generation, shadow_wid, business_app_wid, business_edge_wid,
            cut_epoch, authority_epoch, is_active, phase, state_version,
            request_digest, frozen_receipt_digest,
            frozen_core_schema, frozen_core_seq, frozen_runtime_schema, frozen_runtime_seq,
            shadow_batch_id, shadow_commit_receipt_digest, shadow_full_projection_digest,
            business_db_oid, business_pg_system_id, business_sealed_batch_id,
            business_snapshot_digest, business_mapping_digest, business_seal_digest,
            NULL, NULL, admission_digest,
            last_failure, created_at_ms, updated_at_ms
        FROM handover_cuts_v1;
        DROP TABLE handover_cuts_v1;
        "#,
    )
    .map_err(|_| Failure::Storage)?;
    tx.execute(
        "INSERT INTO __nex_forward_handover_meta (id, version, kind) VALUES (1, ?1, ?2)",
        params![SCHEMA_VERSION, STORE_KIND],
    )
    .map_err(|_| Failure::Storage)?;
    Ok(())
}

struct CutRow {
    workspace_key: String,
    cut_id: Uuid,
    generation: String,
    shadow_wid: Uuid,
    business_app_wid: Uuid,
    business_edge_wid: Uuid,
    cut_epoch: i64,
    authority_epoch: i64,
    is_active: bool,
    phase: HandoverPhase,
    state_version: i64,
    request_digest: Option<String>,
    frozen_receipt_digest: Option<String>,
    frozen_core_schema: Option<i64>,
    frozen_core_seq: Option<i64>,
    frozen_runtime_schema: Option<i64>,
    frozen_runtime_seq: Option<i64>,
    shadow_batch_id: Option<String>,
    shadow_commit_receipt_digest: Option<String>,
    shadow_full_projection_digest: Option<String>,
    business_db_oid: Option<i64>,
    business_pg_system_id: Option<i64>,
    business_sealed_batch_id: Option<Uuid>,
    business_seal_digest: Option<String>,
    shadow_phase_digest: Option<String>,
    active_phase_digest: Option<String>,
    admission_digest: Option<String>,
    last_failure: Option<String>,
    updated_at_ms: i64,
}

impl CutRow {
    fn matches_binding(&self, binding: &HandoverBinding) -> bool {
        self.workspace_key == binding.workspace_key()
            && self.cut_id == binding.cut_id()
            && self.generation == binding.generation()
            && self.shadow_wid == binding.shadow_wid()
            && self.business_app_wid == binding.business_app_wid
            && self.business_edge_wid == binding.business_edge_wid
            && self.cut_epoch == binding.cut_epoch()
    }

    fn frozen_checkpoint(&self) -> Option<CheckpointSummary> {
        Some(CheckpointSummary {
            core_schema_version: self.frozen_core_schema?,
            core_seq: self.frozen_core_seq?,
            runtime_schema_version: self.frozen_runtime_schema?,
            runtime_seq: self.frozen_runtime_seq?,
        })
    }

    fn business_db_identity(&self) -> Option<PgDbIdentity> {
        Some(PgDbIdentity {
            database_oid: self.business_db_oid?,
            pg_system_id: self.business_pg_system_id?,
        })
    }

    fn to_summary(&self) -> HandoverSummary {
        HandoverSummary {
            workspace_key: self.workspace_key.clone(),
            generation: self.generation.clone(),
            shadow_wid: self.shadow_wid,
            business_app_wid: self.business_app_wid,
            business_edge_wid: self.business_edge_wid,
            cut_id: self.cut_id,
            cut_epoch: self.cut_epoch,
            authority_epoch: self.authority_epoch,
            phase: self.phase,
            state_version: self.state_version,
            frozen_checkpoint: self.frozen_checkpoint(),
            shadow_batch_id: self.shadow_batch_id.clone(),
            shadow_full_projection_digest: self.shadow_full_projection_digest.clone(),
            business_db_identity: self.business_db_identity(),
            business_sealed_batch_id: self.business_sealed_batch_id,
            business_seal_digest: self.business_seal_digest.clone(),
            shadow_phase_digest: self.shadow_phase_digest.clone(),
            active_phase_digest: self.active_phase_digest.clone(),
            admission_digest: self.admission_digest.clone(),
            last_failure: self.last_failure.clone(),
            updated_at_ms: self.updated_at_ms,
        }
    }
}

const SELECT_CUT_COLS: &str = "
    workspace_key, cut_id, generation, shadow_wid, business_app_wid, business_edge_wid,
    cut_epoch, authority_epoch, is_active, phase, state_version,
    request_digest, frozen_receipt_digest,
    frozen_core_schema, frozen_core_seq, frozen_runtime_schema, frozen_runtime_seq,
    shadow_batch_id, shadow_commit_receipt_digest, shadow_full_projection_digest,
    business_db_oid, business_pg_system_id, business_sealed_batch_id,
    business_seal_digest, admission_digest, last_failure, updated_at_ms,
    shadow_phase_digest, active_phase_digest
";

fn parse_uuid_col(row: &Row<'_>, idx: usize) -> Result<Uuid> {
    let raw: String = row.get(idx).map_err(|_| Failure::Integrity)?;
    let parsed = Uuid::parse_str(&raw).map_err(|_| Failure::Integrity)?;
    if parsed.is_nil() {
        return Err(Failure::Integrity);
    }
    Ok(parsed)
}

fn parse_opt_uuid_col(row: &Row<'_>, idx: usize) -> Result<Option<Uuid>> {
    let raw: Option<String> = row.get(idx).map_err(|_| Failure::Integrity)?;
    match raw {
        None => Ok(None),
        Some(s) => {
            let parsed = Uuid::parse_str(&s).map_err(|_| Failure::Integrity)?;
            if parsed.is_nil() {
                return Err(Failure::Integrity);
            }
            Ok(Some(parsed))
        }
    }
}

fn decode_cut(row: &Row<'_>) -> Result<CutRow> {
    let active_int: i64 = row.get(8).map_err(|_| Failure::Integrity)?;
    let phase_raw: String = row.get(9).map_err(|_| Failure::Integrity)?;
    Ok(CutRow {
        workspace_key: row.get(0).map_err(|_| Failure::Integrity)?,
        cut_id: parse_uuid_col(row, 1)?,
        generation: row.get(2).map_err(|_| Failure::Integrity)?,
        shadow_wid: parse_uuid_col(row, 3)?,
        business_app_wid: parse_uuid_col(row, 4)?,
        business_edge_wid: parse_uuid_col(row, 5)?,
        cut_epoch: row.get(6).map_err(|_| Failure::Integrity)?,
        authority_epoch: row.get(7).map_err(|_| Failure::Integrity)?,
        is_active: active_int == 1,
        phase: HandoverPhase::parse(&phase_raw)?,
        state_version: row.get(10).map_err(|_| Failure::Integrity)?,
        request_digest: row.get(11).map_err(|_| Failure::Integrity)?,
        frozen_receipt_digest: row.get(12).map_err(|_| Failure::Integrity)?,
        frozen_core_schema: row.get(13).map_err(|_| Failure::Integrity)?,
        frozen_core_seq: row.get(14).map_err(|_| Failure::Integrity)?,
        frozen_runtime_schema: row.get(15).map_err(|_| Failure::Integrity)?,
        frozen_runtime_seq: row.get(16).map_err(|_| Failure::Integrity)?,
        shadow_batch_id: row.get(17).map_err(|_| Failure::Integrity)?,
        shadow_commit_receipt_digest: row.get(18).map_err(|_| Failure::Integrity)?,
        shadow_full_projection_digest: row.get(19).map_err(|_| Failure::Integrity)?,
        business_db_oid: row.get(20).map_err(|_| Failure::Integrity)?,
        business_pg_system_id: row.get(21).map_err(|_| Failure::Integrity)?,
        business_sealed_batch_id: parse_opt_uuid_col(row, 22)?,
        business_seal_digest: row.get(23).map_err(|_| Failure::Integrity)?,
        admission_digest: row.get(24).map_err(|_| Failure::Integrity)?,
        last_failure: row.get(25).map_err(|_| Failure::Integrity)?,
        updated_at_ms: row.get(26).map_err(|_| Failure::Integrity)?,
        shadow_phase_digest: row.get(27).map_err(|_| Failure::Integrity)?,
        active_phase_digest: row.get(28).map_err(|_| Failure::Integrity)?,
    })
}

fn load_cut(conn: &Connection, workspace_key: &str, cut_id: Uuid) -> Result<Option<CutRow>> {
    let sql = format!(
        "SELECT {SELECT_CUT_COLS} FROM handover_cuts WHERE workspace_key = ?1 AND cut_id = ?2"
    );
    let mut stmt = conn.prepare(&sql).map_err(|_| Failure::Storage)?;
    let mut rows = stmt
        .query(params![workspace_key, cut_id.hyphenated().to_string()])
        .map_err(|_| Failure::Storage)?;
    match rows.next().map_err(|_| Failure::Storage)? {
        Some(r) => Ok(Some(decode_cut(r)?)),
        None => Ok(None),
    }
}

fn load_active_cut(conn: &Connection, workspace_key: &str) -> Result<Option<CutRow>> {
    let sql = format!(
        "SELECT {SELECT_CUT_COLS} FROM handover_cuts WHERE workspace_key = ?1 AND is_active = 1"
    );
    let mut stmt = conn.prepare(&sql).map_err(|_| Failure::Storage)?;
    let mut rows = stmt
        .query(params![workspace_key])
        .map_err(|_| Failure::Storage)?;
    match rows.next().map_err(|_| Failure::Storage)? {
        Some(r) => Ok(Some(decode_cut(r)?)),
        None => Ok(None),
    }
}

#[allow(clippy::too_many_arguments)]
fn append_audit(
    tx: &Transaction<'_>,
    workspace_key: &str,
    cut_id: Uuid,
    cut_epoch: i64,
    from_phase: Option<HandoverPhase>,
    to_phase: HandoverPhase,
    event: AuditEventCode,
    failure: Option<&str>,
    digest_ref: Option<&str>,
    at_ms: i64,
) -> Result<()> {
    tx.execute(
        "INSERT INTO handover_audit_log (
            workspace_key, cut_id, cut_epoch, from_phase, to_phase,
            event, failure, digest_ref, at_ms
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        params![
            workspace_key,
            cut_id.hyphenated().to_string(),
            cut_epoch,
            from_phase.map(HandoverPhase::as_str),
            to_phase.as_str(),
            event.as_str(),
            failure,
            digest_ref,
            at_ms,
        ],
    )
    .map_err(|_| Failure::Storage)?;
    Ok(())
}

/// Persistent one-way state machine and audit log for single-account forward
/// write-authority handover.
pub(crate) struct HandoverStore {
    conn: Connection,
}

impl HandoverStore {
    pub(crate) fn open(path: &Path) -> Result<Self> {
        check_private_db_path(path)?;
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
                        let meta = file.metadata().map_err(|_| Failure::Permission)?;
                        if meta.permissions().mode() & 0o077 != 0 {
                            return Err(Failure::Permission);
                        }
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                        check_private_db_path(path)?;
                    }
                    Err(_) => return Err(Failure::Permission),
                }
            }
        }
        let flags = OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_CREATE
            | OpenFlags::SQLITE_OPEN_NO_MUTEX
            | OpenFlags::SQLITE_OPEN_NOFOLLOW;
        let mut conn = Connection::open_with_flags(path, flags).map_err(|_| Failure::Storage)?;
        configure_and_init(&mut conn, true)?;
        Ok(Self { conn })
    }

    pub(crate) fn open_in_memory() -> Result<Self> {
        let mut conn = Connection::open_in_memory().map_err(|_| Failure::Storage)?;
        configure_and_init(&mut conn, false)?;
        Ok(Self { conn })
    }

    /// Registers a new monotonic handover cut bound to `binding`.
    /// Rejects reused `cut_id`, non-increasing `cut_epoch`, concurrent active
    /// cuts for the same account, and cross-account `shadow_wid` /
    /// `business_app_wid` collisions.
    pub(crate) fn prepare_cut(
        &mut self,
        binding: &HandoverBinding,
        now_ms: i64,
    ) -> Result<HandoverSummary> {
        binding.validate()?;
        if now_ms <= 0 {
            return Err(Failure::Invalid);
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|_| Failure::Storage)?;

        let cut_id_str = binding.cut_id().hyphenated().to_string();
        let used: Option<String> = tx
            .query_row(
                "SELECT workspace_key FROM handover_used_cuts WHERE cut_id = ?1",
                params![&cut_id_str],
                |r| r.get(0),
            )
            .optional()
            .map_err(|_| Failure::Storage)?;
        if used.is_some() {
            return Err(Failure::Conflict);
        }

        let max_epoch: Option<i64> = tx
            .query_row(
                "SELECT MAX(cut_epoch) FROM handover_used_cuts WHERE workspace_key = ?1",
                params![binding.workspace_key()],
                |r| r.get(0),
            )
            .map_err(|_| Failure::Storage)?;
        if let Some(prev_epoch) = max_epoch {
            if binding.cut_epoch() <= prev_epoch {
                return Err(Failure::Conflict);
            }
        }

        if load_active_cut(&tx, binding.workspace_key())?.is_some() {
            return Err(Failure::Conflict);
        }

        // Prevent cross-account shadow_wid or business_app_wid contamination.
        let shadow_str = binding.shadow_wid().hyphenated().to_string();
        let app_str = binding.business_app_wid.hyphenated().to_string();
        let edge_str = binding.business_edge_wid.hyphenated().to_string();
        let conflict: i64 = tx
            .query_row(
                "SELECT EXISTS(
                    SELECT 1 FROM handover_cuts
                    WHERE workspace_key <> ?1
                      AND (shadow_wid IN (?2, ?3, ?4) OR business_app_wid IN (?2, ?3, ?4) OR business_edge_wid IN (?2, ?3, ?4))
                )",
                params![binding.workspace_key(), &shadow_str, &app_str, &edge_str],
                |r| r.get(0),
            )
            .map_err(|_| Failure::Storage)?;
        if conflict != 0 {
            return Err(Failure::Binding);
        }

        tx.execute(
            "INSERT INTO handover_used_cuts (cut_id, workspace_key, generation, cut_epoch, recorded_at_ms)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                &cut_id_str,
                binding.workspace_key(),
                binding.generation(),
                binding.cut_epoch(),
                now_ms,
            ],
        )
        .map_err(|_| Failure::Storage)?;

        tx.execute(
            "INSERT INTO handover_cuts (
                workspace_key, cut_id, generation, shadow_wid, business_app_wid, business_edge_wid,
                cut_epoch, authority_epoch, is_active, phase, state_version, created_at_ms, updated_at_ms
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 0, 1, 'prepared', 1, ?8, ?8)",
            params![
                binding.workspace_key(),
                &cut_id_str,
                binding.generation(),
                &shadow_str,
                &app_str,
                &edge_str,
                binding.cut_epoch(),
                now_ms,
            ],
        )
        .map_err(|_| Failure::Storage)?;

        append_audit(
            &tx,
            binding.workspace_key(),
            binding.cut_id(),
            binding.cut_epoch(),
            None,
            HandoverPhase::Prepared,
            AuditEventCode::CutPrepared,
            None,
            None,
            now_ms,
        )?;

        let row =
            load_cut(&tx, binding.workspace_key(), binding.cut_id())?.ok_or(Failure::Storage)?;
        let summary = row.to_summary();
        tx.commit().map_err(|_| Failure::Storage)?;
        Ok(summary)
    }

    pub(crate) fn record_freeze_requested(
        &mut self,
        binding: &HandoverBinding,
        request_digest: &str,
        expected_version: i64,
        now_ms: i64,
    ) -> Result<HandoverSummary> {
        binding.validate()?;
        if !valid_hex(request_digest, 64) || expected_version <= 0 || now_ms <= 0 {
            return Err(Failure::Invalid);
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|_| Failure::Storage)?;
        let row =
            load_cut(&tx, binding.workspace_key(), binding.cut_id())?.ok_or(Failure::Invalid)?;
        if !row.matches_binding(binding) || !row.is_active {
            return Err(Failure::Binding);
        }
        if row.state_version != expected_version {
            return Err(Failure::Conflict);
        }
        if row.phase == HandoverPhase::FreezeRequested
            && row.request_digest.as_deref() == Some(request_digest)
        {
            let summary = row.to_summary();
            tx.commit().map_err(|_| Failure::Storage)?;
            return Ok(summary);
        }
        if row.phase != HandoverPhase::Prepared {
            return Err(Failure::Conflict);
        }
        let updated = tx
            .execute(
                "UPDATE handover_cuts
                 SET phase = 'freeze_requested',
                     request_digest = ?4,
                     state_version = state_version + 1,
                     updated_at_ms = ?5
                 WHERE workspace_key = ?1 AND cut_id = ?2 AND state_version = ?3
                   AND is_active = 1 AND phase = 'prepared'",
                params![
                    binding.workspace_key(),
                    binding.cut_id().hyphenated().to_string(),
                    expected_version,
                    request_digest,
                    now_ms,
                ],
            )
            .map_err(|_| Failure::Storage)?;
        if updated != 1 {
            return Err(Failure::Conflict);
        }
        append_audit(
            &tx,
            binding.workspace_key(),
            binding.cut_id(),
            binding.cut_epoch(),
            Some(HandoverPhase::Prepared),
            HandoverPhase::FreezeRequested,
            AuditEventCode::FreezeRequested,
            None,
            Some(request_digest),
            now_ms,
        )?;
        let refreshed =
            load_cut(&tx, binding.workspace_key(), binding.cut_id())?.ok_or(Failure::Storage)?;
        let summary = refreshed.to_summary();
        tx.commit().map_err(|_| Failure::Storage)?;
        Ok(summary)
    }

    pub(crate) fn record_frozen_verified(
        &mut self,
        binding: &HandoverBinding,
        receipt: &FrozenReceipt,
        expected_version: i64,
        now_ms: i64,
    ) -> Result<HandoverSummary> {
        binding.validate()?;
        if receipt.binding != binding.shadow
            || !receipt.binding.matches(&receipt.checkpoint)
            || !valid_hex(&receipt.receipt_digest, 64)
            || expected_version <= 0
            || now_ms <= 0
        {
            return Err(Failure::Integrity);
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|_| Failure::Storage)?;
        let row =
            load_cut(&tx, binding.workspace_key(), binding.cut_id())?.ok_or(Failure::Invalid)?;
        if !row.matches_binding(binding) || !row.is_active {
            return Err(Failure::Binding);
        }
        if row.state_version != expected_version {
            return Err(Failure::Conflict);
        }
        let cp = receipt.checkpoint_summary();
        if row.phase == HandoverPhase::FrozenVerified
            && row.frozen_receipt_digest.as_deref() == Some(receipt.receipt_digest.as_str())
            && row.frozen_checkpoint() == Some(cp)
        {
            let summary = row.to_summary();
            tx.commit().map_err(|_| Failure::Storage)?;
            return Ok(summary);
        }
        if row.phase != HandoverPhase::FreezeRequested {
            return Err(Failure::Conflict);
        }
        let updated = tx
            .execute(
                "UPDATE handover_cuts
                 SET phase = 'frozen_verified',
                     frozen_receipt_digest = ?4,
                     frozen_core_schema = ?5,
                     frozen_core_seq = ?6,
                     frozen_runtime_schema = ?7,
                     frozen_runtime_seq = ?8,
                     state_version = state_version + 1,
                     updated_at_ms = ?9
                 WHERE workspace_key = ?1 AND cut_id = ?2 AND state_version = ?3
                   AND is_active = 1 AND phase = 'freeze_requested'",
                params![
                    binding.workspace_key(),
                    binding.cut_id().hyphenated().to_string(),
                    expected_version,
                    &receipt.receipt_digest,
                    cp.core_schema_version,
                    cp.core_seq,
                    cp.runtime_schema_version,
                    cp.runtime_seq,
                    now_ms,
                ],
            )
            .map_err(|_| Failure::Storage)?;
        if updated != 1 {
            return Err(Failure::Conflict);
        }
        append_audit(
            &tx,
            binding.workspace_key(),
            binding.cut_id(),
            binding.cut_epoch(),
            Some(HandoverPhase::FreezeRequested),
            HandoverPhase::FrozenVerified,
            AuditEventCode::FrozenVerified,
            None,
            Some(&receipt.receipt_digest),
            now_ms,
        )?;
        let refreshed =
            load_cut(&tx, binding.workspace_key(), binding.cut_id())?.ok_or(Failure::Storage)?;
        let summary = refreshed.to_summary();
        tx.commit().map_err(|_| Failure::Storage)?;
        Ok(summary)
    }

    pub(crate) fn record_shadow_reconciled(
        &mut self,
        binding: &HandoverBinding,
        evidence: &ShadowReconcileReceipt,
        expected_version: i64,
        now_ms: i64,
    ) -> Result<HandoverSummary> {
        binding.validate()?;
        if expected_version <= 0 || now_ms <= 0 {
            return Err(Failure::Invalid);
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|_| Failure::Storage)?;
        let row =
            load_cut(&tx, binding.workspace_key(), binding.cut_id())?.ok_or(Failure::Invalid)?;
        if !row.matches_binding(binding) || !row.is_active {
            return Err(Failure::Binding);
        }
        if row.state_version != expected_version {
            return Err(Failure::Conflict);
        }
        let frozen = row.frozen_checkpoint().ok_or(Failure::Conflict)?;
        evidence.validate(binding, frozen)?;
        if matches!(
            row.phase,
            HandoverPhase::ShadowReconciled
                | HandoverPhase::BusinessSealed
                | HandoverPhase::BusinessShadowPending
                | HandoverPhase::BusinessShadow
                | HandoverPhase::BusinessActivePending
                | HandoverPhase::SingleWriterAdmitted
        ) && row.shadow_batch_id.as_deref() == Some(evidence.batch_id.as_str())
            && row.shadow_commit_receipt_digest.as_deref()
                == Some(evidence.commit_receipt_digest.as_str())
            && row.shadow_full_projection_digest.as_deref()
                == Some(evidence.full_projection_digest.as_str())
        {
            let summary = row.to_summary();
            tx.commit().map_err(|_| Failure::Storage)?;
            return Ok(summary);
        }
        if row.phase != HandoverPhase::FrozenVerified {
            return Err(Failure::Conflict);
        }
        let updated = tx
            .execute(
                "UPDATE handover_cuts
                 SET phase = 'shadow_reconciled',
                     shadow_batch_id = ?4,
                     shadow_commit_receipt_digest = ?5,
                     shadow_full_projection_digest = ?6,
                     state_version = state_version + 1,
                     updated_at_ms = ?7
                 WHERE workspace_key = ?1 AND cut_id = ?2 AND state_version = ?3
                   AND is_active = 1 AND phase = 'frozen_verified'",
                params![
                    binding.workspace_key(),
                    binding.cut_id().hyphenated().to_string(),
                    expected_version,
                    &evidence.batch_id,
                    &evidence.commit_receipt_digest,
                    &evidence.full_projection_digest,
                    now_ms,
                ],
            )
            .map_err(|_| Failure::Storage)?;
        if updated != 1 {
            return Err(Failure::Conflict);
        }
        append_audit(
            &tx,
            binding.workspace_key(),
            binding.cut_id(),
            binding.cut_epoch(),
            Some(HandoverPhase::FrozenVerified),
            HandoverPhase::ShadowReconciled,
            AuditEventCode::ShadowReconciled,
            None,
            Some(&evidence.full_projection_digest),
            now_ms,
        )?;
        let refreshed =
            load_cut(&tx, binding.workspace_key(), binding.cut_id())?.ok_or(Failure::Storage)?;
        let summary = refreshed.to_summary();
        tx.commit().map_err(|_| Failure::Storage)?;
        Ok(summary)
    }

    pub(crate) fn record_business_sealed(
        &mut self,
        binding: &HandoverBinding,
        seal: &BusinessSealReceipt,
        expected_version: i64,
        now_ms: i64,
    ) -> Result<HandoverSummary> {
        binding.validate()?;
        if expected_version <= 0 || now_ms <= 0 {
            return Err(Failure::Invalid);
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|_| Failure::Storage)?;
        let row =
            load_cut(&tx, binding.workspace_key(), binding.cut_id())?.ok_or(Failure::Invalid)?;
        if !row.matches_binding(binding) || !row.is_active {
            return Err(Failure::Binding);
        }
        if row.state_version != expected_version {
            return Err(Failure::Conflict);
        }
        let frozen = row.frozen_checkpoint().ok_or(Failure::Conflict)?;
        seal.validate(binding, frozen)?;
        if row.phase == HandoverPhase::BusinessSealed
            && row.business_seal_digest.as_deref() == Some(seal.seal_receipt_digest.as_str())
        {
            let summary = row.to_summary();
            tx.commit().map_err(|_| Failure::Storage)?;
            return Ok(summary);
        }
        if row.phase != HandoverPhase::ShadowReconciled {
            return Err(Failure::Conflict);
        }
        let updated = tx
            .execute(
                "UPDATE handover_cuts
                 SET phase = 'business_sealed',
                     business_db_oid = ?4,
                     business_pg_system_id = ?5,
                     business_sealed_batch_id = ?6,
                     business_snapshot_digest = ?7,
                     business_mapping_digest = ?8,
                     business_seal_digest = ?9,
                     state_version = state_version + 1,
                     updated_at_ms = ?10
                 WHERE workspace_key = ?1 AND cut_id = ?2 AND state_version = ?3
                   AND is_active = 1 AND phase = 'shadow_reconciled'",
                params![
                    binding.workspace_key(),
                    binding.cut_id().hyphenated().to_string(),
                    expected_version,
                    seal.db_identity.database_oid,
                    seal.db_identity.pg_system_id,
                    seal.sealed_batch_id.hyphenated().to_string(),
                    &seal.snapshot_digest,
                    &seal.mapping_digest,
                    &seal.seal_receipt_digest,
                    now_ms,
                ],
            )
            .map_err(|_| Failure::Storage)?;
        if updated != 1 {
            return Err(Failure::Conflict);
        }
        append_audit(
            &tx,
            binding.workspace_key(),
            binding.cut_id(),
            binding.cut_epoch(),
            Some(HandoverPhase::ShadowReconciled),
            HandoverPhase::BusinessSealed,
            AuditEventCode::BusinessSealed,
            None,
            Some(&seal.seal_receipt_digest),
            now_ms,
        )?;
        let refreshed =
            load_cut(&tx, binding.workspace_key(), binding.cut_id())?.ok_or(Failure::Storage)?;
        let summary = refreshed.to_summary();
        tx.commit().map_err(|_| Failure::Storage)?;
        Ok(summary)
    }

    pub(crate) fn record_business_shadow_pending(
        &mut self,
        binding: &HandoverBinding,
        shadow_phase_digest: &str,
        expected_version: i64,
        now_ms: i64,
    ) -> Result<HandoverSummary> {
        binding.validate()?;
        if !valid_hex(shadow_phase_digest, 64) || expected_version <= 0 || now_ms <= 0 {
            return Err(Failure::Invalid);
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|_| Failure::Storage)?;
        let row =
            load_cut(&tx, binding.workspace_key(), binding.cut_id())?.ok_or(Failure::Invalid)?;
        if !row.matches_binding(binding) || !row.is_active {
            return Err(Failure::Binding);
        }
        if row.state_version != expected_version {
            return Err(Failure::Conflict);
        }
        if row.phase == HandoverPhase::BusinessShadowPending
            && row.shadow_phase_digest.as_deref() == Some(shadow_phase_digest)
        {
            let summary = row.to_summary();
            tx.commit().map_err(|_| Failure::Storage)?;
            return Ok(summary);
        }
        if row.phase != HandoverPhase::BusinessSealed || row.business_seal_digest.is_none() {
            return Err(Failure::Conflict);
        }
        let updated = tx
            .execute(
                "UPDATE handover_cuts
                 SET phase = 'business_shadow_pending',
                     shadow_phase_digest = ?4,
                     state_version = state_version + 1,
                     updated_at_ms = ?5
                 WHERE workspace_key = ?1 AND cut_id = ?2 AND state_version = ?3
                   AND is_active = 1 AND phase = 'business_sealed'",
                params![
                    binding.workspace_key(),
                    binding.cut_id().hyphenated().to_string(),
                    expected_version,
                    shadow_phase_digest,
                    now_ms,
                ],
            )
            .map_err(|_| Failure::Storage)?;
        if updated != 1 {
            return Err(Failure::Conflict);
        }
        append_audit(
            &tx,
            binding.workspace_key(),
            binding.cut_id(),
            binding.cut_epoch(),
            Some(HandoverPhase::BusinessSealed),
            HandoverPhase::BusinessShadowPending,
            AuditEventCode::BusinessShadowPending,
            None,
            Some(shadow_phase_digest),
            now_ms,
        )?;
        let refreshed =
            load_cut(&tx, binding.workspace_key(), binding.cut_id())?.ok_or(Failure::Storage)?;
        let summary = refreshed.to_summary();
        tx.commit().map_err(|_| Failure::Storage)?;
        Ok(summary)
    }

    pub(crate) fn record_business_shadow_entered(
        &mut self,
        binding: &HandoverBinding,
        shadow_phase_digest: &str,
        expected_version: i64,
        now_ms: i64,
    ) -> Result<HandoverSummary> {
        binding.validate()?;
        if !valid_hex(shadow_phase_digest, 64) || expected_version <= 0 || now_ms <= 0 {
            return Err(Failure::Invalid);
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|_| Failure::Storage)?;
        let row =
            load_cut(&tx, binding.workspace_key(), binding.cut_id())?.ok_or(Failure::Invalid)?;
        if !row.matches_binding(binding) || !row.is_active {
            return Err(Failure::Binding);
        }
        if row.state_version != expected_version {
            return Err(Failure::Conflict);
        }
        if row.phase == HandoverPhase::BusinessShadow
            && row.shadow_phase_digest.as_deref() == Some(shadow_phase_digest)
        {
            let summary = row.to_summary();
            tx.commit().map_err(|_| Failure::Storage)?;
            return Ok(summary);
        }
        if row.phase != HandoverPhase::BusinessShadowPending
            || row.shadow_phase_digest.as_deref() != Some(shadow_phase_digest)
        {
            return Err(Failure::Conflict);
        }
        let updated = tx
            .execute(
                "UPDATE handover_cuts
                 SET phase = 'business_shadow',
                     state_version = state_version + 1,
                     updated_at_ms = ?4
                 WHERE workspace_key = ?1 AND cut_id = ?2 AND state_version = ?3
                   AND is_active = 1 AND phase = 'business_shadow_pending'",
                params![
                    binding.workspace_key(),
                    binding.cut_id().hyphenated().to_string(),
                    expected_version,
                    now_ms,
                ],
            )
            .map_err(|_| Failure::Storage)?;
        if updated != 1 {
            return Err(Failure::Conflict);
        }
        append_audit(
            &tx,
            binding.workspace_key(),
            binding.cut_id(),
            binding.cut_epoch(),
            Some(HandoverPhase::BusinessShadowPending),
            HandoverPhase::BusinessShadow,
            AuditEventCode::BusinessShadowEntered,
            None,
            Some(shadow_phase_digest),
            now_ms,
        )?;
        let refreshed =
            load_cut(&tx, binding.workspace_key(), binding.cut_id())?.ok_or(Failure::Storage)?;
        let summary = refreshed.to_summary();
        tx.commit().map_err(|_| Failure::Storage)?;
        Ok(summary)
    }

    pub(crate) fn record_business_active_pending(
        &mut self,
        binding: &HandoverBinding,
        active_phase_digest: &str,
        expected_version: i64,
        now_ms: i64,
    ) -> Result<HandoverSummary> {
        binding.validate()?;
        if !valid_hex(active_phase_digest, 64) || expected_version <= 0 || now_ms <= 0 {
            return Err(Failure::Invalid);
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|_| Failure::Storage)?;
        let row =
            load_cut(&tx, binding.workspace_key(), binding.cut_id())?.ok_or(Failure::Invalid)?;
        if !row.matches_binding(binding) || !row.is_active {
            return Err(Failure::Binding);
        }
        if row.state_version != expected_version {
            return Err(Failure::Conflict);
        }
        if row.phase == HandoverPhase::BusinessActivePending
            && row.active_phase_digest.as_deref() == Some(active_phase_digest)
        {
            let summary = row.to_summary();
            tx.commit().map_err(|_| Failure::Storage)?;
            return Ok(summary);
        }
        if row.phase != HandoverPhase::BusinessShadow || row.shadow_phase_digest.is_none() {
            return Err(Failure::Conflict);
        }
        let updated = tx
            .execute(
                "UPDATE handover_cuts
                 SET phase = 'business_active_pending',
                     active_phase_digest = ?4,
                     state_version = state_version + 1,
                     updated_at_ms = ?5
                 WHERE workspace_key = ?1 AND cut_id = ?2 AND state_version = ?3
                   AND is_active = 1 AND phase = 'business_shadow'",
                params![
                    binding.workspace_key(),
                    binding.cut_id().hyphenated().to_string(),
                    expected_version,
                    active_phase_digest,
                    now_ms,
                ],
            )
            .map_err(|_| Failure::Storage)?;
        if updated != 1 {
            return Err(Failure::Conflict);
        }
        append_audit(
            &tx,
            binding.workspace_key(),
            binding.cut_id(),
            binding.cut_epoch(),
            Some(HandoverPhase::BusinessShadow),
            HandoverPhase::BusinessActivePending,
            AuditEventCode::BusinessActivePending,
            None,
            Some(active_phase_digest),
            now_ms,
        )?;
        let refreshed =
            load_cut(&tx, binding.workspace_key(), binding.cut_id())?.ok_or(Failure::Storage)?;
        let summary = refreshed.to_summary();
        tx.commit().map_err(|_| Failure::Storage)?;
        Ok(summary)
    }

    pub(crate) fn record_business_active_entered(
        &mut self,
        binding: &HandoverBinding,
        authority_epoch: i64,
        active_phase_digest: &str,
        expected_version: i64,
        now_ms: i64,
    ) -> Result<HandoverSummary> {
        binding.validate()?;
        if authority_epoch < 0
            || !valid_hex(active_phase_digest, 64)
            || expected_version <= 0
            || now_ms <= 0
        {
            return Err(Failure::Invalid);
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|_| Failure::Storage)?;
        let row =
            load_cut(&tx, binding.workspace_key(), binding.cut_id())?.ok_or(Failure::Invalid)?;
        if !row.matches_binding(binding) || !row.is_active {
            return Err(Failure::Binding);
        }
        if row.state_version != expected_version {
            return Err(Failure::Conflict);
        }
        if row.phase == HandoverPhase::SingleWriterAdmitted
            && row.active_phase_digest.as_deref() == Some(active_phase_digest)
            && row.admission_digest.as_deref() == Some(active_phase_digest)
            && row.authority_epoch == authority_epoch
        {
            let summary = row.to_summary();
            tx.commit().map_err(|_| Failure::Storage)?;
            return Ok(summary);
        }
        if row.phase != HandoverPhase::BusinessActivePending
            || row.active_phase_digest.as_deref() != Some(active_phase_digest)
        {
            return Err(Failure::Conflict);
        }
        let updated = tx
            .execute(
                "UPDATE handover_cuts
                 SET phase = 'single_writer_admitted',
                     authority_epoch = ?4,
                     admission_digest = ?5,
                     state_version = state_version + 1,
                     updated_at_ms = ?6
                 WHERE workspace_key = ?1 AND cut_id = ?2 AND state_version = ?3
                   AND is_active = 1 AND phase = 'business_active_pending'",
                params![
                    binding.workspace_key(),
                    binding.cut_id().hyphenated().to_string(),
                    expected_version,
                    authority_epoch,
                    active_phase_digest,
                    now_ms,
                ],
            )
            .map_err(|_| Failure::Storage)?;
        if updated != 1 {
            return Err(Failure::Conflict);
        }
        append_audit(
            &tx,
            binding.workspace_key(),
            binding.cut_id(),
            binding.cut_epoch(),
            Some(HandoverPhase::BusinessActivePending),
            HandoverPhase::SingleWriterAdmitted,
            AuditEventCode::SingleWriterAdmitted,
            None,
            Some(active_phase_digest),
            now_ms,
        )?;
        let refreshed =
            load_cut(&tx, binding.workspace_key(), binding.cut_id())?.ok_or(Failure::Storage)?;
        let summary = refreshed.to_summary();
        tx.commit().map_err(|_| Failure::Storage)?;
        Ok(summary)
    }

    pub(crate) fn mark_blocked(
        &mut self,
        binding: &HandoverBinding,
        failure: Failure,
        expected_version: i64,
        now_ms: i64,
    ) -> Result<HandoverSummary> {
        binding.validate()?;
        if expected_version <= 0 || now_ms <= 0 {
            return Err(Failure::Invalid);
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|_| Failure::Storage)?;
        let row =
            load_cut(&tx, binding.workspace_key(), binding.cut_id())?.ok_or(Failure::Invalid)?;
        if !row.matches_binding(binding) || !row.is_active {
            return Err(Failure::Binding);
        }
        if row.state_version != expected_version {
            return Err(Failure::Conflict);
        }
        if matches!(
            row.phase,
            HandoverPhase::SingleWriterAdmitted | HandoverPhase::BusinessActivePending
        ) {
            return Err(Failure::Conflict);
        }
        let code = failure_code(failure);
        let updated = tx
            .execute(
                "UPDATE handover_cuts
                 SET is_active = 0,
                     phase = 'blocked',
                     last_failure = ?4,
                     state_version = state_version + 1,
                     updated_at_ms = ?5
                 WHERE workspace_key = ?1 AND cut_id = ?2 AND state_version = ?3
                   AND is_active = 1
                   AND phase NOT IN ('single_writer_admitted', 'business_active_pending')",
                params![
                    binding.workspace_key(),
                    binding.cut_id().hyphenated().to_string(),
                    expected_version,
                    code,
                    now_ms,
                ],
            )
            .map_err(|_| Failure::Storage)?;
        if updated != 1 {
            return Err(Failure::Conflict);
        }
        append_audit(
            &tx,
            binding.workspace_key(),
            binding.cut_id(),
            binding.cut_epoch(),
            Some(row.phase),
            HandoverPhase::Blocked,
            AuditEventCode::CutBlocked,
            Some(code),
            None,
            now_ms,
        )?;
        let refreshed =
            load_cut(&tx, binding.workspace_key(), binding.cut_id())?.ok_or(Failure::Storage)?;
        let summary = refreshed.to_summary();
        tx.commit().map_err(|_| Failure::Storage)?;
        Ok(summary)
    }

    pub(crate) fn summary(
        &self,
        workspace_key: &str,
        cut_id: Option<Uuid>,
    ) -> Result<HandoverSummary> {
        if !valid_hex(workspace_key, 64) {
            return Err(Failure::Invalid);
        }
        let row = match cut_id {
            Some(id) => {
                if id.is_nil() {
                    return Err(Failure::Invalid);
                }
                load_cut(&self.conn, workspace_key, id)?
            }
            None => load_active_cut(&self.conn, workspace_key)?,
        }
        .ok_or(Failure::Invalid)?;
        Ok(row.to_summary())
    }

    /// Crash-recovery inspection: defaults strictly CLOSED whenever the handover
    /// phase is incomplete, ambiguous (`FreezeRequested`), or blocked.
    pub(crate) fn assess_recovery(
        &self,
        workspace_key: &str,
        cut_id: Option<Uuid>,
    ) -> Result<RecoveryAssessment> {
        let summary = self.summary(workspace_key, cut_id)?;
        let (write_authority_permitted, ambiguous, action_required) = match summary.phase {
            HandoverPhase::Prepared => (false, false, RecoveryAction::AwaitFreezeRequest),
            HandoverPhase::FreezeRequested => {
                (false, true, RecoveryAction::VerifyFrozenOrKeepClosed)
            }
            HandoverPhase::FrozenVerified => (false, false, RecoveryAction::ReconcileFrozenShadow),
            HandoverPhase::ShadowReconciled => (false, false, RecoveryAction::VerifyBusinessSeal),
            HandoverPhase::BusinessSealed => (false, false, RecoveryAction::EnterBusinessShadow),
            HandoverPhase::BusinessShadowPending => {
                (false, true, RecoveryAction::ReconcileBusinessShadow)
            }
            HandoverPhase::BusinessShadow => {
                (false, false, RecoveryAction::ActivateBusinessRustActive)
            }
            HandoverPhase::BusinessActivePending => {
                (false, true, RecoveryAction::ReconcileBusinessActive)
            }
            HandoverPhase::SingleWriterAdmitted => {
                (true, false, RecoveryAction::ReadDualRustLeases)
            }
            HandoverPhase::Blocked => (false, true, RecoveryAction::InspectBlockedCut),
        };
        Ok(RecoveryAssessment {
            phase: summary.phase,
            write_authority_permitted,
            ambiguous,
            action_required,
            summary,
        })
    }

    pub(crate) fn audit_log(
        &self,
        workspace_key: &str,
        cut_id: Option<Uuid>,
    ) -> Result<Vec<HandoverAuditEntry>> {
        if !valid_hex(workspace_key, 64) {
            return Err(Failure::Invalid);
        }
        let mut entries = Vec::new();
        let decode_entry = |row: &Row<'_>| -> Result<HandoverAuditEntry> {
            let from_raw: Option<String> = row.get(4).map_err(|_| Failure::Integrity)?;
            let to_raw: String = row.get(5).map_err(|_| Failure::Integrity)?;
            let ev_raw: String = row.get(6).map_err(|_| Failure::Integrity)?;
            Ok(HandoverAuditEntry {
                seq: row.get(0).map_err(|_| Failure::Integrity)?,
                workspace_key: row.get(1).map_err(|_| Failure::Integrity)?,
                cut_id: parse_uuid_col(row, 2)?,
                cut_epoch: row.get(3).map_err(|_| Failure::Integrity)?,
                from_phase: from_raw.as_deref().map(HandoverPhase::parse).transpose()?,
                to_phase: HandoverPhase::parse(&to_raw)?,
                event: AuditEventCode::parse(&ev_raw)?,
                failure: row.get(7).map_err(|_| Failure::Integrity)?,
                digest_ref: row.get(8).map_err(|_| Failure::Integrity)?,
                at_ms: row.get(9).map_err(|_| Failure::Integrity)?,
            })
        };
        match cut_id {
            Some(id) => {
                if id.is_nil() {
                    return Err(Failure::Invalid);
                }
                let mut stmt = self
                    .conn
                    .prepare(
                        "SELECT seq, workspace_key, cut_id, cut_epoch, from_phase, to_phase,
                                event, failure, digest_ref, at_ms
                         FROM handover_audit_log
                         WHERE workspace_key = ?1 AND cut_id = ?2
                         ORDER BY seq ASC",
                    )
                    .map_err(|_| Failure::Storage)?;
                let mut rows = stmt
                    .query(params![workspace_key, id.hyphenated().to_string()])
                    .map_err(|_| Failure::Storage)?;
                while let Some(r) = rows.next().map_err(|_| Failure::Storage)? {
                    entries.push(decode_entry(r)?);
                }
            }
            None => {
                let mut stmt = self
                    .conn
                    .prepare(
                        "SELECT seq, workspace_key, cut_id, cut_epoch, from_phase, to_phase,
                                event, failure, digest_ref, at_ms
                         FROM handover_audit_log
                         WHERE workspace_key = ?1
                         ORDER BY seq ASC",
                    )
                    .map_err(|_| Failure::Storage)?;
                let mut rows = stmt
                    .query(params![workspace_key])
                    .map_err(|_| Failure::Storage)?;
                while let Some(r) = rows.next().map_err(|_| Failure::Storage)? {
                    entries.push(decode_entry(r)?);
                }
            }
        }
        Ok(entries)
    }
}
