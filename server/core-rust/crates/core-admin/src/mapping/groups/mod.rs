use crate::import::{Column, Kind, Mapping};
pub const TABLES: &[Mapping] = &[
    Mapping::copy(
        "group_defaults",
        "app.group_defaults",
        &["id"],
        &[
            Column::new("id", Kind::Integer),
            Column::new("rules", Kind::Text),
            Column::new("version", Kind::Integer),
        ],
    ),
    Mapping::copy(
        "native_groups",
        "app.native_groups",
        &["id"],
        &[
            Column::new("id", Kind::Text),
            Column::new("name", Kind::Text),
            Column::new("rules", Kind::Text),
            Column::new("version", Kind::Integer),
            Column::new("archived", Kind::Integer),
            Column::new("read_seq", Kind::Integer),
            Column::new("updated_at", Kind::Integer),
            Column {
                nullable: true,
                ..Column::new("lead_bot_id", Kind::Text)
            },
            Column {
                nullable: true,
                ..Column::new("dispatch_consent", Kind::Integer)
            },
        ],
    ),
    Mapping {
        defaults: &["external_join"],
        ..Mapping::copy(
            "group_members",
            "app.group_members",
            &["group_id", "bot_id"],
            &[
                Column::new("group_id", Kind::Text),
                Column::new("bot_id", Kind::Text),
                Column::new("position", Kind::Integer),
                Column::new("manager", Kind::Integer),
            ],
        )
    },
    Mapping::copy(
        "group_roots",
        "app.group_roots",
        &["id"],
        &[
            Column::new("id", Kind::Text),
            Column::new("used", Kind::Integer),
            Column::new("stopped", Kind::Integer),
            Column::new("session_id", Kind::Text),
            Column::new("fallback_used", Kind::Integer),
        ],
    ),
    Mapping {
        sequence: Some("seq"),
        ..Mapping::copy(
            "group_messages",
            "app.group_messages",
            &["seq"],
            &[
                Column::new("seq", Kind::Integer),
                Column::new("id", Kind::Text),
                Column::new("group_id", Kind::Text),
                Column::new("root_id", Kind::Text),
                Column {
                    nullable: true,
                    ..Column::new("sender_id", Kind::Text)
                },
                Column::new("author", Kind::Text),
                Column::new("content", Kind::Text),
                Column::new("mentions", Kind::Text),
                Column {
                    nullable: true,
                    ..Column::new("quote_id", Kind::Text)
                },
                Column::new("route", Kind::Text),
                Column::new("note", Kind::Text),
                Column {
                    nullable: true,
                    ..Column::new("snapshot", Kind::Text)
                },
                Column {
                    nullable: true,
                    ..Column::new("rule_version", Kind::Integer)
                },
                Column {
                    nullable: true,
                    ..Column::new("defaults_version", Kind::Integer)
                },
                Column {
                    nullable: true,
                    ..Column::new("source_task", Kind::Text)
                },
                Column::new("created_at", Kind::Integer),
                Column::new("return_pending", Kind::Integer),
                Column {
                    nullable: true,
                    ..Column::new("deleted_at", Kind::Integer)
                },
            ],
        )
    },
    Mapping::copy(
        "group_deliveries",
        "app.group_deliveries",
        &["id"],
        &[
            Column::new("id", Kind::Text),
            Column::new("group_id", Kind::Text),
            Column::new("root_id", Kind::Text),
            Column::new("message_id", Kind::Text),
            Column::new("bot_id", Kind::Text),
            Column::new("stage", Kind::Text),
            Column::new("status", Kind::Text),
            Column::new("detail", Kind::Text),
            Column {
                nullable: true,
                ..Column::new("task_id", Kind::Text)
            },
            Column::new("external_unread", Kind::Integer),
            Column::new("attempt", Kind::Integer),
            Column {
                nullable: true,
                ..Column::new("dispatch_id", Kind::Text)
            },
            Column {
                nullable: true,
                ..Column::new("dispatch_sent_at", Kind::Integer)
            },
        ],
    ),
    Mapping {
        sequence: Some("rowid"),
        ..Mapping::copy(
            "group_handoffs",
            "app.group_handoffs",
            &["rowid"],
            &[
                Column {
                    target: "legacy_seq",
                    ..Column::new("rowid", Kind::InternalI64)
                },
                Column::new("root_id", Kind::Text),
                Column::new("sender", Kind::Text),
                Column::new("recipient", Kind::Text),
            ],
        )
    },
    Mapping::copy(
        "group_files",
        "app.group_files",
        &["id"],
        &[
            Column::new("id", Kind::Text),
            Column::new("group_id", Kind::Text),
            Column {
                nullable: true,
                ..Column::new("message_id", Kind::Text)
            },
            Column::new("session_id", Kind::Text),
            Column::new("name", Kind::Text),
            Column::new("size", Kind::Integer),
            Column::new("mime", Kind::Text),
            Column::new("ciphertext", Kind::Ciphertext),
            Column::new("created_at", Kind::Integer),
        ],
    ),
    Mapping::copy(
        "group_task_origins",
        "app.group_task_origins",
        &["task_id"],
        &[
            Column::new("task_id", Kind::Text),
            Column::new("root_id", Kind::Text),
            Column::new("group_id", Kind::Text),
            Column::new("execution", Kind::Integer),
        ],
    ),
    Mapping::copy(
        "group_receipts",
        "app.group_receipts",
        &["actor", "operation_id"],
        &[
            Column::new("actor", Kind::Text),
            Column::new("operation_id", Kind::Text),
            Column::new("digest", Kind::Text),
            Column::new("result", Kind::Text),
        ],
    ),
    Mapping::copy(
        "group_projection_cleanup",
        "app.group_projection_cleanup",
        &["runtime_id"],
        &[Column::new("runtime_id", Kind::Text)],
    ),
    Mapping::copy(
        "group_conversations",
        "app.group_conversations",
        &["group_id", "bot_id"],
        &[
            Column::new("group_id", Kind::Text),
            Column::new("bot_id", Kind::Text),
            Column::new("conversation_id", Kind::Text),
            Column::new("through_seq", Kind::Integer),
        ],
    ),
    Mapping::copy(
        "group_dispatch_waits",
        "app.group_dispatch_waits",
        &["group_id", "root_id"],
        &[
            Column::new("group_id", Kind::Text),
            Column::new("bot_id", Kind::Text),
            Column::new("root_id", Kind::Text),
            Column::new("message_id", Kind::Text),
        ],
    ),
    Mapping::copy(
        "group_cli_sessions",
        "app.group_cli_sessions",
        &["session_key"],
        &[
            Column::new("session_key", Kind::Text),
            Column::new("group_id", Kind::Text),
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
    async fn legacy_groups_import_rechecks_resume() {
        async fn scenario(db: core_store::postgres::fixture::Database) {
            let path =
                std::env::temp_dir().join(format!("test_groups_{}.sqlite", uuid::Uuid::new_v4()));
            {
                let conn = Connection::open(&path).expect("synthetic");
                conn.execute_batch(r#"CREATE TABLE group_defaults(id,rules,version,PRIMARY KEY(id));
CREATE TABLE native_groups(id,name,rules,version,archived,read_seq,updated_at,lead_bot_id,dispatch_consent,PRIMARY KEY(id));
CREATE TABLE group_members(group_id,bot_id,position,manager,PRIMARY KEY(group_id,bot_id));
CREATE TABLE group_roots(id,used,stopped,session_id,fallback_used,PRIMARY KEY(id));
CREATE TABLE group_messages(seq INTEGER PRIMARY KEY AUTOINCREMENT,id,group_id,root_id,sender_id,author,content,mentions,quote_id,route,note,snapshot,rule_version,defaults_version,source_task,created_at,return_pending,deleted_at);
CREATE TABLE group_deliveries(id,group_id,root_id,message_id,bot_id,stage,status,detail,task_id,external_unread,attempt,dispatch_id,dispatch_sent_at,PRIMARY KEY(id));
CREATE TABLE group_handoffs(root_id,sender,recipient);
CREATE TABLE group_files(id,group_id,message_id,session_id,name,size,mime,ciphertext,created_at,PRIMARY KEY(id));
CREATE TABLE group_task_origins(task_id,root_id,group_id,execution,PRIMARY KEY(task_id));
CREATE TABLE group_receipts(actor,operation_id,digest,result,PRIMARY KEY(actor,operation_id));
CREATE TABLE group_projection_cleanup(runtime_id,PRIMARY KEY(runtime_id));
CREATE TABLE group_conversations(group_id,bot_id,conversation_id,through_seq,PRIMARY KEY(group_id,bot_id));
CREATE TABLE group_dispatch_waits(group_id,bot_id,root_id,message_id,PRIMARY KEY(group_id,root_id));
CREATE TABLE group_cli_sessions(session_key,group_id,PRIMARY KEY(session_key));
INSERT INTO group_defaults VALUES(1,'{}',1);
INSERT INTO native_groups VALUES('g','name','{}',1,0,0,1,'b',NULL);
INSERT INTO group_members VALUES('g','b',800,1);
INSERT INTO group_roots VALUES('r',2,0,'s',0);
INSERT INTO group_messages VALUES(8,'m','g','r',NULL,'owner','hello','[]',NULL,'quiet','',NULL,NULL,NULL,NULL,1,0,NULL);
UPDATE sqlite_sequence SET seq=2200 WHERE name='group_messages';
INSERT INTO group_handoffs VALUES('r','b','c');
INSERT INTO group_handoffs VALUES('r','b','c');"#).expect("schema");
            }
            db.phase("IMPORTING").await;

            let secrets = crate::import::Secrets::from_root(&[77; 32], None).expect("key");
            let mut plan = Plan {
                wid: db.wid,
                version: "groups.2",
                chunk_size: 1,
                secrets: Some(&secrets),
                seal: false,
            };
            crate::import::tests::cross_domain::seed_import_parents(&db, &plan, &path, TABLES)
                .await;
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
                assert_eq!(report.checked, 7);
            }
            assert_eq!(
                sqlx::query_scalar::<_, i64>("SELECT count(*) FROM app.group_handoffs")
                    .fetch_one(&db.admin)
                    .await
                    .expect("repeated directions"),
                2
            );
            std::fs::remove_file(path).expect("cleanup");
            db.phase("RUST_ACTIVE").await;
            let ctx = core_store::test_support::workspace(db.wid, 1).0;
            let store = db.store().await;
            let fence = ctx
                .claim(&store, &core_store::postgres::fixture::call())
                .await
                .expect("claim");
            db.seed(&store,&ctx,&fence,"INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
                INSERT INTO app.group_members(wid,group_id,bot_id,position,manager) VALUES(app.current_wid(),'g','c',801,0);
                INSERT INTO app.group_messages(wid,id,group_id,root_id,author,content,mentions,route,note,created_at,return_pending)
                VALUES(app.current_wid(),'new','g','r','owner','next','[]','quiet','',2,0);
                INSERT INTO app.group_handoffs(wid,root_id,sender,recipient) VALUES(app.current_wid(),'r','b','c');").await;
            let (pos,seq,handoffs): (i64,i64,i64) = sqlx::query_as("SELECT m.position,g.seq,(SELECT count(*) FROM app.group_handoffs WHERE wid=$1)
                FROM app.group_members m JOIN app.group_messages g USING(wid,group_id) WHERE m.wid=$1 AND m.bot_id='c' AND g.id='new'")
                .bind(db.wid).fetch_one(&db.admin).await.expect("continued");
            assert!(pos > 800 && seq > 2200);
            assert_eq!(handoffs, 3);
        }
        isolated(scenario).await;
    }
}
