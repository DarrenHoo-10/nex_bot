use super::*;
use rusqlite::{Connection, params};

const WORKSPACE_KEY: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const GENERATION: &str = "abcdef0123456789abcdef0123456789";

fn setup_cdc_db(source: Source, user_tables_sql: &[(&str, &str)], max_events: i64) -> Connection {
    let db = Connection::open_in_memory().unwrap();
    db.execute_batch(
        "CREATE TABLE __nex_cdc_meta (
            id INTEGER PRIMARY KEY CHECK(id=1),
            version INTEGER NOT NULL,
            source TEXT NOT NULL,
            workspace_key TEXT NOT NULL,
            generation TEXT NOT NULL,
            schema_version INTEGER NOT NULL,
            head INTEGER NOT NULL,
            floor INTEGER NOT NULL,
            max_events INTEGER NOT NULL,
            state TEXT NOT NULL
        ) STRICT;
        CREATE TABLE __nex_cdc_events (
            seq INTEGER PRIMARY KEY,
            table_name TEXT NOT NULL,
            op TEXT NOT NULL,
            old_rowid INTEGER,
            new_rowid INTEGER,
            at_ms INTEGER NOT NULL
        ) STRICT;",
    )
    .unwrap();

    for &(table, create_sql) in user_tables_sql {
        db.execute_batch(create_sql).unwrap();
        let trigger_sql = format!(
            "CREATE TRIGGER \"__nex_cdc_i_{table}\" AFTER INSERT ON \"{table}\" \
             WHEN (SELECT state FROM __nex_cdc_meta WHERE id=1)='active' \
             BEGIN \
               UPDATE __nex_cdc_meta SET head=head+1 WHERE id=1; \
               INSERT INTO __nex_cdc_events(seq,table_name,op,old_rowid,new_rowid,at_ms) \
                 VALUES((SELECT head FROM __nex_cdc_meta WHERE id=1),'{table}','I',NULL,NEW.rowid,1700000000000); \
             END;
             CREATE TRIGGER \"__nex_cdc_u_{table}\" AFTER UPDATE ON \"{table}\" \
             WHEN (SELECT state FROM __nex_cdc_meta WHERE id=1)='active' \
             BEGIN \
               UPDATE __nex_cdc_meta SET head=head+1 WHERE id=1; \
               INSERT INTO __nex_cdc_events(seq,table_name,op,old_rowid,new_rowid,at_ms) \
                 VALUES((SELECT head FROM __nex_cdc_meta WHERE id=1),'{table}','U',OLD.rowid,NEW.rowid,1700000000000); \
             END;
             CREATE TRIGGER \"__nex_cdc_d_{table}\" AFTER DELETE ON \"{table}\" \
             WHEN (SELECT state FROM __nex_cdc_meta WHERE id=1)='active' \
             BEGIN \
               UPDATE __nex_cdc_meta SET head=head+1 WHERE id=1; \
               INSERT INTO __nex_cdc_events(seq,table_name,op,old_rowid,new_rowid,at_ms) \
                 VALUES((SELECT head FROM __nex_cdc_meta WHERE id=1),'{table}','D',OLD.rowid,NULL,1700000000000); \
             END;"
        );
        if create_sql.to_ascii_uppercase().contains("WITHOUT ROWID") {
            let wr_triggers = format!(
                "CREATE TRIGGER \"__nex_cdc_i_{table}\" AFTER INSERT ON \"{table}\" \
                 WHEN (SELECT state FROM __nex_cdc_meta WHERE id=1)='active' \
                 BEGIN \
                   UPDATE __nex_cdc_meta SET head=head+1 WHERE id=1; \
                   INSERT INTO __nex_cdc_events(seq,table_name,op,old_rowid,new_rowid,at_ms) \
                     VALUES((SELECT head FROM __nex_cdc_meta WHERE id=1),'{table}','I',NULL,NULL,1700000000000); \
                 END;
                 CREATE TRIGGER \"__nex_cdc_u_{table}\" AFTER UPDATE ON \"{table}\" \
                 WHEN (SELECT state FROM __nex_cdc_meta WHERE id=1)='active' \
                 BEGIN \
                   UPDATE __nex_cdc_meta SET head=head+1 WHERE id=1; \
                   INSERT INTO __nex_cdc_events(seq,table_name,op,old_rowid,new_rowid,at_ms) \
                     VALUES((SELECT head FROM __nex_cdc_meta WHERE id=1),'{table}','U',NULL,NULL,1700000000000); \
                 END;
                 CREATE TRIGGER \"__nex_cdc_d_{table}\" AFTER DELETE ON \"{table}\" \
                 WHEN (SELECT state FROM __nex_cdc_meta WHERE id=1)='active' \
                 BEGIN \
                   UPDATE __nex_cdc_meta SET head=head+1 WHERE id=1; \
                   INSERT INTO __nex_cdc_events(seq,table_name,op,old_rowid,new_rowid,at_ms) \
                     VALUES((SELECT head FROM __nex_cdc_meta WHERE id=1),'{table}','D',NULL,NULL,1700000000000); \
                 END;"
            );
            db.execute_batch(&wr_triggers).unwrap();
        } else {
            db.execute_batch(&trigger_sql).unwrap();
        }
    }

    let sv: i64 = db
        .query_row("PRAGMA main.schema_version", [], |r| r.get(0))
        .unwrap();
    db.execute(
        "INSERT INTO __nex_cdc_meta(id,version,source,workspace_key,generation,schema_version,head,floor,max_events,state) \
         VALUES(1,1,?1,?2,?3,?4,0,0,?5,'active')",
        params![source.name(), WORKSPACE_KEY, GENERATION, sv, max_events],
    )
    .unwrap();
    db
}

fn push_event(
    db: &Connection,
    seq: i64,
    table: &str,
    op: &str,
    old_rowid: Option<i64>,
    new_rowid: Option<i64>,
    at_ms: i64,
) {
    db.execute(
        "INSERT INTO __nex_cdc_events(seq,table_name,op,old_rowid,new_rowid,at_ms) \
         VALUES(?1,?2,?3,?4,?5,?6)",
        params![seq, table, op, old_rowid, new_rowid, at_ms],
    )
    .unwrap();
    db.execute("UPDATE __nex_cdc_meta SET head=?1 WHERE id=1", [seq])
        .unwrap();
}

#[test]
fn watermark_requires_pinned_transaction_and_validates_active_meta() {
    let db = setup_cdc_db(
        Source::Core,
        &[(
            "notes",
            "CREATE TABLE notes(id INTEGER PRIMARY KEY, body TEXT)",
        )],
        100,
    );
    assert_eq!(
        watermark(&db, Source::Core, WORKSPACE_KEY).err(),
        Some(ReaderError::Rejected(RejectReason::TransactionRequired))
    );

    db.execute_batch("BEGIN").unwrap();
    let wm = watermark(&db, Source::Core, WORKSPACE_KEY).unwrap();
    assert!(wm.valid());
    assert_eq!(wm.source, Source::Core);
    assert_eq!(wm.workspace_key, WORKSPACE_KEY);
    assert_eq!(wm.generation, GENERATION);
    assert_eq!(wm.seq, 0);
    assert!(!db.is_autocommit());
    db.execute_batch("ROLLBACK").unwrap();
}

#[test]
fn watermark_rejects_overflow_paused_schema_drift_and_missing_trigger() {
    let db = setup_cdc_db(
        Source::Core,
        &[(
            "notes",
            "CREATE TABLE notes(id INTEGER PRIMARY KEY, body TEXT)",
        )],
        100,
    );

    db.execute("UPDATE __nex_cdc_meta SET state='overflow' WHERE id=1", [])
        .unwrap();
    db.execute_batch("BEGIN").unwrap();
    assert_eq!(
        watermark(&db, Source::Core, WORKSPACE_KEY).err(),
        Some(ReaderError::Rebuild(RebuildReason::StateOverflow))
    );
    db.execute_batch("ROLLBACK").unwrap();

    db.execute("UPDATE __nex_cdc_meta SET state='paused' WHERE id=1", [])
        .unwrap();
    db.execute_batch("BEGIN").unwrap();
    assert_eq!(
        watermark(&db, Source::Core, WORKSPACE_KEY).err(),
        Some(ReaderError::Rebuild(RebuildReason::StatePaused))
    );
    db.execute_batch("ROLLBACK").unwrap();

    db.execute("UPDATE __nex_cdc_meta SET state='active' WHERE id=1", [])
        .unwrap();
    db.execute("DROP TRIGGER __nex_cdc_d_notes", []).unwrap();
    let sv: i64 = db
        .query_row("PRAGMA main.schema_version", [], |r| r.get(0))
        .unwrap();
    db.execute_batch("BEGIN").unwrap();
    assert_eq!(
        watermark(&db, Source::Core, WORKSPACE_KEY).err(),
        Some(ReaderError::Rebuild(RebuildReason::SchemaVersionChanged))
    );
    db.execute_batch("ROLLBACK").unwrap();

    db.execute(
        "UPDATE __nex_cdc_meta SET schema_version=?1 WHERE id=1",
        [sv],
    )
    .unwrap();
    db.execute_batch("BEGIN").unwrap();
    assert_eq!(
        watermark(&db, Source::Core, WORKSPACE_KEY).err(),
        Some(ReaderError::Rebuild(RebuildReason::TriggerCoverageMismatch))
    );
    db.execute_batch("ROLLBACK").unwrap();
}

#[test]
fn consume_in_snapshot_reports_no_change_without_calling_consumer() {
    let core = setup_cdc_db(
        Source::Core,
        &[(
            "notes",
            "CREATE TABLE notes(id INTEGER PRIMARY KEY, body TEXT)",
        )],
        100,
    );
    let runtime = setup_cdc_db(
        Source::Runtime,
        &[(
            "runs",
            "CREATE TABLE runs(id INTEGER PRIMARY KEY, status TEXT)",
        )],
        100,
    );
    core.execute_batch("BEGIN").unwrap();
    runtime.execute_batch("BEGIN").unwrap();

    let cp = Checkpoint {
        core: watermark(&core, Source::Core, WORKSPACE_KEY).unwrap(),
        runtime: watermark(&runtime, Source::Runtime, WORKSPACE_KEY).unwrap(),
    };
    let mut called = false;
    let res: Result<ConsumeOutcome<()>, ConsumeError<()>> = consume_in_snapshot(
        &core,
        &runtime,
        &cp,
        &cp,
        &ConsumeOptions::default(),
        |_, _| {
            called = true;
            Ok(())
        },
    );
    assert!(!called);
    assert_eq!(res.unwrap(), ConsumeOutcome::NoChange { checkpoint: cp });
}

#[test]
fn consume_in_snapshot_paginates_deduplicates_and_preserves_batch_id_on_reread() {
    let core = setup_cdc_db(
        Source::Core,
        &[
            (
                "notes",
                "CREATE TABLE notes(id INTEGER PRIMARY KEY, body TEXT)",
            ),
            (
                "kv",
                "CREATE TABLE kv(k TEXT PRIMARY KEY, v TEXT) WITHOUT ROWID",
            ),
        ],
        100,
    );
    let runtime = setup_cdc_db(
        Source::Runtime,
        &[(
            "runs",
            "CREATE TABLE runs(id INTEGER PRIMARY KEY, status TEXT)",
        )],
        100,
    );

    core.execute_batch("BEGIN").unwrap();
    runtime.execute_batch("BEGIN").unwrap();
    let prior = Checkpoint {
        core: watermark(&core, Source::Core, WORKSPACE_KEY).unwrap(),
        runtime: watermark(&runtime, Source::Runtime, WORKSPACE_KEY).unwrap(),
    };
    core.execute_batch("ROLLBACK").unwrap();
    runtime.execute_batch("ROLLBACK").unwrap();

    core.execute("INSERT INTO notes(id, body) VALUES(10, 'secret-v1')", [])
        .unwrap();
    core.execute("UPDATE notes SET body='secret-v2' WHERE id=10", [])
        .unwrap();
    core.execute("INSERT INTO notes(id, body) VALUES(11, 'other')", [])
        .unwrap();
    core.execute("INSERT INTO kv(k, v) VALUES('a', '1')", [])
        .unwrap();
    runtime
        .execute("INSERT INTO runs(id, status) VALUES(7, 'done')", [])
        .unwrap();

    core.execute_batch("BEGIN").unwrap();
    runtime.execute_batch("BEGIN").unwrap();
    let current = Checkpoint {
        core: watermark(&core, Source::Core, WORKSPACE_KEY).unwrap(),
        runtime: watermark(&runtime, Source::Runtime, WORKSPACE_KEY).unwrap(),
    };
    let opts = ConsumeOptions {
        page_size: 2,
        ..ConsumeOptions::default()
    };

    // First attempt fails inside local consumer; re-reading must produce the same batch_id.
    let mut first_batch_id = String::new();
    let failed: Result<ConsumeOutcome<i64>, ConsumeError<&'static str>> =
        consume_in_snapshot(&core, &runtime, &current, &prior, &opts, |_, batch| {
            first_batch_id = batch.batch_id.clone();
            Err("interrupted")
        });
    assert!(matches!(failed, Err(ConsumeError::Consumer("interrupted"))));

    let applied: ConsumeOutcome<(i64, i64)> = consume_in_snapshot(
        &core,
        &runtime,
        &current,
        &prior,
        &opts,
        |view, batch| -> Result<(i64, i64), ()> {
            assert_eq!(batch.batch_id, first_batch_id);
            let notes_count: i64 = view
                .core()
                .query_row("SELECT count(*) FROM notes", [], |r| r.get(0))
                .unwrap();
            let runs_count: i64 = view
                .runtime()
                .query_row("SELECT count(*) FROM runs", [], |r| r.get(0))
                .unwrap();
            Ok((notes_count, runs_count))
        },
    )
    .unwrap();

    let ConsumeOutcome::Applied { batch, output } = applied else {
        panic!("expected Applied outcome");
    };
    assert_eq!(batch_id(&prior, &current).unwrap(), batch.batch_id);
    assert_eq!(output, (2, 1));
    assert_eq!(batch.core.event_count, 4);
    assert_eq!(batch.runtime.event_count, 1);

    let notes = &batch.core.tables["notes"];
    assert_eq!(notes.ops.inserts, 2);
    assert_eq!(notes.ops.updates, 1);
    assert_eq!(
        notes.scope,
        RowScope::RowIds(BTreeSet::from([10_i64, 11_i64]))
    );

    let kv = &batch.core.tables["kv"];
    assert_eq!(kv.scope, RowScope::FullTable(FullTableReason::WithoutRowId));

    let runs = &batch.runtime.tables["runs"];
    assert_eq!(runs.scope, RowScope::RowIds(BTreeSet::from([7_i64])));
}

#[test]
fn consume_enforces_hint_budget_and_rejects_partial_batch_truncation() {
    let core = setup_cdc_db(
        Source::Core,
        &[(
            "notes",
            "CREATE TABLE notes(id INTEGER PRIMARY KEY, body TEXT)",
        )],
        100,
    );
    let runtime = setup_cdc_db(
        Source::Runtime,
        &[(
            "runs",
            "CREATE TABLE runs(id INTEGER PRIMARY KEY, status TEXT)",
        )],
        100,
    );
    core.execute_batch("BEGIN").unwrap();
    runtime.execute_batch("BEGIN").unwrap();
    let prior = Checkpoint {
        core: watermark(&core, Source::Core, WORKSPACE_KEY).unwrap(),
        runtime: watermark(&runtime, Source::Runtime, WORKSPACE_KEY).unwrap(),
    };
    core.execute_batch("ROLLBACK").unwrap();
    runtime.execute_batch("ROLLBACK").unwrap();

    for i in 1..=5_i64 {
        core.execute("INSERT INTO notes(id, body) VALUES(?1, 'x')", [i])
            .unwrap();
    }

    core.execute_batch("BEGIN").unwrap();
    runtime.execute_batch("BEGIN").unwrap();
    let current = Checkpoint {
        core: watermark(&core, Source::Core, WORKSPACE_KEY).unwrap(),
        runtime: watermark(&runtime, Source::Runtime, WORKSPACE_KEY).unwrap(),
    };

    // Exceeding max_batch_events rejects rather than stopping at an intermediate cursor.
    let too_small = ConsumeOptions {
        max_batch_events: 3,
        ..ConsumeOptions::default()
    };
    assert_eq!(
        read_batch_in_snapshot(&core, &runtime, &current, &prior, &too_small),
        Err(ReaderError::Rejected(RejectReason::BatchLimitExceeded))
    );

    // Exceeding row-hint budget degrades the hot table to conservative FullTable.
    let tight_hints = ConsumeOptions {
        page_size: 2,
        max_row_hints_per_table: 2,
        max_total_row_hints: 2,
        ..ConsumeOptions::default()
    };
    let batch = read_batch_in_snapshot(&core, &runtime, &current, &prior, &tight_hints)
        .unwrap()
        .unwrap();
    assert_eq!(
        batch.core.tables["notes"].scope,
        RowScope::FullTable(FullTableReason::HintBudgetExceeded)
    );
}

#[test]
fn consume_detects_sequence_gap_floor_violation_bad_events_and_unknown_table() {
    let core = setup_cdc_db(
        Source::Core,
        &[(
            "notes",
            "CREATE TABLE notes(id INTEGER PRIMARY KEY, body TEXT)",
        )],
        100,
    );
    let runtime = setup_cdc_db(
        Source::Runtime,
        &[(
            "runs",
            "CREATE TABLE runs(id INTEGER PRIMARY KEY, status TEXT)",
        )],
        100,
    );

    core.execute_batch("BEGIN").unwrap();
    runtime.execute_batch("BEGIN").unwrap();
    let prior = Checkpoint {
        core: watermark(&core, Source::Core, WORKSPACE_KEY).unwrap(),
        runtime: watermark(&runtime, Source::Runtime, WORKSPACE_KEY).unwrap(),
    };
    core.execute_batch("ROLLBACK").unwrap();
    runtime.execute_batch("ROLLBACK").unwrap();

    // Unknown table policy rejects migration explicitly.
    let mut known_core = BTreeSet::new();
    known_core.insert("other_table".to_owned());
    let mut known_runtime = BTreeSet::new();
    known_runtime.insert("runs".to_owned());
    let policy_opts = ConsumeOptions {
        known_tables: Some(KnownTables {
            core: known_core,
            runtime: known_runtime,
        }),
        ..ConsumeOptions::default()
    };
    core.execute_batch("BEGIN").unwrap();
    runtime.execute_batch("BEGIN").unwrap();
    assert_eq!(
        read_batch_in_snapshot(&core, &runtime, &prior, &prior, &policy_opts),
        Err(ReaderError::Rejected(RejectReason::UnknownTable))
    );
    core.execute_batch("ROLLBACK").unwrap();
    runtime.execute_batch("ROLLBACK").unwrap();

    // Gap in the middle of (prior.seq, head].
    push_event(&core, 1, "notes", "I", None, Some(1), 1700000000001);
    push_event(&core, 3, "notes", "I", None, Some(3), 1700000000003);
    core.execute_batch("BEGIN").unwrap();
    runtime.execute_batch("BEGIN").unwrap();
    assert!(matches!(
        watermark(&core, Source::Core, WORKSPACE_KEY),
        Err(ReaderError::Rebuild(RebuildReason::SequenceGap))
    ));
    let mut cp_gap = prior.clone();
    cp_gap.core.seq = 3;
    assert_eq!(
        read_batch_in_snapshot(&core, &runtime, &cp_gap, &prior, &ConsumeOptions::default()),
        Err(ReaderError::Rebuild(RebuildReason::SequenceGap))
    );
    core.execute_batch("ROLLBACK").unwrap();
    runtime.execute_batch("ROLLBACK").unwrap();

    // Fill seq=2 with invalid at_ms = 0 -> InvalidEventMetadata.
    core.execute(
        "INSERT INTO __nex_cdc_events(seq,table_name,op,old_rowid,new_rowid,at_ms) \
         VALUES(2,'notes','I',NULL,2,0)",
        [],
    )
    .unwrap();
    core.execute_batch("BEGIN").unwrap();
    runtime.execute_batch("BEGIN").unwrap();
    assert_eq!(
        read_batch_in_snapshot(&core, &runtime, &cp_gap, &prior, &ConsumeOptions::default()),
        Err(ReaderError::Rebuild(RebuildReason::InvalidEventMetadata))
    );
    core.execute_batch("ROLLBACK").unwrap();
    runtime.execute_batch("ROLLBACK").unwrap();

    // Fix seq=2 and advance floor past prior.seq -> CursorBelowFloor.
    core.execute(
        "UPDATE __nex_cdc_events SET at_ms=1700000000002 WHERE seq=2",
        [],
    )
    .unwrap();
    core.execute("DELETE FROM __nex_cdc_events WHERE seq=1", [])
        .unwrap();
    core.execute("UPDATE __nex_cdc_meta SET floor=1 WHERE id=1", [])
        .unwrap();
    core.execute_batch("BEGIN").unwrap();
    runtime.execute_batch("BEGIN").unwrap();
    assert_eq!(
        read_batch_in_snapshot(&core, &runtime, &cp_gap, &prior, &ConsumeOptions::default()),
        Err(ReaderError::Rebuild(RebuildReason::CursorBelowFloor))
    );
    core.execute_batch("ROLLBACK").unwrap();
    runtime.execute_batch("ROLLBACK").unwrap();

    // Cursor ahead of head -> CursorAheadOfHead.
    let mut ahead = cp_gap.clone();
    ahead.core.seq = 99;
    core.execute_batch("BEGIN").unwrap();
    runtime.execute_batch("BEGIN").unwrap();
    assert_eq!(
        read_batch_in_snapshot(&core, &runtime, &cp_gap, &ahead, &ConsumeOptions::default()),
        Err(ReaderError::Rebuild(RebuildReason::CursorAheadOfHead))
    );
    core.execute_batch("ROLLBACK").unwrap();
    runtime.execute_batch("ROLLBACK").unwrap();
}

#[test]
fn errors_redact_sensitive_details() {
    let err = ReaderError::Rejected(RejectReason::UnknownTable);
    let rendered = format!("{err} / {err:?}");
    assert!(!rendered.contains("notes"));
    assert!(!rendered.contains("SELECT"));
    assert!(!rendered.contains(WORKSPACE_KEY));
}
