use crate::import::{Column, Kind, Mapping};
pub const TABLES: &[Mapping] = &[
    Mapping {
        defaults: &["legacy_seq"],
        ..Mapping::copy(
            "agent_routines",
            "app.agent_routines",
            &["id"],
            &[
                Column::new("id", Kind::Text),
                Column::new("bot_id", Kind::Text),
                Column::new("name", Kind::Text),
                Column::new("prompt", Kind::Text),
                Column::new("schedule_kind", Kind::Text),
                Column {
                    nullable: true,
                    ..Column::new("interval_ms", Kind::Integer)
                },
                Column {
                    nullable: true,
                    ..Column::new("local_time", Kind::Text)
                },
                Column::new("time_zone", Kind::Text),
                Column::new("enabled", Kind::Integer),
                Column {
                    nullable: true,
                    ..Column::new("next_due_at", Kind::Integer)
                },
                Column::new("version", Kind::Integer),
                Column::new("created_at", Kind::Integer),
                Column::new("task_kind", Kind::Text),
                Column {
                    nullable: true,
                    ..Column::new("run_at", Kind::Integer)
                },
                Column {
                    nullable: true,
                    ..Column::new("deleted_at", Kind::Integer)
                },
            ],
        )
    },
    Mapping {
        defaults: &["legacy_seq"],
        ..Mapping::copy(
            "routine_occurrences",
            "app.routine_occurrences",
            &["id"],
            &[
                Column::new("id", Kind::Text),
                Column::new("routine_id", Kind::Text),
                Column::new("routine_version", Kind::Integer),
                Column::new("scheduled_at", Kind::Integer),
                Column::new("status", Kind::Text),
                Column {
                    nullable: true,
                    ..Column::new("task_id", Kind::Text)
                },
                Column::new("created_at", Kind::Integer),
                Column::new("name", Kind::Text),
                Column::new("prompt", Kind::Text),
                Column::new("task_kind", Kind::Text),
                Column::new("trigger_source", Kind::Text),
                Column {
                    nullable: true,
                    ..Column::new("expires_at", Kind::Integer)
                },
                Column {
                    nullable: true,
                    ..Column::new("reason", Kind::Text)
                },
                Column {
                    nullable: true,
                    ..Column::new("started_at", Kind::Integer)
                },
                Column {
                    nullable: true,
                    ..Column::new("finished_at", Kind::Integer)
                },
                Column::new("attempt", Kind::Integer),
                Column::new("max_attempts", Kind::Integer),
                Column {
                    nullable: true,
                    ..Column::new("retry_at", Kind::Integer)
                },
            ],
        )
    },
    Mapping::copy(
        "routine_occurrence_attempts",
        "app.routine_occurrence_attempts",
        &["occurrence_id", "attempt"],
        &[
            Column::new("occurrence_id", Kind::Text),
            Column::new("attempt", Kind::Integer),
            Column::new("task_id", Kind::Text),
            Column::new("status", Kind::Text),
            Column {
                nullable: true,
                ..Column::new("error", Kind::Text)
            },
            Column::new("started_at", Kind::Integer),
            Column {
                nullable: true,
                ..Column::new("finished_at", Kind::Integer)
            },
        ],
    ),
    Mapping::copy(
        "routine_tool_receipts",
        "app.routine_tool_receipts",
        &["call_id"],
        &[
            Column::new("call_id", Kind::Text),
            Column::new("argument_hash", Kind::Text),
            Column::new("result_json", Kind::Text),
            Column::new("created_at", Kind::Integer),
        ],
    ),
    Mapping::copy(
        "routine_origins",
        "app.routine_origins",
        &["routine_id", "task_id"],
        &[
            Column::new("routine_id", Kind::Text),
            Column::new("task_id", Kind::Text),
        ],
    ),
];

/// Apply to an isolated rollback candidate only after both schedulers have stopped.
/// A missing ledger means NODE_SAFE. Old running workers must be fenced separately.
/// Returns false if the old writer must remain in NODE_SAFE (manual requests cannot be verified).
pub fn prepare_return(
    copy: &mut rusqlite::Connection,
    target: (uuid::Uuid, u64),
    ledger: Option<&core_domain::domains::routines::Cutover>,
    at: i64,
) -> crate::import::Result<bool> {
    let tx = copy.transaction()?;
    let running: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM routine_occurrences WHERE status='running')",
        [],
        |r| r.get(0),
    )?;
    let Some(ledger) =
        ledger.filter(|l| (l.wid, l.cut_epoch) == target && !l.unsettled && !running)
    else {
        tx.execute("UPDATE agent_routines SET enabled=0 WHERE enabled=1", [])?;
        tx.execute("UPDATE routine_occurrences SET status='cancelled',reason='切换待核对',retry_at=NULL,finished_at=? WHERE status IN ('pending','retrying')",[at])?;
        tx.commit()?;
        return Ok(false);
    };
    // Never overwrite a changed old definition with a different plan's due time.
    let old = tx
        .prepare("SELECT id,version FROM agent_routines")?
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let covered = old.iter().all(|(id, version)| {
        ledger
            .cursors
            .iter()
            .any(|c| &c.id == id && c.version == *version)
    });
    // A cursor missing from the active ledger may have been retired since the snapshot.
    tx.execute("UPDATE agent_routines SET enabled=0 WHERE enabled=1", [])?;
    for c in &ledger.cursors {
        tx.execute(
            "UPDATE agent_routines SET enabled=CASE WHEN version=?2 THEN ?3 ELSE 0 END,
            next_due_at=CASE WHEN version=?2 THEN ?4 ELSE next_due_at END WHERE id=?1",
            rusqlite::params![c.id, c.version, c.enabled, c.due],
        )?;
    }
    for (plan, due) in &ledger.consumed {
        tx.execute("UPDATE routine_occurrences SET status='cancelled',reason='切换已处理',retry_at=NULL,finished_at=? WHERE routine_id=? AND scheduled_at=? AND status IN ('pending','retrying')",rusqlite::params![at,plan,due])?;
    }
    for (id, plan, due) in &ledger.manual_ids {
        tx.execute("INSERT OR IGNORE INTO routine_occurrences(id,routine_id,routine_version,scheduled_at,status,created_at,name,prompt,task_kind,trigger_source,reason,finished_at,attempt,max_attempts)
            SELECT ?1,id,version,?3,'skipped',?4,name,prompt,task_kind,'manual','切换已处理',?4,0,5 FROM agent_routines WHERE id=?2",rusqlite::params![id,plan,due,at])?;
        let blocked:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM agent_routines WHERE id=?1) AND NOT EXISTS(SELECT 1 FROM routine_occurrences WHERE id=?2)",rusqlite::params![plan,id],|r|r.get(0))?;
        if blocked {
            return Err(crate::import::Error::Integrity);
        }
    }
    // A copied retry is a candidate for replay even if its timer has since been disabled.
    // An old running task needs a separate D08 receipt check, never a scheduler-only restart.
    let stray: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM routine_occurrences WHERE status IN ('pending','retrying'))",
        [],
        |r| r.get(0),
    )?;
    if !covered || stray {
        tx.execute("UPDATE agent_routines SET enabled=0 WHERE enabled=1", [])?;
        tx.execute("UPDATE routine_occurrences SET status='cancelled',reason='切换待核对',retry_at=NULL,finished_at=? WHERE status IN ('pending','retrying')",[at])?;
    }
    tx.commit()?;
    Ok(covered && !stray)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::import::{Plan, Snapshot};
    use core_store::postgres::fixture::isolated;
    use rusqlite::Connection;
    #[tokio::test]
    async fn legacy_routines_import_rechecks_resume() {
        async fn scenario(db: core_store::postgres::fixture::Database) {
            let path =
                std::env::temp_dir().join(format!("test_routines_{}.sqlite", uuid::Uuid::new_v4()));
            {
                let conn = Connection::open(&path).expect("synthetic");
                conn.execute_batch(r#"CREATE TABLE agent_routines(id,bot_id,name,prompt,schedule_kind,interval_ms,local_time,time_zone,enabled,next_due_at,version,created_at,task_kind,run_at,deleted_at,PRIMARY KEY(id));
CREATE TABLE routine_occurrences(id,routine_id,routine_version,scheduled_at,status,task_id,created_at,name,prompt,task_kind,trigger_source,expires_at,reason,started_at,finished_at,attempt,max_attempts,retry_at,PRIMARY KEY(id));
CREATE TABLE routine_occurrence_attempts(occurrence_id,attempt,task_id,status,error,started_at,finished_at,PRIMARY KEY(occurrence_id,attempt));
CREATE TABLE routine_tool_receipts(call_id,argument_hash,result_json,created_at,PRIMARY KEY(call_id));
CREATE TABLE routine_origins(routine_id,task_id,PRIMARY KEY(routine_id,task_id));
INSERT INTO agent_routines VALUES('r','b','name','prompt','interval',300000,NULL,'UTC',1,300001,1,1,'monitor',NULL,NULL);
INSERT INTO routine_occurrences VALUES('o','r',1,1,'succeeded','t',1,'name','prompt','monitor','schedule',300001,NULL,1,2,1,5,NULL);
INSERT INTO routine_occurrence_attempts VALUES('o',1,'t','succeeded',NULL,1,2);
INSERT INTO routine_tool_receipts VALUES('call','digest','{}',1);
INSERT INTO routine_origins VALUES('r','t');"#).expect("schema");
            }
            db.phase("IMPORTING").await;

            let plan = Plan {
                wid: db.wid,
                version: "routines.1",
                chunk_size: 1,
                secrets: None,
                seal: false,
            };
            for _ in 0..2 {
                let report = plan
                    .run(
                        &db.import,
                        &[Snapshot {
                            path: &path,
                            tables: TABLES,
                        }],
                        |_| true,
                    )
                    .await
                    .expect("import");
                assert_eq!(report.checked, 5);
            }
            assert_eq!(
                sqlx::query_scalar::<_, i64>("SELECT next_due_at FROM app.agent_routines")
                    .fetch_one(&db.admin)
                    .await
                    .expect("cursor"),
                300001
            );
            {
                use core_domain::domains::routines::{Cursor, Cutover};
                let mut copy = Connection::open(&path).expect("rollback fixture");
                let mut ledger = Cutover {
                    wid: db.wid,
                    cut_epoch: 1,
                    unsettled: false,
                    cursors: vec![Cursor {
                        id: "r".into(),
                        version: 1,
                        due: Some(900001),
                        enabled: true,
                    }],
                    consumed: vec![("r".into(), 1)],
                    manual_ids: vec![("manual:r:x".into(), "r".into(), 4)],
                };
                for _ in 0..2 {
                    assert!(
                        prepare_return(&mut copy, (db.wid, 1), Some(&ledger), 10)
                            .expect("verified")
                    );
                }
                assert_eq!(
                    copy.query_row("SELECT next_due_at FROM agent_routines", [], |r| r
                        .get::<_, i64>(0))
                        .expect("advanced"),
                    900001
                );
                assert_eq!(
                    copy.query_row(
                        "SELECT count(*) FROM routine_occurrences WHERE id='manual:r:x'",
                        [],
                        |r| r.get::<_, i64>(0)
                    )
                    .expect("replay"),
                    1
                );
                assert!(
                    !prepare_return(&mut copy, (db.wid, 2), Some(&ledger), 11).expect("wrong cut")
                );
                assert!(
                    !prepare_return(&mut copy, (uuid::Uuid::new_v4(), 1), Some(&ledger), 11)
                        .expect("wrong workspace")
                );
                ledger.unsettled = true;
                assert!(
                    !prepare_return(&mut copy, (db.wid, 1), Some(&ledger), 11).expect("unsettled")
                );
                ledger.unsettled = false;
                copy.execute(
                    "UPDATE routine_occurrences SET status='running' WHERE id='o'",
                    [],
                )
                .expect("old worker");
                assert!(
                    !prepare_return(&mut copy, (db.wid, 1), Some(&ledger), 11).expect("running")
                );
                assert!(!prepare_return(&mut copy, (db.wid, 1), None, 11).expect("safe"));
                assert_eq!(
                    copy.query_row("SELECT enabled FROM agent_routines", [], |r| r
                        .get::<_, i64>(0))
                        .expect("freeze"),
                    0
                );
            }
            std::fs::remove_file(path).expect("cleanup");
        }
        isolated(scenario).await;
    }
}
