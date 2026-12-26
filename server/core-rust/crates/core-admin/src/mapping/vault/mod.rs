use crate::import::{Column, Disposition, Error, Kind, Mapping, Result, RowView, Value};

// Only ids produced by the old writers. A new writer must declare its authority.
fn shared(row: RowView<'_>) -> Result<bool> {
    classify(row.get("id")?)
}

fn classify(value: &Value) -> Result<bool> {
    match value {
        Value::Text(id) if crate::mapping::identity::identity_secret(id) => Ok(true),
        Value::Text(id)
            if matches!(
                id.as_str(),
                // D04 owns the host pairing and device configuration in app.secrets.
                "node-config"
                    | "model-key"
                    | "host-node-pair"
                    | "retrieval-embedding-key"
                    | "retrieval-rerank-key"
            ) || id.starts_with("model-key:")
                || id.starts_with("vault:sec_") =>
        {
            Ok(false)
        }
        // The import error type only accepts static field names. Never include
        // an opaque id, its instance suffix or the encrypted column in diagnostics.
        Value::Text(id) => {
            let kind = secret_kind(id);
            eprintln!("secrets.id 未知编号种类 {kind}");
            Err(Error::InvalidSource {
                table: "secrets",
                column: "id (未知编号种类)",
            })
        }
        _ => Err(Error::InvalidSource {
            table: "secrets",
            column: "id (非文本)",
        }),
    }
}
fn secret_kind(id: &str) -> &str {
    let kind = id.split_once(':').map_or(id, |(kind, _)| kind);
    if (1..=32).contains(&kind.len()) && kind.bytes().all(|c| c.is_ascii_lowercase() || c == b'-') {
        kind
    } else {
        "非标准编号"
    }
}

pub const TABLES: &[Mapping] = &[
    // D02 alone imports identity-session and identity-login. The filtered
    // count in this mapping's audit must equal its share of the split.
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
    Mapping::copy(
        "vault_events",
        "app.vault_events",
        &["id"],
        &[
            Column::legacy_seq(),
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
    ),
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::import::{Plan, Snapshot};
    use core_store::postgres::fixture::isolated;
    use rusqlite::Connection;
    #[test]
    fn diagnostics_omit_instances_and_untrusted_bytes() {
        assert_eq!(
            secret_kind("future-provider:private-instance"),
            "future-provider"
        );
        assert_eq!(
            secret_kind("future\nprovider:private-instance"),
            "非标准编号"
        );
        assert_eq!(secret_kind("opaque_123"), "非标准编号");
        let err = classify(&Value::Text("future-provider:private-instance".into()))
            .expect_err("new writers must register their authority");
        assert!(matches!(
            err,
            Error::InvalidSource {
                table: "secrets",
                ..
            }
        ));
        assert!(!err.to_string().contains("private-instance"));
        assert!(classify(&Value::Integer(1)).is_err());
    }
    #[tokio::test]
    async fn legacy_vault_import_rechecks_resume() {
        async fn scenario(db: core_store::postgres::fixture::Database) {
            let key =
                core_domain::domains::vault::VaultKey::from_root(&[77; 32], None).expect("key");
            let sample = key
                .encrypt(r#"{"v":1,"item":"sec_aaaaaaaaaaaa","values":{"pwd":"sample"}}"#)
                .expect("envelope");
            let path =
                std::env::temp_dir().join(format!("test_vault_{}.sqlite", uuid::Uuid::new_v4()));
            {
                let conn = Connection::open(&path).expect("synthetic");
                conn.execute_batch(r#"CREATE TABLE secrets(id TEXT PRIMARY KEY,ciphertext TEXT);
CREATE TABLE vault_items(id TEXT PRIMARY KEY,workspace_id,owner_user_id,scene,form_json,secret_ref,created_by,version,created_at,updated_at,last_used_at,deleted_at);
CREATE TABLE vault_requests(id TEXT PRIMARY KEY,kind,item_id,scene,form_json,requester,conversation_id,message_id,cli_request_id,tool_call_id,status,decided_by_session_id,decided_device,created_at,expires_at,decided_at,expected_version);
CREATE TABLE vault_events(id TEXT PRIMARY KEY,item_id,actor,action,tool_call_id,sink,channel,created_at);
INSERT INTO vault_events(rowid,id,item_id,actor,action,tool_call_id,sink,channel,created_at) VALUES(9351,'event','sec_aaaaaaaaaaaa','user','create',NULL,NULL,'app',1);
CREATE TABLE vault_wakeups(request_id TEXT PRIMARY KEY,target_kind,target_id,conversation_id,content,session_id,source_key,status,attempts,next_at,created_at,delivered_at);
INSERT INTO vault_items VALUES('sec_aaaaaaaaaaaa','personal','local-owner','example','{"fields":[]}','vault:sec_aaaaaaaaaaaa','user',1,0,1,NULL,NULL);"#).expect("schema");

                let identity = key.encrypt("fixture").expect("identity");
                for id in [
                    "identity-session:test",
                    "identity-login:test",
                    "vault:sec_aaaaaaaaaaaa",
                    "node-config",
                    "host-node-pair",
                    "model-key",
                    "model-key:fixture",
                ] {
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
            }
            db.phase("IMPORTING").await;
            sqlx::query("SELECT control.provision_vault_roles()")
                .execute(&db.admin)
                .await
                .expect("grant");
            let secrets = crate::import::Secrets::from_root(&[77; 32], None).expect("key");
            let mut plan = Plan {
                wid: db.wid,
                version: "vault.3",
                chunk_size: 1,
                secrets: Some(&secrets),
                seal: false,
            };
            let mut tables = TABLES.to_vec();
            tables.push(
                *crate::mapping::identity::TABLES
                    .iter()
                    .find(|m| m.target == "control.identity_secrets")
                    .expect("D02 split"),
            );
            for seal in [false, true] {
                plan.seal = seal;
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
                assert_eq!(report.checked, 9);
                let audit = report
                    .mappings
                    .iter()
                    .find(|m| m.target == "app.secrets")
                    .expect("vault audit");
                assert_eq!(audit.filtered, 2);
                let saved = sqlx::query_scalar::<_, String>(
                    "SELECT ciphertext FROM app.secrets WHERE id='vault:sec_aaaaaaaaaaaa'",
                )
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

            let counts: (i64, i64, i64) = sqlx::query_as(
                "SELECT
                (SELECT count(*) FROM control.identity_secrets WHERE id LIKE 'identity-%'),
                (SELECT count(*) FROM control.secrets WHERE id LIKE 'identity-%'),
                (SELECT count(*) FROM app.secrets WHERE id LIKE 'identity-%')",
            )
            .fetch_one(&db.admin)
            .await
            .expect("one authority");
            assert_eq!(counts, (2, 0, 0));
            assert_eq!(
                sqlx::query_scalar::<_, String>(
                    "SELECT id FROM app.secrets WHERE id='node-config'"
                )
                .fetch_one(&db.admin)
                .await
                .expect("local"),
                "node-config"
            );
            assert_eq!(
                sqlx::query_scalar::<_, i64>("SELECT legacy_seq FROM app.vault_events")
                    .fetch_one(&db.admin)
                    .await
                    .expect("sequence"),
                9351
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
