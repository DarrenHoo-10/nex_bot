use crate::import::{Column, Kind, Mapping};

pub const TABLES: &[Mapping] = &[
    Mapping::copy(
        "cli_agent_sessions",
        "app.cli_agent_sessions",
        &["key"],
        &[
            Column::new("key", Kind::Text),
            Column::new("device_id", Kind::Text),
            Column::new("engine", Kind::Text),
            Column::new("native_id", Kind::Text),
            Column::new("config_dir", Kind::Text),
            Column::new("cwd", Kind::Text),
            Column {
                nullable: true,
                ..Column::new("repo_root", Kind::Text)
            },
            Column::new("title", Kind::Text),
            Column {
                nullable: true,
                ..Column::new("git_branch", Kind::Text)
            },
            Column::new("state", Kind::Text),
            Column {
                nullable: true,
                ..Column::new("waiting_for", Kind::Text)
            },
            Column {
                nullable: true,
                ..Column::new("live_in", Kind::Text)
            },
            Column {
                nullable: true,
                ..Column::new("terminal", Kind::Text)
            },
            Column {
                nullable: true,
                ..Column::new("model", Kind::Text)
            },
            Column {
                nullable: true,
                ..Column::new("cli_version", Kind::Text)
            },
            Column::new("last_activity_at", Kind::Integer),
            Column::new("hidden", Kind::Integer),
            Column::new("first_seen_at", Kind::Integer),
            Column::new("updated_at", Kind::Integer),
            Column::new("summary_attempt_at", Kind::Integer),
            Column {
                nullable: true,
                ..Column::new("account_id", Kind::Text)
            },
            Column {
                nullable: true,
                ..Column::new("created_at", Kind::Integer)
            },
            Column {
                nullable: true,
                ..Column::new("sort_order", Kind::Real)
            },
        ],
    ),
    Mapping::copy(
        "cli_agent_workbench",
        "app.cli_agent_workbench",
        &["id"],
        &[
            Column::new("id", Kind::Text),
            Column {
                nullable: true,
                ..Column::new("session_key", Kind::Text)
            },
            Column {
                nullable: true,
                ..Column::new("device_id", Kind::Text)
            },
            Column {
                nullable: true,
                ..Column::new("engine", Kind::Text)
            },
            Column::new("cwd", Kind::Text),
            Column {
                nullable: true,
                ..Column::new("parent_id", Kind::Text)
            },
            Column::new("kind", Kind::Text),
            Column::new("title", Kind::Text),
            Column::new("archived", Kind::Integer),
            Column {
                nullable: true,
                ..Column::new("deleted_at", Kind::Integer)
            },
            Column::new("version", Kind::Integer),
            Column::new("created_at", Kind::Integer),
            Column::new("updated_at", Kind::Integer),
            Column {
                nullable: true,
                ..Column::new("active_account_id", Kind::Text)
            },
            Column {
                nullable: true,
                ..Column::new("pending_handoff_json", Kind::Ciphertext)
            },
            Column::legacy_seq(),
        ],
    ),
    Mapping {
        sequence: Some("id"),
        ..Mapping::copy(
            "cli_agent_spans",
            "app.cli_agent_spans",
            &["id"],
            &[
                Column::new("id", Kind::Integer),
                Column::new("session_key", Kind::Text),
                Column::new("state", Kind::Text),
                Column::new("started_at", Kind::Integer),
                Column {
                    nullable: true,
                    ..Column::new("ended_at", Kind::Integer)
                },
            ],
        )
    },
    Mapping::copy(
        "cli_summary_settings",
        "app.cli_summary_settings",
        &["id"],
        &[
            Column::new("id", Kind::Integer),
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
    ),
    Mapping::copy(
        "cli_agent_summaries",
        "app.cli_agent_summaries",
        &["session_key"],
        &[
            Column::new("session_key", Kind::Text),
            Column {
                nullable: true,
                ..Column::new("summary_json", Kind::Ciphertext)
            },
            Column::new("covered_until", Kind::Integer),
            Column::new("covered_turn_id", Kind::Text),
            Column {
                nullable: true,
                ..Column::new("model", Kind::Text)
            },
            Column {
                nullable: true,
                ..Column::new("generated_at", Kind::Integer)
            },
            Column::new("transient_failures", Kind::Integer),
            Column {
                nullable: true,
                ..Column::new("failed_batch", Kind::Text)
            },
            Column::new("retry_at", Kind::Integer),
            Column::new("parse_failures", Kind::Integer),
        ],
    ),
    Mapping::copy(
        "cli_agent_turns",
        "app.cli_agent_turns",
        &["session_key", "turn_id"],
        &[
            Column::new("session_key", Kind::Text),
            Column::new("turn_id", Kind::Text),
            Column::new("started_at", Kind::Integer),
            Column {
                nullable: true,
                ..Column::new("ended_at", Kind::Integer)
            },
            Column::new("outcome", Kind::Text),
            Column::new("digest_json", Kind::Ciphertext),
            Column::new("updated_at", Kind::Integer),
            Column::legacy_seq(),
        ],
    ),
    Mapping::copy(
        "cli_agent_items",
        "app.cli_agent_items",
        &["session_key", "item_id"],
        &[
            Column::new("session_key", Kind::Text),
            Column::new("item_id", Kind::Text),
            Column::new("ts", Kind::Integer),
            Column::new("body", Kind::Ciphertext),
            Column::new("seq", Kind::Integer),
            Column::new("epoch", Kind::Integer),
            Column::legacy_seq(),
        ],
    ),
    Mapping::copy(
        "cli_agent_ops",
        "app.cli_agent_ops",
        &["id"],
        &[
            Column::new("id", Kind::Text),
            Column::new("device_id", Kind::Text),
            Column {
                nullable: true,
                ..Column::new("session_key", Kind::Text)
            },
            Column {
                nullable: true,
                ..Column::new("group_id", Kind::Text)
            },
            Column::new("op", Kind::Text),
            Column::new("args_json", Kind::Text),
            Column::new("status", Kind::Text),
            Column {
                nullable: true,
                ..Column::new("error_code", Kind::Text)
            },
            Column::new("created_by", Kind::Text),
            Column::new("created_at", Kind::Integer),
            Column {
                nullable: true,
                ..Column::new("finished_at", Kind::Integer)
            },
            Column::legacy_seq(),
        ],
    ),
    Mapping::copy(
        "cli_agent_requests",
        "app.cli_agent_requests",
        &["id"],
        &[
            Column::new("id", Kind::Text),
            Column::new("session_key", Kind::Text),
            Column::new("kind", Kind::Text),
            Column::new("tool", Kind::Text),
            Column::new("summary_json", Kind::Ciphertext),
            Column {
                nullable: true,
                ..Column::new("options_json", Kind::Ciphertext)
            },
            Column::new("status", Kind::Text),
            Column {
                nullable: true,
                ..Column::new("decided_by", Kind::Text)
            },
            Column {
                nullable: true,
                ..Column::new("decision_json", Kind::Ciphertext)
            },
            Column::new("created_at", Kind::Integer),
            Column::new("expires_at", Kind::Integer),
        ],
    ),
    Mapping::copy(
        "cli_agent_supervision",
        "app.cli_agent_supervision",
        &["scope"],
        &[
            Column::new("scope", Kind::Text),
            Column::new("settings_json", Kind::Text),
            Column::new("updated_at", Kind::Integer),
        ],
    ),
    Mapping::copy(
        "cli_agent_supervision_actions",
        "app.cli_agent_supervision_actions",
        &["id"],
        &[
            Column::new("id", Kind::Text),
            Column::new("session_key", Kind::Text),
            Column::new("turn", Kind::Integer),
            Column::new("ended_at", Kind::Integer),
            Column::new("kind", Kind::Text),
            Column::new("attempt", Kind::Integer),
            Column::new("due_at", Kind::Integer),
            Column::new("status", Kind::Text),
            Column {
                nullable: true,
                ..Column::new("reason", Kind::Text)
            },
            Column::new("created_at", Kind::Integer),
            Column {
                nullable: true,
                ..Column::new("finished_at", Kind::Integer)
            },
            Column::legacy_seq(),
        ],
    ),
    Mapping::copy(
        "cli_agent_outbox",
        "app.cli_agent_outbox",
        &["id"],
        &[
            Column::new("id", Kind::Text),
            Column::new("workbench_id", Kind::Text),
            Column::new("session_key", Kind::Text),
            Column::new("seq", Kind::Integer),
            Column::new("client_message_id", Kind::Text),
            Column::new("request_id", Kind::Text),
            Column::new("body", Kind::Ciphertext),
            Column {
                nullable: true,
                ..Column::new("revises_message_id", Kind::Text)
            },
            Column::new("delivery", Kind::Text),
            Column::new("status", Kind::Text),
            Column {
                nullable: true,
                ..Column::new("error_code", Kind::Text)
            },
            Column {
                nullable: true,
                ..Column::new("op_id", Kind::Text)
            },
            Column::new("version", Kind::Integer),
            Column::new("created_at", Kind::Integer),
            Column::new("updated_at", Kind::Integer),
        ],
    ),
    Mapping::copy(
        "cli_agent_queue_state",
        "app.cli_agent_queue_state",
        &["workbench_id"],
        &[
            Column::new("workbench_id", Kind::Text),
            Column::new("session_key", Kind::Text),
            Column::new("paused", Kind::Integer),
            Column {
                nullable: true,
                ..Column::new("pause_reason", Kind::Text)
            },
            Column::new("next_seq", Kind::Integer),
            Column::new("updated_at", Kind::Integer),
        ],
    ),
    Mapping::copy(
        "cli_agent_send_requests",
        "app.cli_agent_send_requests",
        &["request_id"],
        &[
            Column::new("request_id", Kind::Text),
            Column::new("fingerprint", Kind::Text),
            Column {
                nullable: true,
                ..Column::new("outbox_id", Kind::Text)
            },
            Column::new("created_at", Kind::Integer),
        ],
    ),
    Mapping::copy(
        "cli_agent_notes",
        "app.cli_agent_notes",
        &["id"],
        &[
            Column::new("id", Kind::Text),
            Column::new("workbench_id", Kind::Text),
            Column::new("message_id", Kind::Text),
            Column::new("num", Kind::Integer),
            Column {
                nullable: true,
                ..Column::new("sel_start", Kind::Integer)
            },
            Column {
                nullable: true,
                ..Column::new("sel_end", Kind::Integer)
            },
            Column::new("content", Kind::Ciphertext),
            Column::new("version", Kind::Integer),
            Column::new("created_at", Kind::Integer),
            Column::new("updated_at", Kind::Integer),
        ],
    ),
    Mapping::copy(
        "cli_agent_conversation",
        "app.cli_agent_conversation",
        &["session_key", "item_id"],
        &[
            // Legacy rows belong to the session's initial visible generation.
            Column::derived("generation", Kind::Uuid, |_| {
                Ok(crate::import::Value::Text(uuid::Uuid::nil().to_string()))
            }),
            Column::new("session_key", Kind::Text),
            Column::new("item_id", Kind::Text),
            Column::new("turn_id", Kind::Text),
            Column::new("ts", Kind::Integer),
            Column::new("seq", Kind::Integer),
            Column::new("epoch", Kind::Integer),
            Column::new("body", Kind::Ciphertext),
            Column::legacy_seq(),
        ],
    ),
    Mapping::copy(
        "cli_agent_workbench_segments",
        "app.cli_agent_workbench_segments",
        &["workbench_id", "seq"],
        &[
            Column::new("workbench_id", Kind::Text),
            Column::new("seq", Kind::Integer),
            Column::new("session_key", Kind::Text),
            Column {
                nullable: true,
                ..Column::new("account_id", Kind::Text)
            },
            Column::new("account_name", Kind::Text),
            Column::new("transition", Kind::Text),
            Column::new("created_at", Kind::Integer),
        ],
    ),
    Mapping::copy(
        "cli_agent_workbench_events",
        "app.cli_agent_workbench_events",
        &["id"],
        &[
            Column::new("id", Kind::Text),
            Column::new("workbench_id", Kind::Text),
            Column::new("after_session_key", Kind::Text),
            Column {
                nullable: true,
                ..Column::new("after_turn_id", Kind::Text)
            },
            Column {
                nullable: true,
                ..Column::new("account_id", Kind::Text)
            },
            Column::new("account_name", Kind::Text),
            Column::new("transition", Kind::Text),
            Column::new("pending", Kind::Integer),
            Column::new("created_at", Kind::Integer),
        ],
    ),
    Mapping::copy(
        "cli_agent_abandoned_starts",
        "app.cli_agent_abandoned_starts",
        &["op_id"],
        &[
            Column::new("op_id", Kind::Text),
            Column::new("workbench_id", Kind::Text),
            Column {
                nullable: true,
                ..Column::new("session_key", Kind::Text)
            },
            Column::new("device_id", Kind::Text),
            Column::new("stopped", Kind::Integer),
            Column::new("created_at", Kind::Integer),
        ],
    ),
    Mapping::copy(
        "cli_next_step_settings",
        "app.cli_next_step_settings",
        &["id"],
        &[
            Column::new("id", Kind::Integer),
            Column::new("enabled", Kind::Integer),
            Column::new("updated_at", Kind::Integer),
        ],
    ),
    Mapping::copy(
        "cli_next_step_usage",
        "app.cli_next_step_usage",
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
        ],
    ),
    Mapping::copy(
        "cli_translation_settings",
        "app.cli_translation_settings",
        &["id"],
        &[
            Column::new("id", Kind::Integer),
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
    ),
    Mapping::copy(
        "cli_agent_images",
        "app.cli_agent_images",
        &["id"],
        &[
            Column::new("id", Kind::Text),
            Column::new("device_id", Kind::Text),
            Column::new("origin", Kind::Text),
            Column::new("mime", Kind::Text),
            Column::new("size", Kind::Integer),
            Column {
                envelope_prefix: Some("oss-gcm-v1:"),
                ..Column::new(
                    "ciphertext",
                    Kind::OffloadableCiphertext {
                        object_key: "object_key",
                        ciphertext_hash: "ciphertext_hash",
                        lookup: None,
                    },
                )
            },
            Column {
                nullable: true,
                ..Column::new("object_key", Kind::Text)
            },
            Column {
                nullable: true,
                ..Column::new("ciphertext_hash", Kind::Text)
            },
            Column::new("created_at", Kind::Integer),
            Column::new("published", Kind::Integer),
        ],
    ),
    Mapping::copy(
        "cli_history_images",
        "app.cli_history_images",
        &["id"],
        &[
            Column::new("id", Kind::Text),
            Column::new("session_key", Kind::Text),
            Column::new("item_id", Kind::Text),
            Column::new("locator", Kind::Text),
            Column {
                nullable: true,
                ..Column::new("file_id", Kind::Text)
            },
        ],
    ),
    Mapping::copy(
        "cli_agent_translations",
        "app.cli_agent_translations",
        &["session_key", "item_id", "cache_key"],
        &[
            Column::new("session_key", Kind::Text),
            Column::new("item_id", Kind::Text),
            Column::new("cache_key", Kind::Text),
            Column {
                nullable: true,
                ..Column::new("ciphertext", Kind::Ciphertext)
            },
            Column::new("updated_at", Kind::Integer),
            Column::legacy_seq(),
        ],
    ),
    Mapping::copy(
        "cli_agent_translation_verdicts",
        "app.cli_agent_translation_verdicts",
        &["session_key", "item_id", "source_hash"],
        &[
            Column::new("session_key", Kind::Text),
            Column::new("item_id", Kind::Text),
            Column::new("source_hash", Kind::Text),
            Column::new("verdict", Kind::Text),
            Column::new("offer_manual", Kind::Integer),
            Column::new("decided_by", Kind::Text),
            Column::new("updated_at", Kind::Integer),
            Column::new("policy_version", Kind::Integer),
            Column {
                nullable: true,
                ..Column::new("confidence", Kind::Real)
            },
            Column {
                nullable: true,
                ..Column::new("retry_at", Kind::Integer)
            },
            Column::new("selected_parts", Kind::Text),
        ],
    ),
    Mapping::copy(
        "cli_agent_pastes",
        "app.cli_agent_pastes",
        &["op_id"],
        &[
            Column::new("op_id", Kind::Text),
            Column::new("session_key", Kind::Text),
            Column::new("sent_at", Kind::Integer),
            Column {
                nullable: true,
                ..Column::new("item_id", Kind::Text)
            },
            Column::new("layout", Kind::Ciphertext),
            Column::legacy_seq(),
        ],
    ),
    Mapping {
        // Phone notices are queued in cli_mobile_pending instead.
        ignored: &["mobile_seen_at"],
        ..Mapping::copy(
            "cli_session_attention",
            "app.cli_session_attention",
            &["session_key"],
            &[
                Column::new("session_key", Kind::Text),
                Column::new("workspace_id", Kind::Text),
                Column::new("owner_user_id", Kind::Text),
                Column {
                    nullable: true,
                    ..Column::new("phase", Kind::Text)
                },
                Column {
                    nullable: true,
                    ..Column::new("phase_since", Kind::Integer)
                },
                Column {
                    nullable: true,
                    ..Column::new("turn_ended_at", Kind::Integer)
                },
                Column {
                    nullable: true,
                    ..Column::new("turn_device_ended_at", Kind::Integer)
                },
                Column {
                    nullable: true,
                    ..Column::new("turn_reason", Kind::Text)
                },
                Column {
                    nullable: true,
                    ..Column::new("turn_error", Kind::Text)
                },
                Column::new("turn_by_bot", Kind::Integer),
                Column::new("seen_at", Kind::Integer),
                Column::new("asked", Kind::Boolean),
                Column {
                    nullable: true,
                    ..Column::new("reply", Kind::Ciphertext)
                },
            ],
        )
    },
];

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn inventory() {
        let names = TABLES
            .iter()
            .map(|m| m.source)
            .collect::<std::collections::BTreeSet<_>>();
        assert_eq!(names.len(), 28);
        for m in TABLES {
            assert!(
                m.keys
                    .iter()
                    .all(|k| m.columns.iter().any(|c| c.source == *k))
            );
        }
        let image = TABLES
            .iter()
            .find(|m| m.source == "cli_agent_images")
            .unwrap();
        assert!(
            image
                .columns
                .iter()
                .any(|c| c.target == "ciphertext" && c.envelope_prefix == Some("oss-gcm-v1:"))
        );
    }
}
#[cfg(test)]
mod legacy;
