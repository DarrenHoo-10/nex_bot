use crate::import::{Column, Kind, Mapping};
pub const TABLES: &[Mapping] = &[
    Mapping::copy(
        "model_connections",
        "app.model_connections",
        &["id"],
        &[
            Column::new("id", Kind::Text),
            Column::new("workspace_id", Kind::Text),
            Column::new("owner_user_id", Kind::Text),
            Column::new("display_name", Kind::Text),
            Column::new("provider_id", Kind::Text),
            Column::new("endpoint", Kind::Text),
            Column {
                nullable: true,
                ..Column::new("credential_ref", Kind::Text)
            },
            Column::new("default_model", Kind::Text),
            Column::new("status", Kind::Text),
            Column::new("created_at", Kind::Integer),
            Column::new("version", Kind::Integer),
            Column::new("enabled", Kind::Boolean),
            Column::new("is_default", Kind::Boolean),
            Column::new("sort_order", Kind::Integer),
            Column::legacy_seq(),
        ],
    ),
    Mapping::copy(
        "model_options",
        "app.model_options",
        &["connection_id", "model"],
        &[
            Column::new("connection_id", Kind::Text),
            Column::new("model", Kind::Text),
            Column {
                nullable: true,
                ..Column::new("image_input", Kind::Boolean)
            },
            Column::new("reasoning_levels_json", Kind::Text),
            Column::new("version", Kind::Integer),
        ],
    ),
    Mapping::copy(
        "model_display_names",
        "app.model_display_names",
        &["provider", "endpoint", "model"],
        &[
            Column::new("provider", Kind::Text),
            Column::new("endpoint", Kind::Text),
            Column::new("model", Kind::Text),
            Column::new("display_name", Kind::Text),
        ],
    ),
    Mapping::copy(
        "model_limit_overrides",
        "app.model_limit_overrides",
        &["provider", "endpoint", "model"],
        &[
            Column::new("provider", Kind::Text),
            Column::new("endpoint", Kind::Text),
            Column::new("model", Kind::Text),
            Column {
                nullable: true,
                ..Column::new("context_window", Kind::Integer)
            },
            Column {
                nullable: true,
                ..Column::new("max_output_tokens", Kind::Integer)
            },
            Column {
                nullable: true,
                ..Column::new("context_budget", Kind::Integer)
            },
        ],
    ),
    Mapping::copy(
        "model_visibility",
        "app.model_visibility",
        &["provider", "endpoint"],
        &[
            Column::new("provider", Kind::Text),
            Column::new("endpoint", Kind::Text),
            Column {
                nullable: true,
                ..Column::new("models_json", Kind::Text)
            },
            Column::new("version", Kind::Integer),
        ],
    ),
    Mapping::copy(
        "image_models",
        "app.image_models",
        &["id"],
        &[
            Column::new("id", Kind::Text),
            Column::new("name", Kind::Text),
            Column::new("endpoint", Kind::Text),
            Column::new("model", Kind::Text),
            Column::new("ciphertext", Kind::Ciphertext),
            Column::new("version", Kind::Integer),
        ],
    ),
    Mapping::copy(
        "image_model_selections",
        "app.image_model_selections",
        &["provider", "endpoint"],
        &[
            Column::new("provider", Kind::Text),
            Column::new("endpoint", Kind::Text),
            Column::new("models_json", Kind::Text),
            Column::new("version", Kind::Integer),
        ],
    ),
    Mapping::copy(
        "model_calibration",
        "app.model_calibration",
        &["provider", "endpoint", "model"],
        &[
            Column::new("provider", Kind::Text),
            Column::new("endpoint", Kind::Text),
            Column::new("model", Kind::Text),
            Column::new("ratio", Kind::Real),
            Column::new("samples", Kind::Integer),
            Column::new("updated_at", Kind::Integer),
        ],
    ),
    Mapping::copy(
        "agent_model_settings",
        "app.agent_model_settings",
        &["bot_id", "provider", "endpoint"],
        &[
            Column::new("bot_id", Kind::Text),
            Column::new("provider", Kind::Text),
            Column::new("endpoint", Kind::Text),
            Column::new("model", Kind::Text),
            Column::new("version", Kind::Integer),
            Column {
                nullable: true,
                ..Column::new("reasoning", Kind::Text)
            },
        ],
    ),
    Mapping::copy(
        "task_model_selections",
        "app.task_model_selections",
        &["task_id"],
        &[
            Column::new("task_id", Kind::Text),
            Column::new("selection_json", Kind::Text),
        ],
    ),
    Mapping::copy(
        "assistant_usage",
        "app.assistant_usage",
        &["id"],
        &[
            Column::new("id", Kind::Text),
            Column::new("bot_id", Kind::Text),
            Column {
                nullable: true,
                ..Column::new("task_id", Kind::Text)
            },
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
                ..Column::new("cache_read", Kind::Integer)
            },
            Column {
                nullable: true,
                ..Column::new("cache_write", Kind::Integer)
            },
            Column {
                nullable: true,
                ..Column::new("output_tokens", Kind::Integer)
            },
            Column::new("created_at", Kind::Integer),
            Column {
                nullable: true,
                ..Column::new("finished_at", Kind::Integer)
            },
            Column {
                nullable: true,
                ..Column::new("conversation_id", Kind::Text)
            },
            Column {
                nullable: true,
                ..Column::derived("owner_boot", Kind::Uuid, |_| Ok(crate::import::Value::Null))
            },
        ],
    ),
];

#[cfg(test)]
#[tokio::test]
async fn import_d15_and_resume() {
    use crate::import::{Plan, Secrets, Snapshot};
    use core_store::postgres::fixture::isolated;
    isolated(|db| async move {
        let path =
            std::env::temp_dir().join(format!("core-test-D15-{}.sqlite", uuid::Uuid::new_v4()));
        let cipher =
            core_domain::legacy_crypto::WorkspaceCipher::from_root(&[7; 32], None).unwrap();
        let keys = Secrets::from_root(&[7; 32], None).unwrap();
        let sql = include_str!("../../../../../fixtures/D15/import.sql")
            .replace("@cipher@", &cipher.encrypt("sample").unwrap());
        rusqlite::Connection::open(&path)
            .unwrap()
            .execute_batch(&sql)
            .unwrap();

        db.phase("IMPORTING").await;
        let files = [Snapshot {
            path: &path,
            tables: TABLES,
        }];
        let plan = Plan {
            wid: db.wid,
            version: "D15-1",
            chunk_size: 10,
            secrets: Some(&keys),
            seal: false,
        };
        let first = plan.run(&db.import, &files, |_| true).await.unwrap();
        assert_eq!(
            (first.inserted, first.checked, first.verified_tables),
            (11, 11, TABLES.len() as u64)
        );
        let second = plan.run(&db.import, &files, |_| true).await.unwrap();
        assert_eq!((second.inserted, second.checked), (0, 11));
        std::fs::remove_file(path).unwrap();
    })
    .await;
}
