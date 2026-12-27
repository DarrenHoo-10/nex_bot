use crate::import::{Column, Disposition, Kind, Mapping, Value, preferences};
pub const TABLES: &[Mapping] = &[
    Mapping::copy(
        "todos",
        "app.todos",
        &["id"],
        &[
            Column::new("id", Kind::Text),
            Column::new("workspace_id", Kind::Text),
            Column::new("owner_user_id", Kind::Text),
            Column::new("title", Kind::Text),
            Column::new("description", Kind::Text),
            Column {
                nullable: true,
                ..Column::new("bot_id", Kind::Text)
            },
            Column::new("due_date", Kind::Text),
            Column::new("priority", Kind::Text),
            Column::new("status", Kind::Text),
            Column::new("steps_json", Kind::Text),
            Column {
                nullable: true,
                ..Column::new("task_id", Kind::Text)
            },
            Column::new("version", Kind::Integer),
            Column::new("created_at", Kind::Integer),
            Column::new("updated_at", Kind::Integer),
            Column {
                nullable: true,
                ..Column::new("deleted_at", Kind::Integer)
            },
            Column::new("undated", Kind::Boolean),
        ],
    ),
    Mapping {
        sequence: Some("id"),
        ..Mapping::copy(
            "todo_events",
            "app.todo_events",
            &["id"],
            &[
                Column::new("id", Kind::Integer),
                Column::new("todo_id", Kind::Text),
                Column::new("label", Kind::Text),
                Column::new("created_at", Kind::Integer),
            ],
        )
    },
    Mapping::copy(
        "todo_runs",
        "app.todo_runs",
        &["client_id"],
        &[
            Column::new("client_id", Kind::Text),
            Column::new("todo_id", Kind::Text),
            Column::new("request_hash", Kind::Text),
            Column::new("task_id", Kind::Text),
        ],
    ),
    Mapping::copy(
        "todo_tool_receipts",
        "app.todo_tool_receipts",
        &["call_id"],
        &[
            Column::new("call_id", Kind::Text),
            Column::new("argument_hash", Kind::Text),
            Column::new("todo_id", Kind::Text),
        ],
    ),
    Mapping::copy(
        "todo_attachments",
        "app.todo_attachments",
        &["todo_id", "attachment_id"],
        &[
            Column::new("todo_id", Kind::Text),
            Column::new("attachment_id", Kind::Text),
            Column::new("sort_order", Kind::Integer),
            Column::new("created_at", Kind::Integer),
        ],
    ),
    Mapping {
        disposition: Disposition::Split,
        filter: |row| {
            Ok(!matches!(
                row.get("key")?,
                Value::Text(key) if key == "user.nickname.onboarding"
            ))
        },
        ..preferences::TABLES[0]
    },
];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::import::{Plan, Snapshot};
    use core_store::postgres::fixture::isolated;
    use rusqlite::Connection;
    #[tokio::test]
    async fn legacy_todos_import_rechecks_resume() {
        async fn scenario(db: core_store::postgres::fixture::Database) {
            let path =
                std::env::temp_dir().join(format!("test_todos_{}.sqlite", uuid::Uuid::new_v4()));
            {
                let conn = Connection::open(&path).expect("synthetic");
                conn.execute_batch(r#"CREATE TABLE users(id TEXT PRIMARY KEY,status TEXT);INSERT INTO users VALUES('local-owner','active');
CREATE TABLE todos(id TEXT PRIMARY KEY,workspace_id,owner_user_id,title,description,bot_id,due_date,priority,status,steps_json,task_id,version,created_at,updated_at,deleted_at,undated);
CREATE TABLE todo_events(id INTEGER PRIMARY KEY,todo_id,label,created_at);
CREATE TABLE todo_runs(client_id TEXT PRIMARY KEY,todo_id,request_hash,task_id);
CREATE TABLE todo_tool_receipts(call_id TEXT PRIMARY KEY,argument_hash,todo_id);
CREATE TABLE todo_attachments(todo_id,attachment_id,sort_order,created_at,PRIMARY KEY(todo_id,attachment_id));
CREATE TABLE user_preferences(key TEXT PRIMARY KEY,value_json,version,updated_at);
INSERT INTO todos VALUES('x','personal','local-owner','title','',NULL,'','普通','todo','[]',NULL,1,1,1,NULL,1);
INSERT INTO todo_events VALUES(12,'x','created',1);
INSERT INTO todo_attachments VALUES('x','a',0,1);
INSERT INTO user_preferences VALUES('todo.dailyPanel','{"enabled":false}',1,1);
INSERT INTO todo_tool_receipts VALUES('t','h','x');"#).expect("schema");
            }
            db.phase("IMPORTING").await;
            const USERS: &[Mapping] = &[Mapping::copy(
                "users",
                "app.users",
                &["id"],
                &[
                    Column::new("id", Kind::Text),
                    Column::new("status", Kind::Text),
                ],
            )];
            let tables = [USERS, TABLES].concat();

            let plan = Plan {
                wid: db.wid,
                version: "todos.2",
                chunk_size: 1,
                secrets: None,
                seal: false,
            };
            crate::import::tests::cross_domain::seed_import_parents(&db, &plan, &path, &tables)
                .await;
            for _ in 0..2 {
                let report = plan
                    .run(
                        &db.import,
                        &[Snapshot {
                            path: &path,
                            tables: &tables,
                        }],
                        |_| true,
                    )
                    .await
                    .expect("import");
                assert_eq!(report.checked, 6);
            }
            assert_eq!(
                sqlx::query_scalar::<_, i64>("SELECT max(id) FROM app.todo_events")
                    .fetch_one(&db.admin)
                    .await
                    .expect("watermark"),
                12
            );
            std::fs::remove_file(path).expect("cleanup");
        }
        isolated(scenario).await;
    }
}
