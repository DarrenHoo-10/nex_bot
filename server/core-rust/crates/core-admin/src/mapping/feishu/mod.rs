//! Frozen workspace projection. Shared app keys are exclusively G-owned.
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
        filter: |r| Ok(!super::shared_feishu::shared(r)?),
        // PG assigns a receiver only to the private app on the first
        // committed insert. Neither historical input table has this proof.
        defaults: &["receiver_instance"],
        ..Mapping::copy(
            "personal_feishu_apps",
            "app.personal_feishu_apps",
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
    Mapping {
        disposition: Disposition::Split,
        filter: super::shared_feishu::shared,
        ignored: &[
            "app_secret",
            "owner_open_id",
            "bind_code",
            "bind_expires_at",
            "user_token",
            "user_scopes_json",
            "user_token_expires_at",
            "connection",
            "error",
            "bot_name",
            "bot_avatar",
            "profile_revision",
            "profile_status",
        ],
        ..Mapping::copy(
            "personal_feishu_apps",
            "app.feishu_shared_apps",
            &["connector_id"],
            &[
                Column::new("connector_id", Kind::Text),
                Column::new("app_id", Kind::Text),
                Column::new("brand", Kind::Text),
                Column::new("bot_id", Kind::Text),
                optional("bot_open_id", Kind::Text),
                Column::new("created_at", Kind::Integer),
            ],
        )
    },
    Mapping::copy(
        "personal_feishu_outbound",
        "app.personal_feishu_outbound",
        &["source_key"],
        &[
            Column::new("source_key", Kind::Text),
            Column::new("app_id", Kind::Text),
            Column::new("chat_id", Kind::Text),
            optional("message_id", Kind::Text),
            Column::new("created_at", Kind::Integer),
            optional("job_id", Kind::Text),
        ],
    ),
    Mapping::copy(
        "personal_feishu_messages",
        "app.personal_feishu_messages",
        &["app_id", "chat_id", "message_id"],
        &[
            Column::new("message_id", Kind::Text),
            Column::new("app_id", Kind::Text),
            Column::new("chat_id", Kind::Text),
            Column::new("chat_type", Kind::Text),
            Column::new("sender_open_id", Kind::Text),
            optional("task_id", Kind::Text),
            Column::new("created_at", Kind::Integer),
            Column::new("inline", Kind::Integer),
            optional("trigger_reason", Kind::Text),
            optional("conversation_id", Kind::Text),
            optional("root_id", Kind::Text),
            optional("parent_id", Kind::Text),
            optional("thread_id", Kind::Text),
            optional("payload", Kind::Text),
            Column::new("state", Kind::Text),
            Column::new("attempts", Kind::Integer),
            Column::new("next_at", Kind::Integer),
            optional("error", Kind::Text),
            Column::legacy_seq(),
        ],
    ),
    Mapping::copy(
        "feishu_topic_aliases",
        "app.feishu_topic_aliases",
        &["app_id", "chat_id", "alias"],
        &[
            Column::new("app_id", Kind::Text),
            Column::new("chat_id", Kind::Text),
            Column::new("alias", Kind::Text),
            Column::new("conversation_id", Kind::Text),
            Column::new("root_id", Kind::Text),
            optional("job_id", Kind::Text),
        ],
    ),
    Mapping::copy(
        "feishu_destinations",
        "app.feishu_destinations",
        &["app_id", "chat_id"],
        &[
            Column::new("app_id", Kind::Text),
            Column::new("chat_id", Kind::Text),
            Column::new("chat_type", Kind::Text),
            Column::new("actor_open_id", Kind::Text),
            Column::new("version", Kind::Integer),
            Column::new("enabled", Kind::Integer),
        ],
    ),
    Mapping::copy(
        "feishu_subscription_receipts",
        "app.feishu_subscription_receipts",
        &["call_id"],
        &[
            Column::new("call_id", Kind::Text),
            Column::new("request_hash", Kind::Text),
            Column::new("result_json", Kind::Text),
        ],
    ),
    Mapping::copy(
        "feishu_subscriptions",
        "app.feishu_subscriptions",
        &["id"],
        &[
            Column::new("id", Kind::Text),
            Column::new("app_id", Kind::Text),
            Column::new("chat_id", Kind::Text),
            Column::new("instance_id", Kind::Text),
            Column::new("kinds_json", Kind::Text),
            Column::new("scenarios_json", Kind::Text),
            Column::new("audience", Kind::Text),
            Column::new("enabled", Kind::Integer),
            Column::new("version", Kind::Integer),
            Column::new("updated_at", Kind::Integer),
        ],
    ),
    Mapping::copy(
        "feishu_delivery_parts",
        "app.feishu_delivery_parts",
        &["id"],
        &[
            Column::new("id", Kind::Text),
            Column::new("source_key", Kind::Text),
            Column::new("app_id", Kind::Text),
            Column::new("chat_id", Kind::Text),
            Column::new("conversation_id", Kind::Text),
            optional("root_id", Kind::Text),
            optional("job_id", Kind::Text),
            Column::new("content", Kind::Text),
            Column::new("part", Kind::Integer),
            Column::new("operation", Kind::Text),
            optional("target_id", Kind::Text),
            optional("message_id", Kind::Text),
            Column::new("uuid", Kind::Text),
            Column::new("state", Kind::Text),
            Column::new("attempts", Kind::Integer),
            Column::new("next_at", Kind::Integer),
            optional("subscription_id", Kind::Text),
            optional("subscription_version", Kind::Integer),
            optional("content_kind", Kind::Text),
            Column::new("audience", Kind::Text),
            optional("actor_open_id", Kind::Text),
            Column::new("created_at", Kind::Integer),
            Column::new("scenario", Kind::Text),
            optional("first_post_at", Kind::Integer),
            Column::new("post_tracking_version", Kind::Integer),
            optional("error", Kind::Text),
            Column::new("inline", Kind::Integer),
            Column::new("msg_type", Kind::Text),
        ],
    ),
    Mapping::copy(
        "feishu_delivery_reconciliations",
        "app.feishu_delivery_reconciliations",
        &["id"],
        &[
            Column::new("id", Kind::Text),
            Column::new("part_id", Kind::Text),
            Column::new("action", Kind::Text),
            Column::new("actor", Kind::Text),
            Column::new("evidence", Kind::Text),
            optional("message_id", Kind::Text),
            Column::new("previous_uuid", Kind::Text),
            optional("first_post_at", Kind::Integer),
            Column::new("recorded_at", Kind::Integer),
        ],
    ),
    Mapping::copy(
        "feishu_reply_cursors",
        "app.feishu_reply_cursors",
        &["bot_id"],
        &[
            Column::new("bot_id", Kind::Text),
            Column::new("seq", Kind::Integer),
        ],
    ),
    Mapping {
        defaults: &["next_at", "reason"],
        ..Mapping::copy(
            "feishu_reply_waiting",
            "app.feishu_reply_waiting",
            &["message_id"],
            &[
                Column::new("message_id", Kind::Text),
                Column::new("created_at", Kind::Integer),
            ],
        )
    },
    Mapping::copy(
        "feishu_group_settings",
        "app.feishu_group_settings",
        &["app_id", "chat_id"],
        &[
            Column::new("app_id", Kind::Text),
            Column::new("chat_id", Kind::Text),
            optional("name", Kind::Text),
            Column::new("kind", Kind::Text),
            optional("members", Kind::Integer),
            Column::new("trigger", Kind::Text),
            Column::new("session", Kind::Text),
            Column::new("context", Kind::Text),
            optional("conversation_id", Kind::Text),
            Column::new("in_group", Kind::Integer),
            Column::new("version", Kind::Integer),
            optional("refreshed_at", Kind::Integer),
            Column::new("updated_at", Kind::Integer),
            optional("avatar_url", Kind::Text),
            Column::new("reply_in_thread", Kind::Integer),
            Column::new("jev_config_json", Kind::Text),
        ],
    ),
    Mapping::copy(
        "feishu_jev_settings",
        "app.feishu_jev_settings",
        &["id"],
        &[
            Column::new("id", Kind::Integer),
            Column::new("config_json", Kind::Text),
            Column::new("version", Kind::Integer),
            Column::new("updated_at", Kind::Integer),
        ],
    ),
    Mapping::copy(
        "feishu_users",
        "app.feishu_users",
        &["app_id", "open_id"],
        &[
            Column::new("app_id", Kind::Text),
            Column::new("open_id", Kind::Text),
            Column::new("name", Kind::Text),
            Column::new("updated_at", Kind::Integer),
        ],
    ),
    Mapping::copy(
        "feishu_chat_history",
        "app.feishu_chat_history",
        &["app_id", "chat_id", "message_id"],
        &[
            Column::new("app_id", Kind::Text),
            Column::new("chat_id", Kind::Text),
            Column::new("message_id", Kind::Text),
            Column::new("sender_open_id", Kind::Text),
            Column::new("sender_name", Kind::Text),
            Column::new("is_bot", Kind::Integer),
            Column::new("msg_type", Kind::Text),
            Column::new("text_content", Kind::Text),
            optional("parent_id", Kind::Text),
            optional("root_id", Kind::Text),
            optional("thread_id", Kind::Text),
            Column::new("mentions_json", Kind::Text),
            optional("image_key", Kind::Text),
            optional("file_key", Kind::Text),
            Column::new("created_at", Kind::Integer),
            Column::legacy_seq(),
        ],
    ),
    Mapping::copy(
        "feishu_task_actions",
        "app.feishu_task_actions",
        &["id"],
        &[
            Column::new("id", Kind::Text),
            Column::new("task_id", Kind::Text),
            Column::new("app_id", Kind::Text),
            Column::new("chat_id", Kind::Text),
            Column::new("action", Kind::Text),
            optional("message_id", Kind::Text),
            Column::new("detail_json", Kind::Text),
            Column::new("created_at", Kind::Integer),
        ],
    ),
    Mapping {
        disposition: Disposition::Split,
        ..Mapping::copy(
            "feishu_stickers",
            "app.feishu_stickers",
            &["id"],
            &[
                Column::new("id", Kind::Text),
                Column::new("name", Kind::Text),
                Column::new("tags_json", Kind::Text),
                Column::new("usage_hint", Kind::Text),
                Column::new("source_kind", Kind::Text),
                optional("local_path", Kind::Text),
                Column::new("mime", Kind::Text),
                optional("content_hash", Kind::Text),
                Column::new("use_count", Kind::Integer),
                optional("last_used_at", Kind::Integer),
                Column::new("created_at", Kind::Integer),
                Column::new("updated_at", Kind::Integer),
            ],
        )
    },
    Mapping {
        disposition: Disposition::Split,
        filter: |r| Ok(!matches!(r.get("local_path")?, crate::import::Value::Null)),
        ignored: &[
            "name",
            "tags_json",
            "usage_hint",
            "source_kind",
            "local_path",
            "mime",
            "content_hash",
            "use_count",
            "last_used_at",
            "created_at",
            "updated_at",
        ],
        ..Mapping::copy(
            "feishu_stickers",
            "app.feishu_images",
            &["id"],
            &[
                Column {
                    target: "sticker_id",
                    ..Column::new("id", Kind::Text)
                },
                Column::derived("bytes", Kind::Bytes, sticker_image),
            ],
        )
    },
    Mapping::copy(
        "feishu_sticker_keys",
        "app.feishu_sticker_keys",
        &["sticker_id", "app_id"],
        &[
            Column::new("sticker_id", Kind::Text),
            Column::new("app_id", Kind::Text),
            optional("sticker_file_key", Kind::Text),
            optional("image_key", Kind::Text),
            Column::new("updated_at", Kind::Integer),
        ],
    ),
    Mapping::copy(
        "feishu_jev_decisions",
        "app.feishu_jev_decisions",
        &["id"],
        &[
            Column::new("id", Kind::Text),
            Column::new("app_id", Kind::Text),
            Column::new("chat_id", Kind::Text),
            Column::new("message_id", Kind::Text),
            Column::new("sender_name", Kind::Text),
            Column::new("preview", Kind::Text),
            Column::new("outcome", Kind::Text),
            Column::new("reason", Kind::Text),
            optional("named", Kind::Real),
            optional("followup", Kind::Real),
            optional("banter", Kind::Real),
            optional("error", Kind::Text),
            Column::new("created_at", Kind::Integer),
            optional("interaction_json", Kind::Text),
            Column::legacy_seq(),
        ],
    ),
];
// Configure the frozen feishu-stickers directory once, before opening the
// snapshot. Keys are file names and are never expanded from absolute paths.
static OBJECTS: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();
pub fn configure_images(root: &std::path::Path) -> crate::import::Result<()> {
    if !root.is_absolute()
        || root
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err(crate::import::Error::Source);
    }
    // Check every component before canonicalizing. Windows canonicalization
    // adds a verbatim prefix even when the directory is a normal absolute path.
    for dir in root.ancestors().take_while(|p| p.is_absolute()) {
        let meta = dir.symlink_metadata()?;
        if !meta.is_dir() || reparse_point(&meta) {
            return Err(crate::import::Error::Source);
        }
    }
    let canonical = root.canonicalize()?;
    if OBJECTS.get_or_init(|| canonical.clone()) != &canonical {
        return Err(crate::import::Error::Mapping);
    }
    Ok(())
}
fn reparse_point(meta: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    {
        meta.is_symlink()
    }
}
fn sticker_image(r: crate::import::RowView<'_>) -> crate::import::Result<crate::import::Value> {
    use crate::import::{Error, Value};
    use std::io::Read;
    let (Value::Text(file), Value::Text(digest)) = (r.get("local_path")?, r.get("content_hash")?)
    else {
        return Err(Error::Invalid);
    };
    if file.is_empty()
        || file.contains("..")
        || !file
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-.".contains(&b))
    {
        return Err(Error::Invalid);
    }
    let path = OBJECTS.get().ok_or(Error::Mapping)?.join(file);
    let meta = path.symlink_metadata()?;
    if !meta.is_file() || reparse_point(&meta) {
        return Err(Error::Source);
    }
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        opts.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let handle = opts.open(path)?;
    let opened = handle.metadata()?;
    if !opened.is_file() || reparse_point(&opened) {
        return Err(Error::Source);
    }
    let mut bytes = Vec::new();
    handle.take(10 * 1024 * 1024 + 1).read_to_end(&mut bytes)?;
    if bytes.is_empty()
        || bytes.len() > 10 * 1024 * 1024
        || core_domain::domains::feishu::image_digest(&bytes) != *digest
    {
        return Err(Error::Integrity);
    }
    Ok(Value::Blob(bytes))
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::import::{Plan, Secrets, Snapshot};
    #[tokio::test]
    async fn private_projection_and_history_order() {
        async fn scenario(db: core_store::postgres::fixture::Database) {
            crate::mapping::shared_feishu::configure(Some("a".into())).unwrap();
            let path = std::env::temp_dir().join(format!("feishu-{}.sqlite", uuid::Uuid::new_v4()));
            {
                let conn = rusqlite::Connection::open(&path).unwrap();
                conn.execute_batch(include_str!("../../../../../fixtures/D19/schema.sql"))
                    .unwrap();
                let root = path.with_extension("objects");
                std::fs::create_dir(&root).unwrap();
                configure_images(&root).unwrap();
                configure_images(&root.canonicalize().unwrap()).unwrap();
                #[cfg(unix)]
                {
                    let alias = root.with_extension("alias");
                    std::os::unix::fs::symlink(&root, &alias).unwrap();
                    std::fs::create_dir(root.join("child")).unwrap();
                    assert!(matches!(
                        configure_images(&alias),
                        Err(crate::import::Error::Source)
                    ));
                    assert!(matches!(
                        configure_images(&alias.join("child")),
                        Err(crate::import::Error::Source)
                    ));
                    std::fs::remove_file(alias).unwrap();
                    std::fs::remove_dir(root.join("child")).unwrap();
                }
                let bytes = b"\x89PNG\r\n\x1a\n";
                std::fs::write(root.join("st.png"), bytes).unwrap();
                conn.execute("INSERT INTO feishu_stickers(id,name,local_path,content_hash,created_at,updated_at) VALUES('s','icon','st.png',?1,1,1)",[core_domain::domains::feishu::image_digest(bytes)]).unwrap();
                let key =
                    core_domain::legacy_crypto::WorkspaceCipher::from_root(&[7; 32], None).unwrap();
                let secret = key.encrypt("unit").unwrap();
                for app in ["a", "private"] {
                    conn.execute("INSERT INTO personal_feishu_apps(connector_id,app_id,brand,app_secret,bot_id,created_at) VALUES(?1,?1,'feishu',?2,'b',1)",[app,&secret]).unwrap();
                }
                conn.execute_batch("INSERT INTO feishu_chat_history(rowid,app_id,chat_id,message_id,sender_open_id,created_at) VALUES(201,'a','c','m','o',5);
 INSERT INTO personal_feishu_messages(rowid,message_id,app_id,chat_id,chat_type,sender_open_id,created_at,state) VALUES(87,'m','a','c','group','o',5,'ignored');
 INSERT INTO feishu_jev_decisions(rowid,id,app_id,chat_id,message_id,outcome,reason,created_at,named) VALUES(9,'d','a','c','m','allowed','named',5,0.5);
 INSERT INTO feishu_reply_cursors VALUES('b',333);
 INSERT INTO feishu_delivery_parts(id,source_key,app_id,chat_id,conversation_id,content,part,uuid,state,created_at) VALUES('p','reply:s','a','c','conv','{}',0,'same','sent',1)").unwrap();
            }
            db.phase("IMPORTING").await;
            let secrets = Secrets::from_root(&[7; 32], None).unwrap();
            let p = Plan {
                wid: db.wid,
                version: "D19",
                chunk_size: 4,
                secrets: Some(&secrets),
                seal: false,
            };
            crate::import::tests::cross_domain::seed_import_parents(&db, &p, &path, TABLES).await;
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
            std::fs::remove_file(path.with_extension("objects").join("st.png")).unwrap();
            std::fs::remove_dir(path.with_extension("objects")).unwrap();
            std::fs::remove_file(path).unwrap();
            result.expect("D19 import");
            assert_eq!(
                sqlx::query_scalar::<_, i32>("SELECT octet_length(bytes) FROM app.feishu_images")
                    .fetch_one(&db.admin)
                    .await
                    .unwrap(),
                8
            );
            assert_eq!(
                sqlx::query_scalar::<_, String>("SELECT app_id FROM app.personal_feishu_apps")
                    .fetch_all(&db.admin)
                    .await
                    .unwrap(),
                ["private"]
            );
            assert_eq!(
                sqlx::query_scalar::<_, String>("SELECT app_id FROM app.feishu_shared_apps")
                    .fetch_all(&db.admin)
                    .await
                    .unwrap(),
                ["a"]
            );
            let ids:(i64,i64,i64)=sqlx::query_as("SELECT h.legacy_seq,m.legacy_seq,j.legacy_seq FROM app.feishu_chat_history h, app.personal_feishu_messages m,app.feishu_jev_decisions j").fetch_one(&db.admin).await.unwrap();
            assert_eq!(ids, (201, 87, 9));
        }
        core_store::postgres::fixture::isolated(scenario).await
    }
}
