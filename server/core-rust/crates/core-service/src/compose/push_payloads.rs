//! Authoritative APNs alert and Live Activity payload reader for D03.
//!
//! Mirrors legacy `push.ts`, `bot-notifications.ts`, `live-activity.ts`, and
//! `notification-preview.ts`: every queued `PushRef` is re-verified against the
//! current database state and redacted with the workspace vault before render.
use super::push::Payloads;
use crate::domains::sync_push::apns::{self, Alert, AlertRequest, Sounds, Target};
use core_domain::{
    CoreError, Result,
    access::{WorkspaceContext, WriteFence},
    domains::{
        bots,
        sync_push::{
            NotificationRules, NotifyCategory, Payload, Pending, RuleDecision, now_ms, preview::*,
        },
        vault::{Masks, VaultKey},
    },
    legacy_crypto::WorkspaceCipher,
    ports::Call,
};
use core_store::{
    Store,
    postgres::{PgRead, PgStore},
};
use core_wire::domains::sync_push::{Channel, PushRef};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};

const DONE_REPORT_MAX_AGE_MS: i64 = 12 * 60 * 60 * 1000;
const ALERT_REPORT_MAX_AGE_MS: i64 = 24 * 60 * 60 * 1000;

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

    fn refresh_activity<'a>(
        &'a self,
        job: &'a WorkspaceContext,
        fence: &'a WriteFence,
        topic: &'a str,
        call: &'a Call,
    ) -> Pending<'a, ()> {
        let empty = HashSet::new();
        Box::pin(async move {
            self.refresh_activity_inner(job, fence, topic, &empty, now_ms(), call)
                .await
        })
    }

    fn refresh_activity_with_foreground<'a>(
        &'a self,
        job: &'a WorkspaceContext,
        fence: &'a WriteFence,
        topic: &'a str,
        foreground_sessions: &'a HashSet<String>,
        call: &'a Call,
    ) -> Pending<'a, ()> {
        Box::pin(async move {
            self.refresh_activity_inner(job, fence, topic, foreground_sessions, now_ms(), call)
                .await
        })
    }
}

impl Authoritative {
    async fn refresh_activity_inner(
        &self,
        job: &WorkspaceContext,
        fence: &WriteFence,
        topic: &str,
        foreground_sessions: &HashSet<String>,
        at: i64,
        call: &Call,
    ) -> Result<()> {
        use core_store::WriteTx as _;
        call.check()?;
        let mut read = self.store.read(job).await?;
        let devices = read.activity_devices(topic).await?;
        if devices.is_empty() {
            return Ok(());
        }
        let masks = read.vault_masks(&self.vault).await?;
        let mut bot_items = Vec::new();
        if devices.iter().any(|d| d.bots) {
            self.collect_bot_activity(&mut read, &masks, at, &mut bot_items)
                .await?;
        }
        let mut cli_items = Vec::new();
        if devices.iter().any(|d| d.cli) {
            self.collect_cli_activity(&mut read, &masks, at, &mut cli_items)
                .await?;
        }
        drop(read);
        let mut updates = Vec::with_capacity(devices.len());
        for device in devices {
            let mut candidates = Vec::new();
            if device.bots {
                candidates.extend(bot_items.iter().cloned());
            }
            if device.cli {
                candidates.extend(cli_items.iter().cloned());
            }
            let (state, meta) = build_activity_state_meta(candidates, &device.theme);
            let is_foreground = foreground_sessions.contains(&device.session);
            updates.push((device, state, meta, is_foreground));
        }
        call.check()?;
        let mut tx = self.store.write(job, fence).await?;
        for (device, state, meta, is_foreground) in &updates {
            tx.schedule_activity_with_context(
                device,
                &core_store::domains::sync_push::ActivityContext {
                    state,
                    waiting_sig: &meta.waiting_sig,
                    has_online_active: meta.has_online_active,
                    is_foreground: *is_foreground,
                },
                at,
            )
            .await?;
        }
        tx.commit().await?;
        Ok(())
    }
    async fn alert(
        &self,
        tx: &mut PgRead,
        masks: &Masks,
        event: &PushRef,
        session: &str,
        sounds: &Sounds,
        at: i64,
    ) -> Result<Option<Payload>> {
        if let Some(batch_str) = event.event.strip_prefix("withdraw:") {
            let Ok(batch_id) = uuid::Uuid::parse_str(batch_str) else {
                return Ok(None);
            };
            let (batched_at, items) = tx.push_withdraw_batch_items(&event.digest, batch_id).await?;
            return Ok(apns::withdraw_payload(&items, batched_at));
        }

        let Some(dev) = tx
            .push_alert_device(event.version, &event.digest, session, at)
            .await?
        else {
            return Ok(None);
        };

        if let Some(approval_id) = event.event.strip_prefix("approval:") {
            return self
                .approval_alert(
                    tx,
                    masks,
                    approval_id,
                    dev.rules.as_ref(),
                    session,
                    &event.event,
                    sounds,
                    at,
                )
                .await;
        }
        if let Some(message_id) = event.event.strip_prefix("reply:") {
            return self
                .reply_alert(
                    tx,
                    masks,
                    message_id,
                    dev.reply_all,
                    &dev.reply_bots,
                    &dev.muted_bots,
                    dev.rules.as_ref(),
                    session,
                    &event.event,
                    sounds,
                    at,
                )
                .await;
        }
        if !dev.cli_enabled {
            return Ok(None);
        }
        if let Some(card_id) = event.event.strip_prefix("card:") {
            return self
                .cli_card_alert(
                    tx,
                    masks,
                    card_id,
                    dev.rules.as_ref(),
                    session,
                    &event.event,
                    sounds,
                    at,
                )
                .await;
        }
        self.cli_attention_alert(
            tx,
            masks,
            dev.rules.as_ref(),
            session,
            &event.event,
            sounds,
            at,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn approval_alert(
        &self,
        tx: &mut PgRead,
        masks: &Masks,
        approval_id: &str,
        rules: Option<&NotificationRules>,
        session: &str,
        event_id: &str,
        sounds: &Sounds,
        at: i64,
    ) -> Result<Option<Payload>> {
        let quiet = match rules.map(|r| r.evaluate(NotifyCategory::Attention, None, at)) {
            Some(RuleDecision::Suppress) => return Ok(None),
            Some(RuleDecision::Deliver { quiet }) => quiet,
            None => false,
        };
        let Some(row) = tx.push_approval_alert(approval_id, at).await? else {
            return Ok(None);
        };
        let title = format_bot_title(masks, &row.bot_name, None);
        let assessed = assess_bot_approval(
            masks,
            &row.tool_name,
            &row.arguments_json,
            &row.authorization_snapshot_json,
        );
        let body = assessed.preview;
        let look = bot_look(tx, &row.bot_id).await?;
        Ok(Some(sounds.payload(
            Alert {
                title: &title,
                subtitle: None,
                body: &body,
                look: look.as_deref(),
                stage: Some("needs_you"),
                request: Some(AlertRequest {
                    id: &row.id,
                    kind: assessed.kind,
                    quick: assessed.quick,
                    command: assessed.command,
                    hash: (!row.argument_hash.is_empty()).then_some(row.argument_hash.as_str()),
                }),
                quiet,
                target: Target::Bot {
                    id: &row.bot_id,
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
        rules: Option<&NotificationRules>,
        session: &str,
        event_id: &str,
        sounds: &Sounds,
        at: i64,
    ) -> Result<Option<Payload>> {
        let Some(row) = tx.push_reply_alert(message_id).await? else {
            return Ok(None);
        };
        let bot_id = row.bot_id;
        let subscribed = if reply_all {
            !muted_bots.iter().any(|id| id == &bot_id)
        } else {
            reply_bots.iter().any(|id| id == &bot_id)
        };
        if !subscribed {
            return Ok(None);
        }
        let bot_name = row.bot_name;
        let content = row.content;
        let kind = row.kind;
        let source_key = row.source_key;
        let job_state = row.job_state;
        let job_summary = row.job_summary;
        let job_question = row.job_question;
        let job_title = row.job_title;
        let routine_name = row.routine_name;
        let task_status = row.task_status;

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

        let (urgent, stage, body) = if reminder {
            (false, None, "有新的主动提醒，打开 NexBot 查看".to_owned())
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
                let reason = if job_state.as_deref() == Some("failed") {
                    std::borrow::Cow::Owned(core_domain::domains::routines::failure(summary))
                } else {
                    std::borrow::Cow::Borrowed(summary)
                };
                let cleaned = notification_text(masks, &reason, false, false);
                (true, Some("error"), format_error_line(&cleaned, fallback))
            } else if job && job_state.as_deref() == Some("question") {
                let raw = job_question
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .unwrap_or(summary);
                let cleaned = notification_text(masks, raw, true, false);
                (
                    true,
                    Some("asked"),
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
                    report.then_some("done"),
                    if cleaned.is_empty() {
                        fallback.to_owned()
                    } else {
                        cleaned
                    },
                )
            }
        };

        let category = if urgent {
            NotifyCategory::Attention
        } else if report {
            NotifyCategory::Completion
        } else {
            NotifyCategory::Reply
        };
        let quiet = match rules.map(|r| r.evaluate(category, row.duration_ms, at)) {
            Some(RuleDecision::Suppress) => return Ok(None),
            Some(RuleDecision::Deliver { quiet }) => quiet,
            None => false,
        };

        let look = bot_look(tx, &bot_id).await?;
        Ok(Some(sounds.payload(
            Alert {
                title: &title,
                subtitle: None,
                body: &body,
                look: look.as_deref(),
                stage,
                request: None,
                quiet,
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
        let tz = opts["timeZone"].as_str().unwrap_or("Asia/Shanghai");
        let zone = core_domain::zone::Zone::parse(tz)
            .or_else(|_| core_domain::zone::Zone::parse("Asia/Shanghai"))?;
        let clock = zone.wall(at)?;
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
        rules: Option<&NotificationRules>,
        session: &str,
        event_id: &str,
        sounds: &Sounds,
        at: i64,
    ) -> Result<Option<Payload>> {
        let quiet = match rules.map(|r| r.evaluate(NotifyCategory::Attention, None, at)) {
            Some(RuleDecision::Suppress) => return Ok(None),
            Some(RuleDecision::Deliver { quiet }) => quiet,
            None => false,
        };
        let Some(row) = tx.push_cli_card(card_id, at).await? else {
            return Ok(None);
        };
        let summary_val: Value = match row.summary_enc.as_deref() {
            Some(raw) => self.cipher.decrypt_json(raw)?,
            None => Value::Null,
        };
        let extra: Value = match row.options_enc.as_deref() {
            Some(raw) => self.cipher.decrypt_json(raw)?,
            None => Value::Null,
        };
        let base = assess_cli_request(masks, &row.kind, &row.tool, &summary_val, &extra);
        let assessed = if row.worker_name.is_some() {
            assess_worker_request(masks, row.worker_name.as_deref(), &base)
        } else {
            base
        };
        let body = assessed.preview;
        let title = mobile_session_title(masks, row.session_title.as_deref().unwrap_or(""));
        let subtitle = row
            .device_name
            .as_deref()
            .and_then(|n| mobile_device_subtitle(masks, n, Some(&row.device_id)));
        Ok(Some(sounds.payload(
            Alert {
                title: &title,
                subtitle: subtitle.as_deref(),
                body: &body,
                look: None,
                stage: Some("needs_you"),
                request: Some(AlertRequest {
                    id: card_id,
                    kind: assessed.kind,
                    quick: assessed.quick,
                    command: assessed.command,
                    hash: None,
                }),
                quiet,
                target: Target::Cli {
                    session: &row.session_key,
                    completed: false,
                },
            },
            session,
            event_id,
            at,
        )?))
    }

    #[allow(clippy::too_many_arguments)]
    async fn cli_attention_alert(
        &self,
        tx: &mut PgRead,
        masks: &Masks,
        rules: Option<&NotificationRules>,
        session: &str,
        event_id: &str,
        sounds: &Sounds,
        at: i64,
    ) -> Result<Option<Payload>> {
        let Some((key, phase, decision_id, since)) = parse_cli_event(event_id) else {
            return Ok(None);
        };
        // Never replay stale (>2 min) CLI attention events across restarts.
        if at.saturating_sub(since) > 120_000 {
            return Ok(None);
        }
        let Some(row) = tx.push_cli_attention(&key, since).await? else {
            return Ok(None);
        };
        let category = if phase == "done" {
            NotifyCategory::Completion
        } else {
            NotifyCategory::Attention
        };
        let quiet = match rules.map(|r| r.evaluate(category, row.turn_duration_ms, at)) {
            Some(RuleDecision::Suppress) => return Ok(None),
            Some(RuleDecision::Deliver { quiet }) => quiet,
            None => false,
        };

        let mut decide_reason_enc: Option<String> = None;
        let active = match phase.as_str() {
            "done" | "asked" => {
                !matches!(row.state.as_str(), "running" | "waiting")
                    && row.turn_ended_at == since
                    && row.seen_at < since
                    && row.turn_reason.as_deref() != Some("interrupted")
            }
            "error" => {
                !matches!(row.state.as_str(), "running" | "waiting")
                    && row.turn_ended_at == since
                    && row.seen_at < since
                    && row.turn_reason.as_deref() == Some("error")
            }
            "decide" => {
                if let Some(reason_enc) = tx.push_cli_decide(&key, decision_id.as_deref()).await? {
                    decide_reason_enc = reason_enc;
                    true
                } else {
                    false
                }
            }
            "needs_you" => {
                row.online
                    && row.state == "waiting"
                    && !tx.push_cli_has_any_pending_request(&key, at).await?
            }
            _ => false,
        };
        if !active {
            return Ok(None);
        }

        let decrypted_preview = row
            .reply_enc
            .as_deref()
            .and_then(|enc| self.cipher.decrypt(enc).ok())
            .map(|s| notification_text(masks, s.as_str(), phase == "asked", phase == "done"))
            .unwrap_or_default();
        let body = match phase.as_str() {
            "error" => {
                let err_clean = row
                    .turn_error
                    .as_deref()
                    .map(|e| notification_text(masks, e, false, false))
                    .unwrap_or_default();
                format_error_line(&err_clean, "运行出错")
            }
            "decide" => {
                let cleaned = decide_reason_enc
                    .as_deref()
                    .and_then(|enc| self.cipher.decrypt(enc).ok())
                    .map(|raw| notification_text(masks, &raw, false, false))
                    .unwrap_or_default();
                if cleaned.is_empty() {
                    "需要你拍板决定".to_owned()
                } else {
                    cleaned
                }
            }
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
        let title = mobile_session_title(masks, row.session_title.as_deref().unwrap_or(""));
        let subtitle = row
            .device_name
            .as_deref()
            .and_then(|n| mobile_device_subtitle(masks, n, Some(&row.device_id)));
        Ok(Some(sounds.payload(
            Alert {
                title: &title,
                subtitle: subtitle.as_deref(),
                body: &body,
                look: None,
                stage: Some(phase.as_str()),
                request: None,
                quiet,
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
        let is_start = event.event.starts_with("live:start:");
        let is_urgent = event.event.starts_with("live:urgent:");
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
        let Some(dev) = tx
            .push_activity_device(event.version, &event.digest, session, seq, is_start, at)
            .await?
        else {
            return Ok(None);
        };

        let mut candidates: Vec<ActivityItem> = Vec::new();
        if dev.bot_enabled {
            self.collect_bot_activity(tx, masks, at, &mut candidates)
                .await?;
        }
        if dev.cli_enabled {
            self.collect_cli_activity(tx, masks, at, &mut candidates)
                .await?;
        }
        let (state, meta) = build_activity_state_meta(candidates, &dev.appearance);
        if is_start {
            if meta.waiting == 0 && meta.working == 0 {
                return Ok(None);
            }
            let title = state["items"]
                .as_array()
                .and_then(|a| a.first())
                .and_then(|v| v["title"].as_str())
                .unwrap_or("NexBot")
                .to_owned();
            let status_text = {
                let top = state["items"].as_array().and_then(|a| a.first());
                let phase = state["phase"].as_str().unwrap_or("working");
                let req_kind = top.and_then(|v| v["request"]["kind"].as_str());
                apns::activity_start_status(phase, req_kind)
            };
            return Ok(Some(apns::activity_start(
                state,
                at / 1000,
                session,
                &title,
                status_text,
                &event.digest,
            )?));
        }
        if end && (meta.waiting > 0 || meta.working > 0) {
            return Ok(None);
        }
        let priority = if is_urgent { 10 } else { 5 };
        Ok(Some(apns::activity_with_priority(
            state,
            at / 1000,
            end,
            &event.digest,
            priority,
        )?))
    }

    async fn collect_bot_activity(
        &self,
        tx: &mut PgRead,
        masks: &Masks,
        at: i64,
        out: &mut Vec<ActivityItem>,
    ) -> Result<()> {
        let mut represented_jobs: HashSet<String> = HashSet::new();

        // 1. Pending Bot approvals.
        for row in tx.push_activity_approvals(at).await? {
            if let Some(jid) = row.job_id {
                represented_jobs.insert(jid);
            }
            let assessed = assess_bot_approval(
                masks,
                &row.tool_name,
                &row.arguments_json,
                &row.authorization_snapshot_json,
            );
            let mut req = json!({
                "id": row.id,
                "kind": assessed.kind,
                "quick": assessed.quick,
                "command": assessed.command,
            });
            if !row.argument_hash.is_empty() {
                req["hash"] = json!(row.argument_hash);
            }
            out.push(ActivityItem {
                key: format!("bot:{}:approval:{}", row.bot_id, row.id),
                phase: "needs_you",
                rank: 10,
                title: format_bot_title(
                    masks,
                    &row.bot_name,
                    row.job_title.as_deref().or(row.routine_name.as_deref()),
                ),
                preview: assessed.preview,
                since: row.created_at,
                source: "bot",
                bot_id: Some(row.bot_id),
                team: None,
                request: Some(req),
                online: true,
            });
        }

        // 2. Active background jobs.
        for row in tx.push_activity_jobs().await? {
            if represented_jobs.contains(&row.job_id) {
                continue;
            }
            represented_jobs.insert(row.job_id.clone());
            if row.task_status == "awaiting_approval" {
                continue;
            }
            let stalled = matches!(row.task_status.as_str(), "needs_reconciliation" | "paused");
            out.push(ActivityItem {
                key: format!("bot:{}:job:{}", row.bot_id, row.job_id),
                phase: if stalled { "error" } else { "working" },
                rank: if stalled { 0 } else { 30 },
                title: format_bot_title(masks, &row.bot_name, Some(&row.job_title)),
                preview: if row.task_status == "paused" {
                    "任务已暂停，等待恢复".to_owned()
                } else if stalled {
                    "任务需要核对后继续".to_owned()
                } else {
                    String::new()
                },
                since: if stalled {
                    row.activity_at
                } else {
                    row.started_at
                },
                source: "bot",
                bot_id: Some(row.bot_id),
                team: None,
                request: None,
                online: true,
            });
        }

        // 3. Unread recent latest job-report per active job.
        let alert_since = at.saturating_sub(ALERT_REPORT_MAX_AGE_MS);
        let done_since = at.saturating_sub(DONE_REPORT_MAX_AGE_MS);
        for row in tx.push_activity_job_reports(alert_since).await? {
            if represented_jobs.contains(&row.job_id) {
                continue;
            }
            if matches!(row.state.as_str(), "ready" | "dropped") && row.reported_at < done_since {
                continue;
            }
            represented_jobs.insert(row.job_id);
            let (phase, rank, preview) = match row.state.as_str() {
                "failed" | "blocked" => {
                    let fb = if row.state == "blocked" {
                        "任务暂时受阻"
                    } else {
                        "运行出错"
                    };
                    let raw = if row.state == "failed" {
                        std::borrow::Cow::Owned(core_domain::domains::routines::failure(
                            &row.summary,
                        ))
                    } else {
                        std::borrow::Cow::Borrowed(row.summary.as_str())
                    };
                    (
                        "error",
                        0,
                        format_error_line(&notification_text(masks, &raw, false, false), fb),
                    )
                }
                "question" => {
                    let raw = row
                        .question
                        .as_deref()
                        .filter(|s| !s.is_empty())
                        .unwrap_or(&row.summary);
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
                    let p = notification_text(masks, &row.summary, false, true);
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
                key: format!("bot:{}:report:{}", row.bot_id, row.message_id),
                phase,
                rank,
                title: format_bot_title(masks, &row.bot_name, Some(&row.job_title)),
                preview,
                since: row.reported_at,
                source: "bot",
                bot_id: Some(row.bot_id),
                team: None,
                request: None,
                online: true,
            });
        }

        // 4. Unread recent latest routine-report per routine.
        for row in tx
            .push_activity_routine_reports(alert_since, done_since)
            .await?
        {
            let is_err = row.kind == "error" || row.task_status.as_deref() == Some("failed");
            let heading = routine_heading(&row.content);
            let stripped = strip_report_heading(&row.content);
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
                key: format!("bot:{}:report:{}", row.bot_id, row.message_id),
                phase: if is_err { "error" } else { "done" },
                rank: if is_err { 0 } else { 20 },
                title: format_bot_title(
                    masks,
                    &row.bot_name,
                    row.routine_name.as_deref().or(heading),
                ),
                preview,
                since: row.reported_at,
                source: "bot",
                bot_id: Some(row.bot_id),
                team: None,
                request: None,
                online: true,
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
        let empty_live = HashMap::new();
        let empty_watched = HashSet::new();
        let output = tx
            .compute_cli_attention(&core_store::domains::cli_sessions::AttentionInput {
                now_ms: at,
                boot_ms: 0,
                online_devices: None,
                live_sessions: &empty_live,
                watched_keys: Some(&empty_watched),
                cipher: Some(&self.cipher),
                masks: Some(masks),
            })
            .await?;
        let Some(sessions) = output.frame["sessions"].as_array() else {
            return Ok(());
        };
        for v in sessions {
            if v.get("dispatch").is_some() {
                continue;
            }
            // Only mobile-eligible main sessions receive `mobileTitle` from compute_cli_attention.
            let Some(title) = v["mobileTitle"].as_str() else {
                continue;
            };
            let Some(key) = v["key"].as_str() else {
                continue;
            };
            let (phase, rank) = match v["phase"].as_str().unwrap_or("") {
                "error" => ("error", 0),
                "needs_you" => ("needs_you", 10),
                "decide" => ("decide", 11),
                "asked" => ("asked", 15),
                "done" => ("done", 20),
                "working" => ("working", 30),
                _ => continue,
            };
            let since = v["since"].as_i64().unwrap_or(at);
            let raw_preview = v["mobilePreview"].as_str().unwrap_or("");
            let preview = match phase {
                "working" => String::new(),
                "error" => format_error_line(raw_preview, "运行出错"),
                "decide" => {
                    if raw_preview.is_empty() {
                        "需要你拍板决定".to_owned()
                    } else {
                        raw_preview.to_owned()
                    }
                }
                "asked" => {
                    if raw_preview.is_empty() {
                        "有个问题等你确认".to_owned()
                    } else {
                        raw_preview.to_owned()
                    }
                }
                "done" => {
                    if raw_preview.is_empty() {
                        "查看最新回复".to_owned()
                    } else {
                        raw_preview.to_owned()
                    }
                }
                _ => {
                    if raw_preview.is_empty() {
                        "需要你确认一下".to_owned()
                    } else {
                        raw_preview.to_owned()
                    }
                }
            };
            let device_id = key.split(':').next().unwrap_or("");
            let is_online = output.online_devices.contains(device_id);
            out.push(ActivityItem {
                key: key.to_owned(),
                phase,
                rank,
                title: title.to_owned(),
                preview,
                since,
                source: "agent",
                bot_id: None,
                team: v.get("mobileTeam").cloned(),
                request: (phase == "needs_you")
                    .then(|| v.get("request").cloned())
                    .flatten(),
                online: is_online,
            });
        }
        Ok(())
    }
}

#[derive(Clone)]
struct ActivityItem {
    key: String,
    phase: &'static str,
    rank: i32,
    title: String,
    preview: String,
    since: i64,
    source: &'static str,
    bot_id: Option<String>,
    team: Option<Value>,
    request: Option<Value>,
    online: bool,
}

struct ActivityStateMeta {
    waiting: usize,
    working: usize,
    waiting_sig: String,
    has_online_active: bool,
}

fn build_activity_state_meta(
    mut candidates: Vec<ActivityItem>,
    appearance: &str,
) -> (Value, ActivityStateMeta) {
    candidates.sort_by(|a, b| {
        a.rank
            .cmp(&b.rank)
            .then_with(|| b.since.cmp(&a.since))
            .then_with(|| a.key.cmp(&b.key))
    });

    let mut working: usize = 0;
    let mut unread: usize = 0;
    let mut waiting: usize = 0;
    let mut has_online_active = false;
    let mut waiting_parts: Vec<String> = Vec::new();
    for item in &candidates {
        match item.phase {
            "working" => {
                working += 1;
                if item.online {
                    has_online_active = true;
                }
            }
            "done" => unread += 1,
            "error" | "needs_you" | "decide" | "asked" => {
                waiting += 1;
                if item.online {
                    has_online_active = true;
                }
                let req_id = item
                    .request
                    .as_ref()
                    .and_then(|r| r["id"].as_str())
                    .unwrap_or("");
                waiting_parts.push(format!("{}:{}:{}", item.key, item.phase, req_id));
            }
            _ => {}
        }
    }
    waiting_parts.sort();
    let waiting_sig = waiting_parts.join("|");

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
            if let Some(team) = &v.team {
                row["team"] = team.clone();
            }
            if v.phase == "needs_you"
                && let Some(req) = &v.request
            {
                row["request"] = req.clone();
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
    if matches!(appearance, "light" | "dark") {
        state["theme"] = json!(appearance);
    }
    (
        state,
        ActivityStateMeta {
            waiting,
            working,
            waiting_sig,
            has_online_active,
        },
    )
}

async fn bot_look(tx: &mut PgRead, bot_id: &str) -> Result<Option<String>> {
    let (saved, first_id) = tx.push_bot_appearance(bot_id).await?;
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
        let form = core_domain::domains::vault::form(&json!({
            "fields": [
                {"key": "token", "label": "令牌", "type": "password", "required": true},
                {"key": "joined", "label": "拼接口令", "type": "password", "required": false}
            ]
        }))
        .unwrap();
        let values = core_domain::domains::vault::merge(
            &form,
            &json!({"token": "topsecret-9988", "joined": "结论：secret9988"}),
            None,
        )
        .unwrap();
        masks.include(&values);
        assert_eq!(
            notification_text(&masks, "token is topsecret-9988", false, false),
            ""
        );
        assert_eq!(
            notification_text(&masks, "结论：\nsecret9988", false, true),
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
                     INSERT INTO app.devices(wid,id,workspace_id,owner_user_id,name,platform,protocol_version,status,capabilities_json,created_at,version,connection)
                       VALUES(app.current_wid(),'dev1','personal','local-owner','开发机','macos','1','bound','[]',1,1,'11111111-1111-1111-1111-111111111111');
                     INSERT INTO app.cli_links(wid,device_id,socket)
                       VALUES(app.current_wid(),'dev1','11111111-1111-1111-1111-111111111111');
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
            assert_eq!(card_json["aps"]["alert"]["subtitle"], "等你批准 · 开发机");
            assert_eq!(card_json["stage"], "needs_you");
            assert_eq!(card_json["request"]["id"], "card1");
            assert_eq!(card_json["request"]["kind"], "permission");
            assert_eq!(card_json["aps"]["interruption-level"], "time-sensitive");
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

    #[tokio::test]
    async fn cli_filters_stale_turns_team_held_waiting_and_subsession_or_worker_cards() {
        isolated(|db| async move {
            let store = db.store().await;
            let (job, _) = workspace(db.wid, 1);
            let fence = job.claim(&store, &call()).await.unwrap();
            let cipher = WorkspaceCipher::from_root(&[7; 32], None).unwrap();
            let vault = VaultKey::from_root(&[7; 32], None).unwrap();
            let now = now_ms();
            let ended = now - 30_000;
            let exp = now + 600_000;
            let req_summary = cipher.encrypt_json(&json!({"summary":"读取配置"})).unwrap();
            db.seed(
                &store,
                &job,
                &fence,
                &format!(
                    "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
                     INSERT INTO app.users(wid,id,status) VALUES(app.current_wid(),'local-owner','active');
                     INSERT INTO app.devices(wid,id,workspace_id,owner_user_id,name,platform,protocol_version,status,capabilities_json,created_at,version,connection)
                       VALUES(app.current_wid(),'dev1','personal','local-owner','办公电脑','macos','1','bound','[]',1,1,'22222222-2222-2222-2222-222222222222');
                     INSERT INTO app.cli_links(wid,device_id,socket)
                       VALUES(app.current_wid(),'dev1','22222222-2222-2222-2222-222222222222');
                     INSERT INTO app.cli_agent_sessions(wid,key,device_id,engine,native_id,config_dir,cwd,title,state,derived,last_activity_at,first_seen_at,updated_at) VALUES
                       (app.current_wid(),'dev1:pi:turn','dev1','pi','turn','','/src','主会话','idle',false,{now},1,{now}),
                       (app.current_wid(),'dev1:pi:held','dev1','pi','held','','/src','托管会话','waiting',false,{now},1,{now}),
                       (app.current_wid(),'dev1:pi:derived','dev1','pi','derived','','/src','派生会话','waiting',true,{now},1,{now}),
                       (app.current_wid(),'dev1:pi:side','dev1','pi','side','','/src','侧会话','waiting',false,{now},1,{now}),
                       (app.current_wid(),'dev1:pi:worker','dev1','pi','worker','','/src','工人会话','waiting',false,{now},1,{now});
                     INSERT INTO app.cli_session_attention(wid,session_key,workspace_id,owner_user_id,phase,phase_since,turn_ended_at,turn_reason,seen_at)
                       VALUES(app.current_wid(),'dev1:pi:turn','personal','local-owner','done',{ended},{ended},'end',500);
                     INSERT INTO app.cli_agent_workbench(wid,id,session_key,device_id,engine,kind,created_at,updated_at)
                       VALUES(app.current_wid(),'wb-side','dev1:pi:side','dev1','pi','side',1,1);
                     INSERT INTO app.cli_team_runs(wid,id,lead_key,device_id,title,cwd,limits_json,status,created_at,updated_at)
                       VALUES(app.current_wid(),'tr-1','dev1:pi:turn','dev1','协作','/src','{{}}','active',1,1);
                     INSERT INTO app.cli_team_workers(wid,id,run_id,name,engine,device_id,session_key,cwd,permissions,status,created_at,updated_at)
                       VALUES(app.current_wid(),'tw-1','tr-1','w1','pi','dev1','dev1:pi:worker','/src','default','active',1,1);
                     INSERT INTO app.cli_agent_requests(wid,id,session_key,kind,tool,summary_json,status,team_held,created_at,expires_at) VALUES
                       (app.current_wid(),'req-held','dev1:pi:held','permission','read','{req_summary}','pending',true,{now},{exp}),
                       (app.current_wid(),'card-derived','dev1:pi:derived','permission','read','{req_summary}','pending',false,{now},{exp}),
                       (app.current_wid(),'card-side','dev1:pi:side','permission','read','{req_summary}','pending',false,{now},{exp}),
                       (app.current_wid(),'card-worker','dev1:pi:worker','permission','read','{req_summary}','pending',false,{now},{exp});"
                ),
            )
            .await;

            let token = "ef".repeat(32);
            let live_token = "01".repeat(32);
            let version = Uuid::new_v4();
            let reg = Registration::parse(
                &json!({
                    "token": token,
                    "activityToken": live_token,
                    "activityBotEnabled": false,
                    "activityCliEnabled": true,
                    "platform": "ios",
                    "environment": "sandbox",
                    "bundleId": "cn.example.app",
                    "cliEnabled": true,
                    "replyMode": "all",
                    "replyBotIds": []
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
            let base = PushRef {
                channel: Channel::Apns,
                version,
                digest: hash(&token),
                event: String::new(),
                expires_ms: exp,
            };

            // 1. Stale turn (mismatched since or >2 min old) is suppressed; exact recent turn fires while idle.
            assert!(
                reader
                    .current(
                        &job,
                        &PushRef {
                            event: format!("dev1:pi:turn:done:{}", ended - 10_000),
                            ..base.clone()
                        },
                        "sess-1",
                        &sounds,
                        &call()
                    )
                    .await
                    .unwrap()
                    .is_none()
            );
            assert!(
                reader
                    .current(
                        &job,
                        &PushRef {
                            event: format!("dev1:pi:turn:done:{ended}"),
                            ..base.clone()
                        },
                        "sess-1",
                        &sounds,
                        &call()
                    )
                    .await
                    .unwrap()
                    .is_some()
            );
            // Once a new turn starts (state='running'), even exact turn_ended_at is suppressed.
            db.seed(
                &store,
                &job,
                &fence,
                "UPDATE app.cli_agent_sessions SET state='running' WHERE wid=app.current_wid() AND key='dev1:pi:turn'",
            )
            .await;
            assert!(
                reader
                    .current(
                        &job,
                        &PushRef {
                            event: format!("dev1:pi:turn:done:{ended}"),
                            ..base.clone()
                        },
                        "sess-1",
                        &sounds,
                        &call()
                    )
                    .await
                    .unwrap()
                    .is_none()
            );

            // 2. Waiting session with only a team_held request does NOT trigger needs_you alert;
            // unheld worker card forwards onto the lead session in Live Activity and APNs.
            assert!(
                reader
                    .current(
                        &job,
                        &PushRef {
                            event: format!("dev1:pi:held:needs_you:{ended}"),
                            ..base.clone()
                        },
                        "sess-1",
                        &sounds,
                        &call()
                    )
                    .await
                    .unwrap()
                    .is_none()
            );
            let act = reader
                .current(
                    &job,
                    &PushRef {
                        channel: Channel::Activity,
                        version,
                        digest: hash(&live_token),
                        event: "live:update:0".into(),
                        expires_ms: exp,
                    },
                    "sess-1",
                    &sounds,
                    &call(),
                )
                .await
                .unwrap()
                .expect("activity renders");
            let act_json: Value = serde_json::from_str(&act.body).unwrap();
            // `dev1:pi:held` is NOT waiting; `dev1:pi:turn` has 1 forwarded worker card.
            assert_eq!(act_json["aps"]["content-state"]["waiting"], 1);
            assert_eq!(act_json["aps"]["content-state"]["items"][0]["key"], "dev1:pi:turn");
            assert_eq!(
                act_json["aps"]["content-state"]["items"][0]["preview"],
                "工人 w1：允许读取文件：读取配置"
            );

            // 3. Derived sub-session and side workbench cards are blocked, while unheld team worker
            // card forwards onto its lead session with "工人 w1：" prefix.
            for card in ["card:card-derived", "card:card-side"] {
                assert!(
                    reader
                        .current(
                            &job,
                            &PushRef {
                                event: card.into(),
                                ..base.clone()
                            },
                            "sess-1",
                            &sounds,
                            &call()
                        )
                        .await
                        .unwrap()
                        .is_none(),
                    "{card} must be filtered"
                );
            }
            let worker_card = reader
                .current(
                    &job,
                    &PushRef {
                        event: "card:card-worker".into(),
                        ..base.clone()
                    },
                    "sess-1",
                    &sounds,
                    &call(),
                )
                .await
                .unwrap()
                .expect("unheld worker card must forward to lead");
            let worker_json: Value = serde_json::from_str(&worker_card.body).unwrap();
            assert_eq!(worker_json["cliSessionKey"], "dev1:pi:turn");
            assert_eq!(worker_json["aps"]["alert"]["title"], "主会话");
            assert_eq!(
                worker_json["aps"]["alert"]["body"],
                "工人 w1：允许读取文件：读取配置"
            );
        })
        .await;
    }

    #[tokio::test]
    async fn live_activity_matches_attention_and_ignores_last_activity_churn() {
        isolated(|db| async move {
            let store = db.store().await;
            let (job, _) = workspace(db.wid, 1);
            let fence = job.claim(&store, &call()).await.unwrap();
            let cipher = WorkspaceCipher::from_root(&[17; 32], None).unwrap();
            let vault = VaultKey::from_root(&[17; 32], None).unwrap();
            let now = now_ms();
            let exp = now + 600_000;
            let stable_since = now - 45_000;
            let reply_enc = cipher.encrypt("结论：已完成接口重构。").unwrap();
            db.seed(
                &store,
                &job,
                &fence,
                &format!(
                    "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
                     INSERT INTO app.users(wid,id,status) VALUES(app.current_wid(),'local-owner','active');
                     INSERT INTO app.devices(wid,id,workspace_id,owner_user_id,name,platform,protocol_version,status,capabilities_json,created_at,version,connection)
                       VALUES(app.current_wid(),'dev1','personal','local-owner','开发机','macos','1','bound','[]',1,1,'33333333-3333-3333-3333-333333333333');
                     INSERT INTO app.cli_links(wid,device_id,socket)
                       VALUES(app.current_wid(),'dev1','33333333-3333-3333-3333-333333333333');
                     INSERT INTO app.cli_agent_sessions(wid,key,device_id,engine,native_id,config_dir,cwd,title,state,derived,last_activity_at,first_seen_at,updated_at) VALUES
                       (app.current_wid(),'dev1:pi:lead','dev1','pi','lead','','/src','重构主会话','idle',false,{now},1,{now}),
                       (app.current_wid(),'dev1:pi:w1','dev1','pi','w1','','/src','工人1','running',false,{now},1,{now}),
                       (app.current_wid(),'dev1:pi:done','dev1','pi','done','','/src','已完成会话','idle',false,{now},1,{now});
                     INSERT INTO app.cli_session_attention(wid,session_key,workspace_id,owner_user_id,phase,phase_since,turn_ended_at,turn_reason,seen_at,asked,reply) VALUES
                       (app.current_wid(),'dev1:pi:lead','personal','local-owner','working',{stable_since},NULL,NULL,0,false,NULL),
                       (app.current_wid(),'dev1:pi:done','personal','local-owner','done',{stable_since},{stable_since},'end',0,false,'{reply_enc}');
                     INSERT INTO app.cli_team_runs(wid,id,lead_key,device_id,title,cwd,limits_json,status,created_at,updated_at)
                       VALUES(app.current_wid(),'tr-live','dev1:pi:lead','dev1','协作','/src','{{}}','active',{stable_since},{stable_since});
                     INSERT INTO app.cli_team_workers(wid,id,run_id,name,engine,device_id,session_key,cwd,permissions,status,parked,created_at,updated_at)
                       VALUES(app.current_wid(),'tw-live','tr-live','w1','pi','dev1','dev1:pi:w1','/src','default','active',false,{stable_since},{stable_since});
                     INSERT INTO app.cli_team_tasks(wid,id,run_id,worker_id,title,spec,status,created_at,updated_at)
                       VALUES(app.current_wid(),'tt-live','tr-live','tw-live','任务','spec','running',{stable_since},{stable_since});
                     INSERT INTO app.cli_team_dispatches(wid,id,task_id,worker_id,status,created_at,updated_at)
                       VALUES(app.current_wid(),'td-live','tt-live','tw-live','running',{stable_since},{stable_since});"
                ),
            )
            .await;

            let token = "12".repeat(32);
            let live_token = "34".repeat(32);
            let version = Uuid::new_v4();
            let reg = Registration::parse(
                &json!({
                    "token": token,
                    "activityToken": live_token,
                    "activityBotEnabled": false,
                    "activityCliEnabled": true,
                    "platform": "ios",
                    "environment": "sandbox",
                    "bundleId": "cn.example.app",
                    "cliEnabled": true,
                    "replyMode": "all",
                    "replyBotIds": []
                }),
                "cn.example.app",
            )
            .unwrap();
            let mut tx = store.write(&job, &fence).await.unwrap();
            tx.register_push("sess-live", &client(), &reg, &cipher, version)
                .await
                .unwrap();
            tx.commit().await.unwrap();

            let reader = Authoritative::new(store.clone(), cipher, vault);
            let sounds = Sounds::default();
            let live_ref = PushRef {
                channel: Channel::Activity,
                version,
                digest: hash(&live_token),
                event: "live:update:0".into(),
                expires_ms: exp,
            };

            let p1 = reader
                .current(&job, &live_ref, "sess-live", &sounds, &call())
                .await
                .unwrap()
                .expect("activity renders");
            let j1: Value = serde_json::from_str(&p1.body).unwrap();
            let state1 = &j1["aps"]["content-state"];
            assert_eq!(state1["working"], 1);
            assert_eq!(state1["unread"], 1);
            assert_eq!(state1["items"][0]["key"], "dev1:pi:done");
            assert_eq!(state1["items"][0]["preview"], "结论：已完成接口重构。");
            assert_eq!(state1["items"][0]["since"], stable_since);
            assert_eq!(state1["items"][1]["key"], "dev1:pi:lead");
            assert_eq!(state1["items"][1]["since"], stable_since);
            assert_eq!(state1["items"][1]["team"], json!({"total": 1, "done": 0}));

            // Advancing ONLY last_activity_at must produce the exact same content-state
            // and schedule_activity must produce ZERO new outbox updates (activity_seq stays 1)!
            let mut tx = store.write(&job, &fence).await.unwrap();
            let devs = tx.activity_devices("cn.example.app").await.unwrap();
            tx.schedule_activity(&devs[0], state1, now).await.unwrap();
            tx.commit().await.unwrap();

            db.seed(
                &store,
                &job,
                &fence,
                &format!(
                    "UPDATE app.cli_agent_sessions SET last_activity_at = {} WHERE wid = app.current_wid()",
                    now + 5_000
                ),
            )
            .await;

            let live_ref_seq1 = PushRef {
                event: "live:update:1".into(),
                ..live_ref
            };
            let p2 = reader
                .current(&job, &live_ref_seq1, "sess-live", &sounds, &call())
                .await
                .unwrap()
                .expect("activity renders at seq 1");
            let j2: Value = serde_json::from_str(&p2.body).unwrap();
            let state2 = &j2["aps"]["content-state"];
            assert_eq!(
                state1, state2,
                "last_activity_at-only change must not alter Live Activity content-state"
            );
            let mut tx = store.write(&job, &fence).await.unwrap();
            let devs2 = tx.activity_devices("cn.example.app").await.unwrap();
            tx.schedule_activity(&devs2[0], state2, now + 5_000).await.unwrap();
            assert!(
                tx.push_activity_device(version, &hash(&live_token), "sess-live", Some(1), false, now)
                    .await
                    .unwrap()
                    .is_some(),
                "identical content-state after last_activity_at churn must not bump activity_seq"
            );
            tx.commit().await.unwrap();

            // Also verify APNs alert for done reads real conclusion even with empty cli_mobile_pending,
            // and rejects >2min stale events.
            let done_ref = PushRef {
                channel: Channel::Apns,
                version,
                digest: hash(&token),
                event: format!("dev1:pi:done:done:{stable_since}"),
                expires_ms: exp,
            };
            let done_alert = reader
                .current(&job, &done_ref, "sess-live", &sounds, &call())
                .await
                .unwrap()
                .expect("done alert renders real conclusion");
            let done_json: Value = serde_json::from_str(&done_alert.body).unwrap();
            assert_eq!(done_json["aps"]["alert"]["body"], "结论：已完成接口重构。");

            let stale_since = now - 180_000;
            db.seed(
                &store,
                &job,
                &fence,
                &format!(
                    "UPDATE app.cli_session_attention SET turn_ended_at = {stale_since}, phase_since = {stale_since}
                     WHERE wid = app.current_wid() AND session_key = 'dev1:pi:done'"
                ),
            )
            .await;
            let stale_ref = PushRef {
                event: format!("dev1:pi:done:done:{stale_since}"),
                ..done_ref
            };
            assert!(
                reader
                    .current(&job, &stale_ref, "sess-live", &sounds, &call())
                    .await
                    .unwrap()
                    .is_none(),
                ">2min stale event must not deliver APNs alert on restart"
            );
        })
        .await;
    }

    #[tokio::test]
    async fn lock_screen_redacts_ips_fqdns_tech_hosts_failed_job_errors_and_secret_cards() {
        let mut masks = Masks::default();
        let form = core_domain::domains::vault::form(&json!({
            "fields": [{"key": "token", "label": "令牌", "type": "password", "required": true}]
        }))
        .unwrap();
        let values =
            core_domain::domains::vault::merge(&form, &json!({"token": "secret-val-9988"}), None)
                .unwrap();
        masks.include(&values);

        // 1. Device subtitle drops IPv4, FQDN, technical prefixes, emails, and vault secrets.
        for bad in [
            "10.0.1.24",
            "192.168.1.5",
            "Mac 10.20.30.40",
            "build.internal.example",
            "dev-a1b2c3d4",
            "node_deadbeef",
            "host-012345",
            "client-abcdef",
            "ops@corp.example",
            "secret-val-9988",
        ] {
            assert_eq!(mobile_device_subtitle(&masks, bad, None), None, "{bad}");
        }
        assert_eq!(
            mobile_device_subtitle(&masks, "Office MacBook.local", None).as_deref(),
            Some("Office MacBook")
        );
        for (input, expected) in [
            ("开发机1", Some("开发机1")),
            ("我的iPad", Some("我的iPad")),
            ("办公室iMac", Some("办公室iMac")),
            ("开发机1.local", Some("开发机1")),
            ("办公电脑.LOCAL", Some("办公电脑")),
        ] {
            assert_eq!(
                mobile_device_subtitle(&masks, input, None).as_deref(),
                expected,
                "{input}"
            );
        }

        // 2. extra["secret"] == true suppresses card summary even on non-secret kind/tool.
        assert_eq!(
            request_preview(
                &masks,
                "permission",
                "read",
                &json!({"summary": "读取数据库密码"}),
                &json!({"secret": true}),
            ),
            "允许使用密钥吗？"
        );

        // 3. Failed background job reports normalize raw upstream errors before APNs alert & Live Activity.
        isolated(|db| async move {
            let store = db.store().await;
            let (job, _) = workspace(db.wid, 1);
            let fence = job.claim(&store, &call()).await.unwrap();
            let cipher = WorkspaceCipher::from_root(&[8; 32], None).unwrap();
            let vault = VaultKey::from_root(&[8; 32], None).unwrap();
            let now = now_ms();
            let exp = now + 600_000;
            db.seed(
                &store,
                &job,
                &fence,
                &format!(
                    "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
                     INSERT INTO app.users(wid,id,status) VALUES(app.current_wid(),'local-owner','active');
                     INSERT INTO app.bots(wid,id,workspace_id,owner_user_id,status,name,created_at)
                       VALUES(app.current_wid(),'b1','personal','local-owner','active','财务助手',1);
                     INSERT INTO app.inbox(wid,bot_id,owner_id,read_seq,next_seq)
                       VALUES(app.current_wid(),'b1','local-owner',0,2);
                     INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,status,title)
                       VALUES(app.current_wid(),'c1','b1','local-owner','open','后台任务');
                     INSERT INTO app.tasks(wid,id,bot_id,owner_user_id,conversation_id,status,created_at,deadline_at,ended_at)
                       VALUES(app.current_wid(),'t1','b1','local-owner','c1','failed',{now},{exp},{now});
                     INSERT INTO app.agent_jobs(wid,id,bot_id,conversation_id,title,brief_json,source_key,created_at)
                       VALUES(app.current_wid(),'j1','b1','c1','拉取账单','{{}}','job:1',1);
                     INSERT INTO app.message(wid,id,bot_id,owner_id,seq,role,kind,source_key,content,created_ms,task_id,conversation_id)
                       VALUES(app.current_wid(),'m-fail','b1','local-owner',1,'system','error','job-report:rep1','后台任务「拉取账单」\nHTTP 502 ECONNREFUSED internal-upstream.local',{now},'t1','c1');
                     INSERT INTO app.agent_job_reports(wid,id,job_id,task_id,state,summary,automatic,message_id,created_at)
                       VALUES(app.current_wid(),'rep1','j1','t1','failed','HTTP 502 ECONNREFUSED internal-upstream.local',0,'m-fail',{now});"
                ),
            )
            .await;

            let token = "23".repeat(32);
            let live_token = "45".repeat(32);
            let version = Uuid::new_v4();
            let reg = Registration::parse(
                &json!({
                    "token": token,
                    "activityToken": live_token,
                    "activityBotEnabled": true,
                    "activityCliEnabled": false,
                    "platform": "ios",
                    "environment": "sandbox",
                    "bundleId": "cn.example.app",
                    "cliEnabled": false,
                    "replyMode": "all"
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

            let alert = reader
                .current(
                    &job,
                    &PushRef {
                        channel: Channel::Apns,
                        version,
                        digest: hash(&token),
                        event: "reply:m-fail".into(),
                        expires_ms: exp,
                    },
                    "sess-1",
                    &sounds,
                    &call(),
                )
                .await
                .unwrap()
                .expect("failed job alert renders");
            let alert_json: Value = serde_json::from_str(&alert.body).unwrap();
            let alert_body = alert_json["aps"]["alert"]["body"].as_str().unwrap();
            assert!(!alert_body.contains("ECONNREFUSED"));
            assert!(!alert_body.contains("internal-upstream"));
            assert!(!alert_body.is_empty());

            let act = reader
                .current(
                    &job,
                    &PushRef {
                        channel: Channel::Activity,
                        version,
                        digest: hash(&live_token),
                        event: "live:update:0".into(),
                        expires_ms: exp,
                    },
                    "sess-1",
                    &sounds,
                    &call(),
                )
                .await
                .unwrap()
                .expect("live activity renders");
            let act_json: Value = serde_json::from_str(&act.body).unwrap();
            let preview = act_json["aps"]["content-state"]["items"][0]["preview"]
                .as_str()
                .unwrap();
            assert!(!preview.contains("ECONNREFUSED"));
            assert!(!preview.contains("internal-upstream"));
            assert!(!preview.is_empty());
        })
        .await;
    }

    #[tokio::test]
    async fn external_group_child_conversations_are_filtered_from_apns_and_live_activity() {
        isolated(|db| async move {
            let store = db.store().await;
            let (job, _) = workspace(db.wid, 1);
            let fence = job.claim(&store, &call()).await.unwrap();
            let cipher = WorkspaceCipher::from_root(&[9; 32], None).unwrap();
            let vault = VaultKey::from_root(&[9; 32], None).unwrap();
            let digest = "b".repeat(64);
            let now = now_ms();
            let exp = now + 600_000;
            db.seed(
                &store,
                &job,
                &fence,
                &format!(
                    "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
                     INSERT INTO app.users(wid,id,status) VALUES(app.current_wid(),'local-owner','active');
                     INSERT INTO app.bots(wid,id,workspace_id,owner_user_id,status,name,created_at)
                       VALUES(app.current_wid(),'b1','personal','local-owner','active','协作助手',1);
                     INSERT INTO app.inbox(wid,bot_id,owner_id,read_seq,next_seq)
                       VALUES(app.current_wid(),'b1','local-owner',0,5);
                     INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,status,title) VALUES
                       (app.current_wid(),'c-group-root','b1','local-owner','open','外部群'),
                       (app.current_wid(),'c-group-apr','b1','local-owner','open','群子审批'),
                       (app.current_wid(),'c-group-run','b1','local-owner','open','群子任务'),
                       (app.current_wid(),'c-group-rep','b1','local-owner','open','群子报告'),
                       (app.current_wid(),'c-pub-root','b1','local-owner','open','公开话题'),
                       (app.current_wid(),'c-pub-routine','b1','local-owner','open','公开例行'),
                       (app.current_wid(),'c-priv-root','b1','local-owner','open','私聊话题'),
                       (app.current_wid(),'c-priv-rep','b1','local-owner','open','私聊子报告');
                     INSERT INTO app.agent_topics(wid,conversation_id,bot_id,audience,source_context,read_seq,created_at) VALUES
                       (app.current_wid(),'c-group-root','b1','private','{{\"chatType\":\"group\"}}',0,1),
                       (app.current_wid(),'c-pub-root','b1','public','{{}}',0,1),
                       (app.current_wid(),'c-priv-root','b1','private','{{\"chatType\":\"p2p\"}}',0,1);
                     INSERT INTO app.agent_topic_children(wid,conversation_id,root_conversation_id) VALUES
                       (app.current_wid(),'c-group-apr','c-group-root'),
                       (app.current_wid(),'c-group-run','c-group-root'),
                       (app.current_wid(),'c-group-rep','c-group-root'),
                       (app.current_wid(),'c-pub-routine','c-pub-root'),
                       (app.current_wid(),'c-priv-rep','c-priv-root');
                     INSERT INTO app.tasks(wid,id,bot_id,owner_user_id,conversation_id,status,created_at,deadline_at,ended_at) VALUES
                       (app.current_wid(),'t-ext-apr','b1','local-owner','c-group-apr','running',{now},{exp},NULL),
                       (app.current_wid(),'t-ext-run','b1','local-owner','c-group-run','running',{now},{exp},NULL),
                       (app.current_wid(),'t-ext-rep','b1','local-owner','c-group-rep','succeeded',{now},{exp},{now}),
                       (app.current_wid(),'t-pub-routine','b1','local-owner','c-pub-routine','succeeded',{now},{exp},{now}),
                       (app.current_wid(),'t-priv-rep','b1','local-owner','c-priv-rep','succeeded',{now},{exp},{now});
                     INSERT INTO app.runtime_sessions(wid,id,workspace_id,owner_user_id,conversation_id,bot_id,storage_key,sdk_version,format_version,status,created_at)
                       VALUES(app.current_wid(),'rs-ext','personal','local-owner','c-group-apr','b1','k','1','1','active',1);
                     INSERT INTO app.task_runs(wid,id,task_id,workspace_id,owner_user_id,conversation_id,bot_id,runtime_session_id,run_no,worker_instance_id,model_connection_id,model_connection_version,model_id,status,started_at)
                       VALUES(app.current_wid(),'run-ext','t-ext-apr','personal','local-owner','c-group-apr','b1','rs-ext',1,'w','m',1,'m','active',1);
                     INSERT INTO app.tool_calls(wid,id,task_id,run_id,workspace_id,owner_user_id,conversation_id,bot_id,runtime_session_id,assistant_entry_id,provider_tool_call_id,tool_name,tool_version,target_kind,target_id,arguments_json,canonical_envelope,argument_hash,status,created_at)
                       VALUES(app.current_wid(),'tc-ext','t-ext-apr','run-ext','personal','local-owner','c-group-apr','b1','rs-ext','e1','p1','device.exec','1','device','dev1','{{}}','{{}}','{digest}','awaiting_approval',{now});
                     INSERT INTO app.approvals(wid,id,tool_call_id,workspace_id,owner_user_id,argument_hash,bot_policy_version,status,created_at,expires_at,version)
                       VALUES(app.current_wid(),'apr-ext','tc-ext','personal','local-owner','{digest}',1,'pending',{now},{exp},1);
                     INSERT INTO app.agent_jobs(wid,id,bot_id,conversation_id,title,brief_json,source_key,created_at) VALUES
                       (app.current_wid(),'j-ext-run','b1','c-group-run','群后台运行中','{{}}','job:ext-run',1),
                       (app.current_wid(),'j-ext-rep','b1','c-group-rep','群后台报告','{{}}','job:ext-rep',1),
                       (app.current_wid(),'j-priv-rep','b1','c-priv-rep','私聊后台报告','{{}}','job:priv-rep',1);
                     INSERT INTO app.message(wid,id,bot_id,owner_id,seq,role,kind,source_key,content,created_ms,task_id,conversation_id) VALUES
                       (app.current_wid(),'m-ext-rep','b1','local-owner',1,'assistant','message','job-report:rep-ext','外部群子任务结论',{now},'t-ext-rep','c-group-rep'),
                       (app.current_wid(),'m-pub-routine','b1','local-owner',2,'assistant','message','routine-report:ro-pub','公开话题例行报告',{now},'t-pub-routine','c-pub-routine'),
                       (app.current_wid(),'m-priv-rep','b1','local-owner',3,'assistant','message','job-report:rep-priv','私聊子任务整理完成，结论：正常。',{now},'t-priv-rep','c-priv-rep');
                     INSERT INTO app.agent_job_reports(wid,id,job_id,task_id,state,summary,automatic,message_id,created_at) VALUES
                       (app.current_wid(),'rep-ext','j-ext-rep','t-ext-rep','ready','外部群子任务结论',0,'m-ext-rep',{now}),
                       (app.current_wid(),'rep-priv','j-priv-rep','t-priv-rep','ready','私聊子任务整理完成，结论：正常。',0,'m-priv-rep',{now});"
                ),
            )
            .await;

            let token = "67".repeat(32);
            let live_token = "89".repeat(32);
            let version = Uuid::new_v4();
            let reg = Registration::parse(
                &json!({
                    "token": token,
                    "activityToken": live_token,
                    "activityBotEnabled": true,
                    "activityCliEnabled": false,
                    "platform": "ios",
                    "environment": "sandbox",
                    "bundleId": "cn.example.app",
                    "cliEnabled": false,
                    "replyMode": "all"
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
            let base = PushRef {
                channel: Channel::Apns,
                version,
                digest: hash(&token),
                event: String::new(),
                expires_ms: exp,
            };

            // External group / public child alerts are all suppressed.
            for event in ["approval:apr-ext", "reply:m-ext-rep", "reply:m-pub-routine"] {
                assert!(
                    reader
                        .current(
                            &job,
                            &PushRef {
                                event: event.into(),
                                ..base.clone()
                            },
                            "sess-1",
                            &sounds,
                            &call(),
                        )
                        .await
                        .unwrap()
                        .is_none(),
                    "{event} from external child conversation must be filtered"
                );
            }

            // Private child conversation still renders APNs alert and Live Activity.
            assert!(
                reader
                    .current(
                        &job,
                        &PushRef {
                            event: "reply:m-priv-rep".into(),
                            ..base
                        },
                        "sess-1",
                        &sounds,
                        &call(),
                    )
                    .await
                    .unwrap()
                    .is_some()
            );

            let act = reader
                .current(
                    &job,
                    &PushRef {
                        channel: Channel::Activity,
                        version,
                        digest: hash(&live_token),
                        event: "live:update:0".into(),
                        expires_ms: exp,
                    },
                    "sess-1",
                    &sounds,
                    &call(),
                )
                .await
                .unwrap()
                .expect("live activity renders");
            let act_json: Value = serde_json::from_str(&act.body).unwrap();
            let items = act_json["aps"]["content-state"]["items"]
                .as_array()
                .unwrap();
            assert_eq!(items.len(), 1);
            assert_eq!(items[0]["key"], "bot:b1:report:m-priv-rep");
            assert_eq!(act_json["aps"]["content-state"]["waiting"], 0);
            assert_eq!(act_json["aps"]["content-state"]["working"], 0);
            assert_eq!(act_json["aps"]["content-state"]["unread"], 1);
        })
        .await;
    }

    #[tokio::test]
    async fn nexbot_secret_cards_and_extra_secret_hide_summary_on_lock_screen() {
        let masks = Masks::default();
        assert_eq!(
            request_preview(
                &masks,
                "permission",
                "nexbot:secret:confirm",
                &json!({"summary": "允许读取生产数据库密钥"}),
                &json!({"binding": "b-1"}),
            ),
            "允许使用密钥吗？"
        );
        assert_eq!(
            request_preview(
                &masks,
                "permission",
                "nexbot:secret:fill",
                &json!({"summary": "填写第三方登录凭证"}),
                &Value::Null,
            ),
            "请填写密钥"
        );
        assert_eq!(
            request_preview(
                &masks,
                "permission",
                "nexbot:secret:reveal",
                &json!({"summary": "查看明文令牌"}),
                &Value::Null,
            ),
            "允许使用密钥吗？"
        );
        assert_eq!(
            request_preview(
                &masks,
                "permission",
                "read",
                &json!({"summary": "查看机密配置"}),
                &json!({"secret": {"id": "sec-1", "name": "prod-key"}}),
            ),
            "允许使用密钥吗？"
        );
        assert_eq!(
            request_preview(
                &masks,
                "permission",
                "read",
                &json!({"summary": "读取普通说明"}),
                &json!({"secret": false}),
            ),
            "允许读取文件：读取普通说明"
        );

        isolated(|db| async move {
            let store = db.store().await;
            let (job, _) = workspace(db.wid, 1);
            let fence = job.claim(&store, &call()).await.unwrap();
            let cipher = WorkspaceCipher::from_root(&[10; 32], None).unwrap();
            let vault = VaultKey::from_root(&[10; 32], None).unwrap();
            let now = now_ms();
            let exp = now + 600_000;
            let confirm_summary = cipher
                .encrypt_json(&json!({"summary": "读取机密凭据列表"}))
                .unwrap();
            let confirm_opts = cipher.encrypt_json(&json!({"binding": "bind-1"})).unwrap();
            let fill_summary = cipher
                .encrypt_json(&json!({"summary": "录入新 API 密钥"}))
                .unwrap();
            let extra_summary = cipher
                .encrypt_json(&json!({"summary": "访问隐藏凭据内容"}))
                .unwrap();
            let extra_opts = cipher
                .encrypt_json(&json!({"secret": {"id": "sec-2"}}))
                .unwrap();
            db.seed(
                &store,
                &job,
                &fence,
                &format!(
                    "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
                     INSERT INTO app.users(wid,id,status) VALUES(app.current_wid(),'local-owner','active');
                     INSERT INTO app.devices(wid,id,workspace_id,owner_user_id,name,platform,protocol_version,status,capabilities_json,created_at,version,connection)
                       VALUES(app.current_wid(),'dev1','personal','local-owner','开发机','macos','1','bound','[]',1,1,'33333333-3333-3333-3333-333333333333');
                     INSERT INTO app.cli_links(wid,device_id,socket)
                       VALUES(app.current_wid(),'dev1','33333333-3333-3333-3333-333333333333');
                     INSERT INTO app.cli_agent_sessions(wid,key,device_id,engine,native_id,config_dir,cwd,title,state,last_activity_at,first_seen_at,updated_at)
                       VALUES(app.current_wid(),'dev1:pi:s1','dev1','pi','s1','','/src','排查脚本','waiting',{now},1,{now});
                     INSERT INTO app.cli_agent_requests(wid,id,session_key,kind,tool,summary_json,options_json,status,created_at,expires_at) VALUES
                       (app.current_wid(),'card-confirm','dev1:pi:s1','permission','nexbot:secret:confirm','{confirm_summary}','{confirm_opts}','pending',{now},{exp}),
                       (app.current_wid(),'card-fill','dev1:pi:s1','permission','nexbot:secret:fill','{fill_summary}',NULL,'pending',{now},{exp}),
                       (app.current_wid(),'card-extra','dev1:pi:s1','permission','read','{extra_summary}','{extra_opts}','pending',{now},{exp});"
                ),
            )
            .await;

            let token = "aa".repeat(32);
            let version = Uuid::new_v4();
            let reg = Registration::parse(
                &json!({
                    "token": token,
                    "platform": "ios",
                    "environment": "sandbox",
                    "bundleId": "cn.example.app",
                    "cliEnabled": true,
                    "replyMode": "all"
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
            let base = PushRef {
                channel: Channel::Apns,
                version,
                digest: hash(&token),
                event: String::new(),
                expires_ms: exp,
            };

            for (event, expected, leaked) in [
                ("card:card-confirm", "允许使用密钥吗？", "读取机密凭据列表"),
                ("card:card-fill", "请填写密钥", "录入新 API 密钥"),
                ("card:card-extra", "允许使用密钥吗？", "访问隐藏凭据内容"),
            ] {
                let payload = reader
                    .current(
                        &job,
                        &PushRef {
                            event: event.into(),
                            ..base.clone()
                        },
                        "sess-1",
                        &sounds,
                        &call(),
                    )
                    .await
                    .unwrap()
                    .expect("secret card renders fixed copy");
                let body_json: Value = serde_json::from_str(&payload.body).unwrap();
                let body = body_json["aps"]["alert"]["body"].as_str().unwrap();
                assert_eq!(body, expected, "{event}");
                assert!(!body.contains(leaked), "{event} leaked summary");
            }
        })
        .await;
    }

    #[tokio::test]
    async fn done_job_reports_stay_visible_for_12h_and_fetch_failed_normalizes() {
        isolated(|db| async move {
            let store = db.store().await;
            let (job, _) = workspace(db.wid, 1);
            let fence = job.claim(&store, &call()).await.unwrap();
            let cipher = WorkspaceCipher::from_root(&[11; 32], None).unwrap();
            let vault = VaultKey::from_root(&[11; 32], None).unwrap();
            let now = now_ms();
            let exp = now + 600_000;
            let two_hours_ago = now - 2 * 60 * 60 * 1000;
            let thirteen_hours_ago = now - 13 * 60 * 60 * 1000;
            db.seed(
                &store,
                &job,
                &fence,
                &format!(
                    "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
                     INSERT INTO app.users(wid,id,status) VALUES(app.current_wid(),'local-owner','active');
                     INSERT INTO app.bots(wid,id,workspace_id,owner_user_id,status,name,created_at)
                       VALUES(app.current_wid(),'b1','personal','local-owner','active','财务助手',1);
                     INSERT INTO app.inbox(wid,bot_id,owner_id,read_seq,next_seq)
                       VALUES(app.current_wid(),'b1','local-owner',0,4);
                     INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,status,title) VALUES
                       (app.current_wid(),'c-2h','b1','local-owner','open','两小时前任务'),
                       (app.current_wid(),'c-13h','b1','local-owner','open','十三小时前任务'),
                       (app.current_wid(),'c-fail','b1','local-owner','open','失败任务');
                     INSERT INTO app.tasks(wid,id,bot_id,owner_user_id,conversation_id,status,created_at,deadline_at,ended_at) VALUES
                       (app.current_wid(),'t-2h','b1','local-owner','c-2h','succeeded',{two_hours_ago},{exp},{two_hours_ago}),
                       (app.current_wid(),'t-13h','b1','local-owner','c-13h','succeeded',{thirteen_hours_ago},{exp},{thirteen_hours_ago}),
                       (app.current_wid(),'t-fail','b1','local-owner','c-fail','failed',{now},{exp},{now});
                     INSERT INTO app.agent_jobs(wid,id,bot_id,conversation_id,title,brief_json,source_key,created_at) VALUES
                       (app.current_wid(),'j-2h','b1','c-2h','日终对账','{{}}','job:2h',1),
                       (app.current_wid(),'j-13h','b1','c-13h','昨日汇总','{{}}','job:13h',1),
                       (app.current_wid(),'j-fail','b1','c-fail','行情拉取','{{}}','job:fail',1);
                     INSERT INTO app.message(wid,id,bot_id,owner_id,seq,role,kind,source_key,content,created_ms,task_id,conversation_id) VALUES
                       (app.current_wid(),'m-2h','b1','local-owner',1,'assistant','message','job-report:rep-2h','对账已完成，结论：账实相符。',{two_hours_ago},'t-2h','c-2h'),
                       (app.current_wid(),'m-13h','b1','local-owner',2,'assistant','message','job-report:rep-13h','昨日汇总已完成，结论：正常。',{thirteen_hours_ago},'t-13h','c-13h'),
                       (app.current_wid(),'m-fail','b1','local-owner',3,'system','error','job-report:rep-fail','后台任务「行情拉取」\nfetch failed: upstream 10.0.0.5',{now},'t-fail','c-fail');
                     INSERT INTO app.agent_job_reports(wid,id,job_id,task_id,state,summary,automatic,message_id,created_at) VALUES
                       (app.current_wid(),'rep-2h','j-2h','t-2h','ready','对账已完成，结论：账实相符。',0,'m-2h',{two_hours_ago}),
                       (app.current_wid(),'rep-13h','j-13h','t-13h','ready','昨日汇总已完成，结论：正常。',0,'m-13h',{thirteen_hours_ago}),
                       (app.current_wid(),'rep-fail','j-fail','t-fail','failed','fetch failed: upstream 10.0.0.5',0,'m-fail',{now});"
                ),
            )
            .await;

            let token = "bb".repeat(32);
            let live_token = "cc".repeat(32);
            let version = Uuid::new_v4();
            let reg = Registration::parse(
                &json!({
                    "token": token,
                    "activityToken": live_token,
                    "activityBotEnabled": true,
                    "activityCliEnabled": false,
                    "platform": "ios",
                    "environment": "sandbox",
                    "bundleId": "cn.example.app",
                    "cliEnabled": false,
                    "replyMode": "all"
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

            let alert = reader
                .current(
                    &job,
                    &PushRef {
                        channel: Channel::Apns,
                        version,
                        digest: hash(&token),
                        event: "reply:m-fail".into(),
                        expires_ms: exp,
                    },
                    "sess-1",
                    &sounds,
                    &call(),
                )
                .await
                .unwrap()
                .expect("failed job alert renders");
            let alert_json: Value = serde_json::from_str(&alert.body).unwrap();
            assert_eq!(alert_json["aps"]["alert"]["body"], "模型连接异常");

            let act = reader
                .current(
                    &job,
                    &PushRef {
                        channel: Channel::Activity,
                        version,
                        digest: hash(&live_token),
                        event: "live:update:0".into(),
                        expires_ms: exp,
                    },
                    "sess-1",
                    &sounds,
                    &call(),
                )
                .await
                .unwrap()
                .expect("live activity renders");
            let act_json: Value = serde_json::from_str(&act.body).unwrap();
            let items = act_json["aps"]["content-state"]["items"]
                .as_array()
                .unwrap();
            assert_eq!(items.len(), 2);
            assert_eq!(items[0]["key"], "bot:b1:report:m-fail");
            assert_eq!(items[0]["phase"], "error");
            assert_eq!(items[0]["preview"], "模型连接异常");
            assert_eq!(items[1]["key"], "bot:b1:report:m-2h");
            assert_eq!(items[1]["phase"], "done");
            assert_eq!(act_json["aps"]["content-state"]["waiting"], 1);
            assert_eq!(act_json["aps"]["content-state"]["unread"], 1);
        })
        .await;
    }

    #[tokio::test]
    async fn cli_needs_you_suppresses_when_card_pending_or_device_offline() {
        isolated(|db| async move {
            let store = db.store().await;
            let (job, _) = workspace(db.wid, 1);
            let fence = job.claim(&store, &call()).await.unwrap();
            let cipher = WorkspaceCipher::from_root(&[12; 32], None).unwrap();
            let vault = VaultKey::from_root(&[12; 32], None).unwrap();
            let now = now_ms();
            let exp = now + 600_000;
            let req_summary = cipher.encrypt_json(&json!({"summary": "读取文件"})).unwrap();
            db.seed(
                &store,
                &job,
                &fence,
                &format!(
                    "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
                     INSERT INTO app.users(wid,id,status) VALUES(app.current_wid(),'local-owner','active');
                     INSERT INTO app.devices(wid,id,workspace_id,owner_user_id,name,platform,protocol_version,status,capabilities_json,created_at,version,connection) VALUES
                       (app.current_wid(),'dev-on','personal','local-owner','在线开发机','macos','1','bound','[]',1,1,'44444444-4444-4444-4444-444444444444'),
                       (app.current_wid(),'dev-off','personal','local-owner','离线开发机','macos','1','bound','[]',1,1,'55555555-5555-5555-5555-555555555555');
                     INSERT INTO app.cli_links(wid,device_id,socket)
                       VALUES(app.current_wid(),'dev-on','44444444-4444-4444-4444-444444444444');
                     INSERT INTO app.cli_agent_sessions(wid,key,device_id,engine,native_id,config_dir,cwd,title,state,last_activity_at,first_seen_at,updated_at) VALUES
                       (app.current_wid(),'dev-on:pi:has-card','dev-on','pi','has-card','','/src','有卡会话','waiting',{now},1,{now}),
                       (app.current_wid(),'dev-on:pi:bare-wait','dev-on','pi','bare-wait','','/src','纯等待会话','waiting',{now},1,{now}),
                       (app.current_wid(),'dev-off:pi:offline-wait','dev-off','pi','offline-wait','','/src','离线会话','waiting',{now},1,{now});
                     INSERT INTO app.cli_agent_requests(wid,id,session_key,kind,tool,summary_json,status,created_at,expires_at) VALUES
                       (app.current_wid(),'card-on','dev-on:pi:has-card','permission','read','{req_summary}','pending',{now},{exp}),
                       (app.current_wid(),'card-off','dev-off:pi:offline-wait','permission','read','{req_summary}','pending',{now},{exp});"
                ),
            )
            .await;

            let token = "dd".repeat(32);
            let version = Uuid::new_v4();
            let reg = Registration::parse(
                &json!({
                    "token": token,
                    "platform": "ios",
                    "environment": "sandbox",
                    "bundleId": "cn.example.app",
                    "cliEnabled": true,
                    "replyMode": "all"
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
            let base = PushRef {
                channel: Channel::Apns,
                version,
                digest: hash(&token),
                event: String::new(),
                expires_ms: exp,
            };

            // 1. Online session with a visible pending card pushes the card only, never a duplicate generic needs_you.
            assert!(
                reader
                    .current(
                        &job,
                        &PushRef {
                            event: "card:card-on".into(),
                            ..base.clone()
                        },
                        "sess-1",
                        &sounds,
                        &call(),
                    )
                    .await
                    .unwrap()
                    .is_some()
            );
            assert!(
                reader
                    .current(
                        &job,
                        &PushRef {
                            event: format!("dev-on:pi:has-card:needs_you:{now}"),
                            ..base.clone()
                        },
                        "sess-1",
                        &sounds,
                        &call(),
                    )
                    .await
                    .unwrap()
                    .is_none()
            );

            // 2. Online waiting session with NO pending requests pushes generic needs_you.
            let bare = reader
                .current(
                    &job,
                    &PushRef {
                        event: format!("dev-on:pi:bare-wait:needs_you:{now}"),
                        ..base.clone()
                    },
                    "sess-1",
                    &sounds,
                    &call(),
                )
                .await
                .unwrap()
                .expect("online waiting session without cards renders needs_you");
            let bare_json: Value = serde_json::from_str(&bare.body).unwrap();
            assert_eq!(bare_json["aps"]["alert"]["body"], "需要你确认一下");

            // 3. Offline device (missing cli_links) suppresses both card and needs_you.
            for event in [
                "card:card-off".to_owned(),
                format!("dev-off:pi:offline-wait:needs_you:{now}"),
            ] {
                assert!(
                    reader
                        .current(
                            &job,
                            &PushRef {
                                event: event.clone(),
                                ..base.clone()
                            },
                            "sess-1",
                            &sounds,
                            &call(),
                        )
                        .await
                        .unwrap()
                        .is_none(),
                    "offline event {event} must be suppressed"
                );
            }
        })
        .await;
    }

    #[tokio::test]
    async fn cli_mobile_notify_filters_dispatches_detached_segments_and_team_bot_fork_ops() {
        isolated(|db| async move {
            let store = db.store().await;
            let (job, _) = workspace(db.wid, 1);
            let fence = job.claim(&store, &call()).await.unwrap();
            let cipher = WorkspaceCipher::from_root(&[13; 32], None).unwrap();
            let vault = VaultKey::from_root(&[13; 32], None).unwrap();
            let now = now_ms();
            let exp = now + 600_000;
            let req_summary = cipher.encrypt_json(&json!({"summary": "执行操作"})).unwrap();
            db.seed(
                &store,
                &job,
                &fence,
                &format!(
                    "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
                     INSERT INTO app.users(wid,id,status) VALUES(app.current_wid(),'local-owner','active');
                     INSERT INTO app.bots(wid,id,workspace_id,owner_user_id,status,name,created_at)
                       VALUES(app.current_wid(),'b1','personal','local-owner','active','助手',1);
                     INSERT INTO app.devices(wid,id,workspace_id,owner_user_id,name,platform,protocol_version,status,capabilities_json,created_at,version,connection)
                       VALUES(app.current_wid(),'dev1','personal','local-owner','开发机','macos','1','bound','[]',1,1,'66666666-6666-6666-6666-666666666666');
                     INSERT INTO app.cli_links(wid,device_id,socket)
                       VALUES(app.current_wid(),'dev1','66666666-6666-6666-6666-666666666666');
                     INSERT INTO app.cli_agent_sessions(wid,key,device_id,engine,native_id,config_dir,cwd,title,state,last_activity_at,first_seen_at,updated_at) VALUES
                       (app.current_wid(),'dev1:pi:root','dev1','pi','root','','/src','主会话','waiting',{now},1,{now}),
                       (app.current_wid(),'dev1:pi:disp','dev1','pi','disp','','/src','派发会话','waiting',{now},1,{now}),
                       (app.current_wid(),'dev1:pi:oldseg','dev1','pi','oldseg','','/src','离队旧段','waiting',{now},1,{now}),
                       (app.current_wid(),'dev1:pi:teamop','dev1','pi','teamop','','/src','团队启动','waiting',{now},1,{now}),
                       (app.current_wid(),'dev1:pi:botop','dev1','pi','botop','','/src','助手启动','waiting',{now},1,{now}),
                       (app.current_wid(),'dev1:pi:forkop','dev1','pi','forkop','','/src','分叉启动','waiting',{now},1,{now});
                     INSERT INTO app.cli_agent_workbench(wid,id,session_key,device_id,engine,kind,created_at,updated_at)
                       VALUES(app.current_wid(),'wb-main','dev1:pi:root','dev1','pi','main',1,1);
                     INSERT INTO app.cli_agent_workbench_segments(wid,workbench_id,seq,session_key,account_name,transition,created_at) VALUES
                       (app.current_wid(),'wb-main',1,'dev1:pi:oldseg','a1','initial',1),
                       (app.current_wid(),'wb-main',2,'dev1:pi:root','a2','handoff',2);
                     INSERT INTO app.bot_cli_dispatches(wid,id,bot_id,session_key,title,status,sent_at,created_at,updated_at)
                       VALUES(app.current_wid(),'bd-1','b1','dev1:pi:disp','后台派发','running',{now},{now},{now});
                     INSERT INTO app.cli_agent_ops(wid,id,device_id,session_key,op,args_json,status,created_by,created_at) VALUES
                       (app.current_wid(),'op-root','dev1','dev1:pi:root','start','{{\"forkFrom\":null}}','succeeded','user',1),
                       (app.current_wid(),'op-team','dev1','dev1:pi:teamop','start','{{}}','succeeded','team:run-1',1),
                       (app.current_wid(),'op-bot','dev1','dev1:pi:botop','start','{{}}','succeeded','bot:b1',1),
                       (app.current_wid(),'op-fork','dev1','dev1:pi:forkop','start','{{\"forkFrom\":\"dev1:pi:root\"}}','succeeded','user',1);
                     INSERT INTO app.cli_agent_requests(wid,id,session_key,kind,tool,summary_json,status,created_at,expires_at) VALUES
                       (app.current_wid(),'c-root','dev1:pi:root','permission','read','{req_summary}','pending',{now},{exp}),
                       (app.current_wid(),'c-disp','dev1:pi:disp','permission','read','{req_summary}','pending',{now},{exp}),
                       (app.current_wid(),'c-oldseg','dev1:pi:oldseg','permission','read','{req_summary}','pending',{now},{exp}),
                       (app.current_wid(),'c-teamop','dev1:pi:teamop','permission','read','{req_summary}','pending',{now},{exp}),
                       (app.current_wid(),'c-botop','dev1:pi:botop','permission','read','{req_summary}','pending',{now},{exp}),
                       (app.current_wid(),'c-forkop','dev1:pi:forkop','permission','read','{req_summary}','pending',{now},{exp});"
                ),
            )
            .await;

            let token = "ee".repeat(32);
            let live_token = "ff".repeat(32);
            let version = Uuid::new_v4();
            let reg = Registration::parse(
                &json!({
                    "token": token,
                    "activityToken": live_token,
                    "activityBotEnabled": false,
                    "activityCliEnabled": true,
                    "platform": "ios",
                    "environment": "sandbox",
                    "bundleId": "cn.example.app",
                    "cliEnabled": true,
                    "replyMode": "all",
                    "replyBotIds": []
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
            let base = PushRef {
                channel: Channel::Apns,
                version,
                digest: hash(&token),
                event: String::new(),
                expires_ms: exp,
            };

            // Positive control: active root session (even with forkFrom: null) renders card & Live Activity.
            assert!(
                reader
                    .current(
                        &job,
                        &PushRef {
                            event: "card:c-root".into(),
                            ..base.clone()
                        },
                        "sess-1",
                        &sounds,
                        &call(),
                    )
                    .await
                    .unwrap()
                    .is_some()
            );

            // Dispatched, detached-segment, team-started, bot-started, and forked sessions are all blocked.
            for card in [
                "card:c-disp",
                "card:c-oldseg",
                "card:c-teamop",
                "card:c-botop",
                "card:c-forkop",
            ] {
                assert!(
                    reader
                        .current(
                            &job,
                            &PushRef {
                                event: card.into(),
                                ..base.clone()
                            },
                            "sess-1",
                            &sounds,
                            &call(),
                        )
                        .await
                        .unwrap()
                        .is_none(),
                    "{card} must be blocked by mobile-notify rules"
                );
            }

            let act = reader
                .current(
                    &job,
                    &PushRef {
                        channel: Channel::Activity,
                        version,
                        digest: hash(&live_token),
                        event: "live:update:0".into(),
                        expires_ms: exp,
                    },
                    "sess-1",
                    &sounds,
                    &call(),
                )
                .await
                .unwrap()
                .expect("activity renders root only");
            let act_json: Value = serde_json::from_str(&act.body).unwrap();
            let items = act_json["aps"]["content-state"]["items"]
                .as_array()
                .unwrap();
            assert_eq!(items.len(), 1);
            assert_eq!(items[0]["key"], "dev1:pi:root");
        })
        .await;
    }

    #[tokio::test]
    async fn publish_and_mark_read_drive_outbox_unread_and_live_activity_refresh() {
        isolated(|db| async move {
            let store = db.store().await;
            store.enable_apns("cn.example.app");
            let (job, _) = workspace(db.wid, 1);
            let fence = job.claim(&store, &call()).await.unwrap();
            let cipher = WorkspaceCipher::from_root(&[14; 32], None).unwrap();
            let vault = VaultKey::from_root(&[14; 32], None).unwrap();
            let now = now_ms();
            let exp = now + 600_000;
            db.seed(
                &store,
                &job,
                &fence,
                &format!(
                    "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
                     INSERT INTO app.users(wid,id,status) VALUES(app.current_wid(),'fixture','active');
                     INSERT INTO app.bots(wid,id,workspace_id,owner_user_id,status,name,created_at)
                       VALUES(app.current_wid(),'b1','personal','fixture','active','测试助手',1);
                     INSERT INTO app.inbox(wid,bot_id,owner_id,read_seq,next_seq)
                       VALUES(app.current_wid(),'b1','fixture',0,1);
                     INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,status,title)
                       VALUES(app.current_wid(),'c1','b1','fixture','open','主对话');
                     INSERT INTO app.tasks(wid,id,bot_id,owner_user_id,conversation_id,status,created_at,deadline_at,ended_at)
                       VALUES(app.current_wid(),'t1','b1','fixture','c1','succeeded',{now},{exp},{now});
                     INSERT INTO app.agent_jobs(wid,id,bot_id,conversation_id,title,brief_json,source_key,created_at)
                       VALUES(app.current_wid(),'j1','b1','c1','每日巡检','{{}}','job:1',1);"
                ),
            )
            .await;

            let token = "12".repeat(32);
            let live_token = "34".repeat(32);
            let version = Uuid::new_v4();
            let reg = Registration::parse(
                &json!({
                    "token": token,
                    "activityToken": live_token,
                    "activityBotEnabled": true,
                    "activityCliEnabled": false,
                    "platform": "ios",
                    "environment": "sandbox",
                    "bundleId": "cn.example.app",
                    "cliEnabled": false,
                    "replyMode": "all"
                }),
                "cn.example.app",
            )
            .unwrap();
            let mut tx = store.write(&job, &fence).await.unwrap();
            tx.register_push("sess-1", &client(), &reg, &cipher, version)
                .await
                .unwrap();
            tx.commit().await.unwrap();

            // Publishing an assistant reply atomically enqueues an APNs outbox entry.
            let mut tx = store.write(&job, &fence).await.unwrap();
            let msg_id = tx
                .publish_chat(core_store::domains::conversations::Publication {
                    bot: "b1",
                    role: "assistant",
                    kind: "message",
                    content: "巡检已完成，一切正常。",
                    source: "answer:t1",
                    task: None,
                    conversation: Some("c1"),
                    sender: None,
                })
                .await
                .unwrap();
            let committed = tx.commit().await.unwrap();
            assert_eq!(committed.effects.len(), 1);

            let reader = Authoritative::new(store.clone(), cipher, vault);
            let sounds = Sounds::default();
            let reply_ref = PushRef {
                channel: Channel::Apns,
                version,
                digest: hash(&token),
                event: format!("reply:{msg_id}"),
                expires_ms: exp,
            };
            assert!(
                reader
                    .current(&job, &reply_ref, "sess-1", &sounds, &call())
                    .await
                    .unwrap()
                    .is_some()
            );

            // Marking the inbox read suppresses the alert before delivery.
            let mut tx = store.write(&job, &fence).await.unwrap();
            tx.mark_read("b1", None, 10).await.unwrap();
            tx.commit().await.unwrap();
            assert!(
                reader
                    .current(&job, &reply_ref, "sess-1", &sounds, &call())
                    .await
                    .unwrap()
                    .is_none()
            );

            // Live Activity refresh schedules once and stays idempotent on unchanged state.
            reader
                .refresh_activity(&job, &fence, "cn.example.app", &call())
                .await
                .unwrap();
            let seq_first: i64 = sqlx::query_scalar(
                "SELECT activity_seq FROM app.apns_devices WHERE wid=$1 AND token_hash=$2",
            )
            .bind(db.wid)
            .bind(hash(&token))
            .fetch_one(&db.admin)
            .await
            .unwrap();
            assert_eq!(seq_first, 1);

            reader
                .refresh_activity(&job, &fence, "cn.example.app", &call())
                .await
                .unwrap();
            let seq_second: i64 = sqlx::query_scalar(
                "SELECT activity_seq FROM app.apns_devices WHERE wid=$1 AND token_hash=$2",
            )
            .bind(db.wid)
            .bind(hash(&token))
            .fetch_one(&db.admin)
            .await
            .unwrap();
            assert_eq!(seq_second, 1);
        })
        .await;
    }

    #[tokio::test]
    async fn decide_preview_uses_sanitized_reason_in_attention_apns_and_live_activity() {
        isolated(|db| async move {
            let store = db.store().await;
            store.enable_apns("cn.example.app");
            let (job, _) = workspace(db.wid, 1);
            let fence = job.claim(&store, &call()).await.unwrap();
            let cipher = WorkspaceCipher::from_root(&[21; 32], None).unwrap();
            let vault = VaultKey::from_root(&[21; 32], None).unwrap();
            let now = now_ms();
            let exp = now + 600_000;
            let sock = Uuid::new_v4();
            let token = "56".repeat(32);
            let live_token = "78".repeat(32);
            let version = Uuid::new_v4();
            let reason = "审查 3 轮仍有 1 个 P1 问题：需要决定是否放行合并或再改一轮？";
            let reason_enc = cipher.encrypt(reason).unwrap();
            let unsafe_enc = cipher
                .encrypt("审查失败：api_key=sk_live_secret_998877 暴露在日志里")
                .unwrap();
            db.seed(
                &store,
                &job,
                &fence,
                &format!(
                    "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
                     INSERT INTO app.users(wid,id,status) VALUES(app.current_wid(),'fixture','active');
                     INSERT INTO app.devices(wid,id,workspace_id,owner_user_id,name,platform,protocol_version,status,capabilities_json,created_at,version,connection)
                       VALUES(app.current_wid(),'dev1','personal','fixture','开发机','macos','1','bound','[]',1,1,'{sock}');
                     INSERT INTO app.cli_links(wid,device_id,socket)
                       VALUES(app.current_wid(),'dev1','{sock}');
                     INSERT INTO app.cli_agent_sessions(wid,key,device_id,engine,native_id,config_dir,cwd,title,state,derived,last_activity_at,first_seen_at,updated_at)
                       VALUES(app.current_wid(),'dev1:pi:lead','dev1','pi','lead','','/repo','发布主会话','idle',false,{now},1,{now});
                     INSERT INTO app.cli_team_runs(wid,id,lead_key,device_id,title,cwd,limits_json,status,created_at,updated_at)
                       VALUES(app.current_wid(),'run-1','dev1:pi:lead','dev1','协作','/repo','{{}}','active',{now},{now});
                     INSERT INTO app.cli_team_workers(wid,id,run_id,name,engine,device_id,session_key,cwd,permissions,status,created_at,updated_at)
                       VALUES(app.current_wid(),'w-impl','run-1','impl','pi','dev1','dev1:pi:impl','/repo','default','active',{now},{now}),
                             (app.current_wid(),'w-rev','run-1','rev','pi','dev1','dev1:pi:rev','/repo','default','active',{now},{now});
                     INSERT INTO app.cli_team_reviews(wid,run_id,implementer,reviewer,phase,max_rounds,decision_id,decision_kind,decision_reason,updated_at)
                       VALUES(app.current_wid(),'run-1','w-impl','w-rev','needs_decision',3,'dec-1','fail','{reason_enc}',{now});"
                ),
            )
            .await;

            let reg = Registration::parse(
                &json!({
                    "token": token,
                    "activityToken": live_token,
                    "activityBotEnabled": false,
                    "activityCliEnabled": true,
                    "platform": "ios",
                    "environment": "sandbox",
                    "bundleId": "cn.example.app",
                    "cliEnabled": true,
                    "replyMode": "all",
                    "replyBotIds": []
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

            // 1. Safe reason appears identically in APNs alert and Live Activity.
            let alert = reader
                .current(
                    &job,
                    &PushRef {
                        channel: Channel::Apns,
                        version,
                        digest: hash(&token),
                        event: format!("dev1:pi:lead:decide:dec-1:{now}"),
                        expires_ms: exp,
                    },
                    "sess-1",
                    &sounds,
                    &call(),
                )
                .await
                .unwrap()
                .expect("decide APNs alert");
            let alert_json: Value = serde_json::from_str(&alert.body).unwrap();
            assert_eq!(alert_json["aps"]["alert"]["body"], reason);

            let act = reader
                .current(
                    &job,
                    &PushRef {
                        channel: Channel::Activity,
                        version,
                        digest: hash(&live_token),
                        event: "live:update:0".into(),
                        expires_ms: exp,
                    },
                    "sess-1",
                    &sounds,
                    &call(),
                )
                .await
                .unwrap()
                .expect("decide Live Activity");
            let act_json: Value = serde_json::from_str(&act.body).unwrap();
            let item = &act_json["aps"]["content-state"]["items"][0];
            assert_eq!(item["phase"], "decide");
            assert_eq!(item["preview"], reason);

            // 2. Sensitive reason (contains token/secret) falls back to generic phrase in BOTH.
            db.seed(
                &store,
                &job,
                &fence,
                &format!(
                    "UPDATE app.cli_team_reviews SET decision_reason='{unsafe_enc}' WHERE wid=app.current_wid() AND implementer='w-impl'"
                ),
            )
            .await;

            let alert_unsafe = reader
                .current(
                    &job,
                    &PushRef {
                        channel: Channel::Apns,
                        version,
                        digest: hash(&token),
                        event: format!("dev1:pi:lead:decide:dec-1:{now}"),
                        expires_ms: exp,
                    },
                    "sess-1",
                    &sounds,
                    &call(),
                )
                .await
                .unwrap()
                .expect("unsafe decide falls back");
            let alert_unsafe_json: Value = serde_json::from_str(&alert_unsafe.body).unwrap();
            assert_eq!(alert_unsafe_json["aps"]["alert"]["body"], "需要你拍板决定");

            let act_unsafe = reader
                .current(
                    &job,
                    &PushRef {
                        channel: Channel::Activity,
                        version,
                        digest: hash(&live_token),
                        event: "live:update:0".into(),
                        expires_ms: exp,
                    },
                    "sess-1",
                    &sounds,
                    &call(),
                )
                .await
                .unwrap()
                .expect("unsafe decide Live Activity falls back");
            let act_unsafe_json: Value = serde_json::from_str(&act_unsafe.body).unwrap();
            assert_eq!(
                act_unsafe_json["aps"]["content-state"]["items"][0]["preview"],
                "需要你拍板决定"
            );

            // 3. Empty/NULL reason also falls back to generic phrase.
            db.seed(
                &store,
                &job,
                &fence,
                "UPDATE app.cli_team_reviews SET decision_reason=NULL WHERE wid=app.current_wid() AND implementer='w-impl'",
            )
            .await;

            let alert_empty = reader
                .current(
                    &job,
                    &PushRef {
                        channel: Channel::Apns,
                        version,
                        digest: hash(&token),
                        event: format!("dev1:pi:lead:decide:dec-1:{now}"),
                        expires_ms: exp,
                    },
                    "sess-1",
                    &sounds,
                    &call(),
                )
                .await
                .unwrap()
                .expect("empty decide falls back");
            let alert_empty_json: Value = serde_json::from_str(&alert_empty.body).unwrap();
            assert_eq!(alert_empty_json["aps"]["alert"]["body"], "需要你拍板决定");
        })
        .await;
    }

    #[tokio::test]
    async fn push_rules_and_quiet_hours_are_reevaluated_at_send_time() {
        isolated(|db| async move {
            let store = db.store().await;
            let (job, _) = workspace(db.wid, 1);
            let fence = job.claim(&store, &call()).await.unwrap();
            let cipher = WorkspaceCipher::from_root(&[17; 32], None).unwrap();
            let vault = VaultKey::from_root(&[17; 32], None).unwrap();
            let now = now_ms();
            let exp = now + 600_000;
            let reply_enc = cipher.encrypt("部署已完成，一切正常。").unwrap();
            db.seed(
                &store,
                &job,
                &fence,
                &format!(
                    "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
                     INSERT INTO app.users(wid,id,status) VALUES(app.current_wid(),'local-owner','active');
                     INSERT INTO app.bots(wid,id,workspace_id,owner_user_id,status,name,created_at)
                       VALUES(app.current_wid(),'b1','personal','local-owner','active','助手',1);
                     INSERT INTO app.inbox(wid,bot_id,owner_id,read_seq,next_seq)
                       VALUES(app.current_wid(),'b1','local-owner',0,3);
                     INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,status,title)
                       VALUES(app.current_wid(),'c1','b1','local-owner','open','对话');
                     INSERT INTO app.message(wid,id,bot_id,owner_id,seq,role,kind,source_key,content,created_ms,conversation_id)
                       VALUES(app.current_wid(),'m-rep','b1','local-owner',1,'assistant','message','answer:1','你好呀',{now},'c1');
                     INSERT INTO app.devices(wid,id,workspace_id,owner_user_id,name,platform,protocol_version,status,capabilities_json,created_at,version,connection)
                       VALUES(app.current_wid(),'dev1','personal','local-owner','开发机','macos','1','bound','[]',1,1,'11111111-1111-1111-1111-111111111111');
                     INSERT INTO app.cli_links(wid,device_id,socket)
                       VALUES(app.current_wid(),'dev1','11111111-1111-1111-1111-111111111111');
                     INSERT INTO app.cli_agent_sessions(wid,key,device_id,engine,native_id,config_dir,cwd,title,state,last_activity_at,first_seen_at,updated_at)
                       VALUES(app.current_wid(),'dev1:pi:s1','dev1','pi','s1','','/src','修复任务','idle',{now},1,{now}),
                             (app.current_wid(),'dev1:pi:err','dev1','pi','err','','/src','出错任务','idle',{now},1,{now});
                     INSERT INTO app.cli_session_attention(wid,session_key,workspace_id,owner_user_id,phase,phase_since,turn_ended_at,turn_device_ended_at,turn_reason,turn_error,turn_by_bot,seen_at,asked,reply)
                       VALUES(app.current_wid(),'dev1:pi:s1','personal','local-owner','done',{now},{now},{now},'end',NULL,0,0,false,'{reply_enc}'),
                             (app.current_wid(),'dev1:pi:err','personal','local-owner','error',{now},{now},{now},'error','构建失败',0,0,false,NULL);
                     INSERT INTO app.cli_agent_turns(wid,session_key,turn_id,started_at,ended_at,outcome,digest_json,updated_at)
                       VALUES(app.current_wid(),'dev1:pi:s1','t1',{short_start},{now},'end','{{}}',{now});",
                    short_start = now - 60_000,
                ),
            )
            .await;

            let token = "aa".repeat(32);
            let start_token = "bb".repeat(32);
            let version = Uuid::new_v4();
            let reg = Registration::parse(
                &json!({
                    "token": token,
                    "startToken": start_token,
                    "activityCliEnabled": true,
                    "features": ["withdraw"],
                    "platform": "ios",
                    "environment": "sandbox",
                    "bundleId": "cn.example.app",
                    "cliEnabled": true,
                    "replyMode": "all",
                    "replyBotIds": [],
                    "rules": {
                        "attention": true,
                        "completion": "long",
                        "replies": false,
                        "quiet": false,
                        "quietStart": 1320,
                        "quietEnd": 480,
                        "timeZone": "UTC"
                    }
                }),
                "cn.example.app",
            )
            .unwrap();
            let mut tx = store.write(&job, &fence).await.unwrap();
            tx.register_push("sess-1", &client(), &reg, &cipher, version)
                .await
                .unwrap();
            tx.commit().await.unwrap();

            let reader = Authoritative::new(
                store.clone(),
                WorkspaceCipher::from_root(&[17; 32], None).unwrap(),
                vault,
            );
            let sounds = Sounds::default();

            // 1. Short (<300s) done turn is suppressed under completion=long; error is NOT completion so it delivers!
            let done_ref = PushRef {
                channel: Channel::Apns,
                version,
                digest: hash(&token),
                event: format!("dev1:pi:s1:done:{now}"),
                expires_ms: exp,
            };
            assert!(
                reader
                    .current(&job, &done_ref, "sess-1", &sounds, &call())
                    .await
                    .unwrap()
                    .is_none(),
                "short 60s turn must be suppressed under completion=long"
            );
            let err_ref = PushRef {
                event: format!("dev1:pi:err:error:{now}"),
                ..done_ref.clone()
            };
            let err_payload = reader
                .current(&job, &err_ref, "sess-1", &sounds, &call())
                .await
                .unwrap()
                .expect("error is attention, not completion");
            let err_json: Value = serde_json::from_str(&err_payload.body).unwrap();
            assert_eq!(err_json["aps"]["interruption-level"], "active");
            assert_eq!(err_json["aps"]["sound"], "default");

            // 2. Ordinary Bot reply is suppressed when rules.replies=false.
            let rep_ref = PushRef {
                event: "reply:m-rep".into(),
                ..done_ref.clone()
            };
            assert!(
                reader
                    .current(&job, &rep_ref, "sess-1", &sounds, &call())
                    .await
                    .unwrap()
                    .is_none()
            );

            // 3. Turn >= 300s passes completion=long.
            db.seed(
                &store,
                &job,
                &fence,
                &format!(
                    "UPDATE app.cli_agent_turns SET started_at={} WHERE wid=app.current_wid() AND session_key='dev1:pi:s1' AND turn_id='t1'",
                    now - 305_000
                ),
            )
            .await;
            assert!(
                reader
                    .current(&job, &done_ref, "sess-1", &sounds, &call())
                    .await
                    .unwrap()
                    .is_some(),
                "305s turn must deliver under completion=long"
            );

            // 4. Re-register with quiet hours covering the current UTC minute -> re-evaluated at send time:
            //    completion suppressed, attention delivered as passive without sound!
            let wall = core_domain::zone::Zone::parse("UTC")
                .unwrap()
                .wall(now_ms())
                .unwrap();
            let cur_min = (wall.hour() as u16) * 60 + (wall.minute() as u16);
            let q_start = cur_min;
            let q_end = (cur_min + 60) % 1440;
            let version2 = Uuid::new_v4();
            let reg_quiet = Registration::parse(
                &json!({
                    "token": token,
                    "startToken": start_token,
                    "activityCliEnabled": true,
                    "features": ["withdraw"],
                    "platform": "ios",
                    "environment": "sandbox",
                    "bundleId": "cn.example.app",
                    "cliEnabled": true,
                    "replyMode": "all",
                    "replyBotIds": [],
                    "rules": {
                        "attention": true,
                        "completion": "always",
                        "replies": true,
                        "quiet": true,
                        "quietStart": q_start,
                        "quietEnd": q_end,
                        "timeZone": "UTC"
                    }
                }),
                "cn.example.app",
            )
            .unwrap();
            let mut tx = store.write(&job, &fence).await.unwrap();
            tx.register_push("sess-1", &client(), &reg_quiet, &cipher, version2)
                .await
                .unwrap();
            tx.commit().await.unwrap();

            let done_ref2 = PushRef {
                version: version2,
                ..done_ref
            };
            assert!(
                reader
                    .current(&job, &done_ref2, "sess-1", &sounds, &call())
                    .await
                    .unwrap()
                    .is_none(),
                "quiet hours must suppress completion"
            );
            let err_ref2 = PushRef {
                version: version2,
                ..err_ref
            };
            let sounds_fresh = Sounds::default();
            let quiet_err = reader
                .current(&job, &err_ref2, "sess-1", &sounds_fresh, &call())
                .await
                .unwrap()
                .expect("quiet hours must still deliver attention passively");
            let quiet_json: Value = serde_json::from_str(&quiet_err.body).unwrap();
            assert_eq!(quiet_json["aps"]["interruption-level"], "passive");
            assert!(quiet_json["aps"].get("sound").is_none());
        })
        .await;
    }

    #[tokio::test]
    async fn withdraw_tracks_deliveries_respects_grace_coalesces_rate_limits_and_treats_unknown_as_sent() {
        use core_domain::domains::sync_push::{ApnsPushType, ProviderResult};

        isolated(|db| async move {
            let store = db.store().await;
            let (job, _) = workspace(db.wid, 1);
            let fence = job.claim(&store, &call()).await.unwrap();
            let cipher = WorkspaceCipher::from_root(&[21; 32], None).unwrap();
            let vault = VaultKey::from_root(&[21; 32], None).unwrap();
            let now = now_ms();
            let exp = now + 600_000;
            let req_summary = cipher.encrypt_json(&json!({"summary": "npm test"})).unwrap();
            db.seed(
                &store,
                &job,
                &fence,
                &format!(
                    "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
                     INSERT INTO app.users(wid,id,status) VALUES(app.current_wid(),'local-owner','active'),(app.current_wid(),'fixture','active');
                     INSERT INTO app.bots(wid,id,workspace_id,owner_user_id,status,name,created_at)
                       VALUES(app.current_wid(),'b1','personal','fixture','active','助手',1);
                     INSERT INTO app.inbox(wid,bot_id,owner_id,read_seq,next_seq)
                       VALUES(app.current_wid(),'b1','fixture',0,2);
                     INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,status,title)
                       VALUES(app.current_wid(),'c1','b1','fixture','open','对话');
                     INSERT INTO app.message(wid,id,bot_id,owner_id,seq,role,kind,source_key,content,created_ms,conversation_id)
                       VALUES(app.current_wid(),'m1','b1','fixture',1,'assistant','message','answer:1','你好',{now},'c1');
                     INSERT INTO app.devices(wid,id,workspace_id,owner_user_id,name,platform,protocol_version,status,capabilities_json,created_at,version,connection)
                       VALUES(app.current_wid(),'dev1','personal','local-owner','开发机','macos','1','bound','[]',1,1,'11111111-1111-1111-1111-111111111111');
                     INSERT INTO app.cli_links(wid,device_id,socket)
                       VALUES(app.current_wid(),'dev1','11111111-1111-1111-1111-111111111111');
                     INSERT INTO app.cli_agent_sessions(wid,key,device_id,engine,native_id,config_dir,cwd,title,state,last_activity_at,first_seen_at,updated_at)
                       VALUES(app.current_wid(),'dev1:pi:s1','dev1','pi','s1','','/src','任务1','idle',{now},1,{now}),
                             (app.current_wid(),'dev1:pi:s2','dev1','pi','s2','','/src','任务2','idle',{now},1,{now});
                     INSERT INTO app.cli_session_attention(wid,session_key,workspace_id,owner_user_id,phase,phase_since,turn_ended_at,turn_device_ended_at,turn_reason,turn_by_bot,seen_at,asked)
                       VALUES(app.current_wid(),'dev1:pi:s1','personal','local-owner','done',{now},{now},{now},'end',0,0,false),
                             (app.current_wid(),'dev1:pi:s2','personal','local-owner','done',{old},{old},{old},'end',0,0,false);
                     INSERT INTO app.cli_agent_requests(wid,id,session_key,kind,tool,summary_json,status,created_at,expires_at)
                       VALUES(app.current_wid(),'card-w1','dev1:pi:s1','permission','bash','{req_summary}','pending',{now},{exp});",
                    old = now - 30_000,
                ),
            )
            .await;

            // Register two devices: dev_w supports withdraw; dev_old does not.
            let tok_w = "11".repeat(32);
            let tok_old = "22".repeat(32);
            let ver_w = Uuid::new_v4();
            let ver_old = Uuid::new_v4();
            let reg_w = Registration::parse(
                &json!({
                    "token": tok_w, "platform": "ios", "environment": "sandbox",
                    "bundleId": "cn.example.app", "cliEnabled": true, "replyMode": "all",
                    "features": ["withdraw"]
                }),
                "cn.example.app",
            )
            .unwrap();
            let reg_old = Registration::parse(
                &json!({
                    "token": tok_old, "platform": "ios", "environment": "sandbox",
                    "bundleId": "cn.example.app", "cliEnabled": true, "replyMode": "all"
                }),
                "cn.example.app",
            )
            .unwrap();
            let mut c2 = client();
            c2.device_id = Some("phone-old".into());
            let mut tx = store.write(&job, &fence).await.unwrap();
            tx.register_push("sess-w", &client(), &reg_w, &cipher, ver_w)
                .await
                .unwrap();
            tx.register_push("sess-old", &c2, &reg_old, &cipher, ver_old)
                .await
                .unwrap();

            // Record deliveries (card Accepted, s1 Accepted, s2 Unknown, bot reply Accepted).
            for (ver, tok, ev, res) in [
                (ver_w, &tok_w, "card:card-w1", ProviderResult::Accepted),
                (ver_old, &tok_old, "card:card-w1", ProviderResult::Accepted),
                (ver_w, &tok_w, &format!("dev1:pi:s1:done:{now}"), ProviderResult::Accepted),
                (ver_w, &tok_w, &format!("dev1:pi:s2:done:{}", now - 30_000), ProviderResult::Unknown),
                (ver_w, &tok_w, "reply:m1", ProviderResult::Accepted),
            ] {
                tx.push_result(
                    &PushRef {
                        channel: Channel::Apns,
                        version: ver,
                        digest: hash(tok),
                        event: ev.into(),
                        expires_ms: exp,
                    },
                    res,
                )
                .await
                .unwrap();
            }

            // 1. desktop-auto within 20s grace on s1 must NOT enqueue a withdraw.
            tx.cli_mark("seen", &json!({"key": "dev1:pi:s1", "source": "desktop-auto"}))
                .await
                .unwrap();
            tx.commit().await.unwrap();
            let s1_queued: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM app.push_withdraw_queue WHERE wid=$1 AND kind='session' AND target_id='dev1:pi:s1'",
            )
            .bind(db.wid)
            .fetch_one(&db.admin)
            .await
            .unwrap();
            assert_eq!(s1_queued, 0, "desktop-auto inside 20s grace must not withdraw");

            // 2. Resolving card-w1 + desktop-auto past 20s grace on s2 + bot mark_read coalesce on tok_w only.
            let mut tx = store.write(&job, &fence).await.unwrap();
            tx.cli_resolve("card-w1", "dev1", "terminal").await.unwrap();
            tx.cli_mark("seen", &json!({"key": "dev1:pi:s2", "source": "desktop-auto"}))
                .await
                .unwrap();
            tx.mark_read("b1", None, 1).await.unwrap();
            tx.commit().await.unwrap();

            // Device without withdraw feature never gets queued.
            let old_queued: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM app.push_withdraw_queue WHERE wid=$1 AND token_hash=$2",
            )
            .bind(db.wid)
            .bind(hash(&tok_old))
            .fetch_one(&db.admin)
            .await
            .unwrap();
            assert_eq!(old_queued, 0);

            // Within 5s coalescing window, nothing schedules yet.
            let mut tx = store.write(&job, &fence).await.unwrap();
            tx.schedule_due_withdraws("cn.example.app", now + 2_000)
                .await
                .unwrap();
            tx.commit().await.unwrap();
            let outbox_early: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM app.outbox WHERE wid=$1 AND kind='push'",
            )
            .bind(db.wid)
            .fetch_one(&db.admin)
            .await
            .unwrap();
            assert_eq!(outbox_early, 0, "must coalesce for 5s");

            // At now + 6s, all three items schedule into ONE withdraw batch.
            let mut tx = store.write(&job, &fence).await.unwrap();
            tx.schedule_due_withdraws("cn.example.app", now + 6_000)
                .await
                .unwrap();
            let attempts = tx.claim_due("push", 4).await.unwrap();
            assert_eq!(attempts.len(), 1, "all items must coalesce into one silent push");
            let p_ref: PushRef = serde_json::from_str(&attempts[0].payload_ref).unwrap();
            assert!(p_ref.event.starts_with("withdraw:"));
            tx.commit().await.unwrap();

            // Authoritative reader produces background prio-5 silent payload with all 3 targets.
            let reader = Authoritative::new(
                store.clone(),
                WorkspaceCipher::from_root(&[21; 32], None).unwrap(),
                vault,
            );
            let payload = reader
                .current(&job, &p_ref, "sess-w", &Sounds::default(), &call())
                .await
                .unwrap()
                .expect("withdraw payload");
            assert_eq!(payload.push_type, ApnsPushType::Background);
            assert_eq!(payload.priority, 5);
            assert!(payload.body.len() <= 4096);
            let body: Value = serde_json::from_str(&payload.body).unwrap();
            assert_eq!(body["aps"]["content-available"], 1);
            assert_eq!(body["withdraw"]["requests"], json!(["card-w1"]));
            assert_eq!(body["withdraw"]["sessions"], json!(["dev1:pi:s2"]));
            assert_eq!(body["withdraw"]["bots"], json!(["b1"]));

            // 3. ProviderResult::Unknown on withdraw MUST be treated as sent (deletes batch, enforces 60s rate limit).
            let mut tx = store.write(&job, &fence).await.unwrap();
            tx.push_result(&p_ref, ProviderResult::Unknown).await.unwrap();
            tx.commit().await.unwrap();
            let remaining: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM app.push_withdraw_queue WHERE wid=$1",
            )
            .bind(db.wid)
            .fetch_one(&db.admin)
            .await
            .unwrap();
            assert_eq!(remaining, 0, "Unknown must mark withdraw batch as sent");

            // Explicit seen on s1 now enqueues, but 1/min rate limit prevents scheduling before 60s.
            let mut tx = store.write(&job, &fence).await.unwrap();
            tx.cli_mark("seen", &json!({"key": "dev1:pi:s1", "source": "explicit"}))
                .await
                .unwrap();
            let check_at = now_ms();
            tx.schedule_due_withdraws("cn.example.app", check_at + 10_000)
                .await
                .unwrap();
            tx.commit().await.unwrap();
            let in_cooldown: Option<uuid::Uuid> = sqlx::query_scalar(
                "SELECT batch_id FROM app.push_withdraw_queue WHERE wid=$1 AND target_id='dev1:pi:s1'",
            )
            .bind(db.wid)
            .fetch_one(&db.admin)
            .await
            .unwrap();
            assert!(in_cooldown.is_none(), "must rate-limit to at most 1 withdraw per minute");

            let mut tx = store.write(&job, &fence).await.unwrap();
            tx.schedule_due_withdraws("cn.example.app", check_at + 65_000)
                .await
                .unwrap();
            tx.commit().await.unwrap();
            let after_cooldown: Option<uuid::Uuid> = sqlx::query_scalar(
                "SELECT batch_id FROM app.push_withdraw_queue WHERE wid=$1 AND target_id='dev1:pi:s1'",
            )
            .bind(db.wid)
            .fetch_one(&db.admin)
            .await
            .unwrap();
            assert!(after_cooldown.is_some(), "must schedule once 60s window passes");
        })
        .await;
    }

    #[tokio::test]
    async fn live_activity_pacing_keepalive_remote_start_and_foreground_suppression() {
        use core_domain::domains::sync_push::{
            ApnsPushType, LIVE_COALESCE_MS, LIVE_KEEPALIVE_MS, LIVE_MIN_INTERVAL_MS,
            LIVE_START_COOLDOWN_MS, LIVE_TOKEN_MAX_AGE_MS, ProviderResult,
        };
        use core_store::domains::sync_push::ActivityContext;

        isolated(|db| async move {
            let store = db.store().await;
            let (job, _) = workspace(db.wid, 1);
            let fence = job.claim(&store, &call()).await.unwrap();
            let cipher = WorkspaceCipher::from_root(&[29; 32], None).unwrap();
            let vault = VaultKey::from_root(&[29; 32], None).unwrap();
            let now = now_ms();
            let exp = now + 600_000;
            let req_summary = cipher.encrypt_json(&json!({"summary": "cargo test"})).unwrap();
            db.seed(
                &store,
                &job,
                &fence,
                &format!(
                    "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
                     INSERT INTO app.users(wid,id,status) VALUES(app.current_wid(),'local-owner','active');
                     INSERT INTO app.devices(wid,id,workspace_id,owner_user_id,name,platform,protocol_version,status,capabilities_json,created_at,version,connection)
                       VALUES(app.current_wid(),'dev1','personal','local-owner','Mac','macos','1','bound','[]',1,1,'11111111-1111-1111-1111-111111111111');
                     INSERT INTO app.cli_links(wid,device_id,socket)
                       VALUES(app.current_wid(),'dev1','11111111-1111-1111-1111-111111111111');
                     INSERT INTO app.cli_agent_sessions(wid,key,device_id,engine,native_id,config_dir,cwd,title,state,last_activity_at,first_seen_at,updated_at)
                       VALUES(app.current_wid(),'dev1:pi:s1','dev1','pi','s1','','/src','修复登录','running',{now},1,{now});
                     INSERT INTO app.cli_session_attention(wid,session_key,workspace_id,owner_user_id,phase,phase_since,seen_at)
                       VALUES(app.current_wid(),'dev1:pi:s1','personal','local-owner','working',{now},0);"
                ),
            )
            .await;

            // 1. Register with startToken ONLY (no activityToken yet) -> remote push-to-start on empty -> active.
            let dev_tok = "31".repeat(32);
            let start_tok = "41".repeat(32);
            let act_tok = "51".repeat(32);
            let ver1 = Uuid::new_v4();
            let reg_start = Registration::parse(
                &json!({
                    "token": dev_tok, "startToken": start_tok, "platform": "ios",
                    "environment": "sandbox", "bundleId": "cn.example.app",
                    "cliEnabled": true, "activityCliEnabled": true, "replyMode": "all"
                }),
                "cn.example.app",
            )
            .unwrap();
            let mut tx = store.write(&job, &fence).await.unwrap();
            tx.register_push("sess-live-v3", &client(), &reg_start, &cipher, ver1)
                .await
                .unwrap();
            tx.commit().await.unwrap();

            let reader = Authoritative::new(
                store.clone(),
                WorkspaceCipher::from_root(&[29; 32], None).unwrap(),
                vault,
            );
            // Foreground suppresses remote start completely.
            let mut fg = HashSet::new();
            fg.insert("sess-live-v3".to_owned());
            reader
                .refresh_activity_inner(&job, &fence, "cn.example.app", &fg, now, &call())
                .await
                .unwrap();
            let outbox_fg: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM app.outbox WHERE wid=$1 AND kind='push'",
            )
            .bind(db.wid)
            .fetch_one(&db.admin)
            .await
            .unwrap();
            assert_eq!(outbox_fg, 0, "foreground session must not trigger remote Live Activity push");

            // Reset had_active to idle, then background refresh triggers remote start.
            db.seed(
                &store,
                &job,
                &fence,
                "UPDATE app.apns_devices SET activity_had_active=false,activity_fingerprint='' WHERE wid=app.current_wid()",
            )
            .await;
            reader
                .refresh_activity_inner(&job, &fence, "cn.example.app", &HashSet::new(), now, &call())
                .await
                .unwrap();
            let mut tx = store.write(&job, &fence).await.unwrap();
            let start_attempts = tx.claim_due("push", 4).await.unwrap();
            assert_eq!(start_attempts.len(), 1);
            let start_ref: PushRef = serde_json::from_str(&start_attempts[0].payload_ref).unwrap();
            assert!(start_ref.event.starts_with("live:start:"));
            assert_eq!(start_ref.digest, hash(&start_tok));
            assert!(tx.push_address(&start_ref).await.unwrap().is_some());
            tx.commit().await.unwrap();

            let start_payload = reader
                .current(&job, &start_ref, "sess-live-v3", &Sounds::default(), &call())
                .await
                .unwrap()
                .expect("start payload");
            assert_eq!(start_payload.push_type, ApnsPushType::LiveActivity);
            assert_eq!(start_payload.priority, 10);
            let sb: Value = serde_json::from_str(&start_payload.body).unwrap();
            assert_eq!(sb["aps"]["event"], "start");
            assert_eq!(sb["aps"]["attributes-type"], "NexActivityAttributes");
            assert_eq!(sb["aps"]["attributes"]["scope"], hash("sess-live-v3"));
            assert_eq!(sb["aps"]["alert"]["title"], "修复登录");
            assert_eq!(sb["aps"]["alert"]["body"], "正在处理");

            // Mark start result as Unknown -> MUST be treated as sent (sets activity_start_at & round flag).
            let mut tx = store.write(&job, &fence).await.unwrap();
            tx.push_result(&start_ref, ProviderResult::Unknown)
                .await
                .unwrap();
            tx.commit().await.unwrap();

            // Simulate round ending and a new round starting 15 min later WITHOUT ever receiving activityToken ->
            // 8h no-token lockout MUST block a second remote start!
            db.seed(
                &store,
                &job,
                &fence,
                "UPDATE app.apns_devices SET activity_had_active=false,activity_start_round=false WHERE wid=app.current_wid()",
            )
            .await;
            reader
                .refresh_activity_inner(
                    &job,
                    &fence,
                    "cn.example.app",
                    &HashSet::new(),
                    now + LIVE_START_COOLDOWN_MS + 300_000,
                    &call(),
                )
                .await
                .unwrap();
            let starts_locked: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM app.outbox WHERE wid=$1 AND kind='push' AND payload_ref LIKE '%live:start:%'",
            )
            .bind(db.wid)
            .fetch_one(&db.admin)
            .await
            .unwrap();
            assert_eq!(starts_locked, 1, "8h no-token lockout must block second start");

            // 2. Now phone returns activityToken -> test urgent prio-10 vs normal 2.5s/30s prio-5 + 20-min keepalive.
            let ver2 = Uuid::new_v4();
            let reg_live = Registration::parse(
                &json!({
                    "token": dev_tok, "activityToken": act_tok, "startToken": start_tok,
                    "platform": "ios", "environment": "sandbox", "bundleId": "cn.example.app",
                    "cliEnabled": true, "activityCliEnabled": true, "replyMode": "all"
                }),
                "cn.example.app",
            )
            .unwrap();
            let mut tx = store.write(&job, &fence).await.unwrap();
            tx.register_push("sess-live-v3", &client(), &reg_live, &cipher, ver2)
                .await
                .unwrap();
            // Cancel prior outbox entries cleanly via UPDATE (satisfies outbox_check).
            tx.commit().await.unwrap();
            db.seed(
                &store,
                &job,
                &fence,
                "UPDATE app.outbox SET state='cancelled',claim_until=NULL WHERE wid=app.current_wid() AND state IN ('ready','claimed','sending')",
            )
            .await;

            // 2a. Non-waiting update -> coalesced 2.5s, prio 5.
            let state_work1 = json!({"working":1,"waiting":0,"unread":0,"phase":"working","key":"dev1:pi:s1","items":[{"key":"dev1:pi:s1","phase":"working","title":"修复登录","preview":"","since":now,"source":"agent"}]});
            let mut tx = store.write(&job, &fence).await.unwrap();
            let dev = tx.activity_devices("cn.example.app").await.unwrap().pop().unwrap();
            tx.schedule_activity_with_context(
                &dev,
                &ActivityContext {
                    state: &state_work1,
                    waiting_sig: "",
                    has_online_active: true,
                    is_foreground: false,
                },
                now,
            )
            .await
            .unwrap();
            tx.commit().await.unwrap();
            let (ev1, due1_ms): (String, i64) = sqlx::query_as(
                "SELECT payload_ref::jsonb->>'event', (extract(epoch FROM due_at)*1000)::bigint
                 FROM app.outbox WHERE wid=$1 AND kind='push' ORDER BY due_at DESC LIMIT 1",
            )
            .bind(db.wid)
            .fetch_one(&db.admin)
            .await
            .unwrap();
            assert!(ev1.starts_with("live:update:"));
            assert!(due1_ms >= now + LIVE_COALESCE_MS - 500);

            // Simulate update sent at `now` -> next non-waiting change must wait >= 30s!
            let sent_at = now_ms();
            let mut tx = store.write(&job, &fence).await.unwrap();
            tx.push_result(
                &PushRef {
                    channel: Channel::Activity,
                    version: ver2,
                    digest: hash(&act_tok),
                    event: ev1.clone(),
                    expires_ms: exp,
                },
                ProviderResult::Accepted,
            )
            .await
            .unwrap();
            let dev = tx.activity_devices("cn.example.app").await.unwrap().pop().unwrap();
            let state_work2 = json!({"working":2,"waiting":0,"unread":0,"phase":"working","key":"dev1:pi:s1","items":[]});
            tx.schedule_activity_with_context(
                &dev,
                &ActivityContext {
                    state: &state_work2,
                    waiting_sig: "",
                    has_online_active: true,
                    is_foreground: false,
                },
                sent_at + 1_000,
            )
            .await
            .unwrap();
            tx.commit().await.unwrap();
            let (ev2, due2_ms): (String, i64) = sqlx::query_as(
                "SELECT payload_ref::jsonb->>'event', (extract(epoch FROM due_at)*1000)::bigint
                 FROM app.outbox WHERE wid=$1 AND kind='push' AND payload_ref LIKE '%live:update:2%'",
            )
            .bind(db.wid)
            .fetch_one(&db.admin)
            .await
            .unwrap();
            assert_eq!(ev2, "live:update:2");
            assert!(
                due2_ms >= sent_at + LIVE_MIN_INTERVAL_MS - 500,
                "same-device non-waiting updates must be at least 30s apart"
            );

            // 2b. needs_you appears -> immediate live:urgent with priority 10!
            db.seed(
                &store,
                &job,
                &fence,
                &format!(
                    "UPDATE app.outbox SET state='cancelled',claim_until=NULL WHERE wid=app.current_wid() AND state IN ('ready','claimed','sending');
                     INSERT INTO app.cli_agent_requests(wid,id,session_key,kind,tool,summary_json,status,created_at,expires_at)
                       VALUES(app.current_wid(),'card-la1','dev1:pi:s1','permission','bash','{req_summary}','pending',{now},{exp});"
                ),
            )
            .await;
            let state_wait = json!({"working":0,"waiting":1,"unread":0,"phase":"needs_you","key":"dev1:pi:s1","items":[{"key":"dev1:pi:s1","phase":"needs_you","title":"修复登录","preview":"cargo test","since":now,"source":"agent","request":{"id":"card-la1","kind":"permission","quick":true,"command":true}}]});
            let mut tx = store.write(&job, &fence).await.unwrap();
            let dev = tx.activity_devices("cn.example.app").await.unwrap().pop().unwrap();
            tx.schedule_activity_with_context(
                &dev,
                &ActivityContext {
                    state: &state_wait,
                    waiting_sig: "dev1:pi:s1:needs_you:card-la1",
                    has_online_active: true,
                    is_foreground: false,
                },
                sent_at + 2_000,
            )
            .await
            .unwrap();
            let urgent_attempts = tx.claim_due("push", 4).await.unwrap();
            assert_eq!(urgent_attempts.len(), 1, "needs_you must be due immediately");
            let urgent_ref: PushRef = serde_json::from_str(&urgent_attempts[0].payload_ref).unwrap();
            assert!(urgent_ref.event.starts_with("live:urgent:"));
            tx.commit().await.unwrap();
            let urgent_payload = reader
                .current(&job, &urgent_ref, "sess-live-v3", &Sounds::default(), &call())
                .await
                .unwrap()
                .expect("urgent payload");
            assert_eq!(urgent_payload.priority, 10);

            // 2c. 20-min keepalive: offline device -> NO keepalive; online device -> keepalive prio 5!
            db.seed(
                &store,
                &job,
                &fence,
                "UPDATE app.outbox SET state='cancelled',claim_until=NULL WHERE wid=app.current_wid() AND state IN ('ready','claimed','sending')",
            )
            .await;
            let mut tx = store.write(&job, &fence).await.unwrap();
            let dev = tx.activity_devices("cn.example.app").await.unwrap().pop().unwrap();
            tx.schedule_activity_with_context(
                &dev,
                &ActivityContext {
                    state: &state_wait,
                    waiting_sig: "dev1:pi:s1:needs_you:card-la1",
                    has_online_active: false,
                    is_foreground: false,
                },
                sent_at + LIVE_KEEPALIVE_MS + 10_000,
            )
            .await
            .unwrap();
            tx.commit().await.unwrap();
            let offline_ka: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM app.outbox WHERE wid=$1 AND kind='push' AND state='ready'",
            )
            .bind(db.wid)
            .fetch_one(&db.admin)
            .await
            .unwrap();
            assert_eq!(offline_ka, 0, "offline device must NOT trigger 20-min keepalive");

            let mut tx = store.write(&job, &fence).await.unwrap();
            let dev = tx.activity_devices("cn.example.app").await.unwrap().pop().unwrap();
            tx.schedule_activity_with_context(
                &dev,
                &ActivityContext {
                    state: &state_wait,
                    waiting_sig: "dev1:pi:s1:needs_you:card-la1",
                    has_online_active: true,
                    is_foreground: false,
                },
                sent_at + LIVE_KEEPALIVE_MS + 10_000,
            )
            .await
            .unwrap();
            let ka_attempts = tx.claim_due("push", 4).await.unwrap();
            assert_eq!(ka_attempts.len(), 1, "online active task must keepalive at 20 min");
            let ka_ref: PushRef = serde_json::from_str(&ka_attempts[0].payload_ref).unwrap();
            assert!(ka_ref.event.starts_with("live:keepalive:"));
            tx.commit().await.unwrap();
            let ka_payload = reader
                .current(&job, &ka_ref, "sess-live-v3", &Sounds::default(), &call())
                .await
                .unwrap()
                .expect("keepalive payload");
            assert_eq!(ka_payload.priority, 5);

            // 2d. User swipes away Live Activity (registers with activityToken=null while active) ->
            // activity_dismissed_round=true blocks remote start in this round.
            let ver3 = Uuid::new_v4();
            let mut tx = store.write(&job, &fence).await.unwrap();
            tx.register_push("sess-live-v3", &client(), &reg_start, &cipher, ver3)
                .await
                .unwrap();
            tx.commit().await.unwrap();
            let dismissed: bool = sqlx::query_scalar(
                "SELECT activity_dismissed_round FROM app.apns_devices WHERE wid=$1",
            )
            .bind(db.wid)
            .fetch_one(&db.admin)
            .await
            .unwrap();
            assert!(dismissed, "clearing activityToken during active round marks dismissed");

            // 2e. Token older than 8h is treated as absent and cleared.
            let ver4 = Uuid::new_v4();
            let mut tx = store.write(&job, &fence).await.unwrap();
            tx.register_push("sess-live-v3", &client(), &reg_live, &cipher, ver4)
                .await
                .unwrap();
            tx.commit().await.unwrap();
            let mut tx = store.write(&job, &fence).await.unwrap();
            let dev = tx.activity_devices("cn.example.app").await.unwrap().pop().unwrap();
            tx.schedule_activity_with_context(
                &dev,
                &ActivityContext {
                    state: &state_work1,
                    waiting_sig: "",
                    has_online_active: true,
                    is_foreground: false,
                },
                now + LIVE_TOKEN_MAX_AGE_MS + 60_000,
            )
            .await
            .unwrap();
            tx.commit().await.unwrap();
            let cleared_hash: Option<String> = sqlx::query_scalar(
                "SELECT activity_hash FROM app.apns_devices WHERE wid=$1",
            )
            .bind(db.wid)
            .fetch_one(&db.admin)
            .await
            .unwrap();
            assert!(cleared_hash.is_none(), "activity token >8h old must be treated as absent");
        })
        .await;
    }

    #[tokio::test]
    async fn withdraw_clears_unbatched_and_batched_keys_when_newer_delivery_arrives() {
        use core_domain::domains::sync_push::ProviderResult;

        isolated(|db| async move {
            let store = db.store().await;
            let (job, _) = workspace(db.wid, 1);
            let fence = job.claim(&store, &call()).await.unwrap();
            let cipher = WorkspaceCipher::from_root(&[31; 32], None).unwrap();
            let vault = VaultKey::from_root(&[31; 32], None).unwrap();
            let now = now_ms();
            let exp = now + 600_000;
            db.seed(
                &store,
                &job,
                &fence,
                &format!(
                    "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
                     INSERT INTO app.users(wid,id,status) VALUES(app.current_wid(),'local-owner','active');
                     INSERT INTO app.devices(wid,id,workspace_id,owner_user_id,name,platform,protocol_version,status,capabilities_json,created_at,version,connection)
                       VALUES(app.current_wid(),'dev1','personal','local-owner','开发机','macos','1','bound','[]',1,1,'11111111-1111-1111-1111-111111111111');
                     INSERT INTO app.cli_links(wid,device_id,socket)
                       VALUES(app.current_wid(),'dev1','11111111-1111-1111-1111-111111111111');
                     INSERT INTO app.cli_agent_sessions(wid,key,device_id,engine,native_id,config_dir,cwd,title,state,last_activity_at,first_seen_at,updated_at) VALUES
                       (app.current_wid(),'dev1:pi:s1','dev1','pi','s1','','/src','会话1','idle',{now},1,{now}),
                       (app.current_wid(),'dev1:pi:s2','dev1','pi','s2','','/src','会话2','idle',{now},1,{now}),
                       (app.current_wid(),'dev1:pi:s3','dev1','pi','s3','','/src','会话3','idle',{now},1,{now});
                     INSERT INTO app.cli_session_attention(wid,session_key,workspace_id,owner_user_id,phase,phase_since,turn_ended_at,turn_device_ended_at,turn_reason,turn_by_bot,seen_at,asked) VALUES
                       (app.current_wid(),'dev1:pi:s1','personal','local-owner','done',{now},{now},{now},'end',0,0,false),
                       (app.current_wid(),'dev1:pi:s2','personal','local-owner','done',{now},{now},{now},'end',0,0,false),
                       (app.current_wid(),'dev1:pi:s3','personal','local-owner','done',{now},{now},{now},'end',0,0,false);"
                ),
            )
            .await;

            let tok = "a1".repeat(32);
            let ver = Uuid::new_v4();
            let reg = Registration::parse(
                &json!({
                    "token": tok, "platform": "ios", "environment": "sandbox",
                    "bundleId": "cn.example.app", "cliEnabled": true, "replyMode": "all",
                    "features": ["withdraw"]
                }),
                "cn.example.app",
            )
            .unwrap();
            let mut tx = store.write(&job, &fence).await.unwrap();
            tx.register_push("sess-race", &client(), &reg, &cipher, ver)
                .await
                .unwrap();
            tx.commit().await.unwrap();
            // Pretend a withdraw was just sent so the next withdraw is rate-limited for 60s.
            db.seed(
                &store,
                &job,
                &fence,
                &format!(
                    "UPDATE app.apns_devices SET withdraw_last_sent_at={now} WHERE wid=app.current_wid()"
                ),
            )
            .await;
            let mut tx = store.write(&job, &fence).await.unwrap();

            let make_ref = |ev: String| PushRef {
                channel: Channel::Apns,
                version: ver,
                digest: hash(&tok),
                event: ev,
                expires_ms: exp,
            };

            // Deliver initial notifications for s1, s2, s3.
            for (s, res) in [
                ("dev1:pi:s1", ProviderResult::Accepted),
                ("dev1:pi:s2", ProviderResult::Accepted),
                ("dev1:pi:s3", ProviderResult::Accepted),
            ] {
                tx.push_result(&make_ref(format!("{s}:done:{now}")), res)
                    .await
                    .unwrap();
            }

            // 1. User views s1 and s3 -> unbatched withdraws queued (delayed 60s by rate limit).
            tx.queue_withdraw("session", "dev1:pi:s1", now + 1_000)
                .await
                .unwrap();
            tx.queue_withdraw("session", "dev1:pi:s3", now + 1_000)
                .await
                .unwrap();

            // 30s later, new results arrive for s1 (Accepted) and s3 (Unknown).
            tx.push_result(
                &make_ref(format!("dev1:pi:s1:done:{}", now + 30_000)),
                ProviderResult::Accepted,
            )
            .await
            .unwrap();
            tx.push_result(
                &make_ref(format!("dev1:pi:s3:done:{}", now + 30_000)),
                ProviderResult::Unknown,
            )
            .await
            .unwrap();

            // 60s later, schedule_due_withdraws must NOT schedule s1 or s3!
            tx.schedule_due_withdraws("cn.example.app", now + 65_000)
                .await
                .unwrap();
            let attempts = tx.claim_due("push", 4).await.unwrap();
            assert!(
                attempts.is_empty(),
                "unbatched withdraws for s1/s3 must be cleared when newer notifications arrive"
            );

            // 2. Post-batch race: queue withdraw for s2 and a card, batch them at t_batch,
            // then BEFORE sending, deliver a new notification for s2 -> s2 MUST be stripped
            // from the rendered withdraw payload, while `withdraw.at` records t_batch.
            tx.push_result(&make_ref("card:card-keep".into()), ProviderResult::Accepted)
                .await
                .unwrap();
            tx.queue_withdraw("session", "dev1:pi:s2", now + 66_000)
                .await
                .unwrap();
            tx.queue_withdraw("request", "card-keep", now + 66_000)
                .await
                .unwrap();
            let t_batch = now + 75_000;
            tx.schedule_due_withdraws("cn.example.app", t_batch)
                .await
                .unwrap();
            let mut batched = tx.claim_due("push", 4).await.unwrap();
            assert_eq!(batched.len(), 1);
            let w_ref: PushRef = serde_json::from_str(&batched.pop().unwrap().payload_ref).unwrap();

            // New notification for s2 arrives AFTER batching, BEFORE payload render/send.
            tx.push_result(
                &make_ref(format!("dev1:pi:s2:done:{}", t_batch + 1_000)),
                ProviderResult::Accepted,
            )
            .await
            .unwrap();
            tx.commit().await.unwrap();

            let reader = Authoritative::new(
                store.clone(),
                WorkspaceCipher::from_root(&[31; 32], None).unwrap(),
                vault,
            );
            let payload = reader
                .current(&job, &w_ref, "sess-race", &Sounds::default(), &call())
                .await
                .unwrap()
                .expect("card-keep still needs withdraw");
            let body: Value = serde_json::from_str(&payload.body).unwrap();
            assert_eq!(body["withdraw"]["at"], t_batch);
            assert_eq!(body["withdraw"]["requests"], json!(["card-keep"]));
            assert_eq!(
                body["withdraw"]["sessions"],
                json!([]),
                "s2 delivered after batching must be omitted from withdraw payload"
            );

            // Also verify alert payload includes top-level sentAt (ms).
            let alert = reader
                .current(
                    &job,
                    &make_ref(format!("dev1:pi:s1:done:{now}")),
                    "sess-race",
                    &Sounds::default(),
                    &call(),
                )
                .await
                .unwrap()
                .expect("alert renders");
            let alert_body: Value = serde_json::from_str(&alert.body).unwrap();
            assert!(
                alert_body["sentAt"].as_i64().is_some_and(|t| t >= now),
                "alert payload must include top-level sentAt in ms"
            );
        })
        .await;
    }
}
