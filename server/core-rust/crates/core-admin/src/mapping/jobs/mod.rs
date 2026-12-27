use crate::import::{Column, Error, Kind, Mapping, Value};

// Both job.list and job.split used a jobs array. A split is a mutation
// with its own splitId and must replay the original result byte for byte.
fn receipt_result(raw: Value) -> crate::import::Result<Value> {
    let invalid = || Error::InvalidSource {
        table: "job_tool_receipts",
        column: "result_json",
    };
    let Value::Text(text) = &raw else {
        return Err(invalid());
    };
    let result: serde_json::Value = serde_json::from_str(text).map_err(|_| invalid())?;
    if result["jobs"].is_array() && !result["splitId"].is_string() {
        return Ok(Value::Text("{}".into()));
    }
    Ok(raw)
}

pub const TABLES: &[Mapping] = &[
    Mapping::copy(
        "job_splits",
        "app.job_splits",
        &["id"],
        &[
            Column::legacy_seq(),
            Column::new("id", Kind::Text),
            Column::new("bot_id", Kind::Text),
            Column::new("conversation_id", Kind::Text),
            Column {
                nullable: true,
                ..Column::new("origin_task_id", Kind::Text)
            },
            Column::new("title", Kind::Text),
            Column::new("source_key", Kind::Text),
            Column {
                nullable: true,
                ..Column::new("stopped_at", Kind::Integer)
            },
            Column {
                nullable: true,
                ..Column::new("merged_at", Kind::Integer)
            },
            Column::new("created_at", Kind::Integer),
        ],
    ),
    Mapping::copy(
        "agent_jobs",
        "app.agent_jobs",
        &["id"],
        &[
            Column::legacy_seq(),
            Column::new("id", Kind::Text),
            Column::new("bot_id", Kind::Text),
            Column::new("conversation_id", Kind::Text),
            Column {
                nullable: true,
                ..Column::new("origin_task_id", Kind::Text)
            },
            Column {
                nullable: true,
                ..Column::new("todo_id", Kind::Text)
            },
            Column::new("title", Kind::Text),
            Column::new("brief_json", Kind::Text),
            Column::new("source_key", Kind::Text),
            Column {
                nullable: true,
                ..Column::new("progress", Kind::Text)
            },
            Column {
                nullable: true,
                ..Column::new("progress_at", Kind::Integer)
            },
            Column {
                nullable: true,
                ..Column::new("stopped_at", Kind::Integer)
            },
            Column::new("created_at", Kind::Integer),
            Column {
                nullable: true,
                ..Column::new("split_id", Kind::Text)
            },
            Column {
                nullable: true,
                ..Column::new("split_position", Kind::Integer)
            },
            Column {
                nullable: true,
                ..Column::new("kept_bot_id", Kind::Text)
            },
        ],
    ),
    Mapping::copy(
        "agent_job_reports",
        "app.agent_job_reports",
        &["id"],
        &[
            Column::legacy_seq(),
            Column::new("id", Kind::Text),
            Column::new("job_id", Kind::Text),
            Column::new("task_id", Kind::Text),
            Column::new("state", Kind::Text),
            Column::new("summary", Kind::Text),
            Column {
                nullable: true,
                ..Column::new("question", Kind::Text)
            },
            Column {
                nullable: true,
                ..Column::new("waiting_for", Kind::Text)
            },
            Column::new("automatic", Kind::Integer),
            Column {
                nullable: true,
                ..Column::new("message_id", Kind::Text)
            },
            Column::new("created_at", Kind::Integer),
            Column {
                nullable: true,
                ..Column::new("detail", Kind::Text)
            },
        ],
    ),
    Mapping::copy(
        "job_tool_receipts",
        "app.job_tool_receipts",
        &["call_id"],
        &[
            Column::new("call_id", Kind::Text),
            Column::new("argument_hash", Kind::Text),
            Column {
                convert: Some(receipt_result),
                ..Column::new("result_json", Kind::Text)
            },
        ],
    ),
    Mapping::copy(
        "job_archive_state",
        "app.job_archive_state",
        &["job_id"],
        &[
            Column::new("job_id", Kind::Text),
            Column::new("task_id", Kind::Text),
            Column::new("version", Kind::Integer),
            Column {
                nullable: true,
                ..Column::new("archived_at", Kind::Integer)
            },
            Column {
                nullable: true,
                ..Column::new("restored_at", Kind::Integer)
            },
            Column::new("source", Kind::Text),
            Column::new("batch_id", Kind::Text),
        ],
    ),
    Mapping::copy(
        "job_archive_batches",
        "app.job_archive_batches",
        &["id"],
        &[
            Column::legacy_seq(),
            Column::new("id", Kind::Text),
            Column::new("bot_id", Kind::Text),
            Column::new("request_key", Kind::Text),
            Column::new("argument_hash", Kind::Text),
            Column::new("source", Kind::Text),
            Column {
                nullable: true,
                ..Column::new("message_id", Kind::Text)
            },
            Column::new("action", Kind::Text),
            Column::new("result_json", Kind::Text),
            Column::new("created_at", Kind::Integer),
        ],
    ),
];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::import::{Plan, Snapshot};
    use core_store::postgres::fixture::isolated;
    use rusqlite::Connection;
    #[tokio::test]
    async fn legacy_jobs_import_rechecks_resume() {
        async fn scenario(db: core_store::postgres::fixture::Database) {
            let path =
                std::env::temp_dir().join(format!("test_jobs_{}.sqlite", uuid::Uuid::new_v4()));
            {
                let conn = Connection::open(&path).expect("synthetic");
                conn.execute_batch(r#"CREATE TABLE job_splits(id,bot_id,conversation_id,origin_task_id,title,source_key,stopped_at,merged_at,created_at,PRIMARY KEY(id));
CREATE TABLE agent_jobs(id,bot_id,conversation_id,origin_task_id,todo_id,title,brief_json,source_key,progress,progress_at,stopped_at,created_at,split_id,split_position,kept_bot_id,PRIMARY KEY(id));
CREATE TABLE agent_job_reports(id,job_id,task_id,state,summary,question,waiting_for,automatic,message_id,created_at,detail,PRIMARY KEY(id));
CREATE TABLE job_tool_receipts(call_id,argument_hash,result_json,PRIMARY KEY(call_id));
CREATE TABLE job_archive_state(job_id,task_id,version,archived_at,restored_at,source,batch_id,PRIMARY KEY(job_id));
CREATE TABLE job_archive_batches(id,bot_id,request_key,argument_hash,source,message_id,action,result_json,created_at,PRIMARY KEY(id));
INSERT INTO job_splits VALUES('x','b','c',NULL,'split','source',NULL,1,1);
INSERT INTO agent_jobs VALUES('j','b','conv',NULL,NULL,'work','{}','source',NULL,NULL,NULL,1,'x',0,NULL);
INSERT INTO agent_job_reports VALUES('r','j','t','failed','error',NULL,NULL,1,'m',2,NULL);
INSERT INTO job_tool_receipts VALUES
 ('list','h','{"jobs":[{"id":"j","title":"forgotten-title-21e4"}],"nextOffset":null}'),
 ('split','s','{"splitId":"x", "jobs":[{"jobId":"j","title":"work"}]}'),
 ('old-list','old','{"jobs":[{"id":"j","title":"forgotten-title-21e4"}]}'),
 ('removed','gone','{"forgotten":true}');
INSERT INTO job_archive_state VALUES('j','t',1,3,NULL,'manual','batch');
INSERT INTO job_archive_batches VALUES('batch','b','req','h','manual',NULL,'archive','{}',3);"#).expect("schema");
            }
            db.phase("IMPORTING").await;

            let plan = Plan {
                wid: db.wid,
                version: "jobs.3",
                chunk_size: 1,
                secrets: None,
                seal: false,
            };
            crate::import::tests::cross_domain::seed_import_parents(&db, &plan, &path, TABLES)
                .await;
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
                assert_eq!(report.checked, 9);
            }
            assert_eq!(
                sqlx::query_scalar::<_, i64>("SELECT version FROM app.job_archive_state")
                    .fetch_one(&db.admin)
                    .await
                    .expect("state"),
                1
            );
            let rows:Vec<(String,String,String)>=sqlx::query_as("SELECT call_id,argument_hash,result_json FROM app.job_tool_receipts WHERE wid=$1 ORDER BY call_id")
                .bind(db.wid).fetch_all(&db.admin).await.expect("receipts");
            assert_eq!(
                rows,
                [
                    ("list".into(), "h".into(), "{}".into()),
                    ("old-list".into(), "old".into(), "{}".into()),
                    (
                        "removed".into(),
                        "gone".into(),
                        r#"{"forgotten":true}"#.into()
                    ),
                    (
                        "split".into(),
                        "s".into(),
                        r#"{"splitId":"x", "jobs":[{"jobId":"j","title":"work"}]}"#.into()
                    ),
                ]
            );
            super::super::routines::assert_absent(&db, "forgotten-title-21e4").await;
            std::fs::remove_file(path).expect("cleanup");
        }
        isolated(scenario).await;
    }
}
