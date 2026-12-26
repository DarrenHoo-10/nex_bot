use crate::import::{Column, Disposition, Error, Kind, Mapping, Result, RowView, Value};

// Only ids produced by the old writers. A new writer must declare its authority.
fn shared(row: RowView<'_>) -> Result<bool> {
    match row.get("id")? {
        Value::Text(id)
            if id.starts_with("identity-login:") || id.starts_with("identity-session:") =>
        {
            Ok(true)
        }
        Value::Text(id)
            if matches!(
                id.as_str(),
                "model-key" | "host-node-pair" | "retrieval-embedding-key" | "retrieval-rerank-key"
            ) || id.starts_with("model-key:")
                || id.starts_with("vault:sec_") =>
        {
            Ok(false)
        }
        _ => Err(Error::Invalid),
    }
}
pub const TABLES: &[Mapping] = &[
    Mapping {
        disposition: Disposition::Split,
        filter: shared,
        ..Mapping::copy(
            "secrets",
            "control.secrets",
            &["id"],
            &[
                Column::new("id", Kind::Text),
                Column::new("ciphertext", Kind::Ciphertext),
            ],
        )
    },
    Mapping {
        disposition: Disposition::Split,
        filter: |row| Ok(!shared(row)?),
        ..Mapping::copy(
            "secrets",
            "app.secrets",
            &["id"],
            &[
                Column::new("id", Kind::Text),
                Column::new("ciphertext", Kind::Ciphertext),
            ],
        )
    },
    Mapping::copy(
        "vault_items",
        "app.vault_items",
        &["id"],
        &[
            Column::new("id", Kind::Text),
            Column::new("workspace_id", Kind::Text),
            Column::new("owner_user_id", Kind::Text),
            Column::new("scene", Kind::Text),
            Column::new("form_json", Kind::Jsonb),
            Column::new("secret_ref", Kind::Text),
            Column::new("created_by", Kind::Text),
            Column::new("version", Kind::Integer),
            Column::new("created_at", Kind::Integer),
            Column::new("updated_at", Kind::Integer),
            Column {
                nullable: true,
                ..Column::new("last_used_at", Kind::Integer)
            },
            Column {
                nullable: true,
                ..Column::new("deleted_at", Kind::Integer)
            },
        ],
    ),
    Mapping::copy(
        "vault_requests",
        "app.vault_requests",
        &["id"],
        &[
            Column::new("id", Kind::Text),
            Column::new("kind", Kind::Text),
            Column {
                nullable: true,
                ..Column::new("item_id", Kind::Text)
            },
            Column {
                nullable: true,
                ..Column::new("scene", Kind::Text)
            },
            Column {
                nullable: true,
                ..Column::new("form_json", Kind::Jsonb)
            },
            Column::new("requester", Kind::Text),
            Column {
                nullable: true,
                ..Column::new("conversation_id", Kind::Text)
            },
            Column {
                nullable: true,
                ..Column::new("message_id", Kind::Text)
            },
            Column {
                nullable: true,
                ..Column::new("cli_request_id", Kind::Text)
            },
            Column {
                nullable: true,
                ..Column::new("tool_call_id", Kind::Text)
            },
            Column::new("status", Kind::Text),
            Column {
                nullable: true,
                ..Column::new("decided_by_session_id", Kind::Text)
            },
            Column {
                nullable: true,
                ..Column::new("decided_device", Kind::Text)
            },
            Column::new("created_at", Kind::Integer),
            Column::new("expires_at", Kind::Integer),
            Column {
                nullable: true,
                ..Column::new("decided_at", Kind::Integer)
            },
            Column {
                nullable: true,
                ..Column::new("expected_version", Kind::Integer)
            },
        ],
    ),
    Mapping {
        defaults: &["legacy_seq"],
        ..Mapping::copy(
            "vault_events",
            "app.vault_events",
            &["id"],
            &[
                Column::new("id", Kind::Text),
                Column::new("item_id", Kind::Text),
                Column::new("actor", Kind::Text),
                Column::new("action", Kind::Text),
                Column {
                    nullable: true,
                    ..Column::new("tool_call_id", Kind::Text)
                },
                Column {
                    nullable: true,
                    ..Column::new("sink", Kind::Text)
                },
                Column {
                    nullable: true,
                    ..Column::new("channel", Kind::Text)
                },
                Column::new("created_at", Kind::Integer),
            ],
        )
    },
    Mapping::copy(
        "vault_wakeups",
        "app.vault_wakeups",
        &["request_id"],
        &[
            Column::new("request_id", Kind::Text),
            Column::new("target_kind", Kind::Text),
            Column::new("target_id", Kind::Text),
            Column {
                nullable: true,
                ..Column::new("conversation_id", Kind::Text)
            },
            Column::new("content", Kind::Text),
            Column::new("session_id", Kind::Text),
            Column::new("source_key", Kind::Text),
            Column::new("status", Kind::Text),
            Column::new("attempts", Kind::Integer),
            Column::new("next_at", Kind::Integer),
            Column::new("created_at", Kind::Integer),
            Column {
                nullable: true,
                ..Column::new("delivered_at", Kind::Integer)
            },
        ],
    ),
];

/// SQLite exposes rowid for TEXT primary keys, but the shared reader can only see
/// declared columns. On a disposable staging copy, materialize it without firing
/// legacy UPDATE triggers. The original, frozen snapshot stays read-only.
pub fn stage_event_order(copy: &mut rusqlite::Connection) -> Result<Vec<Mapping>> {
    let tx = copy.transaction().map_err(|_| Error::Source)?;
    // Disabling triggers on this one staging connection avoids producing synthetic sync events.
    let flag = rusqlite::config::DbConfig::SQLITE_DBCONFIG_ENABLE_TRIGGER;
    let previous = tx.db_config(flag)?;
    tx.set_db_config(flag, false)?;
    let result = tx.execute_batch(
        "ALTER TABLE vault_events ADD COLUMN legacy_seq INTEGER;
        UPDATE vault_events SET legacy_seq=rowid;",
    );
    tx.set_db_config(flag, previous)?;
    result?;
    tx.commit()?;
    let mut tables = TABLES.to_vec();
    let event = tables
        .iter_mut()
        .find(|m| m.source == "vault_events")
        .ok_or(Error::Mapping)?;
    const ORDERED: Mapping = Mapping::copy(
        "vault_events",
        "app.vault_events",
        &["id"],
        &[
            Column::new("id", Kind::Text),
            Column::new("item_id", Kind::Text),
            Column::new("actor", Kind::Text),
            Column::new("action", Kind::Text),
            Column {
                nullable: true,
                ..Column::new("tool_call_id", Kind::Text)
            },
            Column {
                nullable: true,
                ..Column::new("sink", Kind::Text)
            },
            Column {
                nullable: true,
                ..Column::new("channel", Kind::Text)
            },
            Column::new("created_at", Kind::Integer),
            Column::new("legacy_seq", Kind::InternalI64),
        ],
    );
    *event = ORDERED;
    Ok(tables)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::import::{Plan, Snapshot};
    use core_store::postgres::fixture::isolated;
    use rusqlite::Connection;
    #[tokio::test]
    async fn legacy_vault_import_rechecks_resume() {
        async fn scenario(db: core_store::postgres::fixture::Database) {
            let tables;
            let key =
                core_domain::domains::vault::VaultKey::from_root(&[77; 32], None).expect("key");
            let sample = key
                .encrypt(br#"{"v":1,"item":"sec_aaaaaaaaaaaa","values":{"pwd":"sample"}}"#)
                .expect("envelope");
            let path =
                std::env::temp_dir().join(format!("test_vault_{}.sqlite", uuid::Uuid::new_v4()));
            {
                let mut conn = Connection::open(&path).expect("synthetic");
                conn.execute_batch(r#"CREATE TABLE secrets(id TEXT PRIMARY KEY,ciphertext TEXT);
CREATE TABLE vault_items(id TEXT PRIMARY KEY,workspace_id,owner_user_id,scene,form_json,secret_ref,created_by,version,created_at,updated_at,last_used_at,deleted_at);
CREATE TABLE vault_requests(id TEXT PRIMARY KEY,kind,item_id,scene,form_json,requester,conversation_id,message_id,cli_request_id,tool_call_id,status,decided_by_session_id,decided_device,created_at,expires_at,decided_at,expected_version);
CREATE TABLE vault_events(id TEXT PRIMARY KEY,item_id,actor,action,tool_call_id,sink,channel,created_at);
INSERT INTO vault_events VALUES('event','sec_aaaaaaaaaaaa','user','create',NULL,NULL,'app',1);
CREATE TABLE vault_wakeups(request_id TEXT PRIMARY KEY,target_kind,target_id,conversation_id,content,session_id,source_key,status,attempts,next_at,created_at,delivered_at);
INSERT INTO vault_items VALUES('sec_aaaaaaaaaaaa','personal','local-owner','example','{"fields":[]}','vault:sec_aaaaaaaaaaaa','user',1,0,1,NULL,NULL);"#).expect("schema");

                let identity = key.encrypt(b"fixture").expect("identity");
                for id in ["identity-session:test", "vault:sec_aaaaaaaaaaaa"] {
                    let encoded = if id.starts_with("vault:") {
                        &sample
                    } else {
                        &identity
                    };
                    conn.execute(
                        "INSERT INTO secrets VALUES(?,?)",
                        rusqlite::params![id, encoded],
                    )
                    .expect("ciphertext");
                }
                tables = stage_event_order(&mut conn).expect("stage order");
            }
            db.phase("IMPORTING").await;
            sqlx::query("SELECT control.provision_vault_roles()")
                .execute(&db.admin)
                .await
                .expect("grant");
            let secrets = crate::import::Secrets::from_root(&[77; 32], None).expect("key");
            let plan = Plan {
                wid: db.wid,
                version: "vault.1",
                chunk_size: 1,
                secrets: Some(&secrets),
                seal: false,
            };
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
                assert_eq!(report.checked, 4);
                let saved = sqlx::query_scalar::<_, String>("SELECT ciphertext FROM app.secrets")
                    .fetch_one(&db.admin)
                    .await
                    .expect("cipher");
                assert!(saved == sample);
                assert!(
                    key.open("sec_aaaaaaaaaaaa", &saved)
                        .expect("read back")
                        .field("pwd")
                        == Some("sample")
                );
            }

            assert_eq!(
                sqlx::query_scalar::<_, String>("SELECT id FROM control.secrets")
                    .fetch_one(&db.admin)
                    .await
                    .expect("shared"),
                "identity-session:test"
            );
            assert_eq!(
                sqlx::query_scalar::<_, String>("SELECT id FROM app.secrets")
                    .fetch_one(&db.admin)
                    .await
                    .expect("local"),
                "vault:sec_aaaaaaaaaaaa"
            );
            assert_eq!(
                sqlx::query_scalar::<_, i64>("SELECT legacy_seq FROM app.vault_events")
                    .fetch_one(&db.admin)
                    .await
                    .expect("sequence"),
                1
            );
            assert!(
                sqlx::query("SELECT * FROM control.secrets")
                    .execute(&db.runtime)
                    .await
                    .is_err()
            );
            std::fs::remove_file(path).expect("cleanup");
        }
        isolated(scenario).await;
    }
}
