use super::super::{Checkpoint, Source, Watermark};
use super::{
    CDC_VERSION, MAX_MAX_EVENTS, MIN_MAX_EVENTS, ReaderError, RebuildReason, RejectReason,
};
use rusqlite::{Connection, ErrorCode};
use std::collections::{BTreeMap, BTreeSet};

pub(super) const META_TABLE: &str = "__nex_cdc_meta";
pub(super) const EVENTS_TABLE: &str = "__nex_cdc_events";
const CDC_PREFIX: &str = "__nex_cdc_";
const SQLITE_PREFIX: &str = "sqlite_";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct TableInfo {
    pub without_rowid: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct MetaRow {
    pub source: Source,
    pub workspace_key: String,
    pub generation: String,
    pub schema_version: i64,
    pub head: i64,
    pub floor: i64,
}

pub(super) struct ValidatedSource {
    pub meta: MetaRow,
    pub user_tables: BTreeMap<String, TableInfo>,
}

impl ValidatedSource {
    pub(super) fn watermark(&self) -> Watermark {
        Watermark {
            source: self.meta.source,
            workspace_key: self.meta.workspace_key.clone(),
            generation: self.meta.generation.clone(),
            schema_version: self.meta.schema_version,
            seq: self.meta.head,
        }
    }
}

pub(super) fn map_sqlite_error(err: rusqlite::Error) -> ReaderError {
    match err.sqlite_error_code() {
        Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked) => ReaderError::Busy,
        _ => match err {
            rusqlite::Error::InvalidColumnType(..) => {
                ReaderError::Rebuild(RebuildReason::TableSchemaMismatch)
            }
            _ => ReaderError::Rejected(RejectReason::SourceIo),
        },
    }
}

pub(super) fn is_hex_lower(value: &str, len: usize) -> bool {
    value.len() == len
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub(super) fn validate_workspace_key(workspace_key: &str) -> Result<(), ReaderError> {
    if !is_hex_lower(workspace_key, 64) {
        return Err(ReaderError::Rejected(RejectReason::InvalidWorkspaceKey));
    }
    Ok(())
}

pub(super) fn validate_prior_checkpoint(
    prior: &Checkpoint,
    workspace_key: &str,
) -> Result<(), ReaderError> {
    if !prior.valid() {
        return Err(ReaderError::Rejected(RejectReason::InvalidCheckpoint));
    }
    if prior.core.workspace_key != workspace_key || prior.runtime.workspace_key != workspace_key {
        return Err(ReaderError::Rejected(RejectReason::WorkspaceMismatch));
    }
    Ok(())
}

pub(super) fn validate_stream_progression(
    meta: &MetaRow,
    prior: &Watermark,
) -> Result<(), ReaderError> {
    if prior.source != meta.source {
        return Err(ReaderError::Rejected(RejectReason::InvalidCheckpoint));
    }
    if prior.workspace_key != meta.workspace_key {
        return Err(ReaderError::Rejected(RejectReason::WorkspaceMismatch));
    }
    if prior.generation != meta.generation {
        return Err(ReaderError::Rebuild(RebuildReason::GenerationMismatch));
    }
    if prior.schema_version != meta.schema_version {
        return Err(ReaderError::Rebuild(RebuildReason::SchemaVersionChanged));
    }
    if prior.seq < meta.floor {
        return Err(ReaderError::Rebuild(RebuildReason::CursorBelowFloor));
    }
    if prior.seq > meta.head {
        return Err(ReaderError::Rebuild(RebuildReason::CursorAheadOfHead));
    }
    Ok(())
}

pub(super) fn validate_source(
    db: &Connection,
    source: Source,
    workspace_key: &str,
    known_tables: Option<&BTreeSet<String>>,
) -> Result<ValidatedSource, ReaderError> {
    validate_workspace_key(workspace_key)?;
    if db.is_autocommit() {
        return Err(ReaderError::Rejected(RejectReason::TransactionRequired));
    }

    let user_tables = inspect_tables(db, known_tables)?;
    verify_meta_table_schema(db)?;
    verify_events_table_schema(db)?;

    let actual_schema_version = read_schema_version(db)?;
    let meta = read_and_validate_meta(db, source, workspace_key, actual_schema_version)?;

    verify_trigger_coverage(db, &user_tables)?;
    verify_event_bounds(db, &meta)?;

    Ok(ValidatedSource { meta, user_tables })
}

fn inspect_tables(
    db: &Connection,
    known_tables: Option<&BTreeSet<String>>,
) -> Result<BTreeMap<String, TableInfo>, ReaderError> {
    let mut stmt = db
        .prepare("SELECT name, type, wr, strict FROM pragma_table_list WHERE schema = 'main'")
        .map_err(map_sqlite_error)?;
    let mut rows = stmt.query([]).map_err(map_sqlite_error)?;

    let mut has_meta = false;
    let mut has_events = false;
    let mut user_tables = BTreeMap::new();

    while let Some(row) = rows.next().map_err(map_sqlite_error)? {
        let name: String = row.get(0).map_err(map_sqlite_error)?;
        let kind: String = row.get(1).map_err(map_sqlite_error)?;
        let wr: i64 = row.get(2).map_err(map_sqlite_error)?;
        let strict: i64 = row.get(3).map_err(map_sqlite_error)?;

        if name == META_TABLE {
            if kind != "table" || wr != 0 || strict != 1 {
                return Err(ReaderError::Rebuild(RebuildReason::TableSchemaMismatch));
            }
            has_meta = true;
            continue;
        }
        if name == EVENTS_TABLE {
            if kind != "table" || wr != 0 || strict != 1 {
                return Err(ReaderError::Rebuild(RebuildReason::TableSchemaMismatch));
            }
            has_events = true;
            continue;
        }
        if name.starts_with(CDC_PREFIX) {
            return Err(ReaderError::Rebuild(RebuildReason::TableSchemaMismatch));
        }
        if name.starts_with(SQLITE_PREFIX) || kind != "table" {
            continue;
        }
        if let Some(known) = known_tables
            && !known.contains(&name)
        {
            return Err(ReaderError::Rejected(RejectReason::UnknownTable));
        }
        user_tables.insert(
            name,
            TableInfo {
                without_rowid: wr != 0,
            },
        );
    }

    if !has_meta || !has_events {
        return Err(ReaderError::Rebuild(RebuildReason::NotInitialized));
    }

    Ok(user_tables)
}

#[derive(Debug, PartialEq, Eq)]
struct ColumnSpec {
    name: &'static str,
    col_type: &'static str,
    notnull: Option<bool>,
    pk: i64,
}

fn verify_table_columns(
    db: &Connection,
    pragma_sql: &str,
    expected: &[ColumnSpec],
) -> Result<(), ReaderError> {
    let mut stmt = db.prepare(pragma_sql).map_err(map_sqlite_error)?;
    let mut rows = stmt.query([]).map_err(map_sqlite_error)?;
    let mut actual: BTreeMap<String, (String, bool, i64)> = BTreeMap::new();

    while let Some(row) = rows.next().map_err(map_sqlite_error)? {
        let name: String = row.get(1).map_err(map_sqlite_error)?;
        let col_type: String = row.get(2).map_err(map_sqlite_error)?;
        let notnull: i64 = row.get(3).map_err(map_sqlite_error)?;
        let pk: i64 = row.get(5).map_err(map_sqlite_error)?;
        actual.insert(name, (col_type, notnull != 0, pk));
    }

    if actual.len() != expected.len() {
        return Err(ReaderError::Rebuild(RebuildReason::TableSchemaMismatch));
    }

    for spec in expected {
        let Some((col_type, notnull, pk)) = actual.get(spec.name) else {
            return Err(ReaderError::Rebuild(RebuildReason::TableSchemaMismatch));
        };
        if !col_type.eq_ignore_ascii_case(spec.col_type) || *pk != spec.pk {
            return Err(ReaderError::Rebuild(RebuildReason::TableSchemaMismatch));
        }
        if let Some(want_notnull) = spec.notnull
            && *notnull != want_notnull
        {
            return Err(ReaderError::Rebuild(RebuildReason::TableSchemaMismatch));
        }
    }

    Ok(())
}

fn verify_meta_table_schema(db: &Connection) -> Result<(), ReaderError> {
    const EXPECTED: &[ColumnSpec] = &[
        ColumnSpec {
            name: "id",
            col_type: "INTEGER",
            notnull: None,
            pk: 1,
        },
        ColumnSpec {
            name: "version",
            col_type: "INTEGER",
            notnull: Some(true),
            pk: 0,
        },
        ColumnSpec {
            name: "source",
            col_type: "TEXT",
            notnull: Some(true),
            pk: 0,
        },
        ColumnSpec {
            name: "workspace_key",
            col_type: "TEXT",
            notnull: Some(true),
            pk: 0,
        },
        ColumnSpec {
            name: "generation",
            col_type: "TEXT",
            notnull: Some(true),
            pk: 0,
        },
        ColumnSpec {
            name: "schema_version",
            col_type: "INTEGER",
            notnull: Some(true),
            pk: 0,
        },
        ColumnSpec {
            name: "head",
            col_type: "INTEGER",
            notnull: Some(true),
            pk: 0,
        },
        ColumnSpec {
            name: "floor",
            col_type: "INTEGER",
            notnull: Some(true),
            pk: 0,
        },
        ColumnSpec {
            name: "max_events",
            col_type: "INTEGER",
            notnull: Some(true),
            pk: 0,
        },
        ColumnSpec {
            name: "state",
            col_type: "TEXT",
            notnull: Some(true),
            pk: 0,
        },
    ];
    verify_table_columns(db, "PRAGMA main.table_info('__nex_cdc_meta')", EXPECTED)
}

fn verify_events_table_schema(db: &Connection) -> Result<(), ReaderError> {
    const EXPECTED: &[ColumnSpec] = &[
        ColumnSpec {
            name: "seq",
            col_type: "INTEGER",
            notnull: None,
            pk: 1,
        },
        ColumnSpec {
            name: "table_name",
            col_type: "TEXT",
            notnull: Some(true),
            pk: 0,
        },
        ColumnSpec {
            name: "op",
            col_type: "TEXT",
            notnull: Some(true),
            pk: 0,
        },
        ColumnSpec {
            name: "old_rowid",
            col_type: "INTEGER",
            notnull: Some(false),
            pk: 0,
        },
        ColumnSpec {
            name: "new_rowid",
            col_type: "INTEGER",
            notnull: Some(false),
            pk: 0,
        },
        ColumnSpec {
            name: "at_ms",
            col_type: "INTEGER",
            notnull: Some(true),
            pk: 0,
        },
    ];
    verify_table_columns(db, "PRAGMA main.table_info('__nex_cdc_events')", EXPECTED)
}

fn read_schema_version(db: &Connection) -> Result<i64, ReaderError> {
    let version: i64 = db
        .query_row("PRAGMA main.schema_version", [], |row| row.get(0))
        .map_err(map_sqlite_error)?;
    if version < 0 {
        return Err(ReaderError::Rebuild(RebuildReason::MetaCorrupt));
    }
    Ok(version)
}

fn read_and_validate_meta(
    db: &Connection,
    expected_source: Source,
    expected_workspace_key: &str,
    actual_schema_version: i64,
) -> Result<MetaRow, ReaderError> {
    let mut stmt = db
        .prepare(
            "SELECT id, version, source, workspace_key, generation, schema_version, \
             head, floor, max_events, state FROM main.__nex_cdc_meta LIMIT 2",
        )
        .map_err(map_sqlite_error)?;
    let mut rows = stmt.query([]).map_err(map_sqlite_error)?;

    let Some(first) = rows.next().map_err(map_sqlite_error)? else {
        return Err(ReaderError::Rebuild(RebuildReason::NotInitialized));
    };

    let id: i64 = first.get(0).map_err(map_sqlite_error)?;
    let version: i64 = first.get(1).map_err(map_sqlite_error)?;
    let source_name: String = first.get(2).map_err(map_sqlite_error)?;
    let workspace_key: String = first.get(3).map_err(map_sqlite_error)?;
    let generation: String = first.get(4).map_err(map_sqlite_error)?;
    let schema_version: i64 = first.get(5).map_err(map_sqlite_error)?;
    let head: i64 = first.get(6).map_err(map_sqlite_error)?;
    let floor: i64 = first.get(7).map_err(map_sqlite_error)?;
    let max_events: i64 = first.get(8).map_err(map_sqlite_error)?;
    let state: String = first.get(9).map_err(map_sqlite_error)?;

    if rows.next().map_err(map_sqlite_error)?.is_some() {
        return Err(ReaderError::Rebuild(RebuildReason::MetaCorrupt));
    }

    if id != 1 {
        return Err(ReaderError::Rebuild(RebuildReason::MetaCorrupt));
    }
    if version != CDC_VERSION {
        return Err(ReaderError::Rejected(RejectReason::UnsupportedVersion));
    }
    if source_name != expected_source.name() {
        return Err(ReaderError::Rebuild(RebuildReason::SourceMismatch));
    }
    if !is_hex_lower(&workspace_key, 64) || workspace_key != expected_workspace_key {
        return Err(ReaderError::Rebuild(RebuildReason::WorkspaceMismatch));
    }
    if !is_hex_lower(&generation, 32) {
        return Err(ReaderError::Rebuild(RebuildReason::MetaCorrupt));
    }
    if schema_version < 0 || schema_version != actual_schema_version {
        return Err(ReaderError::Rebuild(RebuildReason::SchemaVersionChanged));
    }
    if !(MIN_MAX_EVENTS..=MAX_MAX_EVENTS).contains(&max_events) {
        return Err(ReaderError::Rebuild(RebuildReason::MetaCorrupt));
    }
    if floor < 0 || head < floor {
        return Err(ReaderError::Rebuild(RebuildReason::MetaCorrupt));
    }
    match state.as_str() {
        "active" => {}
        "overflow" => return Err(ReaderError::Rebuild(RebuildReason::StateOverflow)),
        "paused" => return Err(ReaderError::Rebuild(RebuildReason::StatePaused)),
        _ => return Err(ReaderError::Rebuild(RebuildReason::InvalidState)),
    }
    let pending = head
        .checked_sub(floor)
        .ok_or(ReaderError::Rebuild(RebuildReason::MetaCorrupt))?;
    if pending > max_events {
        return Err(ReaderError::Rebuild(RebuildReason::MetaCorrupt));
    }

    Ok(MetaRow {
        source: expected_source,
        workspace_key,
        generation,
        schema_version,
        head,
        floor,
    })
}

fn verify_trigger_coverage(
    db: &Connection,
    user_tables: &BTreeMap<String, TableInfo>,
) -> Result<(), ReaderError> {
    let mut expected: BTreeMap<String, (&str, &str)> = BTreeMap::new();
    for table in user_tables.keys() {
        expected.insert(format!("__nex_cdc_i_{table}"), (table.as_str(), "INSERT"));
        expected.insert(format!("__nex_cdc_u_{table}"), (table.as_str(), "UPDATE"));
        expected.insert(format!("__nex_cdc_d_{table}"), (table.as_str(), "DELETE"));
    }

    let mut stmt = db
        .prepare(
            "SELECT name, tbl_name, sql FROM main.sqlite_schema \
             WHERE type = 'trigger' AND name GLOB '__nex_cdc_*'",
        )
        .map_err(map_sqlite_error)?;
    let mut rows = stmt.query([]).map_err(map_sqlite_error)?;

    let mut seen: BTreeSet<String> = BTreeSet::new();
    while let Some(row) = rows.next().map_err(map_sqlite_error)? {
        let name: String = row.get(0).map_err(map_sqlite_error)?;
        let tbl_name: String = row.get(1).map_err(map_sqlite_error)?;
        let sql: Option<String> = row.get(2).map_err(map_sqlite_error)?;

        let Some(&(expected_table, expected_op)) = expected.get(&name) else {
            return Err(ReaderError::Rebuild(RebuildReason::TriggerCoverageMismatch));
        };
        if tbl_name != expected_table {
            return Err(ReaderError::Rebuild(RebuildReason::TriggerCoverageMismatch));
        }
        let Some(sql) = sql else {
            return Err(ReaderError::Rebuild(RebuildReason::TriggerCoverageMismatch));
        };
        let upper = sql.to_ascii_uppercase();
        if !upper.contains(expected_op)
            || !upper.contains("__NEX_CDC_META")
            || !upper.contains("__NEX_CDC_EVENTS")
        {
            return Err(ReaderError::Rebuild(RebuildReason::TriggerCoverageMismatch));
        }
        if !seen.insert(name) {
            return Err(ReaderError::Rebuild(RebuildReason::TriggerCoverageMismatch));
        }
    }

    if seen.len() != expected.len() {
        return Err(ReaderError::Rebuild(RebuildReason::TriggerCoverageMismatch));
    }

    Ok(())
}

fn verify_event_bounds(db: &Connection, meta: &MetaRow) -> Result<(), ReaderError> {
    // seq is an INTEGER PRIMARY KEY: exact bounds and cardinality prove no gaps.
    let (first, last, count): (Option<i64>, Option<i64>, i64) = db
        .query_row(
            "SELECT (SELECT min(seq) FROM main.__nex_cdc_events),
                (SELECT max(seq) FROM main.__nex_cdc_events),
                (SELECT count(*) FROM main.__nex_cdc_events)",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .map_err(map_sqlite_error)?;
    if first.is_some_and(|seq| seq <= 0) {
        return Err(ReaderError::Rebuild(RebuildReason::InvalidEventMetadata));
    }
    if last.is_some_and(|seq| seq > meta.head) {
        return Err(ReaderError::Rebuild(RebuildReason::MetaCorrupt));
    }
    if count != meta.head - meta.floor
        || (count > 0 && (first != meta.floor.checked_add(1) || last != Some(meta.head)))
    {
        return Err(ReaderError::Rebuild(RebuildReason::SequenceGap));
    }
    Ok(())
}
