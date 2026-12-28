use crate::import::{Column, Disposition, Kind, Mapping};
const fn optional(name: &'static str, kind: Kind) -> Column {
    Column {
        nullable: true,
        ..Column::new(name, kind)
    }
}
pub const TABLES: &[Mapping] = &[
    Mapping {
        disposition: Disposition::Split,
        filter: shared,
        ..Mapping::copy(
            "personal_feishu_apps",
            "control.shared_feishu_apps",
            &["connector_id"],
            &[
                Column::new("connector_id", Kind::Text),
                Column::new("app_id", Kind::Text),
                Column::new("brand", Kind::Text),
                Column::new("app_secret", Kind::Ciphertext),
                optional("owner_open_id", Kind::Text),
                optional("bind_code", Kind::Text),
                optional("bind_expires_at", Kind::Integer),
                Column::new("bot_id", Kind::Text),
                optional("bot_open_id", Kind::Text),
                optional("user_token", Kind::Ciphertext),
                Column::new("user_scopes_json", Kind::Text),
                optional("user_token_expires_at", Kind::Integer),
                Column::new("connection", Kind::Text),
                optional("error", Kind::Text),
                Column::new("created_at", Kind::Integer),
                optional("bot_name", Kind::Text),
                optional("bot_avatar", Kind::Text),
                Column::new("profile_revision", Kind::Integer),
                optional("profile_status", Kind::Text),
            ],
        )
    },
    Mapping::copy(
        "feishu_account_bindings",
        "control.feishu_account_bindings",
        &["app_id", "tenant_key", "open_id"],
        &[
            Column::new("app_id", Kind::Text),
            Column::new("tenant_key", Kind::Text),
            Column::new("open_id", Kind::Text),
            Column::new("issuer", Kind::Text),
            Column::new("subject", Kind::Text),
            Column::new("enabled", Kind::Boolean),
            Column::new("version", Kind::Integer),
        ],
    ),
    Mapping::copy(
        "feishu_account_codes",
        "control.feishu_account_codes",
        &["code_hash"],
        &[
            Column::new("code_hash", Kind::Text),
            Column::new("app_id", Kind::Text),
            Column::new("issuer", Kind::Text),
            Column::new("subject", Kind::Text),
            Column::new("expires_at", Kind::Integer),
            optional("consumed_at", Kind::Integer),
        ],
    ),
    Mapping {
        defaults: &["version"],
        ..Mapping::copy(
            "feishu_group_claims",
            "control.feishu_group_claims",
            &["app_id", "tenant_key", "chat_id"],
            &[
                Column::new("app_id", Kind::Text),
                Column::new("tenant_key", Kind::Text),
                Column::new("chat_id", Kind::Text),
                Column::new("issuer", Kind::Text),
                Column::new("subject", Kind::Text),
                Column::new("actor_open_id", Kind::Text),
                Column::new("enabled", Kind::Boolean),
            ],
        )
    },
    Mapping::copy(
        "feishu_group_members",
        "control.feishu_group_members",
        &["app_id", "tenant_key", "chat_id", "open_id"],
        &[
            Column::new("app_id", Kind::Text),
            Column::new("tenant_key", Kind::Text),
            Column::new("chat_id", Kind::Text),
            Column::new("open_id", Kind::Text),
            Column::new("seen_at", Kind::Integer),
        ],
    ),
    Mapping {
        defaults: &["kind", "next_at"],
        ..Mapping::copy(
            "feishu_router_inbox",
            "control.feishu_router_inbox",
            &["app_id", "tenant_key", "chat_id", "message_id"],
            &[
                Column::new("app_id", Kind::Text),
                Column::new("tenant_key", Kind::Text),
                Column::new("message_id", Kind::Text),
                Column::new("chat_id", Kind::Text),
                Column::new("payload", Kind::Text),
                Column::new("state", Kind::Text),
                optional("target_issuer", Kind::Text),
                optional("target_subject", Kind::Text),
                optional("binding_version", Kind::Integer),
                optional("actor_open_id", Kind::Text),
                Column {
                    nullable: true,
                    ..Column::derived("skip_reason", Kind::Text, legacy_reason)
                },
            ],
        )
    },
];

// Keep a per-row category, rather than counting mapper invocations. The
// importer runs both projection and verification and can resume by chunk.
fn legacy_reason(r: crate::import::RowView<'_>) -> crate::import::Result<crate::import::Value> {
    use crate::import::Value;
    if !matches!(r.get("state")?,Value::Text(s) if s=="pending") {
        return Ok(Value::Null);
    }
    let reason = if !matches!(r.get("binding_version")?,Value::Integer(n) if *n>0) {
        let binding = if let Value::Text(payload) = r.get("payload")? {
            serde_json::from_str::<serde_json::Value>(payload)
                .ok()
                .and_then(|event| {
                    serde_json::from_str::<serde_json::Value>(event["message"]["content"].as_str()?)
                        .ok()
                })
                .is_some_and(|data| {
                    data["text"]
                        .as_str()
                        .is_some_and(|s| s.trim().starts_with("NEX-"))
                })
        } else {
            false
        };
        if binding {
            "unversioned_binding_request"
        } else {
            "missing_binding_version"
        }
    } else if matches!(r.get("target_issuer")?, Value::Null)
        || matches!(r.get("target_subject")?, Value::Null)
    {
        "unproven_target"
    } else {
        return Ok(Value::Null);
    };
    Ok(Value::Text(reason.into()))
}
// A frozen import uses exactly one configuration for both projections.
// The importer must explicitly opt out if no channel is shared.
static APP: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
pub fn configure(app: Option<String>) -> crate::import::Result<()> {
    if app.as_ref().is_some_and(|s| s.trim().is_empty()) {
        return Err(crate::import::Error::Mapping);
    }
    if APP.get_or_init(|| app.clone()) != &app {
        return Err(crate::import::Error::Mapping);
    }
    Ok(())
}
pub(super) fn shared(r: crate::import::RowView<'_>) -> crate::import::Result<bool> {
    use crate::import::{Error, Value};
    let Value::Text(id) = r.get("app_id")? else {
        return Err(Error::Invalid);
    };
    Ok(APP.get().ok_or(Error::Mapping)?.as_ref() == Some(id))
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::import::{Plan, Secrets, Snapshot};
    #[tokio::test]
    async fn frozen_router() {
        async fn scenario(db: core_store::postgres::fixture::Database) {
            configure(Some("a".into())).unwrap();
            let path = std::env::temp_dir().join(format!("router-{}.sqlite", uuid::Uuid::new_v4()));
            {
                let conn = rusqlite::Connection::open(&path).unwrap();
                conn.execute_batch(include_str!("../../../../../fixtures/D18/schema.sql"))
                    .unwrap();
                let key =
                    core_domain::legacy_crypto::WorkspaceCipher::from_root(&[7; 32], None).unwrap();
                let secret = key.encrypt("unit").unwrap();
                for app in ["a", "private"] {
                    conn.execute("INSERT INTO personal_feishu_apps(connector_id,app_id,brand,app_secret,bot_id,created_at) VALUES(?1,?1,'feishu',?2,'b',1)",[app,&secret]).unwrap();
                }
                for (id, body) in [("bind", "NEX-fixture"), ("legacy", "hello")] {
                    let payload=serde_json::json!({"message":{"content":serde_json::json!({"text":body}).to_string()}}).to_string();
                    conn.execute("INSERT INTO feishu_router_inbox VALUES('a','t',?1,'g',?2,'pending',NULL,NULL,NULL,NULL)",[id,&payload]).unwrap();
                }
                conn.execute_batch(
                    "INSERT INTO feishu_account_bindings VALUES('a','t','o','i','s',1,4);
 INSERT INTO feishu_account_codes VALUES('hash','a','i','s',10,NULL);
 INSERT INTO feishu_group_claims VALUES('a','t','g','i','s','o',1);
 INSERT INTO feishu_group_members VALUES('a','t','g','o',1);
 INSERT INTO feishu_router_inbox VALUES('a','t','m','g','{}','ignored',NULL,NULL,NULL,NULL)",
                )
                .unwrap();
            }
            // Only this D18 fixture models the public workspace. The
            // generic fixture binds its importer while legacy_key is "one".
            let login: String = sqlx::query_scalar("SELECT session_user::text")
                .fetch_one(&db.import)
                .await
                .unwrap();
            let prior: bool = sqlx::query_scalar(
                "SELECT has_any_column_privilege(current_user,
                'control.shared_feishu_apps','SELECT,INSERT')",
            )
            .fetch_one(&db.import)
            .await
            .unwrap();
            assert!(!prior);
            sqlx::query("UPDATE control.workspace SET legacy_key='edge' WHERE wid=$1")
                .bind(db.wid)
                .execute(&db.admin)
                .await
                .unwrap();
            sqlx::query("SELECT control.provision($1,$2::text::name,'import')")
                .bind(db.wid)
                .bind(login)
                .execute(&db.admin)
                .await
                .unwrap();
            db.phase("IMPORTING").await;
            let secrets = Secrets::from_root(&[7; 32], None).unwrap();
            let p = Plan {
                wid: db.wid,
                version: "D18",
                chunk_size: 4,
                secrets: Some(&secrets),
                seal: false,
            };
            let result = p
                .run(
                    &db.import,
                    &[Snapshot {
                        path: &path,
                        tables: TABLES,
                    }],
                    |_| true,
                )
                .await;
            std::fs::remove_file(path).unwrap();
            result.expect("import");
            let reasons:Vec<String>=sqlx::query_scalar("SELECT skip_reason FROM control.feishu_router_inbox WHERE skip_reason IS NOT NULL ORDER BY skip_reason").fetch_all(&db.admin).await.unwrap();
            assert_eq!(
                reasons,
                ["missing_binding_version", "unversioned_binding_request"]
            );
            assert_eq!(
                sqlx::query_scalar::<_, String>("SELECT app_id FROM control.shared_feishu_apps")
                    .fetch_all(&db.admin)
                    .await
                    .unwrap(),
                ["a"]
            );
        }
        core_store::postgres::fixture::isolated(scenario).await
    }
}
