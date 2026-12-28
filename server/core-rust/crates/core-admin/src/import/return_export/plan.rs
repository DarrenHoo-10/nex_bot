//! The export policy selects tables and purposes, never a second set of
//! column pairs. Keep SQL identifiers inside the compiled import mappings.
use super::{Error, Result, Snapshot};
use crate::import::{self, Column, Kind, Mapping, target};
use crate::mapping;
use serde_json::{Map, Value};
use sqlx::PgConnection;
use std::collections::BTreeSet;
use uuid::Uuid;

type DomainTables = (&'static str, Option<&'static [Mapping]>);
const DOMAINS: &[DomainTables] = include!(concat!(env!("OUT_DIR"), "/return_domains.rs"));

fn fixed() -> &'static [&'static [Mapping]] {
    &[
        mapping::identity::TABLES,
        mapping::devices::TABLES,
        mapping::sync_push::TABLES,
        mapping::connectors::TABLES,
        mapping::external_bots::TABLES,
        mapping::finance::TABLES,
        mapping::wecom::TABLES,
        mapping::teams::TABLES,
        mapping::vault::TABLES,
        mapping::bots::TABLES,
        mapping::conversations::TABLES,
        mapping::groups::TABLES,
        mapping::todos::TABLES,
        mapping::attachments::TABLES,
        mapping::routines::TABLES,
        mapping::jobs::TABLES,
        mapping::approvals::TABLES,
        mapping::models::TABLES,
        mapping::cli_environment::TABLES,
    ]
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Purpose {
    State,
    // Presence and deletion markers only. Never export the new content.
    Inventory,
    // Recovery needs a small set of identity fields, not the payload.
    Evidence,
    // Existing memories rewritten when a deleted citation was reviewed.
    Reviewed,
}

fn purpose(m: &Mapping) -> Option<Purpose> {
    use Purpose::*;
    if m.omitted() {
        return None;
    }
    match m.target {
        // This split is owned by the identity importer, not the vault importer.
        "control.secrets" | "app.feishu_shared_apps" | "app.attachment_bytes" => return None,
        _ => {}
    }
    Some(match m.source {
        "agent_approval_settings"
        | "agent_approval_rules"
        | "auto_approval_settings"
        | "workspaces"
        | "users"
        | "memberships"
        | "external_identities"
        | "user_sessions"
        | "client_sessions"
        | "client_invites"
        | "identity_provider"
        | "identity_revocations"
        | "login_transactions"
        | "account_flags"
        | "deleted_subjects"
        | "secrets"
        | "user_preferences"
        | "devices"
        | "device_credentials"
        | "device_enrollments"
        | "device_local_grants"
        | "device_grants"
        | "apns_devices"
        | "personal_connectors"
        | "personal_connector_monitors"
        | "personal_connector_deliveries"
        | "stock_finance_bindings"
        | "stock_finance_sessions"
        | "stock_report_cursors"
        | "stock_public_report_cursors"
        | "stock_history_cursors"
        | "personal_wecom_apps"
        | "personal_wecom_messages"
        | "personal_wecom_task_origins"
        | "personal_wecom_outbound"
        | "external_bots"
        | "external_bot_pairing_codes"
        | "external_bot_group_cursors"
        | "feishu_account_bindings"
        | "feishu_account_codes"
        | "feishu_group_claims"
        | "feishu_group_members"
        | "personal_feishu_apps"
        | "personal_feishu_outbound"
        | "feishu_destinations"
        | "feishu_subscriptions"
        | "feishu_reply_cursors"
        | "feishu_group_settings"
        | "feishu_jev_settings"
        | "feishu_task_actions"
        | "cli_team_call_receipts"
        | "retired_call_keys"
        | "memory_forgotten_tasks"
        | "memory_forget_rules"
        | "device_calls" => State,
        "message_deletion_jobs"
        | "feishu_router_inbox"
        | "personal_feishu_messages"
        | "feishu_delivery_parts"
        | "feishu_delivery_reconciliations"
        | "feishu_reply_waiting"
        | "routine_occurrences"
        | "cli_agent_ops"
        | "cli_agent_requests"
        | "cli_team_dispatches"
        | "agent_inboxes" => Evidence,
        "model_connections"
        | "cli_agent_accounts"
        | "bots"
        | "agent_messages"
        | "conversations"
        | "agent_topics"
        | "chat_attachments"
        | "attachment_objects"
        | "todo_attachments"
        | "todos"
        | "agent_routines"
        | "conversation_note_items"
        | "native_groups"
        | "group_members"
        | "group_messages"
        | "group_files"
        | "vault_items"
        | "job_splits"
        | "agent_jobs"
        | "job_archive_state"
        | "stock_history_aliases"
        | "stock_history_messages"
        | "memory_documents"
        | "assistant_core_memory"
        | "assistant_memories"
        | "workspace_memories"
        | "assistant_topics"
        | "assistant_working_notes"
        | "kb_books"
        | "kb_links"
        | "library_drafts"
        | "document_chunks"
        | "matter_pages"
        | "matter_lookups"
        | "cli_agent_workbench"
        | "cli_agent_notes"
        | "cli_agent_pastes"
        | "cli_agent_images" => Inventory,
        _ => return None,
    })
}

fn select_column(m: &Mapping, c: &Column, purpose: Purpose) -> bool {
    if c.derive.is_some() || c.source == "rowid" {
        return false;
    }
    if m.keys.contains(&c.source) {
        return true;
    }
    match purpose {
        Purpose::State => true,
        Purpose::Reviewed => matches!(
            c.source,
            "bot_id"
                | "title"
                | "content"
                | "refs_json"
                | "version"
                | "updated_at"
                | "sensitivity"
                | "status"
        ),
        Purpose::Inventory => matches!(
            c.source,
            "id" | "bot_id"
                | "is_default"
                | "credential_ref"
                | "conversation_id"
                | "message_id"
                | "task_id"
                | "source_cursor"
                | "next_due_at"
                | "enabled"
                | "document_id"
                | "book_id"
                | "todo_id"
                | "attachment_id"
                | "group_id"
                | "workbench_id"
                | "secret_ref"
                | "object_key"
                | "read_seq"
                | "deleted_at"
                | "status"
                | "archived_at"
                | "restored_at"
                | "archived"
                | "stopped_at"
                | "merged_at"
                | "version"
                | "memory_epoch"
        ),
        Purpose::Evidence => matches!(
            c.source,
            "id" | "routine_id"
                | "message_ids"
                | "bot_id"
                | "group_id"
                | "completed_at"
                | "scheduled_at"
                | "source_key"
                | "app_id"
                | "tenant_key"
                | "chat_id"
                | "message_id"
                | "target_issuer"
                | "target_subject"
                | "binding_version"
                | "actor_open_id"
                | "sender_open_id"
                | "chat_type"
                | "state"
                | "status"
                | "part"
                | "uuid"
                | "operation"
                | "first_post_at"
                | "attempts"
                | "session_key"
                | "op"
                | "device_id"
                | "start_op_id"
                | "worker_id"
                | "task_id"
                | "created_at"
                | "updated_at"
                | "finished_at"
                | "settled_at"
                | "error_code"
                | "read_seq"
                | "part_id"
                | "previous_uuid"
                | "action"
                | "recorded_at"
                | "conversation_id"
                | "job_id"
                | "root_id"
                | "subscription_id"
                | "subscription_version"
                | "decided_by"
                | "decision_json"
        ),
    }
}

fn predicate(m: &Mapping, purpose: Purpose) -> &'static str {
    if purpose == Purpose::Reviewed {
        // The current revision need not mention the deleted source at all.
        // Select only keys linked to completed reviews via their history.
        return " AND status='active' AND id IN (
          SELECT v.id FROM app.assistant_memory_versions v
          CROSS JOIN LATERAL jsonb_array_elements(v.refs_json::jsonb) ref
          JOIN app.message_deletion_jobs j ON j.wid=v.wid AND j.completed_at IS NOT NULL
            AND j.message_ids::jsonb ? (ref->>'id') WHERE v.wid=$1)";
    }
    if purpose == Purpose::Inventory && m.target == "app.secrets" {
        // Deletions of user-owned keys must be visible even when their
        // ciphertext is deliberately excluded from the status snapshot.
        return " AND id NOT IN ('node-config','host-node-pair')";
    }
    match (m.source, m.target) {
        ("secrets", "control.identity_secrets") => {
            " AND (id LIKE 'identity-session:%' OR id LIKE 'identity-login:%')"
        }
        ("secrets", _) => " AND id IN ('node-config','host-node-pair')",
        ("user_preferences", "control.user_preferences") => " AND key='user.nickname.onboarding'",
        ("user_preferences", _) => " AND key='memory.reminders'",
        ("cli_team_call_receipts", _) => {
            " AND updated_at >= floor(extract(epoch FROM transaction_timestamp())*1000)::bigint-86400000"
        }
        ("device_calls", _) => {
            " AND (received_at IS NOT NULL OR status IN ('delivered','running','unknown'))"
        }
        _ => "",
    }
}

fn legacy_value(v: import::Value, kind: Kind) -> Result<Value> {
    Ok(match v {
        import::Value::Null if kind == Kind::OptionalCiphertext => Value::String(String::new()),
        import::Value::Null => Value::Null,
        import::Value::Text(s) => Value::String(s),
        import::Value::Integer(n) if n.unsigned_abs() <= 9_007_199_254_740_991 => n.into(),
        import::Value::Real(v) if v.is_finite() => v.into(),
        _ => return Err(Error::Mapping),
    })
}

// Explicit projection keeps unselected bodies out of the client and the
// protected artifact. Order on the mapped primary key for reproducibility.
async fn read_rows(
    conn: &mut PgConnection,
    m: &Mapping,
    purpose: Purpose,
    wid: Uuid,
) -> Result<Vec<Value>> {
    let mut columns = Vec::new();
    let mut sql_columns = Vec::new();
    let mut keys = Vec::new();
    for c in m.columns.iter().filter(|c| select_column(m, c, purpose)) {
        if c.convert.is_some() {
            return Err(Error::Mapping);
        }
        import::ident(c.target)?;
        import::ident(c.source)?;
        let name = import::quote(c.target);
        if m.keys.contains(&c.source) {
            keys.push(name.clone());
        }
        sql_columns.push(if c.kind == Kind::Jsonb {
            format!("{name}::text")
        } else {
            name
        });
        columns.push(c);
    }
    // The two halves of the legacy id=1 row are both keyed solely by wid.
    if m.source == "auto_approval_settings" && keys.is_empty() {
        keys.push("1".to_owned());
    }
    if keys.is_empty() || keys.len() != m.keys.len() {
        return Err(Error::Mapping);
    }
    let sql = format!(
        "SELECT {} FROM {} WHERE wid=$1{} ORDER BY {}",
        sql_columns.join(","),
        m.table()?,
        predicate(m, purpose),
        keys.join(",")
    );
    // FETCH bounds the number of live PG rows even for large message inventories.
    sqlx::query(&format!("DECLARE return_rows NO SCROLL CURSOR FOR {sql}"))
        .bind(wid)
        .execute(&mut *conn)
        .await?;
    let mut output = Vec::new();
    loop {
        let rows = sqlx::query("FETCH FORWARD 1024 FROM return_rows")
            .persistent(false)
            .fetch_all(&mut *conn)
            .await?;
        let count = rows.len();
        for row in rows {
            let mut data = Map::new();
            for (i, col) in columns.iter().enumerate() {
                let raw = target::read(&row, i, col.kind)?;
                let value = legacy_value(raw, col.kind)?;
                if (value.is_null() && !col.nullable)
                    || data.insert(col.source.to_owned(), value).is_some()
                {
                    return Err(Error::Mapping);
                }
            }
            output.push(Value::Object(data));
        }
        if count < 1024 {
            break;
        }
    }
    sqlx::query("CLOSE return_rows").execute(&mut *conn).await?;
    Ok(output)
}

pub(super) fn mappings() -> impl Iterator<Item = &'static Mapping> {
    fixed()
        .iter()
        .copied()
        .chain(DOMAINS.iter().filter_map(|(_, tables)| *tables))
        .flatten()
}

pub(super) async fn collect(conn: &mut PgConnection, out: &mut Snapshot) -> Result<()> {
    let mut definitions = BTreeSet::new();
    for &(domain, tables) in DOMAINS {
        if tables.is_none() {
            out.unavailable.push(domain.to_owned());
        }
    }
    for m in mappings() {
        let Some(kind) = purpose(m) else { continue };
        let public = m.target.starts_with("control.");
        let (ready, wid) = if public {
            (out.public_ready, out.scope.edge)
        } else {
            (out.primary_ready, out.scope.wid)
        };
        if !ready {
            continue;
        }
        if !definitions.insert(m.target) {
            return Err(Error::Mapping);
        }
        let mut rows = read_rows(conn, m, kind, wid).await.inspect_err(|_| {
            eprintln!("export-return mapping failed ({})", m.target);
        })?;
        if m.source == "auto_approval_settings" {
            let singleton = out.state.entry(m.source.to_owned()).or_default();
            for piece in rows.drain(..) {
                if singleton.is_empty() {
                    singleton.push(serde_json::json!({"id":1,"script":""}));
                }
                singleton[0]
                    .as_object_mut()
                    .ok_or(Error::Mapping)?
                    .extend(piece.as_object().ok_or(Error::Mapping)?.clone());
            }
            continue;
        }
        if m.target == "app.secrets" {
            let keys = read_rows(conn, m, Purpose::Inventory, wid).await?;
            out.inventory.insert(m.source.to_owned(), keys);
        }
        if m.target == "app.assistant_memories" {
            let revised = read_rows(conn, m, Purpose::Reviewed, wid).await?;
            out.evidence.insert("reviewed_memories".to_owned(), revised);
        }
        let target = match kind {
            Purpose::Inventory => &mut out.inventory,
            Purpose::State => &mut out.state,
            Purpose::Evidence | Purpose::Reviewed => &mut out.evidence,
        };
        target.entry(m.source.to_owned()).or_default().extend(rows);
    }
    Ok(())
}
