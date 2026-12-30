use crate::import::{Column, Kind::*, Mapping};

pub const TABLES: &[Mapping] = &[
    Mapping::copy(
        "cli_agent_accounts",
        "app.cli_agent_accounts",
        &["device_id", "account_id"],
        &[
            Column::new("device_id", Text),
            Column::new("account_id", Text),
            Column::new("engine", Text),
            Column::new("name", Text),
            Column::new("built_in", Boolean),
            Column::new("is_default", Boolean),
            Column::new("shared_home", Boolean),
            Column::new("continuation_key", Text),
            Column::new("dir_label", Text),
            Column::new("status", Text),
            Column {
                nullable: true,
                ..Column::new("status_detail", Text)
            },
            Column {
                nullable: true,
                ..Column::new("quota_json", Text)
            },
            Column::new("updated_at", Integer),
            Column {
                nullable: true,
                ..Column::new("api_json", Text)
            },
            Column {
                nullable: true,
                ..Column::new("pool_json", Text)
            },
            Column::new("team", Boolean),
        ],
    ),
    Mapping::copy(
        "cli_worktree_aliases",
        "app.cli_worktree_aliases",
        &["id"],
        &[
            Column::new("id", Text),
            Column::new("device_id", Text),
            Column::new("repo_root", Text),
            Column::new("repo_root_key", Text),
            Column::new("path", Text),
            Column::new("path_key", Text),
            Column::new("name", Text),
            Column {
                nullable: true,
                ..Column::new("last_used_at", Integer)
            },
            Column::new("created_at", Integer),
            Column::new("updated_at", Integer),
        ],
    ),
];

#[cfg(test)]
mod tests;
