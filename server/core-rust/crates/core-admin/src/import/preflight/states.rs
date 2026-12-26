//! Read the whole source row. An old send can be pending *again*.
use super::*;
use rusqlite::types::ValueRef;

pub(in crate::import) fn usage(table: &str) -> bool {
    matches!(
        table,
        "assistant_usage" | "auto_approval_usage" | "cli_next_step_usage"
    )
}

// The old Core marks every outstanding usage reservation unknown on restart.
// Keep a conservative drain window for recent reservations. Only a closed
// snapshot can be used. Never manufacture a finish time, tokens or a retry.
pub(in crate::import) fn stale(created: i64) -> bool {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |t| t.as_millis());
    created > 0 && (created as u128) + 86_400_000 <= now
}

type Finding = (&'static str, &'static str);
pub(super) fn check(table: &str, row: &rusqlite::Row<'_>) -> Result<Option<Finding>> {
    let text = |name: &str| {
        row.get_ref(name)
            .ok()
            .and_then(|v| v.as_str().ok())
            .unwrap_or("")
    };
    let null = |name: &str| matches!(row.get_ref(name), Ok(ValueRef::Null));
    let status = text("status");
    let state = text("state");
    let running = matches!(status, "running" | "cancelling");
    let unsettled = Some(("status", "unsettled_operation"));
    let team = |id: &str| {
        if text(id).is_empty() {
            Some(("status", "missing_recovery_key"))
        } else {
            Some(("status", "resume_team"))
        }
    };
    let result = match table {
        "message_deletion_jobs" if null("completed_at") => {
            Some(("completed_at", "unfinished_forget"))
        }
        "memory_forget_rules" if matches!(status, "pending" | "cleaning") => {
            Some(("status", "unfinished_forget"))
        }
        "group_projection_cleanup" => Some(("runtime_id", "projection_cleanup")),
        "bot_lifecycle_operations" if text("phase") != "done" => {
            Some(("phase", "unfinished_lifecycle"))
        }
        "bot_lifecycle_objects" => Some(("operation_id", "unfinished_lifecycle")),
        "memory_privacy_maintenance" if row.get::<_, i64>("active")? != 0 => {
            Some(("active", "privacy_maintenance"))
        }
        "assistant_memory_migrations" if state == "running" => Some(("state", "running_migration")),
        "maintenance_runs" if status == "active" => Some(("status", "running_maintenance")),
        "memory_transfers" | "memory_bank_retirements" | "group_deliveries"
            if running || matches!(status, "unknown" | "uncertain") =>
        {
            unsettled
        }
        "tasks" | "a2a_messages" | "routine_occurrences" | "routine_occurrence_attempts"
            if running =>
        {
            Some(("status", "running_task"))
        }
        "bot_cli_dispatches" if matches!(status, "running" | "reviewing") => {
            Some(("status", "running_task"))
        }
        "task_runs" if status == "active" => Some(("status", "running_task")),
        "feishu_delivery_parts"
            if state == "pending"
                && (!null("first_post_at")
                    || (row.get::<_, i64>("post_tracking_version")? == 0
                        && row.get::<_, i64>("attempts")? > 0
                        && text("operation") == "send")) =>
        {
            Some(("state", "unsettled_operation"))
        }
        "personal_wecom_messages" if state == "processing" => {
            Some(("state", "unsettled_operation"))
        }
        "cli_agent_supervision_actions" if status == "sent" && text("reason") == "unknown" => {
            unsettled
        }
        "external_bot_delegations" if null("closed_at") => {
            Some(("closed_at", "unsettled_operation"))
        }
        "device_resource_leases" => Some(("task_id", "resource_lease")),
        "cli_team_workers" if status == "starting" => Some(("status", "running_worker")),
        "cli_team_workers" if matches!(status, "active" | "running") => team("session_key"),
        "cli_team_dispatches" if status == "starting" => unsettled,
        "cli_team_dispatches" if running => team("worker_id"),
        "cli_team_runs" if matches!(status, "active" | "paused") => team("lead_key"),
        "cli_team_tasks" if running => team("worker_id"),
        "cli_team_reviews" if matches!(text("phase"), "implementing" | "reviewing" | "fixing") => {
            Some((
                "phase",
                if text("run_id").is_empty() {
                    "missing_recovery_key"
                } else {
                    "resume_team"
                },
            ))
        }
        "cli_agent_sessions" if matches!(state, "running" | "waiting") => Some((
            "state",
            if text("key").is_empty() || text("device_id").is_empty() {
                "missing_recovery_key"
            } else {
                "device_resync"
            },
        )),
        "cli_agent_spans" if matches!(state, "running" | "waiting") && null("ended_at") => Some((
            "state",
            if text("session_key").is_empty() {
                "missing_recovery_key"
            } else {
                "device_resync"
            },
        )),
        "cli_team_mail" if text("hold_reason") == "uncertain" || status == "queued" => unsettled,
        "cli_agent_ops" if status == "sent" => unsettled,
        "device_calls" if matches!(status, "delivered" | "running") => unsettled,
        "cli_agent_outbox" if status == "claimed" => unsettled,
        "cli_team_call_receipts" if status == "in_progress" => unsettled,
        "outbox_events" if status == "processing" => unsettled,
        "tool_calls" if status == "executing" => unsettled,
        "model_invocations" | "memory_model_invocations" if status == "in_flight" => unsettled,
        // runtime.ts closes outstanding invoices on Core startup. Their
        // original token counts cannot be recovered by replaying a request.
        "model_invocations"
            if status == "unknown"
                && matches!(row.get_ref("finished_at"),Ok(ValueRef::Integer(t)) if t>0) =>
        {
            Some(("status", "usage_unknown"))
        }
        t if usage(t) && status == "running" => Some((
            "status",
            if stale(row.get("created_at")?) {
                "usage_unknown"
            } else {
                "running_usage"
            },
        )),
        _ if matches!(state, "sending" | "needs_reconciliation") => {
            Some(("state", "unsettled_operation"))
        }
        _ if matches!(status, "sending" | "needs_reconciliation") => unsettled,
        "feishu_delivery_parts"
        | "personal_wecom_outbound"
        | "personal_feishu_outbound"
        | "personal_connector_deliveries"
        | "outbox_events"
        | "cli_agent_outbox"
        | "cli_agent_ops"
        | "cli_team_dispatches"
        | "cli_team_call_receipts"
        | "tool_calls"
        | "device_calls"
        | "model_invocations"
        | "memory_model_invocations"
        | "runtime_input_deliveries"
        | "runtime_deliveries"
        | "cli_agent_supervision_actions"
            if matches!(state, "unknown" | "uncertain")
                || matches!(status, "unknown" | "uncertain") =>
        {
            Some((
                if state.is_empty() { "status" } else { "state" },
                "unsettled_operation",
            ))
        }
        _ => None,
    };
    Ok(result)
}
