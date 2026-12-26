use crate::import::{Column, Kind, Mapping};
pub const TABLES: &[Mapping] = &[
    Mapping::copy(
        "personal_connectors",
        "app.personal_connectors",
        &["id"],
        &[
            Column::new("id", Kind::Text),
            Column::new("workspace_id", Kind::Text),
            Column::new("owner_user_id", Kind::Text),
            Column::new("name", Kind::Text),
            Column::new("url", Kind::Text),
            Column::new("transport", Kind::Text),
            Column::new("provider", Kind::Text),
            Column {
                nullable: true,
                ..Column::new("account", Kind::Text)
            },
            Column::new("kind", Kind::Text),
            Column::new("enabled", Kind::Boolean),
            Column::new("version", Kind::Integer),
            Column {
                nullable: true,
                ..Column::new("credential", Kind::Ciphertext)
            },
            Column::new("tools_json", Kind::Jsonb),
            Column {
                nullable: true,
                ..Column::new("checked_at", Kind::Integer)
            },
            Column {
                nullable: true,
                ..Column::new("error", Kind::Text)
            },
            Column::new("created_at", Kind::Integer),
        ],
    ),
    Mapping::copy(
        "personal_connector_monitors",
        "app.personal_connector_monitors",
        &["id"],
        &[
            Column::new("id", Kind::Text),
            Column::new("workspace_id", Kind::Text),
            Column::new("owner_user_id", Kind::Text),
            Column::new("connector_id", Kind::Text),
            Column::new("bot_id", Kind::Text),
            Column::new("name", Kind::Text),
            Column::new("repos_json", Kind::Jsonb),
            Column::new("ci_mode", Kind::Text),
            Column::new("muted_repos_json", Kind::Jsonb),
            Column::new("ignore_branches_json", Kind::Jsonb),
            Column::new("delivery", Kind::Text),
            Column::new("enabled", Kind::Boolean),
            Column::new("interval_seconds", Kind::Integer),
            Column {
                nullable: true,
                ..Column::new("secret_enc", Kind::Ciphertext)
            },
            Column {
                nullable: true,
                ..Column::new("last_run_at", Kind::Integer)
            },
            Column {
                nullable: true,
                ..Column::new("last_error", Kind::Text)
            },
            Column::new("state_json", Kind::Jsonb),
            Column::new("version", Kind::Integer),
            Column::new("created_at", Kind::Integer),
            Column::legacy_seq(),
        ],
    ),
    Mapping::copy(
        "personal_connector_deliveries",
        "app.personal_connector_deliveries",
        &["monitor_id", "fingerprint"],
        &[
            Column::new("monitor_id", Kind::Text),
            Column::new("fingerprint", Kind::Text),
            Column::new("kind", Kind::Text),
            Column::new("summary", Kind::Text),
            Column::new("delivered_at", Kind::Integer),
            Column {
                nullable: true,
                ..Column::new("task_id", Kind::Text)
            },
            Column::legacy_seq(),
        ],
    ),
];
