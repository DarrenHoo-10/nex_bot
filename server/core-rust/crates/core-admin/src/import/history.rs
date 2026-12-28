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

// The projections below copy the status verbatim and never replay or resend
// carried unknown/uncertain history on startup recovery.
pub(super) fn supported(table: &str, status: &str) -> bool {
    matches!(
        (table, status),
        ("device_calls", "unknown")
            | ("tool_calls", "unknown")
            | ("cli_agent_ops", "unknown")
            | ("cli_agent_outbox", "uncertain")
            | (
                "group_deliveries",
                "unknown" | "uncertain" | "needs_reconciliation"
            )
    )
}

pub(super) fn projection(m: &Mapping) -> bool {
    m.disposition == Disposition::Copy
        && matches!(
            (m.source, m.target),
            ("device_calls", "app.device_calls")
                | ("tool_calls", "app.tool_calls")
                | ("cli_agent_ops", "app.cli_agent_ops")
                | ("cli_agent_outbox", "app.cli_agent_outbox")
                | ("group_deliveries", "app.group_deliveries")
        )
        && m.columns.iter().any(|c| {
            c.source == "status"
                && c.target == "status"
                && c.convert.is_none()
                && c.derive.is_none()
        })
        && (m.source != "device_calls"
            || m.columns
                .iter()
                .any(|c| c.target == "legacy_unknown" && c.derive.is_some()))
}

pub(super) fn posted_part(row: &Row<'_>) -> Result<bool> {
    if !matches!(row.get_ref("first_post_at"), Ok(ValueRef::Null)) {
        return Ok(true);
    }
    match row.get_ref("post_tracking_version") {
        Ok(ValueRef::Integer(0)) => {
            let attempts = match row.get_ref("attempts") {
                Ok(ValueRef::Integer(n)) => n,
                _ => return Ok(true),
            };
            if attempts <= 0 {
                return Ok(false);
            }
            match row.get_ref("operation") {
                Ok(ValueRef::Text(raw)) => Ok(raw == b"send"),
                _ => Ok(true),
            }
        }
        Ok(ValueRef::Integer(_)) => Ok(false),
        _ => Ok(true),
    }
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
        if let Ok(ValueRef::Text(raw)) = row.get_ref("message_id")
            && let Ok(id) = std::str::from_utf8(raw)
            && db
                .prepare_cached(
                    "SELECT 1 FROM pragma_table_list WHERE schema='main' AND name='group_messages' AND type='table'",
                )?
                .exists([])?
            && db
                .prepare_cached(
                    "SELECT count(DISTINCT name)=2 FROM pragma_table_xinfo('group_messages') WHERE name IN ('id','created_at')",
                )?
                .query_row([], |r| r.get::<_, bool>(0))?
        {
            return Ok(db
                .prepare_cached("SELECT created_at FROM group_messages WHERE id=?")?
                .query_row([id], |r| {
                    Ok(match r.get_ref(0)? {
                        ValueRef::Integer(t) if t > 0 => Some(t),
                        _ => None,
                    })
                })
                .optional()?
                .flatten());
        }
        return Ok(None);
    }
    Ok(match row.get_ref("created_at") {
        Ok(ValueRef::Integer(t)) if t > 0 => Some(t),
        _ => None,
    })
}
