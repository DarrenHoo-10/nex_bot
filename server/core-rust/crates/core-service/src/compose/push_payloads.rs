//! Authoritative APNs alert and Live Activity payload reader for D03.
//!
//! Mirrors legacy `push.ts`, `bot-notifications.ts`, `live-activity.ts`, and
//! `notification-preview.ts`: every queued `PushRef` is re-verified against the
//! current database state and redacted with the workspace vault before render.
use super::push::Payloads;
use crate::domains::sync_push::apns::{self, Alert, Sounds, Target};
use core_domain::{
    CoreError, Result,
    access::WorkspaceContext,
    domains::{
        approvals, bots,
        sync_push::{Payload, Pending, now_ms},
        vault::{Masks, VaultKey},
    },
    legacy_crypto::WorkspaceCipher,
    ports::Call,
};
use core_store::{
    Store,
    postgres::{PgRead, PgStore, db_error},
};
use core_wire::domains::sync_push::{Channel, PushRef};
use regress::Regex;
use serde_json::{Value, json};
use sqlx::Row;
use std::collections::HashSet;
use std::sync::LazyLock;

const DONE_REPORT_MAX_AGE_MS: i64 = 30 * 60 * 1000;
const ALERT_REPORT_MAX_AGE_MS: i64 = 24 * 60 * 60 * 1000;
const CLI_GRACE_MS: i64 = 20_000;

pub(super) struct Authoritative {
    store: PgStore,
    cipher: WorkspaceCipher,
    vault: VaultKey,
}

impl Authoritative {
    pub(super) fn new(store: PgStore, cipher: WorkspaceCipher, vault: VaultKey) -> Self {
        Self {
            store,
            cipher,
            vault,
        }
    }
}

impl Payloads for Authoritative {
    fn current<'a>(
        &'a self,
        job: &'a WorkspaceContext,
        event: &'a PushRef,
        session: &'a str,
        sounds: &'a Sounds,
        call: &'a Call,
    ) -> Pending<'a, Option<Payload>> {
        Box::pin(async move {
            call.check()?;
            let mut tx = self.store.read(job).await?;
            let at = now_ms();
            let masks = tx.vault_masks(&self.vault).await?;
            match event.channel {
                Channel::Activity => self.activity(&mut tx, &masks, event, session, at).await,
                Channel::Apns => {
                    self.alert(&mut tx, &masks, event, session, sounds, at)
                        .await
                }
                Channel::Android | Channel::Web => Err(CoreError::Invalid),
            }
        })
    }
}

impl Authoritative {
    async fn alert(
        &self,
        tx: &mut PgRead,
        masks: &Masks,
        event: &PushRef,
        session: &str,
        sounds: &Sounds,
        at: i64,
    ) -> Result<Option<Payload>> {
        let wid = tx.context().wid();
        let dev: Option<(bool, bool, Vec<String>, Vec<String>)> = sqlx::query_as(
            "SELECT cli_enabled, reply_all_bots, reply_bot_ids, muted_bot_ids
             FROM app.apns_devices
             WHERE wid=$1 AND binding=$2 AND token_hash=$3 AND session_id=$4
               AND alerts_enabled AND retry_after<=$5",
        )
        .bind(wid)
        .bind(event.version)
        .bind(&event.digest)
        .bind(session)
        .bind(at)
        .fetch_optional(tx.connection())
        .await
        .map_err(db_error)?;
        let Some((cli_enabled, reply_all, reply_bots, muted_bots)) = dev else {
            return Ok(None);
        };

        if let Some(approval_id) = event.event.strip_prefix("approval:") {
            return self
                .approval_alert(tx, masks, approval_id, session, &event.event, sounds, at)
                .await;
        }
        if let Some(message_id) = event.event.strip_prefix("reply:") {
            return self
                .reply_alert(
                    tx,
                    masks,
                    message_id,
                    reply_all,
                    &reply_bots,
                    &muted_bots,
                    session,
                    &event.event,
                    sounds,
                    at,
                )
                .await;
        }
        if !cli_enabled {
            return Ok(None);
        }
        if let Some(card_id) = event.event.strip_prefix("card:") {
            return self
                .cli_card_alert(tx, masks, card_id, session, &event.event, sounds, at)
                .await;
        }
        self.cli_attention_alert(tx, masks, session, &event.event, sounds, at)
            .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn approval_alert(
        &self,
        tx: &mut PgRead,
        masks: &Masks,
        approval_id: &str,
        session: &str,
        event_id: &str,
        sounds: &Sounds,
        at: i64,
    ) -> Result<Option<Payload>> {
        let wid = tx.context().wid();
        let row: Option<(String, String, String)> = sqlx::query_as(
            "SELECT b.id, b.name, t.tool_name
             FROM app.approvals a
             JOIN app.tool_calls t ON (t.wid,t.id)=(a.wid,a.tool_call_id)
             JOIN app.tasks tk ON (tk.wid,tk.id)=(t.wid,t.task_id)
             JOIN app.bots b ON (b.wid,b.id)=(t.wid,t.bot_id)
             WHERE a.wid=$1 AND a.id=$2 AND a.status='pending' AND a.expires_at>$3
               AND tk.ended_at IS NULL AND b.status='active'
               AND NOT EXISTS(SELECT FROM app.chat_external e WHERE e.conversation_id=t.conversation_id)
               AND NOT EXISTS(SELECT FROM app.group_task_origins g WHERE g.wid=t.wid AND g.task_id=t.task_id AND g.execution=1)",
        )
        .bind(wid)
        .bind(approval_id)
        .bind(at)
        .fetch_optional(tx.connection())
        .await
        .map_err(db_error)?;
        let Some((bot_id, bot_name, tool_name)) = row else {
            return Ok(None);
        };
        let title = format_bot_title(masks, &bot_name, None);
        let body = format_approval_line(&tool_name, "", false);
        let look = bot_look(tx, &bot_id).await?;
        Ok(Some(sounds.payload(
            Alert {
                title: &title,
                subtitle: None,
                body: &body,
                look: look.as_deref(),
                target: Target::Bot {
                    id: &bot_id,
                    approval: true,
                    urgent: false,
                    reminder: false,
                    report: false,
                },
            },
            session,
            event_id,
            at,
        )?))
    }

    #[allow(clippy::too_many_arguments)]
    async fn reply_alert(
        &self,
        tx: &mut PgRead,
        masks: &Masks,
        message_id: &str,
        reply_all: bool,
        reply_bots: &[String],
        muted_bots: &[String],
        session: &str,
        event_id: &str,
        sounds: &Sounds,
        at: i64,
    ) -> Result<Option<Payload>> {
        let wid = tx.context().wid();
        let row = sqlx::query(
            "SELECT m.id, m.bot_id, b.name, m.content, m.kind, m.source_key,
                    r.state AS job_state, r.summary AS job_summary, r.question AS job_question,
                    j.title AS job_title, o.name AS routine_name, t.status AS task_status
             FROM app.chat_visible m
             JOIN app.bots b ON b.wid=$1 AND b.id=m.bot_id
             JOIN app.inbox i ON i.wid=$1 AND i.bot_id=m.bot_id
             LEFT JOIN app.agent_topics p ON p.wid=$1 AND p.conversation_id=m.conversation_id
             LEFT JOIN app.agent_job_reports r ON r.wid=$1 AND m.source_key LIKE 'job-report:%'
               AND r.id=substr(m.source_key, length('job-report:') + 1)
             LEFT JOIN app.agent_jobs j ON j.wid=$1 AND j.id=r.job_id
             LEFT JOIN app.routine_occurrences o ON o.wid=$1 AND o.task_id=m.task_id
             LEFT JOIN app.tasks t ON t.wid=$1 AND t.id=m.task_id
             WHERE m.id=$2 AND b.status='active'
               AND m.seq > coalesce(p.read_seq, i.read_seq)
               AND m.content <> '[已遗忘]' AND trim(m.content) <> ''
               AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks f WHERE f.wid=$1 AND f.task_id=m.task_id)
               AND NOT EXISTS(SELECT FROM app.chat_external e WHERE e.conversation_id=m.conversation_id)
               AND (
                 (m.source_key LIKE 'knowledge-reminder:%' AND m.role='system' AND m.task_id IS NULL AND m.conversation_id IS NULL) OR
                 (m.source_key LIKE 'answer:%' AND m.role='assistant') OR
                 ((m.source_key LIKE 'job-report:%' OR (m.source_key LIKE 'routine-report:%' AND coalesce(t.status,'')<>'cancelled'))
                  AND (m.role='assistant' OR (m.role='system' AND m.kind='error')))
               )
             ORDER BY m.seq DESC LIMIT 1",
        )
        .bind(wid)
        .bind(message_id)
        .fetch_optional(tx.connection())
        .await
        .map_err(db_error)?;
        let Some(row) = row else {
            return Ok(None);
        };
        let bot_id: String = row.try_get("bot_id").map_err(db_error)?;
        let subscribed = if reply_all {
            !muted_bots.iter().any(|id| id == &bot_id)
        } else {
            reply_bots.iter().any(|id| id == &bot_id)
        };
        if !subscribed {
            return Ok(None);
        }
        let bot_name: String = row.try_get("name").map_err(db_error)?;
        let content: String = row.try_get("content").map_err(db_error)?;
        let kind: String = row.try_get("kind").map_err(db_error)?;
        let source_key: String = row.try_get("source_key").map_err(db_error)?;
        let job_state: Option<String> = row.try_get("job_state").map_err(db_error)?;
        let job_summary: Option<String> = row.try_get("job_summary").map_err(db_error)?;
        let job_question: Option<String> = row.try_get("job_question").map_err(db_error)?;
        let job_title: Option<String> = row.try_get("job_title").map_err(db_error)?;
        let routine_name: Option<String> = row.try_get("routine_name").map_err(db_error)?;
        let task_status: Option<String> = row.try_get("task_status").map_err(db_error)?;

        let reminder = source_key.starts_with("knowledge-reminder:");
        if reminder && !self.allow_reminder(tx, &bot_id, &source_key, at).await? {
            return Ok(None);
        }

        let job = source_key.starts_with("job-report:");
        let routine = source_key.starts_with("routine-report:");
        let report = job || routine;
        let heading = routine.then(|| routine_heading(&content)).flatten();
        let subject = if job {
            job_title.as_deref()
        } else if routine {
            routine_name.as_deref().or(heading)
        } else {
            None
        };
        let title = format_bot_title(masks, &bot_name, subject);

        let (urgent, body) = if reminder {
            (false, "有新的主动提醒，打开 NexBot 查看".to_owned())
        } else {
            let summary = if report {
                job_summary
                    .as_deref()
                    .unwrap_or_else(|| strip_report_heading(&content))
            } else {
                content.as_str()
            };
            let is_err = report
                && (kind == "error"
                    || matches!(job_state.as_deref(), Some("failed" | "blocked"))
                    || (routine && task_status.as_deref() == Some("failed")));
            if is_err {
                let fallback = if job_state.as_deref() == Some("blocked") {
                    "任务暂时受阻"
                } else {
                    "运行出错"
                };
                let cleaned = notification_text(masks, summary, false, false);
                (true, format_error_line(&cleaned, fallback))
            } else if job && job_state.as_deref() == Some("question") {
                let raw = job_question
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .unwrap_or(summary);
                let cleaned = notification_text(masks, raw, true, false);
                (
                    true,
                    if cleaned.is_empty() {
                        "有个问题等你确认".to_owned()
                    } else {
                        cleaned
                    },
                )
            } else {
                let cleaned = notification_text(masks, summary, false, report);
                let fallback = if report {
                    "查看最新回复"
                } else {
                    "发来新消息"
                };
                (
                    false,
                    if cleaned.is_empty() {
                        fallback.to_owned()
                    } else {
                        cleaned
                    },
                )
            }
        };

        let look = bot_look(tx, &bot_id).await?;
        Ok(Some(sounds.payload(
            Alert {
                title: &title,
                subtitle: None,
                body: &body,
                look: look.as_deref(),
                target: Target::Bot {
                    id: &bot_id,
                    approval: false,
                    urgent,
                    reminder,
                    report,
                },
            },
            session,
            event_id,
            at,
        )?))
    }

    async fn allow_reminder(
        &self,
        tx: &mut PgRead,
        bot_id: &str,
        source_key: &str,
        at: i64,
    ) -> Result<bool> {
        let reminders = tx.library_reminders(&self.cipher).await?;
        let opts = &reminders.state["options"];
        let last = reminders.state["lastAt"].as_i64().unwrap_or(0);
        if opts["enabled"] != true || opts["botId"] != bot_id || last <= 0 {
            return Ok(false);
        }
        let clock = reminders.zone.wall(at)?;
        let day = clock.date().to_string();
        if opts["hour"] != clock.hour()
            || reminders.state["lastDay"] != day
            || source_key != format!("knowledge-reminder:{day}")
        {
            return Ok(false);
        }
        let Some(marks) = reminders.state["marks"].as_object() else {
            return Ok(false);
        };
        Ok(marks
            .values()
            .any(|m| m["sent"].as_i64() == Some(last) && m["muted"] != true))
    }

    #[allow(clippy::too_many_arguments)]
    async fn cli_card_alert(
        &self,
        tx: &mut PgRead,
        masks: &Masks,
        card_id: &str,
        session: &str,
        event_id: &str,
        sounds: &Sounds,
        at: i64,
    ) -> Result<Option<Payload>> {
        let wid = tx.context().wid();
        let row = sqlx::query(
            "SELECT r.session_key, r.kind, r.tool, r.summary_json, r.options_json,
                    s.title, s.device_id, d.name AS device_name
             FROM app.cli_agent_requests r
             JOIN app.cli_agent_sessions s ON (s.wid,s.key)=(r.wid,r.session_key)
             LEFT JOIN app.devices d ON (d.wid,d.id)=(s.wid,s.device_id) AND d.status<>'revoked'
             WHERE r.wid=$1 AND r.id=$2 AND r.status='pending' AND NOT r.team_held
               AND r.expires_at>$3 AND s.hidden=0 AND s.state<>'stopped'
               AND NOT EXISTS(SELECT FROM app.cli_agent_workbench w
                 WHERE w.wid=s.wid AND w.session_key=s.key AND (w.archived=1 OR w.deleted_at IS NOT NULL))",
        )
        .bind(wid)
        .bind(card_id)
        .bind(at)
        .fetch_optional(tx.connection())
        .await
        .map_err(db_error)?;
        let Some(row) = row else {
            return Ok(None);
        };
        let key: String = row.try_get("session_key").map_err(db_error)?;
        let kind: String = row.try_get("kind").map_err(db_error)?;
        let tool: String = row.try_get("tool").map_err(db_error)?;
        let summary_enc: String = row.try_get("summary_json").map_err(db_error)?;
        let options_enc: Option<String> = row.try_get("options_json").map_err(db_error)?;
        let session_title: Option<String> = row.try_get("title").map_err(db_error)?;
        let device_id: String = row.try_get("device_id").map_err(db_error)?;
        let device_name: Option<String> = row.try_get("device_name").map_err(db_error)?;

        let summary_val: Value = self.cipher.decrypt_json(&summary_enc)?;
        let extra: Value = match options_enc.as_deref() {
            Some(raw) => self.cipher.decrypt_json(raw)?,
            None => Value::Null,
        };
        let body = request_preview(masks, &kind, &tool, &summary_val, &extra);
        let title = mobile_session_title(masks, session_title.as_deref().unwrap_or(""));
        let subtitle = device_name
            .as_deref()
            .and_then(|n| mobile_device_subtitle(masks, n, Some(&device_id)));
        Ok(Some(sounds.payload(
            Alert {
                title: &title,
                subtitle: subtitle.as_deref(),
                body: &body,
                look: None,
                target: Target::Cli {
                    session: &key,
                    completed: false,
                },
            },
            session,
            event_id,
            at,
        )?))
    }

    async fn cli_attention_alert(
        &self,
        tx: &mut PgRead,
        masks: &Masks,
        session: &str,
        event_id: &str,
        sounds: &Sounds,
        at: i64,
    ) -> Result<Option<Payload>> {
        let Some((key, phase, decision_id, since)) = parse_cli_event(event_id) else {
            return Ok(None);
        };
        let wid = tx.context().wid();
        let row = sqlx::query(
            "SELECT s.title, s.device_id, s.state, d.name AS device_name,
                    a.phase AS att_phase, a.seen_at, a.turn_ended_at, a.turn_reason, a.turn_error,
                    p.preview
             FROM app.cli_agent_sessions s
             LEFT JOIN app.devices d ON (d.wid,d.id)=(s.wid,s.device_id) AND d.status<>'revoked'
             LEFT JOIN app.cli_session_attention a ON (a.wid,a.session_key)=(s.wid,s.key)
             LEFT JOIN app.cli_mobile_pending p ON (p.wid,p.session_key)=(s.wid,s.key)
             WHERE s.wid=$1 AND s.key=$2 AND s.hidden=0 AND s.state<>'stopped' AND NOT s.derived
               AND NOT EXISTS(SELECT FROM app.cli_agent_workbench w
                 WHERE w.wid=s.wid AND w.session_key=s.key
                   AND (w.archived=1 OR w.deleted_at IS NOT NULL OR w.kind<>'main' OR w.parent_id IS NOT NULL))
               AND NOT EXISTS(SELECT FROM app.cli_team_workers tw WHERE tw.wid=s.wid AND tw.session_key=s.key)
               AND NOT EXISTS(SELECT FROM app.bot_cli_dispatches bd WHERE bd.wid=s.wid AND bd.session_key=s.key
                 AND (bd.status IN ('running','reviewing','needs_user')
                      OR (bd.created_at<=$3 AND bd.updated_at>=$3)))",
        )
        .bind(wid)
        .bind(&key)
        .bind(since)
        .fetch_optional(tx.connection())
        .await
        .map_err(db_error)?;
        let Some(row) = row else {
            return Ok(None);
        };
        let session_title: Option<String> = row.try_get("title").map_err(db_error)?;
        let device_id: String = row.try_get("device_id").map_err(db_error)?;
        let state: String = row.try_get("state").map_err(db_error)?;
        let device_name: Option<String> = row.try_get("device_name").map_err(db_error)?;
        let seen_at: i64 = row
            .try_get::<Option<i64>, _>("seen_at")
            .map_err(db_error)?
            .unwrap_or(0);
        let turn_ended_at: i64 = row
            .try_get::<Option<i64>, _>("turn_ended_at")
            .map_err(db_error)?
            .unwrap_or(0);
        let turn_reason: Option<String> = row.try_get("turn_reason").map_err(db_error)?;
        let turn_error: Option<String> = row.try_get("turn_error").map_err(db_error)?;
        let preview_enc: Option<String> = row.try_get("preview").map_err(db_error)?;

        let active = match phase.as_str() {
            "done" | "asked" => {
                turn_ended_at >= since
                    && seen_at < since
                    && turn_reason.as_deref() != Some("interrupted")
            }
            "error" => {
                turn_ended_at >= since && seen_at < since && turn_reason.as_deref() == Some("error")
            }
            "decide" => sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS(
                    SELECT FROM app.cli_team_reviews g
                    JOIN app.cli_team_runs r ON (r.wid,r.id)=(g.wid,g.run_id)
                    WHERE g.wid=$1 AND r.lead_key=$2 AND r.status IN ('active','paused')
                      AND g.phase='needs_decision' AND ($3::text IS NULL OR g.decision_id=$3)
                )",
            )
            .bind(wid)
            .bind(&key)
            .bind(decision_id.as_deref())
            .fetch_one(tx.connection())
            .await
            .map_err(db_error)?,
            "needs_you" => {
                state == "waiting"
                    || sqlx::query_scalar::<_, bool>(
                        "SELECT EXISTS(SELECT FROM app.cli_agent_requests
                          WHERE wid=$1 AND session_key=$2 AND status='pending' AND NOT team_held AND expires_at>$3)",
                    )
                    .bind(wid)
                    .bind(&key)
                    .bind(at)
                    .fetch_one(tx.connection())
                    .await
                    .map_err(db_error)?
            }
            _ => false,
        };
        if !active {
            return Ok(None);
        }

        let decrypted_preview = preview_enc
            .as_deref()
            .and_then(|enc| self.cipher.decrypt(enc).ok())
            .map(|s| notification_text(masks, s.as_str(), phase == "asked", phase == "done"))
            .unwrap_or_default();
        let body = match phase.as_str() {
            "error" => {
                let err_clean = turn_error
                    .as_deref()
                    .map(|e| notification_text(masks, e, false, false))
                    .unwrap_or_default();
                format_error_line(&err_clean, "运行出错")
            }
            "decide" => "需要你拍板决定".to_owned(),
            "asked" => {
                if decrypted_preview.is_empty() {
                    "有个问题等你确认".to_owned()
                } else {
                    decrypted_preview
                }
            }
            "done" => {
                if decrypted_preview.is_empty() {
                    "查看最新回复".to_owned()
                } else {
                    decrypted_preview
                }
            }
            _ => "需要你确认一下".to_owned(),
        };
        let title = mobile_session_title(masks, session_title.as_deref().unwrap_or(""));
        let subtitle = device_name
            .as_deref()
            .and_then(|n| mobile_device_subtitle(masks, n, Some(&device_id)));
        Ok(Some(sounds.payload(
            Alert {
                title: &title,
                subtitle: subtitle.as_deref(),
                body: &body,
                look: None,
                target: Target::Cli {
                    session: &key,
                    completed: phase == "done",
                },
            },
            session,
            event_id,
            at,
        )?))
    }

    async fn activity(
        &self,
        tx: &mut PgRead,
        masks: &Masks,
        event: &PushRef,
        session: &str,
        at: i64,
    ) -> Result<Option<Payload>> {
        let wid = tx.context().wid();
        let end = event.event.starts_with("live:end:");
        let seq = if event.event.starts_with("live:") {
            Some(
                event
                    .event
                    .rsplit_once(':')
                    .and_then(|(_, n)| n.parse::<i64>().ok())
                    .ok_or(CoreError::Invalid)?,
            )
        } else {
            None
        };
        let dev: Option<(bool, bool, String)> = sqlx::query_as(
            "SELECT activity_bot_enabled, activity_cli_enabled, appearance
             FROM app.apns_devices
             WHERE wid=$1 AND binding=$2 AND activity_hash=$3 AND session_id=$4
               AND activity_token IS NOT NULL AND (activity_bot_enabled OR activity_cli_enabled)
               AND ($5::bigint IS NULL OR activity_seq=$5)",
        )
        .bind(wid)
        .bind(event.version)
        .bind(&event.digest)
        .bind(session)
        .bind(seq)
        .fetch_optional(tx.connection())
        .await
        .map_err(db_error)?;
        let Some((bot_enabled, cli_enabled, appearance)) = dev else {
            return Ok(None);
        };

        let mut candidates: Vec<ActivityItem> = Vec::new();
        if bot_enabled {
            self.collect_bot_activity(tx, masks, at, &mut candidates)
                .await?;
        }
        if cli_enabled {
            self.collect_cli_activity(tx, masks, at, &mut candidates)
                .await?;
        }
        candidates.sort_by(|a, b| {
            a.rank
                .cmp(&b.rank)
                .then_with(|| b.since.cmp(&a.since))
                .then_with(|| a.key.cmp(&b.key))
        });

        let mut working: usize = 0;
        let mut unread: usize = 0;
        let mut waiting: usize = 0;
        for item in &candidates {
            match item.phase {
                "working" => working += 1,
                "done" => unread += 1,
                "error" | "needs_you" | "decide" | "asked" => waiting += 1,
                _ => {}
            }
        }
        if end && (waiting > 0 || working > 0) {
            return Ok(None);
        }

        let items: Vec<Value> = candidates
            .iter()
            .take(2)
            .map(|v| {
                let mut row = json!({
                    "phase": v.phase,
                    "key": v.key,
                    "since": v.since,
                    "title": v.title,
                    "preview": if v.phase == "working" { "" } else { v.preview.as_str() },
                    "source": v.source,
                });
                if let Some(bot_id) = &v.bot_id {
                    row["botId"] = json!(bot_id);
                }
                row
            })
            .collect();
        let top = candidates.first();
        let mut state = json!({
            "items": items,
            "working": working,
            "unread": unread,
            "waiting": waiting,
            "phase": top.map_or("idle", |t| t.phase),
            "key": top.map_or("", |t| t.key.as_str()),
        });
        if let Some(top) = top {
            state["source"] = json!(top.source);
            if let Some(bot_id) = &top.bot_id {
                state["botId"] = json!(bot_id);
            }
        }
        if matches!(appearance.as_str(), "light" | "dark") {
            state["theme"] = json!(appearance);
        }
        Ok(Some(apns::activity(state, at / 1000, end, &event.digest)?))
    }

    async fn collect_bot_activity(
        &self,
        tx: &mut PgRead,
        masks: &Masks,
        at: i64,
        out: &mut Vec<ActivityItem>,
    ) -> Result<()> {
        let wid = tx.context().wid();
        let mut represented_jobs: HashSet<String> = HashSet::new();

        // 1. Pending Bot approvals.
        let approvals = sqlx::query(
            "SELECT a.id, a.created_at, t.bot_id, t.tool_name, b.name AS bot_name,
                    j.id AS job_id, j.title AS job_title, o.name AS routine_name
             FROM app.approvals a
             JOIN app.tool_calls t ON (t.wid,t.id)=(a.wid,a.tool_call_id)
             JOIN app.tasks tk ON (tk.wid,tk.id)=(t.wid,t.task_id)
             JOIN app.bots b ON (b.wid,b.id)=(t.wid,t.bot_id)
             LEFT JOIN app.agent_jobs j ON j.wid=t.wid AND j.conversation_id=t.conversation_id AND j.stopped_at IS NULL
             LEFT JOIN app.routine_occurrences o ON o.wid=t.wid AND o.task_id=t.task_id
             WHERE a.wid=$1 AND a.status='pending' AND a.expires_at>$2 AND tk.ended_at IS NULL
               AND b.status='active'
               AND NOT EXISTS(SELECT FROM app.chat_external e WHERE e.conversation_id=t.conversation_id)
               AND NOT EXISTS(SELECT FROM app.group_task_origins g WHERE g.wid=t.wid AND g.task_id=t.task_id AND g.execution=1)
             ORDER BY a.created_at DESC, a.legacy_seq DESC",
        )
        .bind(wid)
        .bind(at)
        .fetch_all(tx.connection())
        .await
        .map_err(db_error)?;
        for row in approvals {
            let id: String = row.try_get("id").map_err(db_error)?;
            let created_at: i64 = row.try_get("created_at").map_err(db_error)?;
            let bot_id: String = row.try_get("bot_id").map_err(db_error)?;
            let tool_name: String = row.try_get("tool_name").map_err(db_error)?;
            let bot_name: String = row.try_get("bot_name").map_err(db_error)?;
            let job_id: Option<String> = row.try_get("job_id").map_err(db_error)?;
            let job_title: Option<String> = row.try_get("job_title").map_err(db_error)?;
            let routine_name: Option<String> = row.try_get("routine_name").map_err(db_error)?;
            if let Some(jid) = job_id {
                represented_jobs.insert(jid);
            }
            out.push(ActivityItem {
                key: format!("bot:{bot_id}:approval:{id}"),
                phase: "needs_you",
                rank: 10,
                title: format_bot_title(
                    masks,
                    &bot_name,
                    job_title.as_deref().or(routine_name.as_deref()),
                ),
                preview: format_approval_line(&tool_name, "", false),
                since: created_at,
                source: "bot",
                bot_id: Some(bot_id),
            });
        }

        // 2. Active background jobs.
        let active_jobs = sqlx::query(
            "SELECT j.id AS job_id, j.bot_id, j.title AS job_title, b.name AS bot_name,
                    t.status AS task_status, t.created_at AS started_at,
                    greatest(j.created_at, coalesce(j.progress_at, 0), coalesce(t.created_at, 0)) AS activity_at
             FROM app.agent_jobs j
             JOIN app.bots b ON (b.wid,b.id)=(j.wid,j.bot_id)
             JOIN LATERAL (
               SELECT q.id, q.status, q.created_at, q.ended_at
               FROM app.tasks q WHERE q.wid=j.wid AND q.conversation_id=j.conversation_id
               ORDER BY q.created_at DESC, q.id DESC LIMIT 1
             ) t ON true
             WHERE j.wid=$1 AND b.status='active' AND j.stopped_at IS NULL
               AND t.ended_at IS NULL AND t.status<>'cancelled'
               AND NOT EXISTS(SELECT FROM app.chat_external e WHERE e.conversation_id=j.conversation_id)
               AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks f WHERE f.wid=j.wid AND f.task_id=t.id)
             ORDER BY t.created_at DESC, j.legacy_seq DESC",
        )
        .bind(wid)
        .fetch_all(tx.connection())
        .await
        .map_err(db_error)?;
        for row in active_jobs {
            let job_id: String = row.try_get("job_id").map_err(db_error)?;
            if represented_jobs.contains(&job_id) {
                continue;
            }
            let task_status: String = row.try_get("task_status").map_err(db_error)?;
            represented_jobs.insert(job_id.clone());
            if task_status == "awaiting_approval" {
                continue;
            }
            let bot_id: String = row.try_get("bot_id").map_err(db_error)?;
            let job_title: String = row.try_get("job_title").map_err(db_error)?;
            let bot_name: String = row.try_get("bot_name").map_err(db_error)?;
            let started_at: i64 = row.try_get("started_at").map_err(db_error)?;
            let activity_at: i64 = row.try_get("activity_at").map_err(db_error)?;
            let stalled = matches!(task_status.as_str(), "needs_reconciliation" | "paused");
            out.push(ActivityItem {
                key: format!("bot:{bot_id}:job:{job_id}"),
                phase: if stalled { "error" } else { "working" },
                rank: if stalled { 0 } else { 30 },
                title: format_bot_title(masks, &bot_name, Some(&job_title)),
                preview: if task_status == "paused" {
                    "任务已暂停，等待恢复".to_owned()
                } else if stalled {
                    "任务需要核对后继续".to_owned()
                } else {
                    String::new()
                },
                since: if stalled { activity_at } else { started_at },
                source: "bot",
                bot_id: Some(bot_id),
            });
        }

        // 3. Unread recent latest job-report per active job.
        let alert_since = at.saturating_sub(ALERT_REPORT_MAX_AGE_MS);
        let done_since = at.saturating_sub(DONE_REPORT_MAX_AGE_MS);
        let job_reports = sqlx::query(
            "SELECT j.id AS job_id, j.bot_id, j.title AS job_title, b.name AS bot_name,
                    r.state AS report_state, r.summary, r.question,
                    m.id AS message_id, m.created_at AS reported_at
             FROM app.agent_jobs j
             JOIN app.bots b ON (b.wid,b.id)=(j.wid,j.bot_id)
             JOIN LATERAL (
               SELECT q.id, q.task_id, q.state, q.summary, q.question, q.message_id
               FROM app.agent_job_reports q WHERE q.wid=j.wid AND q.job_id=j.id
               ORDER BY q.created_at DESC, q.legacy_seq DESC LIMIT 1
             ) r ON true
             JOIN app.chat_visible m ON m.id=r.message_id
             JOIN app.inbox i ON i.wid=j.wid AND i.bot_id=m.bot_id
             LEFT JOIN app.agent_topics p ON p.wid=j.wid AND p.conversation_id=m.conversation_id
             LEFT JOIN app.job_archive_state a ON a.wid=j.wid AND a.job_id=j.id AND a.task_id=r.task_id
             WHERE j.wid=$1 AND b.status='active' AND j.stopped_at IS NULL
               AND a.archived_at IS NULL
               AND m.content<>'[已遗忘]' AND m.seq > coalesce(p.read_seq, i.read_seq)
               AND m.created_at >= $2
               AND (r.state IN ('ready','question','blocked','failed') OR (r.state='dropped' AND j.todo_id IS NOT NULL))
               AND NOT EXISTS(SELECT FROM app.chat_external e WHERE e.conversation_id=j.conversation_id)
               AND NOT EXISTS(SELECT FROM app.chat_external e WHERE e.conversation_id=m.conversation_id)
               AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks f WHERE f.wid=j.wid AND f.task_id=r.task_id)
             ORDER BY m.created_at DESC, m.rowid DESC",
        )
        .bind(wid)
        .bind(alert_since)
        .fetch_all(tx.connection())
        .await
        .map_err(db_error)?;
        for row in job_reports {
            let job_id: String = row.try_get("job_id").map_err(db_error)?;
            if represented_jobs.contains(&job_id) {
                continue;
            }
            let state: String = row.try_get("report_state").map_err(db_error)?;
            let reported_at: i64 = row.try_get("reported_at").map_err(db_error)?;
            if matches!(state.as_str(), "ready" | "dropped") && reported_at < done_since {
                continue;
            }
            represented_jobs.insert(job_id);
            let bot_id: String = row.try_get("bot_id").map_err(db_error)?;
            let job_title: String = row.try_get("job_title").map_err(db_error)?;
            let bot_name: String = row.try_get("bot_name").map_err(db_error)?;
            let summary: String = row.try_get("summary").map_err(db_error)?;
            let question: Option<String> = row.try_get("question").map_err(db_error)?;
            let message_id: String = row.try_get("message_id").map_err(db_error)?;
            let (phase, rank, preview) = match state.as_str() {
                "failed" | "blocked" => {
                    let fb = if state == "blocked" {
                        "任务暂时受阻"
                    } else {
                        "运行出错"
                    };
                    (
                        "error",
                        0,
                        format_error_line(&notification_text(masks, &summary, false, false), fb),
                    )
                }
                "question" => {
                    let raw = question
                        .as_deref()
                        .filter(|s| !s.is_empty())
                        .unwrap_or(&summary);
                    let p = notification_text(masks, raw, true, false);
                    (
                        "asked",
                        15,
                        if p.is_empty() {
                            "有个问题等你确认".to_owned()
                        } else {
                            p
                        },
                    )
                }
                _ => {
                    let p = notification_text(masks, &summary, false, true);
                    (
                        "done",
                        20,
                        if p.is_empty() {
                            "查看最新回复".to_owned()
                        } else {
                            p
                        },
                    )
                }
            };
            out.push(ActivityItem {
                key: format!("bot:{bot_id}:report:{message_id}"),
                phase,
                rank,
                title: format_bot_title(masks, &bot_name, Some(&job_title)),
                preview,
                since: reported_at,
                source: "bot",
                bot_id: Some(bot_id),
            });
        }

        // 4. Unread recent latest routine-report per routine.
        let routine_reports = sqlx::query(
            "WITH ranked AS (
               SELECT m.id AS message_id, b.name AS bot_name, o.name AS routine_name, t.status AS task_status,
                      ROW_NUMBER() OVER (PARTITION BY o.routine_id, CASE WHEN o.routine_id IS NULL THEN m.id END
                                         ORDER BY m.created_at DESC, m.rowid DESC) AS position
               FROM app.chat_visible m
               JOIN app.bots b ON b.wid=$1 AND b.id=m.bot_id
               JOIN app.inbox i ON i.wid=$1 AND i.bot_id=m.bot_id
               LEFT JOIN app.agent_topics p ON p.wid=$1 AND p.conversation_id=m.conversation_id
               LEFT JOIN app.tasks t ON t.wid=$1 AND t.id=m.task_id
               LEFT JOIN app.routine_occurrences o ON o.wid=$1 AND o.task_id=m.task_id
               WHERE b.status='active' AND m.source_key LIKE 'routine-report:%'
                 AND (m.role='assistant' OR (m.role='system' AND m.kind='error'))
                 AND coalesce(t.status,'')<>'cancelled'
                 AND m.content<>'[已遗忘]' AND m.seq > coalesce(p.read_seq, i.read_seq)
                 AND m.created_at >= CASE WHEN m.kind='error' OR t.status='failed' THEN $2 ELSE $3 END
                 AND NOT EXISTS(SELECT FROM app.chat_external e WHERE e.conversation_id=m.conversation_id)
                 AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks f WHERE f.wid=$1 AND f.task_id=m.task_id)
             )
             SELECT r.message_id, r.bot_name, r.routine_name, r.task_status,
                    m.bot_id, m.kind, m.content, m.created_at
             FROM ranked r
             JOIN app.chat_visible m ON m.id=r.message_id
             WHERE r.position=1",
        )
        .bind(wid)
        .bind(alert_since)
        .bind(done_since)
        .fetch_all(tx.connection())
        .await
        .map_err(db_error)?;
        for row in routine_reports {
            let message_id: String = row.try_get("message_id").map_err(db_error)?;
            let bot_name: String = row.try_get("bot_name").map_err(db_error)?;
            let routine_name: Option<String> = row.try_get("routine_name").map_err(db_error)?;
            let task_status: Option<String> = row.try_get("task_status").map_err(db_error)?;
            let bot_id: String = row.try_get("bot_id").map_err(db_error)?;
            let kind: String = row.try_get("kind").map_err(db_error)?;
            let content: String = row.try_get("content").map_err(db_error)?;
            let reported_at: i64 = row.try_get("created_at").map_err(db_error)?;
            let is_err = kind == "error" || task_status.as_deref() == Some("failed");
            let heading = routine_heading(&content);
            let stripped = strip_report_heading(&content);
            let preview = if is_err {
                format_error_line(
                    &notification_text(masks, stripped, false, false),
                    "运行出错",
                )
            } else {
                let p = notification_text(masks, stripped, false, true);
                if p.is_empty() {
                    "查看最新回复".to_owned()
                } else {
                    p
                }
            };
            out.push(ActivityItem {
                key: format!("bot:{bot_id}:report:{message_id}"),
                phase: if is_err { "error" } else { "done" },
                rank: if is_err { 0 } else { 20 },
                title: format_bot_title(masks, &bot_name, routine_name.as_deref().or(heading)),
                preview,
                since: reported_at,
                source: "bot",
                bot_id: Some(bot_id),
            });
        }
        Ok(())
    }

    async fn collect_cli_activity(
        &self,
        tx: &mut PgRead,
        masks: &Masks,
        at: i64,
        out: &mut Vec<ActivityItem>,
    ) -> Result<()> {
        let wid = tx.context().wid();
        let rows = sqlx::query(
            "SELECT s.key, s.title, s.state, s.last_activity_at,
                    a.phase AS att_phase, a.phase_since, a.seen_at, a.turn_ended_at, a.turn_reason, a.turn_error,
                    EXISTS(SELECT FROM app.cli_agent_requests q
                      WHERE q.wid=s.wid AND q.session_key=s.key AND q.status='pending' AND NOT q.team_held AND q.expires_at>$2) AS has_req,
                    EXISTS(SELECT FROM app.cli_team_reviews g JOIN app.cli_team_runs tr ON (tr.wid,tr.id)=(g.wid,g.run_id)
                      WHERE g.wid=s.wid AND tr.lead_key=s.key AND tr.status IN ('active','paused') AND g.phase='needs_decision') AS has_decide
             FROM app.cli_agent_sessions s
             LEFT JOIN app.cli_session_attention a ON (a.wid,a.session_key)=(s.wid,s.key)
             WHERE s.wid=$1 AND s.hidden=0 AND s.state<>'stopped' AND NOT s.derived
               AND NOT EXISTS(SELECT FROM app.cli_agent_workbench w
                 WHERE w.wid=s.wid AND w.session_key=s.key
                   AND (w.archived=1 OR w.deleted_at IS NOT NULL OR w.kind<>'main' OR w.parent_id IS NOT NULL))
               AND NOT EXISTS(SELECT FROM app.cli_team_workers tw WHERE tw.wid=s.wid AND tw.session_key=s.key)
               AND NOT EXISTS(SELECT FROM app.bot_cli_dispatches bd WHERE bd.wid=s.wid AND bd.session_key=s.key
                 AND bd.status IN ('running','reviewing','needs_user'))
             ORDER BY s.last_activity_at DESC, s.key
             LIMIT 200",
        )
        .bind(wid)
        .bind(at)
        .fetch_all(tx.connection())
        .await
        .map_err(db_error)?;
        for row in rows {
            let key: String = row.try_get("key").map_err(db_error)?;
            let title_raw: Option<String> = row.try_get("title").map_err(db_error)?;
            let state: String = row.try_get("state").map_err(db_error)?;
            let last_activity: i64 = row.try_get("last_activity_at").map_err(db_error)?;
            let att_phase: Option<String> = row.try_get("att_phase").map_err(db_error)?;
            let phase_since: Option<i64> = row.try_get("phase_since").map_err(db_error)?;
            let seen_at: i64 = row
                .try_get::<Option<i64>, _>("seen_at")
                .map_err(db_error)?
                .unwrap_or(0);
            let turn_ended_at: i64 = row
                .try_get::<Option<i64>, _>("turn_ended_at")
                .map_err(db_error)?
                .unwrap_or(0);
            let turn_reason: Option<String> = row.try_get("turn_reason").map_err(db_error)?;
            let turn_error: Option<String> = row.try_get("turn_error").map_err(db_error)?;
            let has_req: bool = row.try_get("has_req").map_err(db_error)?;
            let has_decide: bool = row.try_get("has_decide").map_err(db_error)?;

            let title = mobile_session_title(masks, title_raw.as_deref().unwrap_or(""));
            let picked = if has_req {
                Some((
                    "needs_you",
                    10,
                    phase_since.unwrap_or(last_activity),
                    "需要你确认一下".to_owned(),
                ))
            } else if has_decide {
                Some((
                    "decide",
                    11,
                    phase_since.unwrap_or(last_activity),
                    "需要你拍板决定".to_owned(),
                ))
            } else if state == "waiting" {
                Some(("needs_you", 10, last_activity, "需要你确认一下".to_owned()))
            } else if state == "running" {
                Some(("working", 30, last_activity, String::new()))
            } else if matches!(att_phase.as_deref(), Some("error" | "done"))
                && turn_ended_at > seen_at
                && turn_ended_at.saturating_add(CLI_GRACE_MS) <= at
                && turn_reason.as_deref() != Some("interrupted")
            {
                if att_phase.as_deref() == Some("error") {
                    let clean_err = turn_error
                        .as_deref()
                        .map(|e| notification_text(masks, e, false, false))
                        .unwrap_or_default();
                    Some((
                        "error",
                        0,
                        turn_ended_at,
                        format_error_line(&clean_err, "运行出错"),
                    ))
                } else {
                    Some(("done", 20, turn_ended_at, "查看最新回复".to_owned()))
                }
            } else {
                None
            };
            if let Some((phase, rank, since, preview)) = picked {
                out.push(ActivityItem {
                    key,
                    phase,
                    rank,
                    title,
                    preview,
                    since,
                    source: "agent",
                    bot_id: None,
                });
            }
        }
        Ok(())
    }
}

struct ActivityItem {
    key: String,
    phase: &'static str,
    rank: i32,
    title: String,
    preview: String,
    since: i64,
    source: &'static str,
    bot_id: Option<String>,
}

async fn bot_look(tx: &mut PgRead, bot_id: &str) -> Result<Option<String>> {
    let wid = tx.context().wid();
    let saved: Option<String> = sqlx::query_scalar(
        "SELECT appearance_json FROM app.bot_appearance WHERE wid=$1 AND bot_id=$2",
    )
    .bind(wid)
    .bind(bot_id)
    .fetch_optional(tx.connection())
    .await
    .map_err(db_error)?;
    if let Some(raw) = saved
        && let Ok(parsed) = serde_json::from_str::<Value>(&raw)
        && let Ok(valid) = bots::appearance(&parsed)
    {
        return Ok(match (valid["kind"].as_str(), valid["id"].as_str()) {
            (Some("plush"), Some(id)) => Some(id.to_owned()),
            (Some("external"), Some(id)) => Some(format!("external-{id}")),
            _ => None,
        });
    }
    let first_id: Option<String> =
        sqlx::query_scalar("SELECT id FROM app.bots WHERE wid=$1 ORDER BY created_at, id LIMIT 1")
            .bind(wid)
            .fetch_optional(tx.connection())
            .await
            .map_err(db_error)?;
    Ok(Some(
        default_plush(bot_id, first_id.as_deref().unwrap_or("")).to_owned(),
    ))
}

fn default_plush(bot_id: &str, first_id: &str) -> &'static str {
    const PLUSH: &[&str] = &["blue", "green", "apricot", "iris", "petal", "slate"];
    if bot_id.is_empty() || bot_id == first_id {
        return "blue";
    }
    let mut seed: u32 = 0;
    for unit in bot_id.encode_utf16() {
        seed = seed.wrapping_mul(31).wrapping_add(u32::from(unit));
    }
    PLUSH[(seed as usize) % PLUSH.len()]
}

fn parse_cli_event(event: &str) -> Option<(String, String, Option<String>, i64)> {
    let parts: Vec<&str> = event.split(':').collect();
    if parts.len() < 5 || parts[0].is_empty() || parts[1].is_empty() || parts[2].is_empty() {
        return None;
    }
    let key = format!("{}:{}:{}", parts[0], parts[1], parts[2]);
    let phase = parts[3];
    let since: i64 = parts.last()?.parse().ok()?;
    let decision = if phase == "decide" && parts.len() >= 6 && !parts[4].is_empty() {
        Some(parts[4].to_owned())
    } else {
        None
    };
    Some((key, phase.to_owned(), decision, since))
}

fn clip_preview(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        return text.to_owned();
    }
    format!(
        "{}…",
        text.chars()
            .take(limit.saturating_sub(1))
            .collect::<String>()
    )
}

fn strip_report_heading(value: &str) -> &str {
    for prefix in ["后台任务「", "定时任务「"] {
        if let Some(rest) = value.strip_prefix(prefix)
            && let Some((_, tail)) = rest.split_once("」\n")
        {
            return tail;
        }
        if let Some(rest) = value.strip_prefix(prefix)
            && let Some((_, tail)) = rest.split_once("」\r\n")
        {
            return tail;
        }
    }
    value
}

fn routine_heading(content: &str) -> Option<&str> {
    let rest = content.strip_prefix("定时任务「")?;
    let end = rest.find('」')?;
    let name = &rest[..end];
    (!name.contains('\n') && !name.is_empty()).then_some(name)
}

fn looks_sensitive(text: &str) -> bool {
    static EXTRA: LazyLock<Regex> = LazyLock::new(|| {
        Regex::with_flags(
            r"(?:验证码|校验码|动态口令)\D{0,8}\d{4,8}|bearer\s+\S+|(?:token|secret|验证码|口令|密码|密钥|passw(?:or)?d|api[_ -]?key)\s*[:=：]\s*\S+|\b(?:gh[pousr]_|github_pat_|AKIA|xox[baprs]-)\w+",
            "i",
        )
        .expect("sensitive regex")
    });
    approvals::sensitive(text)
        || EXTRA
            .find_from_ucs2(&text.encode_utf16().collect::<Vec<_>>(), 0)
            .next()
            .is_some()
}

fn notification_text(masks: &Masks, value: &str, question: bool, skip_hollow: bool) -> String {
    static FENCE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(```|~~~)[\s\S]*?(?:\1|$)").expect("fence"));
    static LINK: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"!?\[([^\]\n]*)\]\([^\n)]*\)").expect("md link"));
    static INLINE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"`[^`\n]*`").expect("inline code"));
    static URL: LazyLock<Regex> =
        LazyLock::new(|| Regex::with_flags(r"https?://\S+", "i").expect("url"));
    static CODE_LINE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"^(?: {4}|\t|\s*(?:\$ |>|\{|\[\{|at \S+\s*\(|[-*_]{3,}\s*$|\|?[\s:|-]+\|[\s:|-]*$))",
        )
        .expect("code line")
    });
    static PATH: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?:/(?:Users|home|private|var|tmp)/|[A-Za-z]:\\)\S+").expect("path")
    });
    static HOLLOW: LazyLock<Regex> = LazyLock::new(|| {
        Regex::with_flags(
            r"^(?:已?完成|已处理|处理完毕|已结束|全部完成|好了|好的|ok|done|completed)(?:[。！!.，,：:\s]*)$",
            "i",
        )
        .expect("hollow")
    });
    static CONCLUSION: LazyLock<Regex> = LazyLock::new(|| {
        Regex::with_flags(
            r"^(?:结论|最终结果|处理结果|总结|结果|summary|result|conclusion)(?:[：:]|$)",
            "i",
        )
        .expect("conclusion")
    });
    static BARE_CONCLUSION: LazyLock<Regex> = LazyLock::new(|| {
        Regex::with_flags(
            r"^(?:结论|最终结果|处理结果|总结|结果|summary|result|conclusion)[：:]?$",
            "i",
        )
        .expect("bare conclusion")
    });

    if value.is_empty() || masks.redact(value) != value || looks_sensitive(value) {
        return String::new();
    }
    let stripped = replace_all(&FENCE, value, " ");
    let stripped = replace_link(&LINK, &stripped);
    let stripped = replace_all(&INLINE, &stripped, " ");
    let stripped = replace_all(&URL, &stripped, " ");
    let cleaned_lines: Vec<&str> = stripped
        .lines()
        .filter(|line| CODE_LINE.find(line).is_none())
        .collect();
    let prose_lines: Vec<&str> = cleaned_lines
        .iter()
        .copied()
        .filter(|line| {
            let t = line.trim();
            !(t.starts_with('|') && t.ends_with('|'))
        })
        .collect();
    let raw_lines = if prose_lines.is_empty() {
        cleaned_lines
    } else {
        prose_lines
    };
    let lines: Vec<String> = raw_lines
        .into_iter()
        .filter_map(|line| {
            let trimmed = strip_md_prefix(line);
            let no_bold = trimmed.replace("**", "").replace("__", "");
            let no_bidi: String = no_bold
                .chars()
                .filter(|c| !matches!(*c, '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
                .collect();
            let no_path = replace_all(&PATH, &no_bidi, "…");
            let ws = no_path.split_whitespace().collect::<Vec<_>>().join(" ");
            let compact = compact_cjk_punct(&ws);
            let t = compact.trim();
            (!t.is_empty()).then(|| t.to_owned())
        })
        .collect();
    if lines.is_empty() {
        return String::new();
    }
    let joined = lines.join("\n");
    if joined != value && (masks.redact(&joined) != joined || looks_sensitive(&joined)) {
        return String::new();
    }

    let selected = if question {
        lines.last().cloned().unwrap_or_default()
    } else if let Some(idx) = lines.iter().rposition(|l| CONCLUSION.find(l).is_some()) {
        let head = &lines[idx];
        let tail = &lines[idx + 1..];
        let non_hollow: Vec<&str> = tail
            .iter()
            .filter(|l| HOLLOW.find(l).is_none())
            .map(String::as_str)
            .collect();
        if BARE_CONCLUSION.find(head).is_some() {
            if !non_hollow.is_empty() {
                format!(
                    "{}：{}",
                    head.trim_end_matches(['：', ':']),
                    non_hollow.join(" ")
                )
            } else if skip_hollow {
                return String::new();
            } else if tail.is_empty() {
                head.clone()
            } else {
                format!("{head} {}", tail.join(" "))
            }
        } else if non_hollow.is_empty() {
            head.clone()
        } else {
            format!("{head} {}", non_hollow.join(" "))
        }
    } else {
        let meaningful: Vec<&str> = lines
            .iter()
            .filter(|l| HOLLOW.find(l).is_none())
            .map(String::as_str)
            .collect();
        if meaningful.is_empty() {
            if skip_hollow {
                return String::new();
            }
            lines.join(" ")
        } else {
            meaningful.join(" ")
        }
    };

    if selected != value
        && selected != joined
        && (masks.redact(&selected) != selected || looks_sensitive(&selected))
    {
        return String::new();
    }
    if selected.chars().count() <= 140 {
        return selected;
    }
    let head: String = selected.chars().take(140).collect();
    if let Some(pos) = head.rfind(['。', '！', '？']) {
        let candidate = &head[..pos + head[pos..].chars().next().map_or(0, char::len_utf8)];
        if candidate.chars().count() >= 60 {
            return candidate.to_owned();
        }
    }
    clip_preview(&selected, 140)
}

fn replace_all(re: &Regex, input: &str, with: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut at = 0;
    for m in re.find_iter(input) {
        out.push_str(&input[at..m.range.start]);
        out.push_str(with);
        at = m.range.end;
    }
    out.push_str(&input[at..]);
    out
}

fn replace_link(re: &Regex, input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut at = 0;
    for m in re.find_iter(input) {
        out.push_str(&input[at..m.range.start]);
        if let Some(g) = m.group(1) {
            out.push_str(&input[g]);
        }
        at = m.range.end;
    }
    out.push_str(&input[at..]);
    out
}

fn strip_md_prefix(line: &str) -> &str {
    let s = line.trim_start();
    if let Some(rest) = s.strip_prefix('#') {
        let after_hashes = rest.trim_start_matches('#');
        if after_hashes.starts_with(' ') && s.len() - after_hashes.len() <= 6 {
            return after_hashes.trim_start();
        }
    }
    for prefix in ["- ", "* ", "+ "] {
        if let Some(rest) = s.strip_prefix(prefix) {
            return rest.trim_start();
        }
    }
    let digits = s.bytes().take_while(|b| b.is_ascii_digit()).count();
    if digits > 0
        && let Some(rest) = s[digits..].strip_prefix(". ")
    {
        return rest.trim_start();
    }
    s
}

fn compact_cjk_punct(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let chars: Vec<char> = s.chars().collect();
    for (i, &c) in chars.iter().enumerate() {
        if c == ' '
            && chars.get(i + 1).is_some_and(|n| {
                matches!(
                    *n,
                    '，' | '。' | '！' | '？' | '；' | '：' | '、' | '）' | '】' | '》'
                )
            })
        {
            continue;
        }
        out.push(c);
    }
    out
}

fn format_bot_title(masks: &Masks, bot_name: &str, subject: Option<&str>) -> String {
    let name = {
        let c = notification_text(masks, bot_name, false, false);
        if c.is_empty() {
            "助手".to_owned()
        } else {
            clip_preview(&c, 18)
        }
    };
    let sub = subject
        .map(|s| notification_text(masks, s, false, false))
        .filter(|s| !s.is_empty())
        .map(|s| clip_preview(&s, 28));
    match sub {
        Some(s) if s != name => clip_preview(&format!("{name} · {s}"), 48),
        _ => name,
    }
}

fn mobile_session_title(masks: &Masks, title: &str) -> String {
    let clean = notification_text(masks, title, false, false);
    if clean.is_empty() {
        return "Agent 会话".to_owned();
    }
    clip_preview(&clean, 28)
}

fn mobile_device_subtitle(masks: &Masks, raw: &str, device_id: Option<&str>) -> Option<String> {
    let raw = raw.trim();
    if raw.is_empty()
        || raw.contains(['/', '\\', ':'])
        || raw.bytes().any(|b| b < 0x20 || b == 0x7f)
        || raw.contains('@')
    {
        return None;
    }
    let without_local = raw
        .strip_suffix(".local")
        .or_else(|| raw.strip_suffix(".LOCAL"))
        .unwrap_or(raw)
        .trim();
    if without_local.is_empty() || uuid::Uuid::parse_str(without_local).is_ok() {
        return None;
    }
    if without_local.len() >= 12 && without_local.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    if device_id.is_some_and(|id| id == raw)
        && raw.len() >= 12
        && raw.bytes().any(|b| b.is_ascii_digit())
    {
        return None;
    }
    let cleaned = notification_text(masks, without_local, false, false);
    if cleaned.is_empty() || cleaned == "…" {
        return None;
    }
    Some(clip_preview(&cleaned, 32))
}

fn approval_label(tool: &str) -> Option<&'static str> {
    match tool.to_ascii_lowercase().as_str() {
        "bash" | "shell" | "device.exec" => Some("执行终端命令"),
        "apply_patch" => Some("修改文件"),
        "edit" => Some("编辑文件"),
        "write" => Some("写入文件"),
        "read" => Some("读取文件"),
        "permissions" => Some("额外权限"),
        "device.read" => Some("读取设备文件"),
        "device.list" => Some("查看设备目录"),
        "device.computer" => Some("操作电脑界面"),
        "device.phone" => Some("操作安卓手机"),
        "connector.call" => Some("调用连接器"),
        "plan.propose" => Some("确认方案"),
        "agent.delegate" => Some("联系其他助手"),
        "agent.create" => Some("创建新的助手"),
        "agent.update" => Some("修改助手资料"),
        "memory.write" => Some("写入长期记忆"),
        "memory.forget" => Some("清理相关记忆"),
        "secret.delete" => Some("删除密钥"),
        "user.avatar" => Some("修改账号头像"),
        _ => None,
    }
}

fn format_approval_line(tool_name: &str, summary: &str, allow_raw: bool) -> String {
    if tool_name.eq_ignore_ascii_case("plan.propose") {
        return clip_preview(
            &if summary.is_empty() {
                "方案已整理好，可以开始吗？".to_owned()
            } else {
                format!("确认方案：{summary}")
            },
            140,
        );
    }
    if let Some(label) = approval_label(tool_name) {
        return clip_preview(
            &if summary.is_empty() {
                format!("需要{label}，允许吗？")
            } else {
                format!("允许{label}：{summary}")
            },
            140,
        );
    }
    if allow_raw && !tool_name.is_empty() {
        return clip_preview(
            &if summary.is_empty() {
                format!("需要使用 {tool_name}，允许吗？")
            } else {
                format!("允许使用 {tool_name}：{summary}")
            },
            140,
        );
    }
    clip_preview(
        &if summary.is_empty() {
            "有一项操作待你批准".to_owned()
        } else {
            format!("需要你确认：{summary}")
        },
        140,
    )
}

fn format_error_line(preview: &str, fallback: &str) -> String {
    static CUE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^(?:出错|错误|失败|异常)[：:]|(?:未完成|未能|出错|失败|异常|中断|超时|不足|无效|拒绝|断开|过期|受限|无法)")
            .expect("error cue")
    });
    if preview.is_empty() {
        return fallback.to_owned();
    }
    if CUE.find(preview).is_some() {
        preview.to_owned()
    } else {
        clip_preview(&format!("出错：{preview}"), 140)
    }
}

fn request_preview(
    masks: &Masks,
    kind: &str,
    tool: &str,
    summary: &Value,
    extra: &Value,
) -> String {
    if kind.starts_with("secret-") || tool.starts_with("secret.") {
        return if kind == "secret-fill" {
            "请填写密钥".to_owned()
        } else {
            "允许使用密钥吗？".to_owned()
        };
    }
    if kind == "question" {
        let q = extra["questions"]
            .as_array()
            .and_then(|a| a.first())
            .and_then(|v| v["question"].as_str())
            .or_else(|| summary["summary"].as_str())
            .unwrap_or("");
        let cleaned = notification_text(masks, q, true, false);
        return if cleaned.is_empty() {
            "有个问题等你确认".to_owned()
        } else {
            cleaned
        };
    }
    let tool_clean = if approval_label(tool).is_some() {
        tool.to_owned()
    } else if (1..=36).contains(&tool.len())
        && tool
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
    {
        notification_text(masks, tool, false, false)
    } else {
        String::new()
    };
    let is_shell = matches!(
        tool.to_ascii_lowercase().as_str(),
        "bash" | "shell" | "exec_command" | "terminal" | "powershell" | "command" | "device.exec"
    );
    let raw_desc = if is_shell {
        if tool == "shell" {
            extra["detail"]
                .as_str()
                .and_then(|d| d.lines().rev().find_map(|l| l.strip_prefix("原因：")))
                .unwrap_or("")
        } else {
            ""
        }
    } else {
        summary["summary"].as_str().unwrap_or("")
    };
    let has_shell_meta = raw_desc.contains(['|', ';', '&', '`'])
        || ["sudo ", "git ", "ssh ", "curl ", "rm ", "npm ", "python"]
            .iter()
            .any(|p| raw_desc.trim_start().to_ascii_lowercase().starts_with(p));
    let desc = if has_shell_meta {
        String::new()
    } else {
        notification_text(masks, raw_desc, false, false)
    };
    format_approval_line(&tool_clean, &desc, true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use core_domain::{
        domains::sync_push::{Client, Registration},
        legacy_digest::hash,
    };
    use core_store::{
        WriteTx,
        postgres::fixture::{call, isolated},
        test_support::workspace,
    };
    use uuid::Uuid;

    fn client() -> Client {
        Client {
            workspace_id: "personal".into(),
            user_id: "local-owner".into(),
            owner: true,
            device_id: Some("phone-1".into()),
        }
    }

    #[test]
    fn preview_redacts_secrets_strips_code_and_formats_approvals() {
        let mut masks = Masks::default();
        masks.include("topsecret-9988");
        assert_eq!(
            notification_text(&masks, "token is topsecret-9988", false, false),
            ""
        );
        assert_eq!(
            notification_text(&masks, "验证码：123456 请勿泄露", false, false),
            ""
        );
        assert_eq!(
            notification_text(
                &masks,
                "```sh\necho hi\n```\n已完成\n结论：部署已生效。",
                false,
                true
            ),
            "结论：部署已生效。"
        );
        assert_eq!(notification_text(&masks, "已完成。", false, true), "");
        assert_eq!(
            format_approval_line("device.exec", "", false),
            "需要执行终端命令，允许吗？"
        );
        assert_eq!(
            request_preview(
                &masks,
                "permission",
                "bash",
                &json!({"summary":"rm -rf /tmp/a"}),
                &Value::Null
            ),
            "需要执行终端命令，允许吗？"
        );
    }

    #[tokio::test]
    async fn authoritative_reader_verifies_alerts_unread_state_and_live_activity() {
        isolated(|db| async move {
            let store = db.store().await;
            let (job, _) = workspace(db.wid, 1);
            let fence = job.claim(&store, &call()).await.unwrap();
            let cipher = WorkspaceCipher::from_root(&[4; 32], None).unwrap();
            let vault = VaultKey::from_root(&[4; 32], None).unwrap();
            let digest = "a".repeat(64);
            let now = now_ms();
            let req_summary = cipher.encrypt_json(&json!({"summary":"读取配置"})).unwrap();
            db.seed(
                &store,
                &job,
                &fence,
                &format!(
                    "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
                     INSERT INTO app.users(wid,id,status) VALUES(app.current_wid(),'local-owner','active');
                     INSERT INTO app.bots(wid,id,workspace_id,owner_user_id,status,name,created_at)
                       VALUES(app.current_wid(),'b1','personal','local-owner','active','财务助手',1);
                     INSERT INTO app.bot_appearance(wid,bot_id,appearance_json)
                       VALUES(app.current_wid(),'b1','{{\"kind\":\"plush\",\"id\":\"iris\"}}');
                     INSERT INTO app.inbox(wid,bot_id,owner_id,read_seq,next_seq)
                       VALUES(app.current_wid(),'b1','local-owner',1,4);
                     INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,status,title)
                       VALUES(app.current_wid(),'c1','b1','local-owner','open','对话');
                     INSERT INTO app.tasks(wid,id,bot_id,owner_user_id,conversation_id,status,created_at,deadline_at)
                       VALUES(app.current_wid(),'t1','b1','local-owner','c1','running',{now},{exp});
                     INSERT INTO app.runtime_sessions(wid,id,workspace_id,owner_user_id,conversation_id,bot_id,storage_key,sdk_version,format_version,status,created_at)
                       VALUES(app.current_wid(),'rs1','personal','local-owner','c1','b1','k','1','1','active',1);
                     INSERT INTO app.task_runs(wid,id,task_id,workspace_id,owner_user_id,conversation_id,bot_id,runtime_session_id,run_no,worker_instance_id,model_connection_id,model_connection_version,model_id,status,started_at)
                       VALUES(app.current_wid(),'run1','t1','personal','local-owner','c1','b1','rs1',1,'w','m',1,'m','active',1);
                     INSERT INTO app.tool_calls(wid,id,task_id,run_id,workspace_id,owner_user_id,conversation_id,bot_id,runtime_session_id,assistant_entry_id,provider_tool_call_id,tool_name,tool_version,target_kind,target_id,arguments_json,canonical_envelope,argument_hash,status,created_at)
                       VALUES(app.current_wid(),'tc1','t1','run1','personal','local-owner','c1','b1','rs1','e1','p1','device.exec','1','device','dev1','{{}}','{{}}','{digest}','awaiting_approval',{now});
                     INSERT INTO app.approvals(wid,id,tool_call_id,workspace_id,owner_user_id,argument_hash,bot_policy_version,status,created_at,expires_at,version)
                       VALUES(app.current_wid(),'apr1','tc1','personal','local-owner','{digest}',1,'pending',{now},{exp},1);
                     INSERT INTO app.message(wid,id,bot_id,owner_id,seq,role,kind,source_key,content,created_ms,task_id,conversation_id) VALUES
                       (app.current_wid(),'m-read','b1','local-owner',1,'assistant','message','answer:1','已读消息',{now},'t1','c1'),
                       (app.current_wid(),'m-unread','b1','local-owner',2,'assistant','message','answer:2','报表已整理完毕，结论：营收增长 12%。',{now},'t1','c1');
                     INSERT INTO app.devices(wid,id,workspace_id,owner_user_id,name,platform,protocol_version,status,capabilities_json,created_at,version)
                       VALUES(app.current_wid(),'dev1','personal','local-owner','开发机','mac','1','bound','[]',1,1);
                     INSERT INTO app.cli_agent_sessions(wid,key,device_id,engine,native_id,config_dir,cwd,title,state,last_activity_at,first_seen_at,updated_at)
                       VALUES(app.current_wid(),'dev1:pi:s1','dev1','pi','s1','','/src','修复登录页','waiting',{now},1,{now});
                     INSERT INTO app.cli_agent_requests(wid,id,session_key,kind,tool,summary_json,status,created_at,expires_at)
                       VALUES(app.current_wid(),'card1','dev1:pi:s1','permission','read','{req_summary}','pending',{now},{exp});",
                    exp = now + 600_000,
                ),
            )
            .await;

            let token = "ab".repeat(32);
            let live_token = "cd".repeat(32);
            let version = Uuid::new_v4();
            let reg = Registration::parse(
                &json!({
                    "token": token,
                    "activityToken": live_token,
                    "activityBotEnabled": true,
                    "activityCliEnabled": true,
                    "platform": "ios",
                    "environment": "sandbox",
                    "bundleId": "cn.example.app",
                    "cliEnabled": true,
                    "replyMode": "selected",
                    "replyBotIds": ["b1"],
                    "appearance": "dark"
                }),
                "cn.example.app",
            )
            .unwrap();
            let mut tx = store.write(&job, &fence).await.unwrap();
            tx.register_push("sess-1", &client(), &reg, &cipher, version)
                .await
                .unwrap();
            tx.commit().await.unwrap();

            let reader = Authoritative::new(store.clone(), cipher, vault);
            let sounds = Sounds::default();

            // 1. Pending approval produces authoritative APNs alert payload with look & label.
            let apr_ref = PushRef {
                channel: Channel::Apns,
                version,
                digest: hash(&token),
                event: "approval:apr1".into(),
                expires_ms: now + 60_000,
            };
            let apr_payload = reader
                .current(&job, &apr_ref, "sess-1", &sounds, &call())
                .await
                .unwrap()
                .expect("pending approval must render");
            let apr_json: Value = serde_json::from_str(&apr_payload.body).unwrap();
            assert_eq!(apr_json["botID"], "b1");
            assert_eq!(apr_json["kind"], "approval");
            assert_eq!(apr_json["look"], "iris");
            assert_eq!(apr_json["aps"]["alert"]["title"], "财务助手");
            assert_eq!(
                apr_json["aps"]["alert"]["body"],
                "需要执行终端命令，允许吗？"
            );

            // 2. Read message returns None; unread subscribed reply renders payload.
            let read_ref = PushRef {
                event: "reply:m-read".into(),
                ..apr_ref.clone()
            };
            assert!(
                reader
                    .current(&job, &read_ref, "sess-1", &sounds, &call())
                    .await
                    .unwrap()
                    .is_none()
            );
            let unread_ref = PushRef {
                event: "reply:m-unread".into(),
                ..apr_ref.clone()
            };
            let reply_payload = reader
                .current(&job, &unread_ref, "sess-1", &sounds, &call())
                .await
                .unwrap()
                .expect("unread reply must render");
            let reply_json: Value = serde_json::from_str(&reply_payload.body).unwrap();
            assert_eq!(reply_json["botID"], "b1");
            assert_eq!(reply_json["kind"], "reply");
            assert!(
                reply_json["aps"]["alert"]["body"]
                    .as_str()
                    .unwrap()
                    .contains("营收增长 12%")
            );

            // 3. CLI permission card renders session title, device subtitle and tool preview.
            let card_ref = PushRef {
                event: "card:card1".into(),
                ..apr_ref.clone()
            };
            let card_payload = reader
                .current(&job, &card_ref, "sess-1", &sounds, &call())
                .await
                .unwrap()
                .expect("pending cli card must render");
            let card_json: Value = serde_json::from_str(&card_payload.body).unwrap();
            assert_eq!(card_json["cliSessionKey"], "dev1:pi:s1");
            assert_eq!(card_json["aps"]["alert"]["title"], "修复登录页");
            assert_eq!(card_json["aps"]["alert"]["subtitle"], "开发机");
            assert_eq!(card_json["aps"]["alert"]["body"], "允许读取文件：读取配置");

            // 4. Live Activity aggregates bot approval + CLI session, applies theme, and skips stale end while waiting > 0.
            let live_update = PushRef {
                channel: Channel::Activity,
                version,
                digest: hash(&live_token),
                event: "live:update:0".into(),
                expires_ms: now + 60_000,
            };
            let act_payload = reader
                .current(&job, &live_update, "sess-1", &sounds, &call())
                .await
                .unwrap()
                .expect("live activity must render");
            let act_json: Value = serde_json::from_str(&act_payload.body).unwrap();
            assert_eq!(act_json["aps"]["event"], "update");
            assert_eq!(act_json["aps"]["content-state"]["theme"], "dark");
            assert_eq!(act_json["aps"]["content-state"]["waiting"], 2);
            assert_eq!(
                act_json["aps"]["content-state"]["items"]
                    .as_array()
                    .unwrap()
                    .len(),
                2
            );

            let live_end = PushRef {
                event: "live:end:0".into(),
                ..live_update
            };
            assert!(
                reader
                    .current(&job, &live_end, "sess-1", &sounds, &call())
                    .await
                    .unwrap()
                    .is_none()
            );
        })
        .await;
    }
}
