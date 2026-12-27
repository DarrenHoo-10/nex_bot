use crate::import::{Column, Error, Kind, Mapping, Value};

// SQLite receipts have no tool_name. Only routine.list returns a top-level
// routines array. Its replay checks the digest and reads the live list.
fn receipt_result(raw: Value) -> crate::import::Result<Value> {
    let invalid = || Error::InvalidSource {
        table: "routine_tool_receipts",
        column: "result_json",
    };
    let Value::Text(text) = &raw else {
        return Err(invalid());
    };
    let result: serde_json::Value = serde_json::from_str(text).map_err(|_| invalid())?;
    if result["routines"].is_array() {
        return Ok(Value::Text("{}".into()));
    }
    Ok(raw)
}

pub const TABLES: &[Mapping] = &[
    Mapping {
        validate: |row| match row.get("time_zone")? {
            crate::import::Value::Text(s) if core_domain::zone::Zone::parse(s).is_ok() => Ok(()),
            _ => Err(crate::import::Error::InvalidSource {
                table: "agent_routines",
                column: "time_zone",
            }),
        },
        ..Mapping::copy(
            "agent_routines",
            "app.agent_routines",
            &["id"],
            &[
                Column::legacy_seq(),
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
    Mapping::copy(
        "routine_occurrences",
        "app.routine_occurrences",
        &["id"],
        &[
            Column::legacy_seq(),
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
    ),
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
            Column {
                convert: Some(receipt_result),
                ..Column::new("result_json", Kind::Text)
            },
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

mod rollback;
pub use rollback::{ReturnPlan, prepare_return, routine_cutover};

#[cfg(test)]
mod privacy;
#[cfg(test)]
pub(super) use privacy::assert_absent;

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
CREATE TABLE routine_occurrences(id,routine_id,routine_version,scheduled_at,status,task_id,created_at,name,prompt,task_kind,trigger_source,expires_at,reason,started_at,finished_at,attempt,max_attempts,retry_at,PRIMARY KEY(id),UNIQUE(routine_id,scheduled_at));
CREATE TABLE routine_occurrence_attempts(occurrence_id,attempt,task_id,status,error,started_at,finished_at,PRIMARY KEY(occurrence_id,attempt));
CREATE TABLE routine_tool_receipts(call_id,argument_hash,result_json,created_at,PRIMARY KEY(call_id));
CREATE TABLE routine_origins(routine_id,task_id,PRIMARY KEY(routine_id,task_id));
INSERT INTO agent_routines VALUES('r','b','name','prompt','interval',300000,NULL,'UTC',1,300001,1,1,'monitor',NULL,NULL);
INSERT INTO routine_occurrences VALUES('o','r',1,1,'succeeded','t',1,'name','prompt','monitor','schedule',300001,NULL,1,2,1,5,NULL);
INSERT INTO routine_occurrence_attempts VALUES('o',1,'t','succeeded',NULL,1,2);
-- The current plan has since been edited. Only the saving task and
-- a list from another task contain the old prompt.
INSERT INTO routine_tool_receipts VALUES
 ('call','digest','{"routine":{"id":"r","prompt":"forgotten-prompt-8ba27"},"scheduled":true}',1),
 ('other-list','list-digest','{"routines":[{"id":"r","prompt":"forgotten-prompt-8ba27"}]}',2);
INSERT INTO routine_origins VALUES('r','t');"#).expect("schema");
            }
            db.phase("IMPORTING").await;

            let mut plan = Plan {
                wid: db.wid,
                version: "routines.4",
                chunk_size: 1,
                secrets: None,
                seal: false,
            };
            crate::import::tests::cross_domain::seed_import_parents(&db, &plan, &path, TABLES)
                .await;
            // The workspace opens below, so the last pass seals the batch.
            for seal in [false, true] {
                plan.seal = seal;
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
                assert_eq!(report.checked, 6);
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
                    authority_epoch: 7,
                    frozen_at: 9,
                    skipped: vec![],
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
                        prepare_return(&mut copy, (db.wid, 1, 7), Some(&ledger), 10)
                            .expect("verified")
                            .safe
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
                    !prepare_return(&mut copy, (db.wid, 2, 7), Some(&ledger), 11)
                        .expect("wrong cut")
                        .safe
                );
                assert!(
                    !prepare_return(&mut copy, (uuid::Uuid::new_v4(), 1, 7), Some(&ledger), 11)
                        .expect("wrong workspace")
                        .safe
                );
                assert!(
                    !prepare_return(&mut copy, (db.wid, 1, 8), Some(&ledger), 11)
                        .expect("stale authority")
                        .safe
                );
                copy.execute_batch("INSERT INTO agent_routines VALUES('s','b','changed','prompt','interval',300000,NULL,'UTC',1,1,2,1,'monitor',NULL,NULL);
                INSERT INTO routine_occurrences VALUES('pending','r',1,900001,'pending',NULL,1,'name','prompt','monitor','schedule',NULL,NULL,NULL,NULL,0,5,NULL);
                INSERT INTO routine_occurrences VALUES('backoff','r',1,1200001,'retrying','prev',1,'name','prompt','monitor','schedule',NULL,'retry',1,NULL,1,5,1200002);").expect("pending slots");
                ledger.cursors.push(Cursor {
                    id: "s".into(),
                    version: 3,
                    due: Some(7),
                    enabled: true,
                });
                ledger.skipped = vec![
                    ("pending".into(), "r".into(), 900001),
                    ("backoff".into(), "r".into(), 1200001),
                ];
                let result = prepare_return(&mut copy, (db.wid, 1, 7), Some(&ledger), 11)
                    .expect("selective");
                assert!(result.safe);
                assert_eq!(result.frozen, ["s"]);
                assert_eq!(
                    copy.query_row(
                        "SELECT next_due_at FROM agent_routines WHERE id='r' AND enabled=1",
                        [],
                        |r| r.get::<_, i64>(0)
                    )
                    .expect("advanced"),
                    1500001
                );
                assert_eq!(
                    copy.query_row(
                        "SELECT count(*) FROM routine_occurrences WHERE status='skipped'",
                        [],
                        |r| r.get::<_, i64>(0)
                    )
                    .expect("skipped"),
                    3
                );
                ledger.manual_ids.push(("colliding".into(), "r".into(), 1));
                assert!(
                    !prepare_return(&mut copy, (db.wid, 1, 7), Some(&ledger), 11)
                        .expect("conflict")
                        .safe
                );
                assert_eq!(
                    copy.query_row("SELECT sum(enabled) FROM agent_routines", [], |r| r
                        .get::<_, i64>(0))
                        .expect("fenced"),
                    0
                );
                ledger.manual_ids.pop();
                ledger.unsettled = true;
                assert!(
                    !prepare_return(&mut copy, (db.wid, 1, 7), Some(&ledger), 11)
                        .expect("unsettled")
                        .safe
                );
                ledger.unsettled = false;
                copy.execute(
                    "UPDATE routine_occurrences SET status='running' WHERE id='o'",
                    [],
                )
                .expect("old worker");
                assert!(
                    !prepare_return(&mut copy, (db.wid, 1, 7), Some(&ledger), 11)
                        .expect("running")
                        .safe
                );
                assert!(
                    !prepare_return(&mut copy, (db.wid, 1, 7), None, 11)
                        .expect("safe")
                        .safe
                );
                assert_eq!(
                    copy.query_row("SELECT enabled FROM agent_routines", [], |r| r
                        .get::<_, i64>(0))
                        .expect("freeze"),
                    0
                );
            }
            std::fs::remove_file(path).expect("cleanup");
            super::privacy::verify_forget(&db).await;
        }
        isolated(scenario).await;
    }
}
