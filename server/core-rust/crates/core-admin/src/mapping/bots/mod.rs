use crate::import::{Column, Kind, Mapping};
pub const TABLES: &[Mapping] = &[
    Mapping::copy(
        "bots",
        "app.bots",
        &["id"],
        &[
            Column::new("id", Kind::Text),
            Column::new("workspace_id", Kind::Text),
            Column::new("owner_user_id", Kind::Text),
            Column::new("name", Kind::Text),
            Column::new("instructions", Kind::Text),
            Column {
                nullable: true,
                ..Column::new("model_connection_id", Kind::Text)
            },
            Column {
                nullable: true,
                ..Column::new("model_id", Kind::Text)
            },
            Column::new("status", Kind::Text),
            Column {
                nullable: true,
                ..Column::new("legacy_id", Kind::Text)
            },
            Column::new("created_at", Kind::Integer),
            Column::new("version", Kind::Integer),
            Column::new("memory_epoch", Kind::Integer),
            Column::legacy_seq(),
        ],
    ),
    Mapping::copy(
        "agent_bootstrap",
        "app.agent_bootstrap",
        &["id"],
        &[
            Column::new("id", Kind::Integer),
            Column::new("completed_at", Kind::Integer),
        ],
    ),
    Mapping::copy(
        "agent_roles",
        "app.agent_roles",
        &["workspace_id", "owner_user_id", "role"],
        &[
            Column::new("workspace_id", Kind::Text),
            Column::new("owner_user_id", Kind::Text),
            Column::new("role", Kind::Text),
            Column::new("bot_id", Kind::Text),
        ],
    ),
    Mapping::copy(
        "bot_appearance",
        "app.bot_appearance",
        &["bot_id"],
        &[
            Column::new("bot_id", Kind::Text),
            Column::new("appearance_json", Kind::Text),
            Column::new("version", Kind::Integer),
        ],
    ),
    Mapping::copy(
        "bot_custom_avatars",
        "app.bot_custom_avatars",
        &["id"],
        &[
            Column::new("id", Kind::Text),
            Column::new("workspace_id", Kind::Text),
            Column::new("owner_user_id", Kind::Text),
            Column::new("mime", Kind::Text),
            Column::new("size", Kind::Integer),
            Column::new("ciphertext", Kind::Ciphertext),
            Column::new("created_at", Kind::Integer),
        ],
    ),
    Mapping::copy(
        "bot_lifecycle_operations",
        "app.bot_lifecycle_operations",
        &["id"],
        &[
            Column::new("id", Kind::Text),
            Column::new("preview_id", Kind::Text),
            Column::new("bot_id", Kind::Text),
            Column::new("created_at", Kind::Integer),
            Column::new("phase", Kind::Text),
            Column {
                nullable: true,
                ..Column::new("replacement_id", Kind::Text)
            },
            Column::new("page_cursor", Kind::Text),
            Column::new("retry_at", Kind::Integer),
        ],
    ),
    Mapping {
        defaults: &["enqueue_at"],
        ..Mapping::copy(
            "bot_lifecycle_objects",
            "app.bot_lifecycle_objects",
            &["operation_id", "object_key"],
            &[
                Column::new("operation_id", Kind::Text),
                Column::new("object_key", Kind::Text),
            ],
        )
    },
    Mapping::copy(
        "bot_lifecycle_revisions",
        "app.bot_lifecycle_revisions",
        &["bot_id"],
        &[
            Column::new("bot_id", Kind::Text),
            Column::new("revision", Kind::Integer),
        ],
    ),
    Mapping::copy(
        "bot_policies",
        "app.bot_policies",
        &["bot_id"],
        &[
            Column::new("bot_id", Kind::Text),
            Column::new("workspace_id", Kind::Text),
            Column::new("owner_user_id", Kind::Text),
            Column::new("policy_json", Kind::Text),
            Column::new("approval_mode", Kind::Text),
            Column::new("version", Kind::Integer),
        ],
    ),
    Mapping::copy(
        "bot_projects",
        "app.bot_projects",
        &["id"],
        &[
            Column::new("id", Kind::Text),
            Column::new("workspace_id", Kind::Text),
            Column::new("owner_user_id", Kind::Text),
            Column::new("bot_id", Kind::Text),
            Column::new("device_id", Kind::Text),
            Column::new("cwd", Kind::Text),
            Column::new("label", Kind::Text),
            Column::new("created_at", Kind::Integer),
        ],
    ),
    Mapping::copy(
        "bot_public_profiles",
        "app.bot_public_profiles",
        &["bot_id"],
        &[
            Column::new("bot_id", Kind::Text),
            Column::new("workspace_id", Kind::Text),
            Column::new("owner_user_id", Kind::Text),
            Column::new("expertise_json", Kind::Text),
        ],
    ),
    Mapping::copy(
        "bot_skills",
        "app.bot_skills",
        &["bot_id", "id"],
        &[
            Column::new("bot_id", Kind::Text),
            Column::new("id", Kind::Text),
            Column::new("title", Kind::Text),
            Column::new("content", Kind::Text),
            Column::new("version", Kind::Integer),
        ],
    ),
];

#[cfg(test)]
#[tokio::test]
async fn import_d06_and_resume() {
    use crate::import::{Plan, Secrets, Snapshot};
    use core_store::postgres::fixture::isolated;
    isolated(|db| async move {
        let path =
            std::env::temp_dir().join(format!("core-test-D06-{}.sqlite", uuid::Uuid::new_v4()));
        let cipher =
            core_domain::legacy_crypto::WorkspaceCipher::from_root(&[7; 32], None).unwrap();
        let keys = Secrets::from_root(&[7; 32], None).unwrap();
        let sql = include_str!("../../../../../fixtures/D06/import.sql")
            .replace("@cipher@", &cipher.encrypt("iVBORw0KGgo=").unwrap());
        rusqlite::Connection::open(&path)
            .unwrap()
            .execute_batch(&sql)
            .unwrap();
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
        db.phase("IMPORTING").await;
        let files = [Snapshot {
            path: &path,
            tables: &tables,
        }];
        let plan = Plan {
            wid: db.wid,
            version: "D06-1",
            chunk_size: 10,
            secrets: Some(&keys),
            seal: false,
        };
        let first = plan.run(&db.import, &files, |_| true).await.unwrap();
        assert_eq!(
            (first.inserted, first.checked, first.verified_tables),
            (13, 13, tables.len() as u64)
        );
        let second = plan.run(&db.import, &files, |_| true).await.unwrap();
        assert_eq!((second.inserted, second.checked), (0, 13));
        std::fs::remove_file(path).unwrap();
    })
    .await;
}
