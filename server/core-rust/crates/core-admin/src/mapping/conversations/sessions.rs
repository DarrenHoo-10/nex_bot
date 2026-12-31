//! Offline conversion inside Plan::run, after verification and before sealing.
//! The two runtime.db tables are source formats, never live PostgreSQL state.
use crate::import::{Disposition, Error, Mapping, Result};
use core_domain::{legacy_digest::hash, session::v1::*};
use rusqlite::{Connection, OptionalExtension};
use serde_json::{Value, json};
use sqlx::{Connection as _, PgConnection};
use std::collections::{HashMap, HashSet};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use uuid::Uuid;

pub const PROJECTIONS: &[Mapping] = &[
    Mapping::omit("projections", Disposition::Rebuild),
    Mapping::omit("projection_entries", Disposition::Rebuild),
];

fn string<'a>(row: &'a Value, key: &str) -> Result<&'a str> {
    row[key]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or(Error::Invalid)
}
fn part(text: &str) -> Content {
    Content::Text { text: text.into() }
}
fn blocks(value: &Value) -> Result<Vec<Content>> {
    if let Some(body) = value.as_str() {
        return Ok(vec![part(body)]);
    }
    value
        .as_array()
        .ok_or(Error::Invalid)?
        .iter()
        .map(|v| {
            match string(v, "type")? {
                "text" => Ok(part(v["text"].as_str().ok_or(Error::Invalid)?)),
                // Only opaque attachment references can leave the conversion area.
                // Legacy toolResult screenshots embedded inline base64 (`data` + `mimeType`)
                // without an attachment_objects row; never emit raw bytes.
                "image" => {
                    let mime = string(v, "mimeType")?;
                    if let Ok(attachment_ref) = string(v, "attachmentRef") {
                        Ok(Content::Media(core_wire::content::Media {
                            attachment_ref: attachment_ref.into(),
                            mime: mime.into(),
                        }))
                    } else if v["data"].as_str().is_some_and(|s| !s.is_empty()) {
                        Ok(part(""))
                    } else {
                        Err(Error::Invalid)
                    }
                }
                _ => Err(Error::Invalid),
            }
        })
        .collect()
}

fn projection(source: &Connection, runtime: &str) -> Result<Vec<Value>> {
    let has_entries:bool=source.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='projection_entries' AND type='table')",[],|r|r.get(0))?;
    let mut entries = Vec::new();
    if has_entries {
        let mut stmt = source.prepare(
            "SELECT seq,entry_id,json FROM projection_entries WHERE runtime_id=? ORDER BY seq",
        )?;
        let mut rows = stmt.query([runtime])?;
        while let Some(row) = rows.next()? {
            let (seq, id, json): (i64, String, String) = (row.get(0)?, row.get(1)?, row.get(2)?);
            let parsed = serde_json::from_str(&json).map_err(|_| Error::Invalid)?;
            if seq != entries.len() as i64 || string(&parsed, "id")? != id {
                return Err(Error::Integrity);
            }
            entries.push(parsed);
        }
    }
    if entries.is_empty() {
        let legacy: Option<String> = source
            .query_row(
                "SELECT entries FROM projections WHERE id=?",
                [runtime],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(json) = legacy {
            entries = serde_json::from_str(&json).map_err(|_| Error::Invalid)?
        }
    }
    Ok(entries)
}

// Ignore unreadable discarded entries. SQLite returns only aggregate counts,
// never a discarded payload. Use the same per-runtime fallback as projection().
fn discarded_counts(source: &Connection, runtime: &str) -> Result<(u64, u64)> {
    let has_rows:bool=source.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='projection_entries')",[],|r| r.get(0))?;
    let rows = if has_rows {
        "SELECT json AS item FROM projection_entries WHERE runtime_id=?1"
    } else {
        "SELECT NULL AS item WHERE 0"
    };
    let sql=format!("WITH parts AS ({rows}), records AS (
        SELECT item FROM parts UNION ALL
        SELECT j.value FROM projections p,json_each(CASE WHEN json_valid(p.entries) THEN p.entries ELSE '[]' END) j
        WHERE p.id=?1 AND j.type='object' AND NOT EXISTS(SELECT 1 FROM parts)
      ), valid AS (SELECT CASE WHEN json_valid(item) THEN item END AS data FROM records)
      SELECT count(*) FILTER (WHERE coalesce(json_extract(data,'$.details.checkpoint'),'')=''),
             count(*) FILTER (WHERE coalesce(json_extract(data,'$.details.checkpoint'),'')<>'')
        FROM valid WHERE json_extract(data,'$.type')='compaction'");
    Ok(source.query_row(&sql, [runtime], |r| Ok((r.get(0)?, r.get(1)?)))?)
}

mod legacy;
pub(crate) use legacy::GroupPrivacy;
use legacy::{SessionPrivacy, Sources};

/// Counts only. No message ID, task ID, body or database path is reported.
#[derive(Default, Debug, serde::Serialize)]
pub struct SessionReport {
    /// Active source sessions, including those with no matching destination.
    pub sessions_total: u64,
    pub skipped_sessions: u64,
    pub scrubbed_sessions: u64,
    pub group_withdrawal_rebuilds: u64,
    pub dropped_derivatives: u64,
    pub dropped_summaries: u64,
    pub dropped_handovers: u64,
    pub events: u64,
    pub placeholders: u64,
    pub rebuilt_cleanups: u64,
    pub group_placeholders: u64,
    pub removed_sessions: u64,
    pub uncertain_sessions: u64,
    pub unmatched_inputs: u64,
    pub unmatched_history: u64,
    pub linked_notices: u64,
    pub unmatched_notices: u64,
    pub unmatched_messages: u64,
    pub kept_preparations: u64,
    pub dropped_preparations: u64,
    pub kept_checkpoints: u64,
    pub dropped_checkpoints: u64,
}

#[derive(Default)]
struct Facts {
    privacy: SessionPrivacy,
    // original input id -> sequence, hash, delivery, body, originating task
    inputs: HashMap<String, (u64, String, String, String, String)>,
    calls: HashMap<(String, String), String>,
    forgotten: HashSet<String>,
}
struct Converted {
    events: Vec<SessionEvent>,
    tasks: HashMap<String, String>,
    pending: Vec<String>,
    counts: SessionReport,
    aliases: HashMap<String, String>,
}
fn notice_text(parts: &[Content]) -> Option<String> {
    parts
        .iter()
        .map(|p| match p {
            Content::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect()
}

fn convert(conv: &str, entries: Vec<Value>, facts: &Facts) -> Result<Converted> {
    let mut counts = SessionReport::default();
    let mut aliases = HashMap::new();
    let mut events = Vec::<SessionEvent>::new();
    let mut positions = HashMap::<String, usize>::new();
    let mut calls = HashMap::<String, String>::new();
    let mut tasks = HashMap::new();
    let mut task = None::<String>;
    let mut revoked = HashSet::new();
    let mut deleted = HashSet::new();
    // Explicit nex.history links take priority. Only one-to-one body
    // matches inside this conversation can acquire an inferred message ID.
    let mut ambiguous = HashSet::new();
    let mut reserved = HashSet::new();
    let mut seen = HashSet::new();
    for row in &entries {
        if row["type"] == "custom_message" && row["customType"] == "nex.history" {
            let data: Value =
                serde_json::from_str(string(row, "content")?).map_err(|_| Error::Invalid)?;
            if let Some(id) = string(&data, "ref")?.strip_prefix("message:") {
                reserved.insert(id.to_owned());
            }
        }
        if row["type"] == "message"
            && row["message"]["role"] == "user"
            && let Some(body) = notice_text(&blocks(&row["message"]["content"])?)
            && !seen.insert(body.clone())
        {
            ambiguous.insert(body);
        }
    }
    for (i, row) in entries.into_iter().enumerate() {
        let raw = string(&row, "id")?;
        if positions.contains_key(raw) {
            return Err(Error::Integrity);
        }
        let kind = string(&row, "type")?;
        if (i == 0) != (kind == "session") {
            return Err(Error::Integrity);
        }
        let parent = if i == 0 {
            None
        } else {
            let idx = match row["parentId"].as_str() {
                Some(id) => *positions.get(id).ok_or(Error::Integrity)?,
                None => 0,
            };
            let parent = events.get(idx).ok_or(Error::Integrity)?;
            task = tasks.get(&parent.event_id).cloned();
            Some(idx)
        };
        let seq = events.len() as u64;
        let mut source_ref = None;
        let mut event_id = raw.to_owned();
        let created_ms = (OffsetDateTime::parse(string(&row, "timestamp")?, &Rfc3339)
            .map_err(|_| Error::Invalid)?
            .unix_timestamp_nanos()
            / 1_000_000) as i64;
        let alias = |key: &str| {
            positions
                .get(key)
                .and_then(|i| events.get(*i))
                .ok_or(Error::Integrity)
        };
        let event = match kind {
            "session" => Event::SessionStart {
                model: String::new(),
            },
            "custom_message" if row["customType"] == "nex.input" => {
                let d = &row["details"];
                let input = string(d, "inputId")?;
                let (n, digest, mode, body, original) = if let Some(found) = facts.inputs.get(input)
                {
                    found
                } else {
                    // A lost intake row gives no authority to restore the
                    // engine's private copy. Keep the original position.
                    counts.unmatched_inputs += 1;
                    revoked.insert(input.to_owned());
                    positions.insert(raw.into(), events.len());
                    events.push(SessionEvent {
                        conversation_id: conv.into(),
                        seq,
                        event_id: input.into(),
                        parent_id: parent.map(|i| events[i].event_id.clone()),
                        schema_version: VERSION,
                        source_ref: None,
                        created_ms,
                        event: Event::Redaction {
                            event_ids: vec![input.into()],
                            reason: RedactionReason::Deleted,
                            privacy_epoch: 0,
                        },
                    });
                    continue;
                };
                task = Some(original.clone());
                event_id = input.to_string();
                aliases.insert(raw.to_owned(), event_id.clone());
                if !facts.privacy.matched_inputs.contains(input)
                    && !facts.privacy.message_tasks.contains(original)
                {
                    counts.unmatched_inputs += 1;
                    if facts.privacy.dirty {
                        revoked.insert(event_id.clone());
                    }
                }
                if facts.privacy.hidden_inputs.contains(input) {
                    revoked.insert(event_id.clone());
                    deleted.insert(event_id.clone());
                }
                if !facts.forgotten.contains(original)
                    && !revoked.contains(&event_id)
                    && (d["hash"] != *digest || d["seq"] != *n || row["content"] != *body)
                {
                    return Err(Error::Integrity);
                }
                Event::Input {
                    input_seq: *n,
                    request_hash: digest.clone(),
                    delivery: match mode.as_str() {
                        "start" => Delivery::Prompt,
                        "steer" => Delivery::Steer,
                        "supplement" => Delivery::Supplement,
                        _ => return Err(Error::Invalid),
                    },
                    content: vec![part(body)],
                }
            }
            "custom_message" if row["customType"] == "nex.history" => {
                let data: Value =
                    serde_json::from_str(string(&row, "content")?).map_err(|_| Error::Invalid)?;
                let reference = string(&data, "ref")?;
                source_ref = Some(reference.to_owned());
                match reference
                    .strip_prefix("message:")
                    .and_then(|id| facts.privacy.messages.get(id))
                {
                    Some(message) => {
                        task = message.task.clone();
                        if message.hidden {
                            revoked.insert(event_id.clone());
                            if message.deleted {
                                deleted.insert(event_id.clone());
                            }
                        }
                    }
                    None => {
                        counts.unmatched_history += 1;
                        task = None;
                        revoked.insert(event_id.clone());
                        deleted.insert(event_id.clone());
                    }
                }
                let role = match string(&data, "role")? {
                    "user" | "peer" => NoticeRole::User,
                    "assistant" => NoticeRole::Assistant,
                    "system" => NoticeRole::System,
                    _ => return Err(Error::Invalid),
                };
                Event::Notice {
                    role,
                    content: blocks(&data["content"])?,
                }
            }
            "message" => {
                let message = &row["message"];
                let role = string(message, "role")?;
                if role != "system"
                    && role != "user"
                    && !task
                        .as_ref()
                        .is_some_and(|t| facts.privacy.message_tasks.contains(t))
                {
                    counts.unmatched_messages += 1;
                    if facts.privacy.dirty
                        || parent.is_some_and(|i| revoked.contains(&events[i].event_id))
                    {
                        revoked.insert(event_id.clone());
                        deleted.insert(event_id.clone());
                    }
                }
                match role {
                    "assistant" => {
                        let mut content = Vec::new();
                        for item in message["content"].as_array().ok_or(Error::Invalid)? {
                            match string(item, "type")? {
                                "text" => {
                                    content.push(part(item["text"].as_str().ok_or(Error::Invalid)?))
                                }
                                "toolCall" => {
                                    let provider = string(item, "id")?;
                                    let call_id = facts
                                        .calls
                                        .get(&(raw.to_owned(), provider.to_owned()))
                                        .cloned()
                                        .unwrap_or_else(|| {
                                            hash(&json!([conv, raw, provider]).to_string())
                                        });
                                    if calls.insert(provider.to_owned(), call_id.clone()).is_some()
                                    {
                                        return Err(Error::Integrity);
                                    }
                                    content.push(Content::ToolRequest(ToolCall {
                                        call_id,
                                        provider_id: provider.into(),
                                        name: string(item, "name")?.into(),
                                        arguments: item["arguments"]
                                            .as_object()
                                            .cloned()
                                            .ok_or(Error::Invalid)?,
                                    }));
                                }
                                "thinking" | "redactedThinking" => (),
                                _ => return Err(Error::Invalid),
                            }
                        }
                        Event::Assistant { content }
                    }
                    "toolResult" => {
                        let call_id = calls
                            .remove(string(message, "toolCallId")?)
                            .ok_or(Error::Integrity)?;
                        let mut body = String::new();
                        let mut media = Vec::new();
                        for block in blocks(&message["content"])? {
                            match block {
                                Content::Text { text } => body.push_str(&text),
                                Content::Media(m) => media.push(m),
                                _ => return Err(Error::Invalid),
                            }
                        }
                        let result = serde_json::from_str(&body).unwrap_or(Value::String(body));
                        Event::ToolResult(ToolResult {
                            call_id,
                            result,
                            media,
                            outcome: if message["isError"] == true {
                                ToolOutcome::Failed
                            } else {
                                ToolOutcome::Succeeded
                            },
                        })
                    }
                    "user" => {
                        let content = blocks(&message["content"])?;
                        let linked = notice_text(&content)
                            .filter(|body| !ambiguous.contains(body))
                            .and_then(|body| facts.privacy.notices.get(&body)?.clone())
                            .filter(|id| !reserved.contains(id));
                        if let Some(id) = linked {
                            let matched =
                                facts.privacy.messages.get(&id).ok_or(Error::Integrity)?;
                            counts.linked_notices += 1;
                            task = matched.task.clone();
                            source_ref = Some(format!("message:{id}"));
                            if matched.hidden {
                                revoked.insert(event_id.clone());
                                if matched.deleted {
                                    deleted.insert(event_id.clone());
                                }
                            }
                        } else {
                            // An ordinary user entry is not proof of its parent's
                            // task. Leave the uncertain origin eligible for erasure.
                            task = None;
                            counts.unmatched_notices += 1;
                            counts.unmatched_messages += 1;
                            if facts.privacy.dirty
                                || parent.is_some_and(|i| revoked.contains(&events[i].event_id))
                            {
                                revoked.insert(event_id.clone());
                                deleted.insert(event_id.clone());
                            }
                        }
                        Event::Notice {
                            role: NoticeRole::User,
                            content,
                        }
                    }
                    // Runtime injects current system credentials and policies per invocation.
                    "system" => {
                        positions.insert(raw.into(), parent.ok_or(Error::Integrity)?);
                        continue;
                    }
                    _ => return Err(Error::Invalid),
                }
            }
            "compaction"
                if row["details"]["checkpoint"]
                    .as_str()
                    .is_none_or(str::is_empty) =>
            {
                // A plain Pi compaction (including stock-history) carries
                // only a kept tail. It is not an episode boundary.
                let keep = alias(string(&row, "firstKeptEntryId")?)?;
                let source = |key: &str| {
                    row["details"][key]
                        .as_str()
                        .map(|id| alias(id).map(|item| item.seq))
                        .transpose()
                };
                let from = source("sourceFirst")?.unwrap_or(0);
                let end = source("sourceLast")?.unwrap_or_else(|| {
                    keep.parent_id
                        .as_ref()
                        .and_then(|id| events.iter().rev().find(|e| &e.event_id == id))
                        .map_or(0, |e| e.seq)
                });
                Event::Summary {
                    history_through: 0,
                    from,
                    through: end,
                    content: vec![part(string(&row, "summary")?)],
                }
            }
            "compaction" => {
                let details = &row["details"];
                let keep = alias(string(&row, "firstKeptEntryId")?)?;
                let first = alias(string(details, "sourceFirst")?)?;
                let last = alias(string(details, "sourceLast")?)?;
                Event::Handover {
                    history_through: 0,
                    source_first_id: first.event_id.clone(),
                    source_first_ms: first.created_ms,
                    source_last_id: last.event_id.clone(),
                    source_last_ms: last.created_ms,
                    from: first.seq,
                    through: last.seq,
                    summary: string(&row, "summary")?.into(),
                    segments: Vec::new(),
                    checkpoint: string(details, "checkpoint")?.into(),
                    episode: details["episode"].as_str().map(String::from),
                    keep_from: keep.event_id.clone(),
                }
            }
            "context_edit" => {
                let target = alias(string(&row, "targetId")?)?.event_id.clone();
                if row["replacement"].is_null() {
                    deleted.insert(target.clone());
                    revoked.insert(target);
                    positions.insert(raw.into(), parent.ok_or(Error::Integrity)?);
                    continue;
                } else {
                    Event::Excerpt {
                        history_through: 0,
                        target_id: target,
                        content: blocks(&row["replacement"]["content"])?,
                    }
                }
            }
            "custom" if row["customType"] == "nex.settled" => {
                positions.insert(raw.into(), parent.ok_or(Error::Integrity)?);
                continue;
            }
            "model_change" | "thinking_level_change" | "session_info" | "label" => {
                positions.insert(raw.into(), parent.ok_or(Error::Integrity)?);
                continue;
            }
            _ => return Err(Error::Invalid),
        };
        if let Some(t) = &task {
            tasks.insert(event_id.clone(), t.clone());
            if facts.forgotten.contains(t)
                && !matches!(event, Event::Handover { .. } | Event::Summary { .. })
            {
                revoked.insert(event_id.clone());
            }
        }
        positions.insert(raw.into(), events.len());
        let record = SessionEvent {
            conversation_id: conv.into(),
            schema_version: VERSION,
            seq,
            event_id,
            parent_id: parent.map(|i| events[i].event_id.clone()),
            event,
            source_ref,
            created_ms,
        };
        record.check(seq).map_err(|_| Error::Integrity)?;
        events.push(record);
    }
    // W=0 for all legacy derivatives. Scrub invalid bodies *before*
    // persistence as well as applying the same rule in Snapshot::project.
    // A tombstone is a withdrawal at its original position, never a new
    // trailing event. Preserve unrelated branches.
    if events
        .first()
        .is_some_and(|root| revoked.contains(&root.event_id))
    {
        return Err(Error::Integrity);
    }
    let mut erased_calls = HashSet::new();
    for r in &events {
        if revoked.contains(&r.event_id) {
            erased_calls.extend(r.event.calls().map(|c| c.call_id.clone()));
            if let Event::ToolResult(result) = &r.event {
                erased_calls.insert(result.call_id.clone());
            }
        }
    }
    let mut affected = HashSet::new();
    let mut partial = HashSet::new();
    for r in &mut events {
        let inherited = r.parent_id.as_ref().is_some_and(|p| affected.contains(p));
        let strip = match &mut r.event {
            Event::ToolResult(result) => erased_calls.contains(&result.call_id),
            Event::Assistant { content } => {
                let count = content.len();
                content.retain(|part|!matches!(part,Content::ToolRequest(c) if erased_calls.contains(&c.call_id)));
                if count != content.len() {
                    partial.insert(r.event_id.clone());
                }
                count != 0 && content.is_empty()
            }
            Event::Summary { .. } | Event::Handover { .. } => inherited,
            Event::Excerpt { target_id, .. } => {
                revoked.contains(target_id) || partial.contains(target_id)
            }
            _ => false,
        };
        if inherited || strip || revoked.contains(&r.event_id) || partial.contains(&r.event_id) {
            affected.insert(r.event_id.clone());
        }
        if strip || revoked.contains(&r.event_id) {
            match r.event {
                Event::Summary { .. } => counts.dropped_summaries += 1,
                Event::Handover { .. } => counts.dropped_handovers += 1,
                _ => {}
            }
            revoked.insert(r.event_id.clone());
            r.event = Event::Redaction {
                event_ids: vec![r.event_id.clone()],
                reason: if strip || deleted.contains(&r.event_id) {
                    RedactionReason::Deleted
                } else {
                    RedactionReason::Forgotten
                },
                privacy_epoch: 0,
            };
            r.source_ref = None;
        }
    }
    let pending = calls
        .into_values()
        .filter(|id| !erased_calls.contains(id))
        .collect();
    Ok(Converted {
        events,
        tasks,
        pending,
        counts,
        aliases,
    })
}

fn json_of(value: &impl serde::Serialize) -> Result<Value> {
    serde_json::to_value(value).map_err(|_| Error::Invalid)
}

/// Reuse the verified source snapshots. Read one runtime at a time.
pub(crate) async fn import_sessions(
    conn: &mut PgConnection,
    wid: Uuid,
    batch: Uuid,
    core: &mut Connection,
    source: &mut Connection,
) -> Result<SessionReport> {
    let sessions_total: u64 = core.query_row(
        "SELECT count(*) FROM runtime_sessions WHERE status='active'",
        [],
        |r| r.get(0),
    )?;
    let mut legacy = Sources::read(core)?;
    let mut report = SessionReport {
        sessions_total,
        skipped_sessions: sessions_total,
        ..Default::default()
    };
    let mut position = None::<i64>;
    loop {
        let mut tx = conn.begin().await?;
        sqlx::query(
            "SELECT set_config('app.wid',$1,true),set_config('transaction_timeout','300s',true)",
        )
        .bind(wid.to_string())
        .execute(&mut *tx)
        .await?;
        sqlx::query("SELECT control.bind_batch($1)")
            .bind(batch)
            .execute(&mut *tx)
            .await?;
        let next: Option<(String, String, i64, bool, bool)> = sqlx::query_as(
            "SELECT r.id,r.conversation_id,r.legacy_seq,
               c.status='deleted' OR b.status='deleted' OR EXISTS(
                  SELECT FROM app.agent_topic_children ch JOIN app.conversations root ON root.id=ch.root_conversation_id
                  WHERE ch.conversation_id=c.id AND root.status='deleted'),
               EXISTS(SELECT FROM app.agent_topics WHERE conversation_id=c.id)
               OR EXISTS(SELECT FROM app.assistant_conversations WHERE conversation_id=c.id AND bot_id=b.id)
               OR EXISTS(SELECT FROM app.message WHERE conversation_id=c.id AND bot_id=b.id)
               OR EXISTS(SELECT FROM app.tasks t JOIN app.agent_task_links l ON t.id=l.task_id WHERE t.conversation_id=c.id)
             FROM app.runtime_sessions r JOIN app.conversations c ON c.id=r.conversation_id AND c.bot_id=r.bot_id
             JOIN app.bots b ON b.id=r.bot_id WHERE r.status='active'
             AND ($1::bigint IS NULL OR r.legacy_seq>$1) ORDER BY r.legacy_seq LIMIT 1",
        )
        .bind(position)
        .fetch_optional(&mut *tx)
        .await?;
        let Some((runtime, conv, seq, removed, private)) = next else {
            // The import may copy group rows before their tasks. Preserve
            // dissolved groups and derived sessions even in that order.
            legacy.groups.remember(&mut tx).await?;
            // Keep the verified copy intact on resume. Imported tombstones
            // fence their taskless copies before the first runtime read.
            sqlx::query("INSERT INTO app.chat_transcript_erase SELECT * FROM app.chat_transcript_stale ON CONFLICT DO NOTHING")
                .execute(&mut *tx).await?;
            // Rebuild mappings are not generic copies. Check explicitly
            // for leftover rows on replay before allowing the batch to seal.
            let (events,preparations,checkpoints,proofs):(i64,i64,i64,i64)=sqlx::query_as(
                "SELECT (SELECT count(*) FROM app.session_event),
                        (SELECT count(*) FROM app.conversation_handovers),
                        (SELECT count(*) FROM app.context_checkpoints),
                        (SELECT count(*) FROM app.runtime_handover_proof p JOIN app.session_checkpoint c USING(wid,conversation_id)
                           WHERE p.history_through=0 AND p.privacy_epoch=c.privacy_epoch AND p.branch_head=c.branch_head)")
                .fetch_one(&mut *tx).await?;
            if (
                events as u64,
                preparations as u64,
                checkpoints as u64,
                proofs as u64,
            ) != (
                report.events,
                report.kept_preparations,
                report.kept_checkpoints,
                report.kept_preparations,
            ) {
                return Err(Error::Integrity);
            }
            tx.commit().await?;
            break;
        };
        position = Some(seq);
        report.skipped_sessions = report
            .skipped_sessions
            .checked_sub(1)
            .ok_or(Error::Integrity)?;
        let cleanup = legacy.cleanup.contains(&runtime);
        let scope = legacy.groups.scope(&conv, private, cleanup, removed);
        report.rebuilt_cleanups += u64::from(cleanup);
        report.removed_sessions += u64::from(scope.removed);
        report.uncertain_sessions += u64::from(scope.uncertain);
        if scope.withdrawals && !scope.removed && !scope.uncertain {
            report.group_withdrawal_rebuilds += 1;
            legacy::restart_group(&mut tx, &conv).await?;
        }
        // Cleanup queues omit delegated work and may already be drained.
        // A nonempty projection cannot prove that it postdates every deletion.
        let discard = scope.removed || scope.uncertain || cleanup || scope.withdrawals;
        let entries = if discard {
            let (summaries, handovers) = discarded_counts(source, &runtime)?;
            report.dropped_summaries += summaries;
            report.dropped_handovers += handovers;
            vec![]
        } else {
            projection(source, &runtime)?
        };
        let mut facts = Facts::default();
        if !entries.is_empty() {
            let input_ids: Vec<_> = entries
                .iter()
                .filter(|e| e["type"] == "custom_message" && e["customType"] == "nex.input")
                .map(|e| string(&e["details"], "inputId"))
                .collect::<Result<_>>()?;
            legacy
                .populate(&mut tx, &conv, &mut facts, &entries, &input_ids)
                .await?;
            let inputs:Vec<(String,i64,String,String,String,String,bool)>=sqlx::query_as(
           "SELECT i.id,i.input_seq,i.request_hash,i.input_kind,coalesce(i.content_json::jsonb->>'text',''),i.task_id,
             (i.discarded_reason='privacy' IS TRUE OR EXISTS(SELECT FROM app.memory_forgotten_tasks f WHERE f.task_id=i.task_id)
              OR EXISTS(SELECT FROM app.message m WHERE m.task_id=i.task_id AND (m.content IN ('[已遗忘]','[已替换]') OR m.deleted_ms IS NOT NULL)))
           FROM app.conversation_inputs i WHERE i.conversation_id=$1 AND i.id=ANY($2)").bind(&conv).bind(&input_ids).fetch_all(&mut *tx).await?;
            for (input, n, digest, mode, body, task, hidden) in inputs {
                if hidden
                    || legacy.forgotten.contains(&task)
                    || facts.privacy.hidden_inputs.contains(&input)
                {
                    facts.forgotten.insert(task.clone());
                    facts.privacy.dirty = true;
                }
                facts.inputs.insert(
                    input,
                    (
                        n.try_into().map_err(|_| Error::Integrity)?,
                        digest,
                        mode,
                        body,
                        task,
                    ),
                );
            }
            for (entry,provider,id) in sqlx::query_as::<_,(String,String,String)>(
            "SELECT assistant_entry_id,provider_tool_call_id,id FROM app.tool_calls WHERE runtime_session_id=$1")
            .bind(&runtime).fetch_all(&mut *tx).await?{facts.calls.insert((entry,provider),id);}
        }
        let mut converted = convert(&conv, entries, &facts)?;
        report.dropped_summaries += converted.counts.dropped_summaries;
        report.dropped_handovers += converted.counts.dropped_handovers;
        report.unmatched_inputs += converted.counts.unmatched_inputs;
        report.unmatched_history += converted.counts.unmatched_history;
        report.linked_notices += converted.counts.linked_notices;
        report.unmatched_notices += converted.counts.unmatched_notices;
        report.unmatched_messages += converted.counts.unmatched_messages;
        // A root-only or metadata-only projection contains no usable IDs
        // for an old preparation. Rebuild private history only from messages.
        let empty = converted.events.len() <= 1;
        if empty {
            converted.events.clear();
            report.group_placeholders += u64::from(scope.group && !scope.uncertain);
            let mut head = None;
            let mut push =
                |event_id: String, event, source_ref, created_ms, task: Option<String>| {
                    if let Some(task) = task {
                        converted.tasks.insert(event_id.clone(), task);
                    }
                    converted.events.push(SessionEvent {
                        conversation_id: conv.clone(),
                        schema_version: VERSION,
                        seq: converted.events.len() as u64,
                        parent_id: head.replace(event_id.clone()),
                        event_id,
                        event,
                        source_ref,
                        created_ms,
                    });
                };
            push(
                format!("root:{runtime}"),
                Event::SessionStart {
                    model: String::new(),
                },
                None,
                0,
                None,
            );
            if !scope.group && !scope.removed {
                let messages: Vec<(String, String, String, i64, Option<String>)> =
                sqlx::query_as("SELECT m.id,m.role,m.content,m.created_at,m.task_id FROM app.chat_visible m
                  JOIN app.conversations c ON c.id=m.conversation_id AND m.bot_id=c.bot_id
                  WHERE m.conversation_id=$1 AND m.content NOT IN ('[已遗忘]','[已替换]')
                  AND NOT EXISTS(SELECT FROM app.tasks a WHERE a.id=m.task_id AND a.ended_at IS NULL)
                  AND NOT EXISTS(SELECT FROM app.message sibling WHERE sibling.task_id=m.task_id
                      AND (sibling.deleted_ms IS NOT NULL OR sibling.content IN ('[已遗忘]','[已替换]')))
                  ORDER BY m.seq")
                    .bind(&conv)
                    .fetch_all(&mut *tx)
                    .await?;
                for (id, role, body, ms, task) in messages {
                    if task.as_ref().is_some_and(|t| legacy.forgotten.contains(t)) {
                        continue;
                    }
                    let role = match role.as_str() {
                        "user" | "peer" => NoticeRole::User,
                        "assistant" => NoticeRole::Assistant,
                        "system" | "tool" => NoticeRole::System,
                        _ => return Err(Error::Invalid),
                    };
                    push(
                        id.clone(),
                        Event::Notice {
                            role,
                            content: vec![part(&body)],
                        },
                        Some(format!("message:{id}")),
                        ms,
                        task,
                    );
                }
            }
        }
        let events = &converted.events;
        let placeholders = events
            .iter()
            .filter(|e| matches!(e.event, Event::Redaction { .. }))
            .count() as u64;
        report.placeholders += placeholders;
        report.scrubbed_sessions += u64::from(discard || placeholders != 0);
        if !empty && !scope.withdrawals && placeholders == 0 && !facts.privacy.dirty {
            legacy
                .restore(&mut tx, &conv, &converted.aliases, &mut report)
                .await?;
        }
        let head = events.last().ok_or(Error::Integrity)?;
        let mut records = Vec::new();
        for event in events {
            let mut v = json_of(event)?;
            v["work_tokens"] = json!(
                core_domain::domains::runtime::event_cost(&event.event)
                    .map_err(|_| Error::Invalid)?
            );
            v["task"] = json!(converted.tasks.get(&event.event_id));
            records.push(v);
            if records.len() >= 256 || event.event_id == head.event_id {
                sqlx::query(
                   "WITH data AS (SELECT * FROM jsonb_to_recordset($1::jsonb) AS x(conversation_id text,seq bigint,event_id text,parent_id text,schema_version integer,
                     kind text,payload jsonb,source_ref text,created_ms bigint,work_tokens bigint,task text)),
                   saved AS (INSERT INTO app.session_event(wid,conversation_id,seq,event_id,parent_id,schema_version,kind,payload,source_ref,created_ms,work_tokens)
                   SELECT app.current_wid(),conversation_id,seq,event_id,parent_id,schema_version,kind,payload,source_ref,created_ms,work_tokens FROM data ORDER BY seq
                   ON CONFLICT(wid,conversation_id,seq) DO NOTHING RETURNING event_id),
                   unowned AS (INSERT INTO app.chat_unowned
                     SELECT app.current_wid(),conversation_id,event_id FROM data JOIN saved USING(event_id)
                     WHERE task IS NULL AND (kind IN ('assistant','tool_request','tool_result')
                       OR (kind='notice' AND (source_ref IS NULL OR source_ref NOT LIKE 'message:%'))))
                   INSERT INTO app.chat_provenance SELECT app.current_wid(),conversation_id,event_id,task FROM data JOIN saved USING(event_id) WHERE task IS NOT NULL")
                    .bind(json!(&records)).execute(&mut *tx).await?;

                let actual:Vec<(Value,)>=sqlx::query_as("SELECT to_jsonb(e)-'wid'-'metadata' FROM app.session_event e WHERE conversation_id=$1 AND seq BETWEEN $2 AND $3 ORDER BY seq")
                   .bind(&conv).bind(records[0]["seq"].as_i64()).bind(event.seq as i64).fetch_all(&mut *tx).await?;
                if actual.len() != records.len() {
                    return Err(Error::Integrity);
                }
                for ((actual,), mut expected) in actual.into_iter().zip(records.drain(..)) {
                    expected
                        .as_object_mut()
                        .ok_or(Error::Invalid)?
                        .remove("task");
                    if expected != actual {
                        return Err(Error::Integrity);
                    }
                }
            }
        }
        sqlx::query("INSERT INTO app.session_branch VALUES(app.current_wid(),$1,'main',$2,$3) ON CONFLICT DO NOTHING")
           .bind(&conv).bind(&events[0].event_id).bind(&head.event_id).execute(&mut *tx).await?;
        report.events += events.len() as u64;
        super::super::runtime::index_session(&mut tx, converted.events, converted.pending).await?;
        tx.commit().await?;
    }
    report.dropped_derivatives = report.dropped_summaries + report.dropped_handovers;
    legacy.finish(&mut report)?;
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn projection_zeroes_legacy_compactions_and_rejects_gaps() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch("CREATE TABLE projections(id TEXT PRIMARY KEY,entries TEXT);CREATE TABLE projection_entries(runtime_id TEXT,seq INTEGER,entry_id TEXT,json TEXT,PRIMARY KEY(runtime_id,seq));").unwrap();
        let mut entries = vec![
            json!({"id":"s","type":"session"}),
            json!({"id":"u","type":"custom_message","parentId":null,"customType":"nex.input","content":"原文","details":{"inputId":"i","seq":1,"hash":"h"}}),
            json!({"id":"a","type":"message","parentId":"u","message":{"role":"assistant","content":[{"type":"text","text":"答复"}]}}),
            json!({"id":"h1","type":"compaction","parentId":"a","summary":"摘要一","firstKeptEntryId":"a","details":{"checkpoint":"cp","sourceFirst":"u","sourceLast":"a"}}),
            json!({"id":"b","type":"message","parentId":"h1","message":{"role":"assistant","content":[{"type":"text","text":"保留"}]}}),
            json!({"id":"h2","type":"compaction","parentId":"b","summary":"摘要二","firstKeptEntryId":"b","details":{"checkpoint":"cp2","sourceFirst":"b","sourceLast":"b"}}),
        ];
        for e in &mut entries {
            e["timestamp"] = json!("2025-01-01T00:00:00.000Z");
        }
        let mut facts = Facts::default();
        facts.inputs.insert(
            "i".into(),
            (1, "h".into(), "start".into(), "原文".into(), "t".into()),
        );
        db.execute(
            "INSERT INTO projections VALUES('r',?)",
            [json!(&entries).to_string()],
        )
        .unwrap();
        for by_row in [false, true] {
            if by_row {
                for (seq, e) in entries.iter().enumerate() {
                    db.execute(
                        "INSERT INTO projection_entries VALUES('r',?,?,?)",
                        rusqlite::params![seq, e["id"].as_str().unwrap(), e.to_string()],
                    )
                    .unwrap();
                }
            }
            let result = convert("conv", projection(&db, "r").unwrap(), &facts).unwrap();
            assert_eq!(result.aliases["u"], "i");
            let events = result.events;
            assert!(
                matches!(&events[1].event,Event::Input{content,..} if content==&[part("原文")])
            );
            assert!(
                matches!(&events[3].event,Event::Handover{source_first_id,..} if source_first_id=="i")
            );
            assert!(matches!(
                events[5].event,
                Event::Handover {
                    history_through: 0,
                    ..
                }
            ));
            assert!(matches!(
                events[3].event,
                Event::Handover {
                    history_through: 0,
                    ..
                }
            ));
            assert!(
                matches!(&events[5].event,Event::Handover{keep_from,summary,..} if keep_from=="b"&&summary=="摘要二")
            );
            assert!(
                matches!(&events[4].event,Event::Assistant{content} if content==&[part("保留")])
            );
        }
        let mut mixed = entries.clone();
        mixed[3]["details"] = json!({"sourceFirst":"u","sourceLast":"u","origin":"stock-history"});
        let old = convert("conv", mixed, &facts).unwrap();
        assert!(matches!(
            old.events[3].event,
            Event::Summary {
                from: 1,
                through: 1,
                history_through: 0,
                ..
            }
        ));
        assert!(matches!(
            old.events[5].event,
            Event::Handover {
                history_through: 0,
                ..
            }
        ));
        let missing = convert("conv", entries.clone(), &Facts::default()).unwrap();
        assert_eq!(missing.counts.unmatched_inputs, 1);
        assert!(matches!(missing.events[1].event, Event::Redaction { .. }));
        assert!(matches!(missing.events[5].event, Event::Redaction { .. }));
        assert!(
            !json_of(&missing.events)
                .unwrap()
                .to_string()
                .contains("原文")
        );
        facts.forgotten.insert("t".into());
        let erased = convert("conv", projection(&db, "r").unwrap(), &facts).unwrap();
        assert_eq!(erased.events.len(), entries.len());
        assert!(matches!(erased.events[1].event, Event::Redaction { .. }));
        for idx in [3, 5] {
            assert!(matches!(erased.events[idx].event, Event::Redaction { .. }));
        }
        assert!(
            !json_of(&erased.events)
                .unwrap()
                .to_string()
                .contains("原文")
        );
        db.execute("DELETE FROM projection_entries WHERE seq=2", [])
            .unwrap();
        assert_eq!(projection(&db, "r"), Err(Error::Integrity));
    }
}
