use crate::import::{Column, Kind, Mapping};
pub const TABLES: &[Mapping] = &[
    Mapping {
        defaults: &["next_check"],
        ..Mapping::copy(
            "cli_team_runs",
            "app.cli_team_runs",
            &["id"],
            &[
                Column::new("id", Kind::Text),
                Column::new("lead_key", Kind::Text),
                Column::new("device_id", Kind::Text),
                Column::new("title", Kind::Text),
                Column::new("cwd", Kind::Text),
                Column::new("limits_json", Kind::Text),
                Column::new("status", Kind::Text),
                Column {
                    nullable: true,
                    ..Column::new("limit_hit", Kind::Text)
                },
                Column {
                    nullable: true,
                    ..Column::new("summary", Kind::Ciphertext)
                },
                Column::new("created_at", Kind::Integer),
                Column::new("updated_at", Kind::Integer),
                Column {
                    nullable: true,
                    ..Column::new("finished_at", Kind::Integer)
                },
                Column::legacy_seq(),
            ],
        )
    },
    Mapping::copy(
        "cli_team_workers",
        "app.cli_team_workers",
        &["id"],
        &[
            Column::new("id", Kind::Text),
            Column::new("run_id", Kind::Text),
            Column::new("name", Kind::Text),
            Column::new("engine", Kind::Text),
            Column::new("device_id", Kind::Text),
            Column {
                nullable: true,
                ..Column::new("session_key", Kind::Text)
            },
            Column {
                nullable: true,
                ..Column::new("workbench_id", Kind::Text)
            },
            Column::new("cwd", Kind::Text),
            Column {
                nullable: true,
                ..Column::new("base_ref", Kind::Text)
            },
            Column {
                nullable: true,
                ..Column::new("role", Kind::Text)
            },
            Column::new("title", Kind::Text),
            Column::new("permissions", Kind::Text),
            Column {
                nullable: true,
                ..Column::new("model", Kind::Text)
            },
            Column {
                nullable: true,
                ..Column::new("effort", Kind::Text)
            },
            Column::new("status", Kind::Text),
            Column::new("created_at", Kind::Integer),
            Column::new("updated_at", Kind::Integer),
            Column {
                nullable: true,
                ..Column::new("git_changes_json", Kind::Text)
            },
            Column {
                nullable: true,
                ..Column::new("review_replaced_by", Kind::Text)
            },
            Column {
                nullable: true,
                ..Column::new("progress_note", Kind::Ciphertext)
            },
            Column {
                nullable: true,
                ..Column::new("progress_at", Kind::Integer)
            },
            Column::legacy_seq(),
        ],
    ),
    Mapping::copy(
        "cli_team_tasks",
        "app.cli_team_tasks",
        &["id"],
        &[
            Column::new("id", Kind::Text),
            Column::new("run_id", Kind::Text),
            Column {
                nullable: true,
                ..Column::new("worker_id", Kind::Text)
            },
            Column {
                nullable: true,
                ..Column::new("role", Kind::Text)
            },
            Column::new("title", Kind::Text),
            Column::new("spec", Kind::Ciphertext),
            Column {
                nullable: true,
                ..Column::new("launch_json", Kind::Text)
            },
            Column::new("after_json", Kind::Text),
            Column::new("status", Kind::Text),
            Column::new("rounds", Kind::Integer),
            Column {
                nullable: true,
                ..Column::new("result", Kind::Ciphertext)
            },
            Column::new("created_at", Kind::Integer),
            Column::new("updated_at", Kind::Integer),
            Column::legacy_seq(),
        ],
    ),
    Mapping::copy(
        "cli_team_dispatches",
        "app.cli_team_dispatches",
        &["id"],
        &[
            Column::new("id", Kind::Text),
            Column::new("task_id", Kind::Text),
            Column::new("worker_id", Kind::Text),
            Column {
                nullable: true,
                ..Column::new("start_op_id", Kind::Text)
            },
            Column {
                nullable: true,
                ..Column::new("retry_of", Kind::Text)
            },
            Column::new("failures", Kind::Integer),
            Column::new("status", Kind::Text),
            Column {
                nullable: true,
                ..Column::new("nudged_turn", Kind::Integer)
            },
            Column {
                nullable: true,
                ..Column::new("last_action_turn", Kind::Integer)
            },
            Column::new("created_at", Kind::Integer),
            Column::new("updated_at", Kind::Integer),
            Column {
                nullable: true,
                ..Column::new("settled_at", Kind::Integer)
            },
            Column {
                nullable: true,
                ..Column::new("followup_spec", Kind::Ciphertext)
            },
            Column {
                nullable: true,
                ..Column::new("review_result", Kind::Ciphertext)
            },
            Column::legacy_seq(),
        ],
    ),
    Mapping::copy(
        "cli_team_mail",
        "app.cli_team_mail",
        &["id"],
        &[
            Column::new("id", Kind::Text),
            Column::new("run_id", Kind::Text),
            Column::new("seq", Kind::Integer),
            Column::new("sender", Kind::Text),
            Column::new("recipient", Kind::Text),
            Column::new("type", Kind::Text),
            Column::new("subject", Kind::Text),
            Column::new("body", Kind::Ciphertext),
            Column {
                nullable: true,
                ..Column::new("payload_json", Kind::Text)
            },
            Column::new("status", Kind::Text),
            Column {
                nullable: true,
                ..Column::new("hold_reason", Kind::Text)
            },
            Column {
                nullable: true,
                ..Column::new("outbox_id", Kind::Text)
            },
            Column {
                nullable: true,
                ..Column::new("reply_to", Kind::Text)
            },
            Column::new("created_at", Kind::Integer),
            Column {
                nullable: true,
                ..Column::new("delivered_at", Kind::Integer)
            },
            Column {
                nullable: true,
                ..Column::new("read_at", Kind::Integer)
            },
            Column {
                nullable: true,
                ..Column::new("delivery_request_id", Kind::Text)
            },
        ],
    ),
    Mapping::copy(
        "cli_team_settings",
        "app.cli_team_settings",
        &["id"],
        &[
            Column::new("id", Kind::Integer),
            Column::new("settings_json", Kind::Text),
            Column::new("updated_at", Kind::Integer),
        ],
    ),
    Mapping::copy(
        "cli_team_call_receipts",
        "app.cli_team_call_receipts",
        &["caller_key", "command", "request_id"],
        &[
            Column::new("caller_key", Kind::Text),
            Column::new("command", Kind::Text),
            Column::new("request_id", Kind::Text),
            Column::new("status", Kind::Text),
            Column {
                nullable: true,
                ..Column::new("result_json", Kind::Text)
            },
            Column::new("created_at", Kind::Integer),
            Column::new("updated_at", Kind::Integer),
        ],
    ),
    Mapping::copy(
        "cli_dispatch_defaults",
        "app.cli_dispatch_defaults",
        &["id"],
        &[
            Column::new("id", Kind::Integer),
            Column::new("settings_json", Kind::Text),
            Column::new("updated_at", Kind::Integer),
        ],
    ),
    Mapping::copy(
        "bot_cli_sessions",
        "app.bot_cli_sessions",
        &["session_key"],
        &[
            Column::new("session_key", Kind::Text),
            Column::new("workspace_id", Kind::Text),
            Column::new("owner_user_id", Kind::Text),
            Column::new("bot_id", Kind::Text),
            Column::new("origin", Kind::Text),
            Column::new("created_at", Kind::Integer),
        ],
    ),
    Mapping {
        defaults: &["next_check"],
        ..Mapping::copy(
            "bot_cli_dispatches",
            "app.bot_cli_dispatches",
            &["id"],
            &[
                Column::new("id", Kind::Text),
                Column::new("bot_id", Kind::Text),
                Column::new("session_key", Kind::Text),
                Column {
                    nullable: true,
                    ..Column::new("conversation_id", Kind::Text)
                },
                Column {
                    nullable: true,
                    ..Column::new("session_id", Kind::Text)
                },
                Column::new("title", Kind::Text),
                Column::new("done_when_json", Kind::Text),
                Column::new("status", Kind::Text),
                Column::new("rework_count", Kind::Integer),
                Column::new("after_turn", Kind::Integer),
                Column {
                    nullable: true,
                    ..Column::new("base_turn", Kind::Integer)
                },
                Column {
                    nullable: true,
                    ..Column::new("base_ended_at", Kind::Integer)
                },
                Column {
                    nullable: true,
                    ..Column::new("prompt_hash", Kind::Text)
                },
                Column::new("sent_at", Kind::Integer),
                Column {
                    nullable: true,
                    ..Column::new("result_turn", Kind::Integer)
                },
                Column {
                    nullable: true,
                    ..Column::new("result_reason", Kind::Text)
                },
                Column {
                    nullable: true,
                    ..Column::new("result_error", Kind::Text)
                },
                Column {
                    nullable: true,
                    ..Column::new("result_text", Kind::Text)
                },
                Column {
                    nullable: true,
                    ..Column::new("question", Kind::Text)
                },
                Column {
                    nullable: true,
                    ..Column::new("delivered_at", Kind::Integer)
                },
                Column {
                    nullable: true,
                    ..Column::new("delivery_task_id", Kind::Text)
                },
                Column::new("delivery_attempts", Kind::Integer),
                Column::new("created_at", Kind::Integer),
                Column::new("updated_at", Kind::Integer),
                Column::new("checks_json", Kind::Text),
                Column {
                    nullable: true,
                    ..Column::new("team_runs_json", Kind::Text)
                },
                Column {
                    nullable: true,
                    ..Column::new("git_base", Kind::Text)
                },
                Column {
                    nullable: true,
                    ..Column::new("git_changes_json", Kind::Text)
                },
                Column {
                    nullable: true,
                    ..Column::new("question_id", Kind::Text)
                },
                Column {
                    nullable: true,
                    ..Column::new("options_json", Kind::Text)
                },
                Column {
                    nullable: true,
                    ..Column::new("answered_id", Kind::Text)
                },
                Column {
                    nullable: true,
                    ..Column::new("answer_text", Kind::Text)
                },
                Column {
                    nullable: true,
                    ..Column::new("answer_at", Kind::Integer)
                },
                Column {
                    nullable: true,
                    ..Column::new("answer_ref", Kind::Text)
                },
                Column {
                    nullable: true,
                    ..Column::new("relay_json", Kind::Text)
                },
                Column {
                    nullable: true,
                    ..Column::new("result_at", Kind::Integer)
                },
                Column {
                    nullable: true,
                    ..Column::new("group_id", Kind::Text)
                },
                Column {
                    nullable: true,
                    ..Column::new("group_root_id", Kind::Text)
                },
                Column {
                    nullable: true,
                    ..Column::new("group_message_id", Kind::Text)
                },
                Column {
                    nullable: true,
                    ..Column::new("shots_dir", Kind::Text)
                },
                Column::new("shots_off", Kind::Integer),
                Column::new("shots_tasks_json", Kind::Text),
                Column {
                    nullable: true,
                    ..Column::new("shots_json", Kind::Text)
                },
                Column::legacy_seq(),
            ],
        )
    },
    Mapping::copy(
        "cli_team_reviews",
        "app.cli_team_reviews",
        &["implementer"],
        &[
            Column::new("run_id", Kind::Text),
            Column::new("implementer", Kind::Text),
            Column::new("reviewer", Kind::Text),
            Column::new("phase", Kind::Text),
            Column::new("round", Kind::Integer),
            Column::new("max_rounds", Kind::Integer),
            Column::new("extensions", Kind::Integer),
            Column {
                nullable: true,
                ..Column::new("action", Kind::Text)
            },
            Column::new("implementer_inputs", Kind::Integer),
            Column {
                nullable: true,
                ..Column::new("decision_id", Kind::Text)
            },
            Column {
                nullable: true,
                ..Column::new("pending_phase", Kind::Text)
            },
            Column {
                nullable: true,
                ..Column::new("decision_kind", Kind::Text)
            },
            Column {
                nullable: true,
                ..Column::new("decision_reason", Kind::Ciphertext)
            },
            Column {
                nullable: true,
                ..Column::new("decision_version_json", Kind::Text)
            },
            Column {
                nullable: true,
                ..Column::new("version_json", Kind::Text)
            },
            Column {
                nullable: true,
                ..Column::new("stalled_at", Kind::Integer)
            },
            Column::new("updated_at", Kind::Integer),
        ],
    ),
];
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn inventory_has_no_duplicate_or_unscoped_fields() {
        assert_eq!(TABLES.len(), 11);
        for t in TABLES {
            let mut fields = std::collections::HashSet::new();
            for col in t.columns {
                assert!(fields.insert(col.target));
            }
            assert!(t.keys.iter().all(|key| fields.contains(key)));
            assert!(!fields.contains("wid"));
        }
        assert_eq!(
            TABLES
                .iter()
                .filter(|t| t.columns.iter().any(|c| c.target == "legacy_seq"))
                .count(),
            5
        );
    }
}
#[cfg(test)]
mod legacy;
