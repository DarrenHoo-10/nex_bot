//! Authoritative APNs alert and Live Activity payload reader for D03.
//!
//! Mirrors legacy `push.ts`, `bot-notifications.ts`, `live-activity.ts`, and
//! `notification-preview.ts`: every queued `PushRef` is re-verified against the
//! current database state and redacted with the workspace vault before render.
use super::push::Payloads;
use crate::domains::sync_push::apns::{self, Alert, Sounds, Target};
use core_domain::{
    CoreError, Result,
    access::{WorkspaceContext, WriteFence},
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
    postgres::{PgRead, PgStore},
};
use core_wire::domains::sync_push::{Channel, PushRef};
use regress::Regex;
use serde_json::{Value, json};
use std::collections::HashSet;
use std::sync::LazyLock;

const DONE_REPORT_MAX_AGE_MS: i64 = 12 * 60 * 60 * 1000;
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

    fn refresh_activity<'a>(
        &'a self,
        job: &'a WorkspaceContext,
        fence: &'a WriteFence,
        topic: &'a str,
        call: &'a Call,
    ) -> Pending<'a, ()> {
        Box::pin(async move {
            use core_store::WriteTx as _;
            call.check()?;
            let mut read = self.store.read(job).await?;
            let devices = read.activity_devices(topic).await?;
            if devices.is_empty() {
                return Ok(());
            }
            let at = now_ms();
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
                let (state, _, _) = build_activity_state(candidates, &device.theme);
                updates.push((device, state));
            }
            call.check()?;
            let mut tx = self.store.write(job, fence).await?;
            tx.lock_workflow().await?;
            for (device, state) in &updates {
                tx.schedule_activity(device, state, at).await?;
            }
            tx.commit().await?;
            Ok(())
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
        let Some(dev) = tx
            .push_alert_device(event.version, &event.digest, session, at)
            .await?
        else {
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
                    dev.reply_all,
                    &dev.reply_bots,
                    &dev.muted_bots,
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
        let Some(row) = tx.push_approval_alert(approval_id, at).await? else {
            return Ok(None);
        };
        let title = format_bot_title(masks, &row.bot_name, None);
        let body = format_approval_line(&row.tool_name, "", false);
        let look = bot_look(tx, &row.bot_id).await?;
        Ok(Some(sounds.payload(
            Alert {
                title: &title,
                subtitle: None,
                body: &body,
                look: look.as_deref(),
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
                let reason = if job_state.as_deref() == Some("failed") {
                    std::borrow::Cow::Owned(core_domain::domains::routines::failure(summary))
                } else {
                    std::borrow::Cow::Borrowed(summary)
                };
                let cleaned = notification_text(masks, &reason, false, false);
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
        session: &str,
        event_id: &str,
        sounds: &Sounds,
        at: i64,
    ) -> Result<Option<Payload>> {
        let Some(row) = tx.push_cli_card(card_id, at).await? else {
            return Ok(None);
        };
        let summary_val: Value = self.cipher.decrypt_json(&row.summary_enc)?;
        let extra: Value = match row.options_enc.as_deref() {
            Some(raw) => self.cipher.decrypt_json(raw)?,
            None => Value::Null,
        };
        let body = request_preview(masks, &row.kind, &row.tool, &summary_val, &extra);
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
        let Some(row) = tx.push_cli_attention(&key, since).await? else {
            return Ok(None);
        };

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
            "decide" => tx.push_cli_has_decide(&key, decision_id.as_deref()).await?,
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
            .preview_enc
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
            .push_activity_device(event.version, &event.digest, session, seq)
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
        let (state, waiting, working) = build_activity_state(candidates, &dev.appearance);
        if end && (waiting > 0 || working > 0) {
            return Ok(None);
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
        let mut represented_jobs: HashSet<String> = HashSet::new();

        // 1. Pending Bot approvals.
        for row in tx.push_activity_approvals(at).await? {
            if let Some(jid) = row.job_id {
                represented_jobs.insert(jid);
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
                preview: format_approval_line(&row.tool_name, "", false),
                since: row.created_at,
                source: "bot",
                bot_id: Some(row.bot_id),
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
        for row in tx.push_activity_cli(at).await? {
            let title = mobile_session_title(masks, row.title.as_deref().unwrap_or(""));
            let picked = if row.has_req {
                Some((
                    "needs_you",
                    10,
                    row.phase_since.unwrap_or(row.last_activity),
                    "需要你确认一下".to_owned(),
                ))
            } else if row.has_decide {
                Some((
                    "decide",
                    11,
                    row.phase_since.unwrap_or(row.last_activity),
                    "需要你拍板决定".to_owned(),
                ))
            } else if row.state == "waiting" && !row.has_any_req {
                Some((
                    "needs_you",
                    10,
                    row.last_activity,
                    "需要你确认一下".to_owned(),
                ))
            } else if row.state == "running" {
                Some(("working", 30, row.last_activity, String::new()))
            } else if matches!(row.att_phase.as_deref(), Some("error" | "done"))
                && row.turn_ended_at > row.seen_at
                && row.turn_ended_at.saturating_add(CLI_GRACE_MS) <= at
                && row.turn_reason.as_deref() != Some("interrupted")
            {
                if row.att_phase.as_deref() == Some("error") {
                    let clean_err = row
                        .turn_error
                        .as_deref()
                        .map(|e| notification_text(masks, e, false, false))
                        .unwrap_or_default();
                    Some((
                        "error",
                        0,
                        row.turn_ended_at,
                        format_error_line(&clean_err, "运行出错"),
                    ))
                } else {
                    Some(("done", 20, row.turn_ended_at, "查看最新回复".to_owned()))
                }
            } else {
                None
            };
            if let Some((phase, rank, since, preview)) = picked {
                out.push(ActivityItem {
                    key: row.key,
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
}

fn build_activity_state(
    mut candidates: Vec<ActivityItem>,
    appearance: &str,
) -> (Value, usize, usize) {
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
    if matches!(appearance, "light" | "dark") {
        state["theme"] = json!(appearance);
    }
    (state, waiting, working)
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

    if value.is_empty() || masks.contains(value) || looks_sensitive(value) {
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
    if joined != value && (masks.contains(&joined) || looks_sensitive(&joined)) {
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
        && (masks.contains(&selected) || looks_sensitive(&selected))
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
    static EMAIL: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\S+@\S+\.\S+").expect("device email regex"));
    static IPV4: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\b(?:\d{1,3}\.){3}\d{1,3}\b").expect("device ipv4 regex"));
    static FQDN: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^(?:[A-Za-z0-9-]+\.)+[A-Za-z]{2,}$").expect("fqdn regex"));
    static TECH_PREFIX: LazyLock<Regex> = LazyLock::new(|| {
        Regex::with_flags(
            r"^(?:dev|device|node|inst|session|sess|machine|host|client)[_-][0-9a-f-]{6,}$",
            "i",
        )
        .expect("tech prefix regex")
    });

    let raw = raw.trim();
    if raw.is_empty()
        || raw.contains(['/', '\\', ':'])
        || raw.bytes().any(|b| b < 0x20 || b == 0x7f)
        || EMAIL.find(raw).is_some()
        || IPV4.find(raw).is_some()
    {
        return None;
    }
    let without_local =
        if raw.len() >= 6 && raw.as_bytes()[raw.len() - 6..].eq_ignore_ascii_case(b".local") {
            raw[..raw.len() - 6].trim()
        } else {
            raw
        };
    if without_local.is_empty()
        || FQDN.find(without_local).is_some()
        || uuid::Uuid::parse_str(without_local).is_ok()
    {
        return None;
    }
    if without_local.len() >= 12 && without_local.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    if TECH_PREFIX.find(without_local).is_some() {
        return None;
    }
    if device_id.is_some_and(|id| id == raw)
        && raw.len() >= 12
        && raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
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
    let has_secret_extra = match &extra["secret"] {
        Value::Null | Value::Bool(false) => false,
        Value::String(s) => !s.is_empty(),
        _ => true,
    };
    if tool.starts_with("nexbot:secret:")
        || kind.starts_with("secret-")
        || tool.starts_with("secret.")
        || has_secret_extra
    {
        return if kind == "secret-fill" || tool == "nexbot:secret:fill" {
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

    #[tokio::test]
    async fn cli_filters_stale_turns_team_held_waiting_and_subsession_or_worker_cards() {
        isolated(|db| async move {
            let store = db.store().await;
            let (job, _) = workspace(db.wid, 1);
            let fence = job.claim(&store, &call()).await.unwrap();
            let cipher = WorkspaceCipher::from_root(&[7; 32], None).unwrap();
            let vault = VaultKey::from_root(&[7; 32], None).unwrap();
            let now = now_ms();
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
                       VALUES(app.current_wid(),'dev1:pi:turn','personal','local-owner','done',2000,2000,'end',500);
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

            // 1. Stale turn (since=1000 != turn_ended_at=2000) is suppressed; exact turn (2000) fires while idle.
            assert!(
                reader
                    .current(
                        &job,
                        &PushRef {
                            event: "dev1:pi:turn:done:1000".into(),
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
                            event: "dev1:pi:turn:done:2000".into(),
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
            // Once a new turn starts (state='running'), even exact turn_ended_at=2000 is suppressed.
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
                            event: "dev1:pi:turn:done:2000".into(),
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

            // 2. Waiting session with only a team_held request does NOT trigger needs_you alert or Live Activity waiting.
            assert!(
                reader
                    .current(
                        &job,
                        &PushRef {
                            event: "dev1:pi:held:needs_you:1000".into(),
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
            assert_eq!(act_json["aps"]["content-state"]["waiting"], 0);

            // 3. Derived sub-session, side workbench, and team worker cards are all blocked.
            for card in ["card:card-derived", "card:card-side", "card:card-worker"] {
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
                            event: "dev-on:pi:has-card:needs_you:1000".into(),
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
                        event: "dev-on:pi:bare-wait:needs_you:1000".into(),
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
                "card:card-off",
                "dev-off:pi:offline-wait:needs_you:1000",
            ] {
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
}
