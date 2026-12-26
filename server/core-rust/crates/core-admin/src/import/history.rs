//! A status is safe to carry only after exercising its real mapping, startup
//! recovery and scheduler together. A new catalog entry alone is insufficient.
use super::*;
use rusqlite::{Connection, OptionalExtension, Row, types::ValueRef};

#[derive(Default, Debug, serde::Serialize)]
pub struct UnknownRange {
    pub count: u64,
    pub earliest_at: Option<i64>,
    pub latest_at: Option<i64>,
    pub untimed: u64,
}

impl UnknownRange {
    pub(super) fn record(&mut self, at: Option<i64>) {
        self.count += 1;
        if let Some(t) = at {
            self.earliest_at = Some(self.earliest_at.map_or(t, |old| old.min(t)));
            self.latest_at = Some(self.latest_at.map_or(t, |old| old.max(t)));
        } else {
            self.untimed += 1;
        }
    }
}

pub(super) fn owner(table: &str) -> Option<&'static str> {
    Some(match table {
        "device_calls" => "D04",
        "a2a_messages" => "D07",
        "tool_calls"
        | "tasks"
        | "outbox_events"
        | "runtime_input_deliveries"
        | "runtime_deliveries"
        | "bot_cli_dispatches" => "D08",
        "routine_occurrences" | "routine_occurrence_attempts" => "D11",
        "group_deliveries" => "D13",
        "personal_connector_deliveries" => "D17",
        "feishu_delivery_parts" | "personal_feishu_outbound" => "D19",
        "personal_wecom_outbound" => "D20",
        "cli_team_mail" | "cli_team_dispatches" | "cli_team_call_receipts" => "D23",
        "cli_agent_ops" | "cli_agent_outbox" | "cli_agent_supervision_actions" => "D25",
        "memory_transfers" | "memory_bank_retirements" => "D27",
        _ => return None,
    })
}

// D04 accepts unknown and leaves it untouched during recovery, but still
// fences new calls in begin_device_call. Wait for that domain's admission fix.
pub(super) fn supported(table: &str, status: &str) -> bool {
    matches!(
        (table, status),
        (
            "group_deliveries",
            "unknown" | "uncertain" | "needs_reconciliation"
        )
    )
}

pub(super) fn projection(m: &Mapping) -> bool {
    m.disposition == Disposition::Copy
        && matches!(
            (m.source, m.target),
            ("group_deliveries", "app.group_deliveries")
        )
        && m.columns.iter().any(|c| {
            c.source == "status"
                && c.target == "status"
                && c.convert.is_none()
                && c.derive.is_none()
        })
}

pub(super) fn posted_part(row: &Row<'_>) -> Result<bool> {
    Ok(!matches!(row.get_ref("first_post_at")?, ValueRef::Null)
        || (row.get::<_, i64>("post_tracking_version")? == 0
            && row.get::<_, i64>("attempts")? > 0
            && row.get_ref("operation")?.as_str().ok() == Some("send")))
}

pub(super) fn timestamp(db: &Connection, table: &str, row: &Row<'_>) -> Result<Option<i64>> {
    if table == "group_deliveries" {
        // Legacy group_deliveries has no created_at. Prefer the actual send
        // time and fall back to the originating message, never a device clock.
        if let Ok(ValueRef::Integer(t)) = row.get_ref("dispatch_sent_at")
            && t > 0
        {
            return Ok(Some(t));
        }
        if let Ok(id) = row.get::<_, String>("message_id") {
            return Ok(db
                .prepare_cached("SELECT created_at FROM group_messages WHERE id=?")?
                .query_row([id], |r| r.get::<_, i64>(0))
                .optional()?
                .filter(|t| *t > 0));
        }
    }
    Ok(row.get::<_, i64>("created_at").ok().filter(|t| *t > 0))
}
