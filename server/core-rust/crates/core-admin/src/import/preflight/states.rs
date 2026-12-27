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
    for (column, value) in [("status", status), ("state", state)] {
        if matches!(
            value,
            "sending" | "executing" | "processing" | "in_flight" | "claimed"
        ) {
            return Ok(Some((column, "unsettled_operation")));
        }
    }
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
        "message_deletion_jobs"
            if null("completed_at")
                && null("group_id")
                && !text("bot_id").is_empty()
                && !text("id").is_empty() =>
        {
            Some(("completed_at", "resume_deletion"))
        }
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
        "memory_privacy_maintenance"
            if !matches!(row.get_ref("active"), Ok(ValueRef::Integer(0))) =>
        {
            Some(("active", "privacy_maintenance"))
        }
        "assistant_memory_migrations" if state == "running" => Some(("state", "running_migration")),
        "maintenance_runs" if status == "active" => Some(("status", "running_maintenance")),
        "memory_transfers" | "memory_bank_retirements" | "group_deliveries" if running => unsettled,
        "tasks" | "a2a_messages" | "routine_occurrences" | "routine_occurrence_attempts"
            if running =>
        {
            Some(("status", "running_task"))
        }
        "bot_cli_dispatches" if matches!(status, "running" | "reviewing") => {
            Some(("status", "running_task"))
        }
        "task_runs" if matches!(status, "active" | "waiting") || null("ended_at") => {
            Some(("status", "running_task"))
        }
        "feishu_delivery_parts" if state == "pending" && history::posted_part(row)? => {
            Some(("state", "unknown_domain_gap"))
        }
        "cli_agent_supervision_actions"
            if status == "sent"
                && (text("reason") == "unknown"
                    || text("reason")
                        .get(..7)
                        .is_some_and(|s| s.eq_ignore_ascii_case("triage:"))) =>
        {
            Some(("status", "unknown_domain_gap"))
        }
        "cli_agent_workbench" if null("deleted_at") && !text("pending_handoff_json").is_empty() => {
            Some(("pending_handoff_json", "pending_handoff"))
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
        // A queued action takes precedence even if the phase looks passive.
        "cli_team_reviews" if !matches!(row.get_ref("action"), Ok(ValueRef::Null)) => {
            Some(("action", "pending_review_action"))
        }
        "cli_team_reviews"
            if matches!(
                text("phase"),
                "waiting" | "implementing" | "reviewing" | "fixing" | "needs_decision"
            ) =>
        {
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
        // Pull can mark the mail read before submit binds its outbox id.
        // The outbox state is inspected separately, never requeue the mail.
        "cli_team_mail" if status == "read" => None,
        "cli_team_mail" if status == "held" && text("hold_reason") == "uncertain" => {
            Some(("status", "unknown_domain_gap"))
        }
        "cli_team_mail" if text("hold_reason") == "uncertain" || status == "queued" => unsettled,
        "cli_agent_ops" if status == "sent" => unsettled,
        "device_calls" if matches!(status, "queued" | "delivered" | "running") => unsettled,
        "cli_team_call_receipts" if status == "in_progress" => unsettled,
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
            if matches!(row.get_ref("created_at"), Ok(ValueRef::Integer(t)) if stale(t)) {
                "usage_unknown"
            } else {
                "running_usage"
            },
        )),
        _ if history::supported(table, status) => Some(("status", "carried_unknown")),
        _ if history::owner(table).is_some() => [("status", status), ("state", state)]
            .into_iter()
            .find_map(|(column, value)| {
                matches!(value, "unknown" | "uncertain" | "needs_reconciliation")
                    .then_some((column, "unknown_domain_gap"))
            }),
        _ if state == "needs_reconciliation" => Some(("state", "unsettled_operation")),
        _ if status == "needs_reconciliation" => unsettled,
        "model_invocations" | "memory_model_invocations"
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
