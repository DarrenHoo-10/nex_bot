use crate::import::{Column, Kind, Mapping};

pub const TABLES: &[Mapping] = &[
    Mapping::copy(
        "a2a_messages",
        "app.a2a_messages",
        &["id"],
        &[
            Column::new("id", Kind::Text),
            Column::new("call_id", Kind::Text),
            Column::new("parent_task_id", Kind::Text),
            Column::new("sender_bot_id", Kind::Text),
            Column::new("receiver_bot_id", Kind::Text),
            Column::new("child_conversation_id", Kind::Text),
            Column::new("child_task_id", Kind::Text),
            Column::new("root_task_id", Kind::Text),
            Column::new("depth", Kind::Integer),
            Column::new("status", Kind::Text),
            Column::new("payload", Kind::Text),
            Column {
                nullable: true,
                ..Column::new("result", Kind::Text)
            },
            Column::new("created_at", Kind::Integer),
            Column {
                nullable: true,
                ..Column::new("finished_at", Kind::Integer)
            },
        ],
    ),
    Mapping::copy(
        "agent_inboxes",
        "app.inbox",
        &["bot_id"],
        &[
            Column::new("bot_id", Kind::Text),
            Column::new("workspace_id", Kind::Text),
            Column {
                target: "owner_id",
                ..Column::new("owner_user_id", Kind::Text)
            },
            Column {
                nullable: true,
                ..Column::new("active_task_id", Kind::Text)
            },
            Column::new("read_seq", Kind::Integer),
            Column::new("next_seq", Kind::Integer),
        ],
    ),
    Mapping::copy(
        "agent_input_receipts",
        "app.agent_input_receipts",
        &["bot_id", "client_message_id"],
        &[
            Column::new("bot_id", Kind::Text),
            Column::new("client_message_id", Kind::Text),
            Column::new("request_hash", Kind::Text),
            Column::new("task_id", Kind::Text),
            Column::new("conversation_id", Kind::Text),
        ],
    ),
    Mapping::copy(
        "agent_journal",
        "app.agent_journal",
        &["task_id"],
        &[
            Column::new("task_id", Kind::Text),
            Column::new("bot_id", Kind::Text),
            Column::new("objective", Kind::Text),
            Column::new("result", Kind::Text),
            Column::new("created_at", Kind::Integer),
        ],
    ),
    Mapping::copy(
        "agent_messages",
        "app.message",
        &["id"],
        &[
            Column::new("id", Kind::Text),
            Column::new("bot_id", Kind::Text),
            Column::new("workspace_id", Kind::Text),
            Column {
                target: "owner_id",
                ..Column::new("owner_user_id", Kind::Text)
            },
            Column::new("seq", Kind::Integer),
            Column::new("role", Kind::Text),
            Column::new("kind", Kind::Text),
            Column {
                nullable: true,
                ..Column::new("sender_bot_id", Kind::Text)
            },
            Column {
                nullable: true,
                ..Column::new("task_id", Kind::Text)
            },
            Column::new("content", Kind::Text),
            Column::new("source_key", Kind::Text),
            Column {
                target: "created_ms",
                ..Column::new("created_at", Kind::Integer)
            },
            Column {
                nullable: true,
                ..Column::new("conversation_id", Kind::Text)
            },
            Column {
                target: "deleted_ms",
                nullable: true,
                ..Column::new("deleted_at", Kind::Integer)
            },
            Column::legacy_seq(),
        ],
    ),
    Mapping::copy(
        "agent_topic_children",
        "app.agent_topic_children",
        &["conversation_id"],
        &[
            Column::new("conversation_id", Kind::Text),
            Column::new("root_conversation_id", Kind::Text),
        ],
    ),
    Mapping::copy(
        "agent_topic_edits",
        "app.agent_topic_edits",
        &["bot_id", "client_id"],
        &[
            Column::new("bot_id", Kind::Text),
            Column::new("client_id", Kind::Text),
            Column::new("request_hash", Kind::Text),
        ],
    ),
    Mapping {
        sequence: Some("position"),
        ..Mapping::copy(
            "agent_topic_inputs",
            "app.agent_topic_inputs",
            &["position"],
            &[
                Column {
                    target: "legacy_seq",
                    ..Column::new("position", Kind::Integer)
                },
                Column::new("bot_id", Kind::Text),
                Column::new("client_id", Kind::Text),
                Column::new("request_hash", Kind::Text),
                Column::new("conversation_id", Kind::Text),
                Column::new("message_id", Kind::Text),
                Column::new("content", Kind::Text),
                Column::new("session_id", Kind::Text),
                Column {
                    nullable: true,
                    ..Column::new("task_id", Kind::Text)
                },
                Column::new("status", Kind::Text),
                Column {
                    nullable: true,
                    ..Column::new("model_selection_json", Kind::Text)
                },
            ],
        )
    },
    Mapping::copy(
        "agent_topics",
        "app.agent_topics",
        &["conversation_id"],
        &[
            Column::new("conversation_id", Kind::Text),
            Column::new("bot_id", Kind::Text),
            Column::new("audience", Kind::Text),
            Column::new("source_context", Kind::Text),
            Column::new("read_seq", Kind::Integer),
            Column::new("created_at", Kind::Integer),
        ],
    ),
    Mapping::copy(
        "assistant_conversations",
        "app.assistant_conversations",
        &["bot_id"],
        &[
            Column::new("bot_id", Kind::Text),
            Column::new("conversation_id", Kind::Text),
        ],
    ),
    Mapping::copy(
        "conversation_inputs",
        "app.conversation_inputs",
        &["id"],
        &[
            Column::new("id", Kind::Text),
            Column::new("workspace_id", Kind::Text),
            Column::new("owner_user_id", Kind::Text),
            Column::new("bot_id", Kind::Text),
            Column::new("conversation_id", Kind::Text),
            Column::new("task_id", Kind::Text),
            Column::new("sender_session_id", Kind::Text),
            Column::new("client_message_id", Kind::Text),
            Column::new("input_seq", Kind::Integer),
            Column::new("input_kind", Kind::Text),
            Column::new("content_json", Kind::Text),
            Column::new("request_hash", Kind::Text),
            Column::new("status", Kind::Text),
            Column {
                nullable: true,
                ..Column::new("discarded_reason", Kind::Text)
            },
            Column::new("created_at", Kind::Integer),
        ],
    ),
    Mapping::copy(
        "conversation_note_counters",
        "app.conversation_note_counters",
        &["conversation_id"],
        &[
            Column::new("conversation_id", Kind::Text),
            Column::new("bot_id", Kind::Text),
            Column::new("next_seq", Kind::Integer),
        ],
    ),
    Mapping::copy(
        "conversation_note_item_history",
        "app.conversation_note_item_history",
        &["id"],
        &[
            Column::new("id", Kind::Text),
            Column::new("conversation_id", Kind::Text),
            Column::new("item_id", Kind::Text),
            Column::new("bot_id", Kind::Text),
            Column::new("kind", Kind::Text),
            Column::new("text", Kind::Text),
            Column {
                nullable: true,
                ..Column::new("source", Kind::Text)
            },
            Column::new("task_id", Kind::Text),
            Column::new("edited_by_task_id", Kind::Text),
            Column::new("created_at", Kind::Integer),
            Column::new("archived_at", Kind::Integer),
        ],
    ),
    Mapping::copy(
        "conversation_note_items",
        "app.conversation_note_items",
        &["conversation_id", "id"],
        &[
            Column::new("conversation_id", Kind::Text),
            Column::new("id", Kind::Text),
            Column::new("seq", Kind::Integer),
            Column::new("bot_id", Kind::Text),
            Column::new("kind", Kind::Text),
            Column::new("text", Kind::Text),
            Column {
                nullable: true,
                ..Column::new("source", Kind::Text)
            },
            Column::new("task_id", Kind::Text),
            Column::new("created_at", Kind::Integer),
            Column::new("updated_at", Kind::Integer),
            Column {
                nullable: true,
                ..Column::new("deleted_at", Kind::Integer)
            },
            Column {
                nullable: true,
                ..Column::new("delete_reason", Kind::Text)
            },
            Column {
                nullable: true,
                ..Column::new("deleted_by_task_id", Kind::Text)
            },
            Column {
                nullable: true,
                ..Column::new("delete_source", Kind::Text)
            },
        ],
    ),
    Mapping::copy(
        "conversations",
        "app.conversations",
        &["id"],
        &[
            Column::new("id", Kind::Text),
            Column::new("workspace_id", Kind::Text),
            Column::new("owner_user_id", Kind::Text),
            Column::new("bot_id", Kind::Text),
            Column::new("title", Kind::Text),
            Column::new("status", Kind::Text),
            Column {
                nullable: true,
                ..Column::new("legacy_thread_id", Kind::Text)
            },
            Column::new("next_input_seq", Kind::Integer),
            Column::new("created_at", Kind::Integer),
            Column::new("version", Kind::Integer),
            Column::legacy_seq(),
        ],
    ),
    Mapping::copy(
        "message_deletion_jobs",
        "app.message_deletion_jobs",
        &["id"],
        &[
            Column::new("id", Kind::Text),
            Column {
                nullable: true,
                ..Column::new("bot_id", Kind::Text)
            },
            Column {
                nullable: true,
                ..Column::new("group_id", Kind::Text)
            },
            Column::new("message_ids", Kind::Text),
            Column::new("cursor", Kind::Integer),
            Column::new("document_cursor", Kind::Integer),
            Column::new("ledger_cursor", Kind::Integer),
            Column::new("created_at", Kind::Integer),
            Column::new("next_attempt", Kind::Integer),
            Column::new("attempts", Kind::Integer),
            Column {
                nullable: true,
                ..Column::new("completed_at", Kind::Integer)
            },
        ],
    ),
    Mapping::copy(
        "message_forward_receipts",
        "app.message_forward_receipts",
        &["id"],
        &[
            Column::new("id", Kind::Text),
            Column::new("request_hash", Kind::Text),
        ],
    ),
    Mapping::copy(
        "transcript",
        "app.transcript",
        &["id"],
        &[
            Column::new("id", Kind::Text),
            Column::new("conversation_id", Kind::Text),
            Column {
                nullable: true,
                ..Column::new("task_id", Kind::Text)
            },
            Column::new("role", Kind::Text),
            Column::new("content", Kind::Text),
            Column::new("source_key", Kind::Text),
            Column::new("created_at", Kind::Integer),
            Column {
                nullable: true,
                ..Column::new("stream_progress", Kind::Text)
            },
            Column::legacy_seq(),
        ],
    ),
];

pub mod sessions;

#[cfg(test)]
mod tests;
