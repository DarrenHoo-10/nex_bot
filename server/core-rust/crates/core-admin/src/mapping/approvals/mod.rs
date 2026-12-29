use crate::import::{Column, Disposition, Error, Kind, Mapping, Value};
pub(crate) mod legacy;
pub const TABLES: &[Mapping] = &[
    Mapping::copy(
        "agent_approval_settings",
        "app.agent_approval_settings",
        &["bot_id"],
        &[
            Column::new("bot_id", Kind::Text),
            Column::new("mode", Kind::Text),
            Column::new("version", Kind::Integer),
        ],
    ),
    Mapping::copy(
        "agent_approval_rules",
        "app.agent_approval_rules",
        &["id"],
        &[
            Column::new("id", Kind::Text),
            Column::new("bot_id", Kind::Text),
            Column::new("action", Kind::Text),
            Column::new("target_id", Kind::Text),
            Column::new("operation", Kind::Text),
            Column::new("policy_version", Kind::Integer),
            Column::new("resource_version", Kind::Integer),
            Column::new("created_at", Kind::Integer),
        ],
    ),
    Mapping {
        defaults: &["effect_key"],
        ..Mapping::copy(
            "approvals",
            "app.approvals",
            &["id"],
            &[
                Column::legacy_seq(),
                Column::new("id", Kind::Text),
                Column::new("tool_call_id", Kind::Text),
                Column::new("workspace_id", Kind::Text),
                Column::new("owner_user_id", Kind::Text),
                Column::new("argument_hash", Kind::Text),
                Column::new("bot_policy_version", Kind::Integer),
                Column {
                    nullable: true,
                    ..Column::new("device_grant_id", Kind::Text)
                },
                Column {
                    nullable: true,
                    ..Column::new("grant_version", Kind::Integer)
                },
                Column {
                    nullable: true,
                    ..Column::new("local_policy_version", Kind::Integer)
                },
                Column::new("status", Kind::Text),
                Column {
                    nullable: true,
                    ..Column::new("decided_by_session_id", Kind::Text)
                },
                Column {
                    nullable: true,
                    ..Column::new("decided_at", Kind::Integer)
                },
                Column {
                    nullable: true,
                    ..Column::new("consumed_at", Kind::Integer)
                },
                Column::new("created_at", Kind::Integer),
                Column::new("expires_at", Kind::Integer),
                Column::new("version", Kind::Integer),
            ],
        )
    },
    Mapping {
        disposition: Disposition::Split,
        ignored: &["id", "script"],
        filter: |r| match r.get("id")? {
            Value::Integer(1) => Ok(true),
            _ => Err(Error::Invalid),
        },
        ..Mapping::copy(
            "auto_approval_settings",
            "app.auto_approval_settings",
            &["id"],
            &[
                Column::new("enabled", Kind::Boolean),
                Column {
                    nullable: true,
                    ..Column::new("connection_id", Kind::Text)
                },
                Column {
                    nullable: true,
                    ..Column::new("model", Kind::Text)
                },
                Column::new("version", Kind::Integer),
            ],
        )
    },
    Mapping {
        disposition: Disposition::Split,
        ignored: &["id", "enabled", "connection_id", "model", "version"],
        filter: |r| match r.get("script")? {
            Value::Text(s) => Ok(!s.is_empty()),
            _ => Err(Error::Invalid),
        },
        ..Mapping::copy(
            "auto_approval_settings",
            "app.auto_approval_scripts",
            &["id"],
            &[Column::new("script", Kind::OptionalCiphertext)],
        )
    },
    Mapping {
        sequence: Some("id"),
        ..Mapping::copy(
            "auto_approval_log",
            "app.auto_approval_log",
            &["id"],
            &[
                Column::new("id", Kind::Integer),
                Column::new("source", Kind::Text),
                Column::new("request_id", Kind::Text),
                Column::new("created_at", Kind::Integer),
                Column::new("body", Kind::Ciphertext),
            ],
        )
    },
    Mapping::copy(
        "auto_approval_usage",
        "app.auto_approval_usage",
        &["id"],
        &[
            Column::new("id", Kind::Text),
            Column::new("purpose", Kind::Text),
            Column::new("model", Kind::Text),
            Column::new("status", Kind::Text),
            Column::new("reserved_tokens", Kind::Integer),
            Column {
                nullable: true,
                ..Column::new("input_tokens", Kind::Integer)
            },
            Column {
                nullable: true,
                ..Column::new("output_tokens", Kind::Integer)
            },
            Column {
                nullable: true,
                ..Column::new("cache_read", Kind::Integer)
            },
            Column {
                nullable: true,
                ..Column::new("cache_write", Kind::Integer)
            },
            Column::new("created_at", Kind::Integer),
            Column {
                nullable: true,
                ..Column::new("finished_at", Kind::Integer)
            },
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
    async fn legacy_approvals_import_rechecks_resume() {
        async fn scenario(db: core_store::postgres::fixture::Database) {
            let path = std::env::temp_dir()
                .join(format!("test_approvals_{}.sqlite", uuid::Uuid::new_v4()));
            {
                let conn = Connection::open(&path).expect("synthetic");
                conn.execute_batch(r#"CREATE TABLE agent_approval_settings(bot_id TEXT PRIMARY KEY,mode,version);
CREATE TABLE agent_approval_rules(id TEXT PRIMARY KEY,bot_id,action,target_id,operation,policy_version,resource_version,created_at);
CREATE TABLE approvals(id TEXT PRIMARY KEY,tool_call_id,workspace_id,owner_user_id,argument_hash,bot_policy_version,device_grant_id,grant_version,local_policy_version,status,decided_by_session_id,decided_at,consumed_at,created_at,expires_at,version);
CREATE TABLE auto_approval_settings(id INTEGER PRIMARY KEY,enabled,connection_id,model,script,version);
CREATE TABLE auto_approval_log(id INTEGER PRIMARY KEY,source,request_id,created_at,body);
CREATE TABLE auto_approval_usage(id TEXT PRIMARY KEY,purpose,model,status,reserved_tokens,input_tokens,output_tokens,cache_read,cache_write,created_at,finished_at);
INSERT INTO auto_approval_settings VALUES(1,0,NULL,NULL,'',1);
INSERT INTO approvals VALUES('id','tool','personal','local-owner','aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa',1,NULL,NULL,NULL,'pending',NULL,NULL,NULL,1,2,1);"#).expect("schema");
                let key =
                    core_domain::domains::vault::VaultKey::from_root(&[77; 32], None).expect("key");
                conn.execute(
                    "INSERT INTO auto_approval_log VALUES(37,'NexBot','older',1,?1),(8042,'NexBot','recent',1,?1)",
                    [key.encrypt("{}").expect("cipher")],
                )
                .expect("history");
            }
            db.phase("IMPORTING").await;
            let secrets = crate::import::Secrets::from_root(&[77; 32], None).expect("key");

            let mut plan = Plan {
                wid: db.wid,
                version: "approvals.3",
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
                assert_eq!(report.checked, 4);
                assert_eq!(report.absent_ciphertext_rows, 1);
            }
            assert_eq!(
                sqlx::query_scalar::<_, i64>("SELECT count(*) FROM app.auto_approval_scripts")
                    .fetch_one(&db.admin)
                    .await
                    .expect("empty"),
                0
            );
            std::fs::remove_file(path).expect("cleanup");
            db.phase("RUST_ACTIVE").await;
            let ctx = core_store::test_support::workspace(db.wid, 1).0;
            let store = db.store().await;
            let fence = ctx
                .claim(&store, &core_store::postgres::fixture::call())
                .await
                .expect("claim");
            db.seed(&store, &ctx, &fence, "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
                INSERT INTO app.auto_approval_log(wid,source,request_id,created_at,body)
                SELECT wid,source,'new',created_at,body FROM app.auto_approval_log WHERE wid=app.current_wid() AND request_id='recent';").await;
            let ids: Vec<i64> =
                sqlx::query_scalar("SELECT id FROM app.auto_approval_log WHERE wid=$1 ORDER BY id")
                    .bind(db.wid)
                    .fetch_all(&db.admin)
                    .await
                    .expect("newer than imported");
            assert_eq!(ids.len(), 3);
            assert_eq!(ids[..2], [37, 8042]);
            assert!(ids[2] > 8042);
        }
        isolated(scenario).await;
    }
}
