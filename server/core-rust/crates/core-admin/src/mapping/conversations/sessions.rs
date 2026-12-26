//! Private, offline conversion step between Plan::run(seal=false) and sealing.
//! The two runtime.db tables are source formats, never live PostgreSQL state.
use crate::import::{Disposition, Error, Mapping, Result};
use core_domain::{legacy_digest::hash, session::v1::*};
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use serde_json::{Value, json};
use sqlx::PgPool;
use std::{
    collections::{HashMap, HashSet},
    path::Path,
};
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
                "image" => Ok(Content::Media(core_wire::content::Media {
                    attachment_ref: string(v, "attachmentRef")?.into(),
                    mime: string(v, "mimeType")?.into(),
                })),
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

#[derive(Default)]
struct Facts {
    // original input id -> sequence, hash, delivery, body, originating task
    inputs: HashMap<String, (u64, String, String, String, String)>,
    calls: HashMap<(String, String), String>,
    forgotten: HashSet<String>,
}
struct Converted {
    events: Vec<SessionEvent>,
    tasks: HashMap<String, String>,
    pending: Vec<String>,
}
fn convert(conv: &str, entries: Vec<Value>, facts: &Facts) -> Result<Converted> {
    let mut events = Vec::<SessionEvent>::new();
    let mut positions = HashMap::<String, usize>::new();
    let mut calls = HashMap::<String, String>::new();
    let mut tasks = HashMap::new();
    let mut task = None::<String>;
    let mut revoked = HashSet::new();
    let mut deleted = HashSet::new();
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
                let (n, digest, mode, body, original) =
                    facts.inputs.get(input).ok_or(Error::Integrity)?;
                task = Some(original.clone());
                event_id = input.to_string();
                if !facts.forgotten.contains(original)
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
                source_ref = Some(string(&data, "ref")?.to_string());
                let role = match string(&data, "role")? {
                    "user" => NoticeRole::User,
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
                match string(message, "role")? {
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
                    "user" => Event::Notice {
                        role: NoticeRole::User,
                        content: blocks(&message["content"])?,
                    },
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
    // Legacy compactions have already passed the source's privacy edits.
    // Stamp every derived record with the imported snapshot's *final* seq.
    let through = events.last().map_or(0, |e| e.seq);
    let mut erased_calls = HashSet::new();
    for r in &events {
        if revoked.contains(&r.event_id) {
            erased_calls.extend(r.event.calls().map(|c| c.call_id.clone()));
            if let Event::ToolResult(result) = &r.event {
                erased_calls.insert(result.call_id.clone());
            }
        }
    }
    for r in &mut events {
        r.event.stamp(through);
        let strip = match &mut r.event {
            Event::ToolResult(result) => erased_calls.contains(&result.call_id),
            Event::Assistant { content } => {
                let count = content.len();
                content.retain(|part|!matches!(part,Content::ToolRequest(c) if erased_calls.contains(&c.call_id)));
                count != 0 && content.is_empty()
            }
            Event::Excerpt { target_id, .. } => revoked.contains(target_id),
            _ => false,
        };
        if strip || revoked.contains(&r.event_id) {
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
    })
}

fn json_of(value: &impl serde::Serialize) -> Result<Value> {
    serde_json::to_value(value).map_err(|_| Error::Invalid)
}

/// Called after importing D07 and D08 rows, before sealing the same batch.
/// The frozen runtime.db must already be included in that batch's fingerprint.
/// Read one runtime at a time. Divergent reruns fail instead of overwriting.
pub async fn import_sessions(
    pool: &PgPool,
    wid: Uuid,
    batch: Uuid,
    runtime_db: &Path,
) -> Result<u64> {
    let meta = std::fs::symlink_metadata(runtime_db)?;
    if !meta.is_file() || meta.is_symlink() {
        return Err(Error::Source);
    }
    for suffix in ["-wal", "-journal"] {
        let mut path = runtime_db.as_os_str().to_os_string();
        path.push(suffix);
        if Path::new(&path).try_exists()? {
            return Err(Error::Source);
        }
    }
    let source = Connection::open_with_flags(runtime_db, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    source.execute_batch("PRAGMA query_only=ON;PRAGMA trusted_schema=OFF;BEGIN")?;
    let mut position = None::<i64>;
    let mut total = 0;
    loop {
        let mut tx = pool.begin().await?;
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
        let next: Option<(String, String, i64)> = sqlx::query_as(
            "SELECT id,conversation_id,legacy_seq FROM app.runtime_sessions WHERE status='active'
            AND ($1::bigint IS NULL OR legacy_seq>$1) ORDER BY legacy_seq LIMIT 1",
        )
        .bind(position)
        .fetch_optional(&mut *tx)
        .await?;
        let Some((runtime, conv, seq)) = next else {
            break;
        };
        position = Some(seq);
        let mut facts = Facts::default();
        let inputs:Vec<(String,i64,String,String,String,String,bool)>=sqlx::query_as(
           "SELECT i.id,i.input_seq,i.request_hash,i.input_kind,coalesce(i.content_json::jsonb->>'text',''),i.task_id,
             (i.discarded_reason='privacy' IS TRUE OR EXISTS(SELECT FROM app.memory_forgotten_tasks f WHERE f.task_id=i.task_id)
              OR EXISTS(SELECT FROM app.message m WHERE m.task_id=i.task_id AND (m.content IN ('[已遗忘]','[已替换]') OR m.deleted_ms IS NOT NULL)))
           FROM app.conversation_inputs i WHERE i.conversation_id=$1").bind(&conv).fetch_all(&mut *tx).await?;
        for (input, n, digest, mode, body, task, hidden) in inputs {
            if hidden {
                facts.forgotten.insert(task.clone());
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
        let entries = projection(&source, &runtime)?;
        let mut converted = convert(&conv, entries, &facts)?;
        if converted.events.is_empty() {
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
            let transcripts:Vec<(String,String,String,i64,Option<String>)>=sqlx::query_as(
                "SELECT t.id,t.role,t.content,t.created_at,t.task_id FROM app.transcript t WHERE conversation_id=$1
                 AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks f WHERE f.task_id=t.task_id)
                 AND NOT EXISTS(SELECT FROM app.tasks a WHERE a.id=t.task_id AND a.ended_at IS NULL)
                 AND t.content NOT IN ('[已遗忘]','[已替换]') ORDER BY created_at,legacy_seq")
                .bind(&conv).fetch_all(&mut *tx).await?;
            for (id, role, body, ms, task) in transcripts {
                if task.as_ref().is_some_and(|t| facts.forgotten.contains(t)) {
                    continue;
                }
                let role = match role.as_str() {
                    "user" => NoticeRole::User,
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
                    Some(format!("transcript:{id}")),
                    ms,
                    task,
                );
            }
        }
        let events = &converted.events;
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
                   ON CONFLICT(wid,conversation_id,seq) DO NOTHING RETURNING event_id)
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
        total += events.len() as u64;
        super::super::runtime::index_session(&mut tx, converted.events, converted.pending).await?;
        tx.commit().await?;
    }
    Ok(total)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn projection_stamps_legacy_compactions_and_rejects_gaps() {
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
                    history_through: 5,
                    ..
                }
            ));
            assert!(matches!(
                events[3].event,
                Event::Handover {
                    history_through: 5,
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
                history_through: 5,
                ..
            }
        ));
        assert!(matches!(
            old.events[5].event,
            Event::Handover {
                history_through: 5,
                ..
            }
        ));
        facts.forgotten.insert("t".into());
        let erased = convert("conv", projection(&db, "r").unwrap(), &facts).unwrap();
        assert_eq!(erased.events.len(), entries.len());
        assert!(matches!(erased.events[1].event, Event::Redaction { .. }));
        assert!(matches!(
            erased.events[3].event,
            Event::Handover {
                history_through: 5,
                ..
            }
        ));
        assert!(matches!(
            erased.events[5].event,
            Event::Handover {
                history_through: 5,
                ..
            }
        ));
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
