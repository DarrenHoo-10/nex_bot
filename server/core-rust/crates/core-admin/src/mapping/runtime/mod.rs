use crate::import::{Column, Kind, Mapping};

pub const TABLES: &[Mapping] = &[
    Mapping::copy(
        "agent_task_links",
        "app.agent_task_links",
        &["task_id"],
        &[
            Column::new("task_id", Kind::Text),
            Column::new("bot_id", Kind::Text),
            Column::new("origin", Kind::Text),
            Column::new("source_key", Kind::Text),
        ],
    ),
    Mapping::copy(
        "artifacts",
        "app.artifacts",
        &["id"],
        &[
            Column::new("id", Kind::Text),
            Column::new("workspace_id", Kind::Text),
            Column::new("owner_user_id", Kind::Text),
            Column {
                nullable: true,
                ..Column::new("task_id", Kind::Text)
            },
            Column::new("storage_key", Kind::Text),
            Column::new("content_hash", Kind::Text),
            Column::new("bytes", Kind::Integer),
            Column::new("media_type", Kind::Text),
            Column::new("provenance_json", Kind::Text),
            Column::new("created_at", Kind::Integer),
            Column {
                nullable: true,
                ..Column::new("deleted_at", Kind::Integer)
            },
        ],
    ),
    Mapping::copy(
        "audit_records",
        "app.audit_records",
        &["id"],
        &[
            Column::new("id", Kind::Text),
            Column::new("workspace_id", Kind::Text),
            Column {
                nullable: true,
                ..Column::new("actor_user_id", Kind::Text)
            },
            Column::new("action", Kind::Text),
            Column::new("entity_type", Kind::Text),
            Column::new("entity_id", Kind::Text),
            Column::new("details_json", Kind::Text),
            Column::new("created_at", Kind::Integer),
            Column::legacy_seq(),
        ],
    ),
    Mapping::copy(
        "call_reconciliations",
        "app.call_reconciliations",
        &["id"],
        &[
            Column::new("id", Kind::Text),
            Column::new("tool_call_id", Kind::Text),
            Column::new("workspace_id", Kind::Text),
            Column::new("owner_user_id", Kind::Text),
            Column::new("argument_hash", Kind::Text),
            Column::new("decision_key", Kind::Text),
            Column::new("expected_call_version", Kind::Integer),
            Column::new("source", Kind::Text),
            Column::new("outcome", Kind::Text),
            Column::new("evidence_json", Kind::Text),
            Column {
                nullable: true,
                ..Column::new("evidence_artifact_id", Kind::Text)
            },
            Column {
                nullable: true,
                ..Column::new("reviewed_by_session_id", Kind::Text)
            },
            Column::new("created_at", Kind::Integer),
        ],
    ),
    Mapping::copy(
        "command_receipts",
        "app.command_receipts",
        &[
            "workspace_id",
            "actor_user_id",
            "command_type",
            "idempotency_key",
        ],
        &[
            Column::new("workspace_id", Kind::Text),
            Column::new("actor_user_id", Kind::Text),
            Column::new("command_type", Kind::Text),
            Column::new("idempotency_key", Kind::Text),
            Column::new("request_hash", Kind::Text),
            Column::new("result_json", Kind::Text),
            Column::new("created_at", Kind::Integer),
        ],
    ),
    Mapping::copy(
        "compaction_failures",
        "app.compaction_failures",
        &["runtime_id", "target"],
        &[
            Column::new("runtime_id", Kind::Text),
            Column::new("target", Kind::Text),
            Column::new("attempts", Kind::Integer),
            Column::new("next_at", Kind::Integer),
            Column::new("last_error", Kind::Text),
            Column::new("updated_at", Kind::Integer),
        ],
    ),
    Mapping::copy(
        "context_checkpoints",
        "app.context_checkpoints",
        &["id"],
        &[
            Column::new("id", Kind::Text),
            Column::new("bot_id", Kind::Text),
            Column::new("task_id", Kind::Text),
            Column::new("conversation_id", Kind::Text),
            Column::new("summary", Kind::Text),
            Column::new("first_entry", Kind::Text),
            Column::new("last_entry", Kind::Text),
            Column::new("tokens_before", Kind::Integer),
            Column::new("created_at", Kind::Integer),
        ],
    ),
    Mapping::copy(
        "conversation_handovers",
        "app.conversation_handovers",
        &["conversation_id"],
        &[
            Column::new("conversation_id", Kind::Text),
            Column::new("bot_id", Kind::Text),
            Column::new("first_entry", Kind::Text),
            Column::new("last_entry", Kind::Text),
            Column::new("started_at", Kind::Integer),
            Column::new("ended_at", Kind::Integer),
            Column::new("body", Kind::Text),
            Column::new("model", Kind::Text),
            Column::new("input_tokens", Kind::Integer),
            Column::new("output_tokens", Kind::Integer),
            Column::new("cache_read", Kind::Integer),
            Column::new("cache_write", Kind::Integer),
            Column::new("duration_ms", Kind::Integer),
            Column::new("notes_snapshot_json", Kind::Text),
            Column::new("gathered_at", Kind::Integer),
            Column::new("created_at", Kind::Integer),
        ],
    ),
    Mapping::copy(
        "maintenance_runs",
        "app.maintenance_runs",
        &["id"],
        &[
            Column::new("id", Kind::Text),
            Column::new("conversation_id", Kind::Text),
            Column::new("bot_id", Kind::Text),
            Column::new("runtime_session_id", Kind::Text),
            Column::new("model_id", Kind::Text),
            Column::new("reason", Kind::Text),
            Column::new("status", Kind::Text),
            Column::new("estimate", Kind::Integer),
            Column {
                nullable: true,
                ..Column::new("error", Kind::Text)
            },
            Column::new("started_at", Kind::Integer),
            Column {
                nullable: true,
                ..Column::new("ended_at", Kind::Integer)
            },
            Column::legacy_seq(),
        ],
    ),
    Mapping::copy(
        "model_invocations",
        "app.model_invocations",
        &["id"],
        &[
            Column::new("id", Kind::Text),
            Column::new("run_id", Kind::Text),
            Column::new("request_key", Kind::Text),
            Column::new("purpose", Kind::Text),
            Column {
                nullable: true,
                ..Column::new("purpose_detail", Kind::Text)
            },
            Column::new("status", Kind::Text),
            Column {
                nullable: true,
                ..Column::new("input_tokens", Kind::Integer)
            },
            Column {
                nullable: true,
                ..Column::new("output_tokens", Kind::Integer)
            },
            Column {
                nullable: true,
                ..Column::new("cost_microusd", Kind::Integer)
            },
            Column::new("usage_known", Kind::Integer),
            Column::new("created_at", Kind::Integer),
            Column {
                nullable: true,
                ..Column::new("finished_at", Kind::Integer)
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
                ..Column::new("memory_tokens", Kind::Integer)
            },
            Column::legacy_seq(),
        ],
    ),
    Mapping::copy(
        "outbox_events",
        "app.outbox_events",
        &["id"],
        &[
            Column::new("id", Kind::Text),
            Column::new("workspace_id", Kind::Text),
            Column::new("event_type", Kind::Text),
            Column::new("aggregate_id", Kind::Text),
            Column::new("aggregate_version", Kind::Integer),
            Column::new("payload_json", Kind::Text),
            Column::new("status", Kind::Text),
            Column::new("attempts", Kind::Integer),
            Column::new("available_at", Kind::Integer),
            Column {
                nullable: true,
                ..Column::new("claim_expires_at", Kind::Integer)
            },
            Column::new("created_at", Kind::Integer),
            Column {
                nullable: true,
                ..Column::new("delivered_at", Kind::Integer)
            },
        ],
    ),
    Mapping::copy(
        "retired_call_keys",
        "app.retired_call_keys",
        &["digest"],
        &[Column::new("digest", Kind::Text)],
    ),
    Mapping::copy(
        "runtime_deliveries",
        "app.runtime_deliveries",
        &["runtime_session_id", "tool_call_id"],
        &[
            Column::new("runtime_session_id", Kind::Text),
            Column::new("tool_call_id", Kind::Text),
            Column::new("workspace_id", Kind::Text),
            Column::new("owner_user_id", Kind::Text),
            Column::new("conversation_id", Kind::Text),
            Column::new("result_hash", Kind::Text),
            Column::new("status", Kind::Text),
            Column {
                nullable: true,
                ..Column::new("runtime_entry_id", Kind::Text)
            },
            Column::new("created_at", Kind::Integer),
            Column {
                nullable: true,
                ..Column::new("applied_at", Kind::Integer)
            },
        ],
    ),
    Mapping::copy(
        "runtime_input_deliveries",
        "app.runtime_input_deliveries",
        &["input_id"],
        &[
            Column::new("input_id", Kind::Text),
            Column::new("workspace_id", Kind::Text),
            Column::new("owner_user_id", Kind::Text),
            Column::new("bot_id", Kind::Text),
            Column::new("conversation_id", Kind::Text),
            Column::new("runtime_session_id", Kind::Text),
            Column::new("channel", Kind::Text),
            Column::new("status", Kind::Text),
            Column {
                nullable: true,
                ..Column::new("runtime_entry_id", Kind::Text)
            },
            Column {
                nullable: true,
                ..Column::new("applied_at", Kind::Integer)
            },
            Column {
                nullable: true,
                ..Column::new("consumed_at", Kind::Integer)
            },
            Column::new("created_at", Kind::Integer),
        ],
    ),
    Mapping::copy(
        "runtime_sessions",
        "app.runtime_sessions",
        &["id"],
        &[
            Column::new("id", Kind::Text),
            Column::new("workspace_id", Kind::Text),
            Column::new("owner_user_id", Kind::Text),
            Column::new("conversation_id", Kind::Text),
            Column::new("bot_id", Kind::Text),
            Column::new("storage_key", Kind::Text),
            Column::new("sdk_version", Kind::Text),
            Column::new("format_version", Kind::Text),
            Column::new("status", Kind::Text),
            Column::new("created_at", Kind::Integer),
            Column::new("version", Kind::Integer),
            Column::legacy_seq(),
        ],
    ),
    Mapping::copy(
        "task_runs",
        "app.task_runs",
        &["id"],
        &[
            Column::new("id", Kind::Text),
            Column::new("task_id", Kind::Text),
            Column::new("workspace_id", Kind::Text),
            Column::new("owner_user_id", Kind::Text),
            Column::new("conversation_id", Kind::Text),
            Column::new("bot_id", Kind::Text),
            Column::new("runtime_session_id", Kind::Text),
            Column::new("run_no", Kind::Integer),
            Column::new("worker_instance_id", Kind::Text),
            Column::new("model_connection_id", Kind::Text),
            Column::new("model_connection_version", Kind::Integer),
            Column::new("model_id", Kind::Text),
            Column::new("status", Kind::Text),
            Column {
                nullable: true,
                ..Column::new("wait_started_at", Kind::Integer)
            },
            Column {
                nullable: true,
                ..Column::new("release_after_at", Kind::Integer)
            },
            Column::new("started_at", Kind::Integer),
            Column {
                nullable: true,
                ..Column::new("ended_at", Kind::Integer)
            },
            Column::new("version", Kind::Integer),
        ],
    ),
    Mapping::copy(
        "tasks",
        "app.tasks",
        &["id"],
        &[
            Column::new("id", Kind::Text),
            Column::new("workspace_id", Kind::Text),
            Column::new("owner_user_id", Kind::Text),
            Column::new("conversation_id", Kind::Text),
            Column::new("bot_id", Kind::Text),
            Column::new("initiated_by_session_id", Kind::Text),
            Column::new("authorized_session_id", Kind::Text),
            Column::new("objective", Kind::Text),
            Column::new("status", Kind::Text),
            Column::new("legacy_max_model_calls", Kind::Integer),
            Column::new("legacy_max_tool_calls", Kind::Integer),
            Column::new("legacy_token_budget", Kind::Integer),
            Column {
                target: "deadline_at",
                ..Column::new("legacy_deadline_at", Kind::Integer)
            },
            Column::new("run_generation", Kind::Integer),
            Column {
                nullable: true,
                ..Column::new("result_summary", Kind::Text)
            },
            Column::new("created_at", Kind::Integer),
            Column {
                nullable: true,
                ..Column::new("ended_at", Kind::Integer)
            },
            Column::new("version", Kind::Integer),
            Column::legacy_seq(),
        ],
    ),
    Mapping::copy(
        "tool_calls",
        "app.tool_calls",
        &["id"],
        &[
            Column::new("id", Kind::Text),
            Column::new("task_id", Kind::Text),
            Column::new("run_id", Kind::Text),
            Column::new("workspace_id", Kind::Text),
            Column::new("owner_user_id", Kind::Text),
            Column::new("conversation_id", Kind::Text),
            Column::new("bot_id", Kind::Text),
            Column::new("runtime_session_id", Kind::Text),
            Column::new("assistant_entry_id", Kind::Text),
            Column::new("provider_tool_call_id", Kind::Text),
            Column::new("tool_name", Kind::Text),
            Column::new("tool_version", Kind::Text),
            Column::new("target_kind", Kind::Text),
            Column::new("target_id", Kind::Text),
            Column::new("arguments_json", Kind::Text),
            Column::new("canonical_envelope", Kind::Text),
            Column::new("argument_hash", Kind::Text),
            Column::new("digest_version", Kind::Integer),
            Column::new("status", Kind::Text),
            Column {
                nullable: true,
                ..Column::new("authorization_snapshot_json", Kind::Text)
            },
            Column {
                nullable: true,
                ..Column::new("result_json", Kind::Text)
            },
            Column {
                nullable: true,
                ..Column::new("result_hash", Kind::Text)
            },
            Column {
                nullable: true,
                ..Column::new("result_artifact_id", Kind::Text)
            },
            Column::new("created_at", Kind::Integer),
            Column::new("version", Kind::Integer),
            Column::new("retention_stage", Kind::Integer),
            Column::legacy_seq(),
        ],
    ),
];

// Both source formats are converted by the D07 offline session reader.
pub use super::conversations::sessions::{PROJECTIONS, import_sessions};

// Called inside the same import transaction. Project once while the events
// are already in memory. Never infer a safe cut from the newest row alone.
pub(super) async fn index_session(
    conn: &mut sqlx::PgConnection,
    events: Vec<core_domain::session::v1::SessionEvent>,
    pending: Vec<String>,
) -> crate::import::Result<()> {
    use crate::import::Error;
    use core_domain::session::v1::{Checkpoint, Snapshot, VERSION};
    let head = events.last().ok_or(Error::Integrity)?;
    let conv = head.conversation_id.clone();
    let through = head.seq as i64;
    let pending_input_ids=sqlx::query_scalar("SELECT input_id FROM app.runtime_input_deliveries WHERE conversation_id=$1 AND status IN ('pending','applied') ORDER BY created_at,input_id")
        .bind(&conv).fetch_all(&mut *conn).await?;
    let mut snapshot = Snapshot {
        schema_version: VERSION,
        anchor: None,
        checkpoint: Checkpoint {
            schema_version: VERSION,
            conversation_id: conv.clone(),
            through: head.seq,
            branch_id: "main".into(),
            branch_head: head.event_id.clone(),
            privacy_epoch: 0,
            summary_id: None,
            model: String::new(),
            pending_call_ids: pending,
            pending_input_ids,
        },
        events,
        applied_input_ids: vec![],
        consumed_input_ids: vec![],
        progress_length: 0,
    };
    snapshot.project().map_err(|_| Error::Integrity)?;
    let first = snapshot.events.first().ok_or(Error::Integrity)?;
    let cp = &snapshot.checkpoint;
    sqlx::query("INSERT INTO app.session_checkpoint(wid,conversation_id,through,branch_head,model,pending_input_ids,first_kept,summary_id)
           VALUES(app.current_wid(),$1,$2,$3,'',$4,$5,$6) ON CONFLICT DO NOTHING")
        .bind(&conv).bind(through).bind(&cp.branch_head).bind(&cp.pending_input_ids)
        .bind(first.seq as i64).bind(&cp.summary_id).execute(&mut *conn).await?;
    for call in &cp.pending_call_ids {
        let origin = snapshot
            .events
            .iter()
            .find(|e| e.event.calls().any(|c| &c.call_id == call))
            .ok_or(Error::Integrity)?;
        sqlx::query("INSERT INTO app.pending_tool VALUES(app.current_wid(),$1,$2,$3,$4) ON CONFLICT DO NOTHING")
          .bind(&conv).bind(through).bind(call).bind(&origin.event_id).execute(&mut *conn).await?;
    }
    // Active legacy preparations use the same frozen import watermark.
    // project_for still checks the selected branch and exact timestamps.
    sqlx::query("INSERT INTO app.runtime_handover_proof(wid,conversation_id,history_through,privacy_epoch)
        SELECT wid,conversation_id,$2,$3 FROM app.conversation_handovers WHERE conversation_id=$1 ON CONFLICT DO NOTHING")
        .bind(&conv).bind(through).bind(cp.privacy_epoch as i64).execute(&mut *conn).await?;
    sqlx::query("INSERT INTO app.runtime_proposal(wid,call_id,conversation_id,event_id,task_id,provider_id)
      SELECT c.wid,c.id,c.conversation_id,p.event_id,c.task_id,c.provider_tool_call_id FROM app.pending_tool p
      JOIN app.tool_calls c ON c.id=p.call_id AND c.conversation_id=p.conversation_id
      WHERE p.conversation_id=$1 AND p.through=$2 ON CONFLICT DO NOTHING")
      .bind(&conv).bind(through).execute(conn).await?;
    Ok(())
}
#[cfg(test)]
mod tests;
