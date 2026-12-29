use super::super::Checkpoint;
use super::{
    ConsumeOptions, FullTableReason, MAX_AT_MS, ReaderError, RebuildReason, RejectReason, RowScope,
    SourceBatch, TableChange, TableOps,
    validate::{ValidatedSource, map_sqlite_error},
};
use ring::digest::{Context, SHA256};
use rusqlite::{Connection, params};
use std::collections::{BTreeMap, BTreeSet};

const BATCH_ID_DOMAIN: &[u8] = b"nex.forward.cdc.batch.v1\0";

pub(super) fn compute_batch_id(from: &Checkpoint, to: &Checkpoint) -> String {
    let mut ctx = Context::new(&SHA256);
    ctx.update(BATCH_ID_DOMAIN);
    ctx.update(to.core.workspace_key.as_bytes());
    ctx.update(b"\0");
    ctx.update(to.core.generation.as_bytes());
    ctx.update(b"\0");
    ctx.update(&from.core.schema_version.to_be_bytes());
    ctx.update(&from.core.seq.to_be_bytes());
    ctx.update(&to.core.seq.to_be_bytes());
    ctx.update(&from.runtime.schema_version.to_be_bytes());
    ctx.update(&from.runtime.seq.to_be_bytes());
    ctx.update(&to.runtime.seq.to_be_bytes());

    let digest = ctx.finish();
    let mut hex = String::with_capacity(64);
    for byte in digest.as_ref() {
        use std::fmt::Write;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    hex
}

pub(super) fn read_source_batch(
    db: &Connection,
    validated: &ValidatedSource,
    prior_seq: i64,
    options: &ConsumeOptions,
    known_tables: Option<&BTreeSet<String>>,
    remaining_hint_budget: &mut usize,
) -> Result<SourceBatch, ReaderError> {
    let meta = &validated.meta;
    if prior_seq < meta.floor {
        return Err(ReaderError::Rebuild(RebuildReason::CursorBelowFloor));
    }
    if prior_seq > meta.head {
        return Err(ReaderError::Rebuild(RebuildReason::CursorAheadOfHead));
    }

    if prior_seq == meta.head {
        return Ok(SourceBatch {
            source: meta.source,
            from_seq: prior_seq,
            to_seq: meta.head,
            floor: meta.floor,
            event_count: 0,
            min_at_ms: None,
            max_at_ms: None,
            tables: BTreeMap::new(),
        });
    }

    let page_limit = i64::try_from(options.page_size)
        .map_err(|_| ReaderError::Rejected(RejectReason::InvalidConfig))?;

    let mut stmt = db
        .prepare(
            "SELECT seq, table_name, op, old_rowid, new_rowid, at_ms \
             FROM main.__nex_cdc_events \
             WHERE seq > ?1 AND seq <= ?2 \
             ORDER BY seq ASC \
             LIMIT ?3",
        )
        .map_err(map_sqlite_error)?;

    let mut cursor = prior_seq;
    let mut expected_seq = prior_seq
        .checked_add(1)
        .ok_or(ReaderError::Rebuild(RebuildReason::MetaCorrupt))?;
    let mut event_count: u64 = 0;
    let mut min_at_ms: Option<i64> = None;
    let mut max_at_ms: Option<i64> = None;
    let mut tables: BTreeMap<String, TableChange> = BTreeMap::new();

    while cursor < meta.head {
        let mut rows = stmt
            .query(params![cursor, meta.head, page_limit])
            .map_err(map_sqlite_error)?;
        let mut page_rows: usize = 0;

        while let Some(row) = rows.next().map_err(map_sqlite_error)? {
            page_rows += 1;
            let seq: i64 = row.get(0).map_err(map_sqlite_error)?;
            let table_name: String = row.get(1).map_err(map_sqlite_error)?;
            let op: String = row.get(2).map_err(map_sqlite_error)?;
            let old_rowid: Option<i64> = row.get(3).map_err(map_sqlite_error)?;
            let new_rowid: Option<i64> = row.get(4).map_err(map_sqlite_error)?;
            let at_ms: i64 = row.get(5).map_err(map_sqlite_error)?;

            if seq < expected_seq {
                return Err(ReaderError::Rebuild(RebuildReason::SequenceDuplicate));
            }
            if seq > expected_seq {
                return Err(ReaderError::Rebuild(RebuildReason::SequenceGap));
            }
            if !(1..=MAX_AT_MS).contains(&at_ms) {
                return Err(ReaderError::Rebuild(RebuildReason::InvalidEventMetadata));
            }
            let Some(table_info) = validated.user_tables.get(&table_name) else {
                return Err(ReaderError::Rebuild(RebuildReason::InvalidEventMetadata));
            };
            if let Some(known) = known_tables
                && !known.contains(&table_name)
            {
                return Err(ReaderError::Rejected(RejectReason::UnknownTable));
            }

            let hint = classify_event(&op, old_rowid, new_rowid, table_info.without_rowid)?;
            fold_event(
                &mut tables,
                table_name,
                seq,
                &op,
                hint,
                options.max_row_hints_per_table,
                remaining_hint_budget,
            );

            min_at_ms = Some(min_at_ms.map_or(at_ms, |m| m.min(at_ms)));
            max_at_ms = Some(max_at_ms.map_or(at_ms, |m| m.max(at_ms)));
            event_count = event_count
                .checked_add(1)
                .ok_or(ReaderError::Rejected(RejectReason::BatchLimitExceeded))?;
            cursor = seq;
            expected_seq = seq
                .checked_add(1)
                .ok_or(ReaderError::Rebuild(RebuildReason::MetaCorrupt))?;
        }

        if page_rows == 0 {
            return Err(ReaderError::Rebuild(RebuildReason::SequenceGap));
        }
        if page_rows < options.page_size && cursor < meta.head {
            return Err(ReaderError::Rebuild(RebuildReason::SequenceGap));
        }
    }

    let expected_count = u64::try_from(
        meta.head
            .checked_sub(prior_seq)
            .ok_or(ReaderError::Rebuild(RebuildReason::CursorAheadOfHead))?,
    )
    .map_err(|_| ReaderError::Rebuild(RebuildReason::MetaCorrupt))?;

    if cursor != meta.head || event_count != expected_count {
        return Err(ReaderError::Rebuild(RebuildReason::SequenceGap));
    }

    Ok(SourceBatch {
        source: meta.source,
        from_seq: prior_seq,
        to_seq: meta.head,
        floor: meta.floor,
        event_count,
        min_at_ms,
        max_at_ms,
        tables,
    })
}

enum EventRowHint {
    RowId(i64),
    FullTable(FullTableReason),
}

fn classify_event(
    op: &str,
    old_rowid: Option<i64>,
    new_rowid: Option<i64>,
    without_rowid: bool,
) -> Result<EventRowHint, ReaderError> {
    match op {
        "I" => {
            if old_rowid.is_some() {
                return Err(ReaderError::Rebuild(RebuildReason::InvalidEventMetadata));
            }
            if without_rowid {
                Ok(EventRowHint::FullTable(FullTableReason::WithoutRowId))
            } else if let Some(id) = new_rowid {
                Ok(EventRowHint::RowId(id))
            } else {
                Ok(EventRowHint::FullTable(FullTableReason::MissingRowIdHint))
            }
        }
        "D" => {
            if new_rowid.is_some() {
                return Err(ReaderError::Rebuild(RebuildReason::InvalidEventMetadata));
            }
            if without_rowid {
                Ok(EventRowHint::FullTable(FullTableReason::WithoutRowId))
            } else if let Some(id) = old_rowid {
                Ok(EventRowHint::RowId(id))
            } else {
                Ok(EventRowHint::FullTable(FullTableReason::MissingRowIdHint))
            }
        }
        "U" => {
            if without_rowid {
                Ok(EventRowHint::FullTable(FullTableReason::WithoutRowId))
            } else {
                match (old_rowid, new_rowid) {
                    (Some(old), Some(new)) if old == new => Ok(EventRowHint::RowId(new)),
                    (Some(_), Some(_)) => {
                        Ok(EventRowHint::FullTable(FullTableReason::RowIdChanged))
                    }
                    _ => Ok(EventRowHint::FullTable(FullTableReason::MissingRowIdHint)),
                }
            }
        }
        _ => Err(ReaderError::Rebuild(RebuildReason::InvalidEventMetadata)),
    }
}

fn fold_event(
    tables: &mut BTreeMap<String, TableChange>,
    table_name: String,
    seq: i64,
    op: &str,
    hint: EventRowHint,
    max_per_table: usize,
    remaining_hint_budget: &mut usize,
) {
    let entry = tables.entry(table_name).or_insert_with(|| TableChange {
        ops: TableOps::default(),
        min_seq: seq,
        max_seq: seq,
        scope: RowScope::RowIds(BTreeSet::new()),
    });
    entry.min_seq = entry.min_seq.min(seq);
    entry.max_seq = entry.max_seq.max(seq);
    match op {
        "I" => entry.ops.inserts = entry.ops.inserts.saturating_add(1),
        "U" => entry.ops.updates = entry.ops.updates.saturating_add(1),
        "D" => entry.ops.deletes = entry.ops.deletes.saturating_add(1),
        _ => {}
    }

    match hint {
        EventRowHint::FullTable(reason) => {
            if let RowScope::RowIds(ids) = &mut entry.scope {
                *remaining_hint_budget = remaining_hint_budget.saturating_add(ids.len());
                entry.scope = RowScope::FullTable(reason);
            }
        }
        EventRowHint::RowId(rowid) => {
            if let RowScope::RowIds(ids) = &mut entry.scope {
                if ids.contains(&rowid) {
                    return;
                }
                if ids.len() >= max_per_table || *remaining_hint_budget == 0 {
                    *remaining_hint_budget = remaining_hint_budget.saturating_add(ids.len());
                    entry.scope = RowScope::FullTable(FullTableReason::HintBudgetExceeded);
                    return;
                }
                ids.insert(rowid);
                *remaining_hint_budget -= 1;
            }
        }
    }
}
