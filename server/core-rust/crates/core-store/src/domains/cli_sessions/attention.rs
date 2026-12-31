//! Unified CLI mobile-root eligibility, raw reply extraction, request-card
//! mobile enrichment, and attention snapshot computation.
use super::*;
use core_domain::domains::{
    sync_push::preview::{
        NotificationTextOptions, RequestAssessment, assess_cli_request, assess_worker_request,
        mobile_device_subtitle, mobile_session_title, notification_text,
        notification_text_with_options,
    },
    vault::Masks,
};
use sqlx::Row;
use std::collections::{HashMap, HashSet};

pub const ATTENTION_GRACE_MS: i64 = 20_000;
pub const TEAM_PROGRESS_GRACE_MS: i64 = 120_000;
const FIRST_TURN_TAIL_MS: i64 = 30_000;
const MAX_STORED_REPLY_CHARS: usize = 8_000;
const LEDGER_REPLY_LIMIT: usize = 400;

#[derive(Debug, Clone, Default)]
pub struct LiveSessionFact {
    pub archived: bool,
    pub fork_of: bool,
    pub side_of: bool,
}

pub struct AttentionInput<'a> {
    pub now_ms: i64,
    pub boot_ms: i64,
    /// Authoritative online devices from Hub links. When `None`, falls back to
    /// `app.devices JOIN app.cli_links` in PostgreSQL.
    pub online_devices: Option<&'a HashSet<String>>,
    /// Live in-memory device flags (`archived`, `forkOf`, `sideOf`).
    pub live_sessions: &'a HashMap<String, LiveSessionFact>,
    /// Currently watched session keys (for `pendingResult` / `mobilePendingResult`
    /// visibility during 20s grace). `None` keeps `pendingResult` visible for
    /// direct store-level callers without stream watchers.
    pub watched_keys: Option<&'a HashSet<String>>,
    pub cipher: Option<&'a WorkspaceCipher>,
    pub masks: Option<&'a Masks>,
}

#[derive(Debug, Clone)]
pub struct AttentionOutput {
    pub frame: Value,
    pub needs_you: i64,
    pub unread: i64,
    pub next_grace_at: Option<i64>,
    pub online_devices: HashSet<String>,
}

#[derive(Debug, Clone)]
pub struct ExtractedReply {
    pub text: String,
    pub asked: bool,
    pub truncated_head: bool,
}

struct PendingCard {
    id: String,
    kind: String,
    tool: String,
    summary_enc: Option<String>,
    options_enc: Option<String>,
    created_at: i64,
    expires_at: i64,
}

struct ActiveDispatch {
    id: String,
    bot_id: String,
    title: String,
    status: String,
    rework_count: i64,
    question: Option<String>,
    question_id: Option<String>,
    options_json: Option<String>,
    done_when_json: String,
    answer_pending: bool,
    updated_at: i64,
}

impl ActiveDispatch {
    fn effective_status(&self) -> &str {
        if self.answer_pending && self.status == "needs_user" {
            "running"
        } else {
            self.status.as_str()
        }
    }

    fn to_json(&self) -> Value {
        let done_when: Value = serde_json::from_str(&self.done_when_json)
            .ok()
            .filter(Value::is_array)
            .unwrap_or_else(|| json!([]));
        let mut obj = json!({
            "id": self.id,
            "botId": self.bot_id,
            "title": self.title,
            "status": self.effective_status(),
            "reworkCount": self.rework_count.max(0),
            "doneWhen": done_when,
        });
        if self.status == "needs_user"
            && !self.answer_pending
            && let Some(q) = self.question.as_deref().filter(|s| !s.is_empty())
        {
            obj["question"] = json!(q);
            let qid = self
                .question_id
                .as_deref()
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| {
                    core_domain::legacy_digest::hash(
                        &json!([self.id, q, self.updated_at]).to_string(),
                    )
                });
            obj["questionId"] = json!(qid);
            if let Some(opts) = self
                .options_json
                .as_deref()
                .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
                .filter(Value::is_array)
            {
                obj["options"] = opts;
            }
        }
        obj
    }
}

struct TeamDecide {
    #[allow(dead_code)]
    decision_id: Option<String>,
    reason_enc: Option<String>,
    updated_at: i64,
}

struct LeadAttention {
    active: bool,
    working: bool,
    working_since: Option<i64>,
    workers: i64,
    completed: i64,
    cards: Vec<(String, RequestAssessment, i64)>, // (card_id, assessment, created_at)
}

struct CandidateSession {
    key: String,
    device_id: String,
    cwd: String,
    title: String,
    state: String,
    last_activity_at: i64,
    derived: bool,
    att_phase: Option<String>,
    phase_since: Option<i64>,
    turn_ended_at: Option<i64>,
    turn_reason: Option<String>,
    turn_error: Option<String>,
    turn_by_bot: bool,
    seen_at: i64,
    asked: bool,
    reply_enc: Option<String>,
    turn_duration_ms: Option<i64>,
    span_state: Option<String>,
    span_started_at: Option<i64>,
    mobile_pending_due: Option<i64>,
    mobile_pending_ended: Option<i64>,
    mobile_desktop_seen: bool,
}

struct TurnRoute {
    finished_lead: bool,
    worker_lead: Option<String>,
    /// Normalized dispatch status matching `shared/cli-dispatch.ts::parseDispatchStatus`
    /// (`running` | `needs_user` | `completed` | `failed` | `cancelled`).
    dispatch_status: Option<&'static str>,
    supervised: bool,
}

/// Mirrors `shared/cli-dispatch.ts::dispatchOutcome` (04519bebf).
fn dispatch_outcome(reason: Option<&str>) -> &'static str {
    match reason {
        Some("error") => "failed",
        Some("interrupted") => "cancelled",
        _ => "completed",
    }
}

/// Mirrors `shared/cli-dispatch.ts::parseDispatchStatus` (04519bebf).
/// Normalizes legacy `reviewing` and `accepted` rows into terminal outcomes
/// so attention never handles `reviewing` as an active or pending phase.
fn normalize_dispatch_status(status: &str, reason: Option<&str>) -> Option<&'static str> {
    match status {
        "running" => Some("running"),
        "needs_user" => Some("needs_user"),
        "completed" | "accepted" => Some("completed"),
        "failed" => Some("failed"),
        "cancelled" => Some("cancelled"),
        "reviewing" => Some(dispatch_outcome(reason)),
        _ => None,
    }
}

/// Mirrors `shared/cli-dispatch.ts::isDispatchOpen` (04519bebf).
fn is_dispatch_open(status: &str) -> bool {
    matches!(status, "running" | "needs_user")
}

fn phase_rank(phase: &str) -> i32 {
    match phase {
        "error" => 0,
        "needs_you" => 10,
        "decide" => 11,
        "asked" => 15,
        "done" => 20,
        "working" => 30,
        "dispatched" => 31,
        _ => 40,
    }
}

fn is_counted_phase(phase: &str) -> bool {
    matches!(phase, "error" | "needs_you" | "decide")
}

fn cap_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        text.to_owned()
    } else {
        text.chars().take(max_chars).collect()
    }
}

fn assess_pending_card(
    card: &PendingCard,
    session_cwd: Option<&str>,
    cipher: Option<&WorkspaceCipher>,
    masks: &Masks,
) -> RequestAssessment {
    if card.kind.starts_with("secret-") || card.tool.starts_with("nexbot:secret:") {
        return assess_cli_request(
            masks,
            &card.kind,
            &card.tool,
            &Value::Null,
            &Value::Null,
            session_cwd,
        );
    }
    let summary_val = cipher
        .and_then(|c| {
            card.summary_enc
                .as_deref()
                .and_then(|enc| c.decrypt_json::<Value>(enc).ok())
        })
        .unwrap_or(Value::Null);
    let extra_val = cipher
        .and_then(|c| {
            card.options_enc
                .as_deref()
                .and_then(|enc| c.decrypt_json::<Value>(enc).ok())
        })
        .unwrap_or(Value::Null);
    assess_cli_request(
        masks,
        &card.kind,
        &card.tool,
        &summary_val,
        &extra_val,
        session_cwd,
    )
}

impl<M> PgTx<M> {
    /// Returns the subset of `keys` that are eligible mobile main sessions.
    ///
    /// Mirrors legacy `markMobileRoots`: excludes hidden, derived (`forkOf`/`sideOf`),
    /// team workers (including pooled/reused workers), non-main / child / archived /
    /// deleted workbench rows, superseded workbench segments, sessions started by
    /// `team:*` / `bot:*` / `forkFrom`, and sessions with an open Bot dispatch
    /// (`running`/`needs_user`).
    ///
    /// Callers with live in-memory session views should additionally exclude live
    /// `hidden`, `archived`, `forkOf`, and `sideOf` fields.
    pub async fn cli_mobile_roots(&mut self, keys: &[String]) -> Result<HashSet<String>> {
        if keys.is_empty() {
            return Ok(HashSet::new());
        }
        let rows: Vec<String> = sqlx::query_scalar(
            "SELECT DISTINCT s.key
             FROM unnest($1::text[]) AS c(key)
             JOIN app.cli_agent_sessions s
               ON s.wid = app.current_wid() AND s.key = c.key
             WHERE s.hidden = 0 AND NOT s.derived
               AND NOT EXISTS (
                 SELECT 1 FROM app.cli_team_workers tw
                 WHERE tw.wid = s.wid AND tw.session_key = s.key
               )
               AND NOT EXISTS (
                 SELECT 1 FROM app.cli_team_worker_pool tp
                 WHERE tp.wid = s.wid AND tp.session_key = s.key
               )
               AND NOT EXISTS (
                 SELECT 1 FROM app.cli_agent_workbench w
                 WHERE w.wid = s.wid AND w.session_key = s.key
                   AND (w.kind <> 'main'
                        OR w.parent_id IS NOT NULL
                        OR w.archived = 1
                        OR w.deleted_at IS NOT NULL)
               )
               AND NOT EXISTS (
                 SELECT 1 FROM app.cli_agent_workbench_segments seg
                 JOIN app.cli_agent_workbench w
                   ON (w.wid, w.id) = (seg.wid, seg.workbench_id)
                 WHERE seg.wid = s.wid AND seg.session_key = s.key
                   AND w.session_key IS DISTINCT FROM s.key
               )
               AND NOT EXISTS (
                 SELECT 1 FROM app.cli_agent_ops o
                 WHERE o.wid = s.wid AND o.session_key = s.key
                   AND o.op = 'start' AND o.status = 'succeeded'
                   AND (o.created_by LIKE 'team:%'
                        OR o.created_by LIKE 'bot:%'
                        OR (pg_input_is_valid(o.args_json, 'jsonb')
                            AND jsonb_typeof(o.args_json::jsonb) = 'object'
                            AND o.args_json::jsonb->>'forkFrom' IS NOT NULL))
               )
               AND NOT EXISTS (
                 SELECT 1 FROM app.bot_cli_dispatches bd
                 WHERE bd.wid = s.wid AND bd.session_key = s.key
                   AND bd.status IN ('running', 'needs_user')
               )",
        )
        .bind(keys)
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?;
        Ok(rows.into_iter().collect())
    }

    /// Resolves sanitized mobile titles preferring non-deleted non-empty workbench
    /// titles over raw session titles (mirrors legacy `hub.mobileTitles`).
    pub async fn cli_mobile_titles(
        &mut self,
        keys: &[String],
        fallback_titles: Option<&HashMap<String, String>>,
        masks: &Masks,
    ) -> Result<HashMap<String, String>> {
        let mut out = HashMap::new();
        if keys.is_empty() {
            return Ok(out);
        }
        let wb_rows: Vec<(String, String)> = sqlx::query_as(
            "SELECT session_key, title
             FROM app.cli_agent_workbench
             WHERE wid = app.current_wid()
               AND session_key = ANY($1)
               AND deleted_at IS NULL AND btrim(title) <> ''
             ORDER BY updated_at DESC, legacy_seq DESC",
        )
        .bind(keys)
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?;
        let mut wb = HashMap::with_capacity(wb_rows.len());
        for (k, t) in wb_rows {
            wb.entry(k).or_insert(t);
        }
        let loaded_sessions: Option<HashMap<String, String>> = if fallback_titles.is_some() {
            None
        } else {
            let rows: Vec<(String, String)> = sqlx::query_as(
                "SELECT key, title FROM app.cli_agent_sessions
                 WHERE wid = app.current_wid() AND key = ANY($1)",
            )
            .bind(keys)
            .fetch_all(self.connection())
            .await
            .map_err(db_error)?;
            Some(rows.into_iter().collect())
        };
        let sess_map = fallback_titles.or(loaded_sessions.as_ref());
        for k in keys {
            let raw = wb
                .get(k)
                .map(String::as_str)
                .or_else(|| sess_map.and_then(|m| m.get(k).map(String::as_str)))
                .unwrap_or("");
            out.insert(k.clone(), mobile_session_title(masks, raw));
        }
        Ok(out)
    }

    /// Resolves sanitized device display names as lock-screen subtitles
    /// (mirrors legacy `hub.mobileSubtitles`).
    pub async fn cli_mobile_subtitles(
        &mut self,
        keys: &[String],
        masks: &Masks,
    ) -> Result<HashMap<String, String>> {
        let mut out = HashMap::new();
        if keys.is_empty() {
            return Ok(out);
        }
        let mut key_device: Vec<(&str, &str)> = Vec::with_capacity(keys.len());
        let mut dev_ids: HashSet<String> = HashSet::new();
        for k in keys {
            if let Some((dev, _)) = session_key(k) {
                key_device.push((k.as_str(), dev));
                dev_ids.insert(dev.to_owned());
            }
        }
        if dev_ids.is_empty() {
            return Ok(out);
        }
        let dev_vec: Vec<String> = dev_ids.into_iter().collect();
        let dev_rows: Vec<(String, String)> = sqlx::query_as(
            "SELECT id, name FROM app.devices
             WHERE wid = app.current_wid() AND status <> 'revoked' AND id = ANY($1)",
        )
        .bind(&dev_vec)
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?;
        let mut safe_names = HashMap::with_capacity(dev_rows.len());
        for (id, name) in dev_rows {
            if let Some(sub) = mobile_device_subtitle(masks, &name, Some(&id)) {
                safe_names.insert(id, sub);
            }
        }
        for (k, dev) in key_device {
            if let Some(sub) = safe_names.get(dev) {
                out.insert(k.to_owned(), sub.clone());
            }
        }
        Ok(out)
    }

    /// Attaches sanitized `mobileTitle`, `mobileSubtitle`, and `mobilePreview`
    /// onto client-facing request cards.
    pub async fn enrich_requests_mobile(
        &mut self,
        cards: &mut [Value],
        masks: &Masks,
    ) -> Result<()> {
        if cards.is_empty() {
            return Ok(());
        }
        let keys: Vec<String> = cards
            .iter()
            .filter_map(|c| c["key"].as_str().map(str::to_owned))
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();
        let titles = self.cli_mobile_titles(&keys, None, masks).await?;
        let subtitles = self.cli_mobile_subtitles(&keys, masks).await?;
        let cwd_rows: Vec<(String, String)> = sqlx::query_as(
            "SELECT key, cwd FROM app.cli_agent_sessions
             WHERE wid = app.current_wid() AND key = ANY($1)",
        )
        .bind(&keys)
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?;
        let cwds: HashMap<String, String> = cwd_rows.into_iter().collect();
        for card in cards {
            let key = card["key"].as_str().unwrap_or("").to_owned();
            let title = titles
                .get(&key)
                .cloned()
                .unwrap_or_else(|| "Agent 会话".to_owned());
            let kind = card["kind"].as_str().unwrap_or("");
            let tool = card["tool"].as_str().unwrap_or("");
            let summary_obj = json!({"summary": card["summary"].as_str().unwrap_or("")});
            let assessed = assess_cli_request(
                masks,
                kind,
                tool,
                &summary_obj,
                card,
                cwds.get(&key).map(String::as_str),
            );
            card["mobileTitle"] = json!(title);
            if let Some(sub) = subtitles.get(&key) {
                card["mobileSubtitle"] = json!(sub);
            }
            card["mobilePreview"] = json!(assessed.preview);
            card["quick"] = json!(assessed.quick);
            card["command"] = json!(assessed.command);
        }
        Ok(())
    }

    /// Extracts the last official assistant reply for a finished turn, skipping
    /// `commentary` and `artifact` phases, preferring full conversation items over
    /// the 400-char turn ledger tail. Caps stored raw text at 8,000 chars while
    /// classifying `asked` on the full text.
    pub(super) async fn extract_turn_reply(
        &mut self,
        key: &str,
        device_ended_at: i64,
        prev_device_ended_at: Option<i64>,
        turn_ended_at: i64,
        cipher: &WorkspaceCipher,
    ) -> Result<Option<ExtractedReply>> {
        let after = prev_device_ended_at.unwrap_or_else(|| device_ended_at.saturating_sub(FIRST_TURN_TAIL_MS));

        let latest_turn: Option<(String, i64)> = sqlx::query_as(
            "SELECT digest_json, updated_at
             FROM app.cli_agent_turns
             WHERE wid = app.current_wid() AND session_key = $1
             ORDER BY started_at DESC, legacy_seq DESC
             LIMIT 1",
        )
        .bind(key)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?;

        let mut fallback_started: Option<i64> = None;
        let mut fallback_ended: Option<i64> = None;
        let mut fallback_reply: Option<String> = None;
        let mut exact_ledger_reply: Option<String> = None;
        if let Some((sealed, updated_at)) = latest_turn
            && let Ok(digest) = cipher.decrypt_json::<Value>(&sealed)
        {
            let started = digest["startedAt"].as_i64().unwrap_or(0);
            let ended = digest["endedAt"].as_i64();
            let reply = digest["reply"]
                .as_str()
                .filter(|s| !s.trim().is_empty())
                .map(str::to_owned);
            let matches = match ended {
                None => {
                    started > prev_device_ended_at.unwrap_or(0)
                        && started <= device_ended_at
                        && updated_at >= turn_ended_at.saturating_sub(FIRST_TURN_TAIL_MS)
                }
                Some(e) => e > after && e <= device_ended_at,
            };
            if matches {
                if ended == Some(device_ended_at) && reply.is_some() {
                    exact_ledger_reply = reply.clone();
                }
                fallback_started = Some(started);
                fallback_ended = ended;
                fallback_reply = reply;
            }
        }

        // Prefer full untruncated assistant replies from conversation/items over ledger tail.
        let mut raw_items: Vec<String> = sqlx::query_scalar(
            "SELECT body FROM app.cli_current_conversation
             WHERE wid = app.current_wid() AND session_key = $1
             ORDER BY seq DESC, ts DESC, legacy_seq DESC
             LIMIT 40",
        )
        .bind(key)
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?;
        if raw_items.is_empty() {
            raw_items = sqlx::query_scalar(
                "SELECT body FROM app.cli_agent_items
                 WHERE wid = app.current_wid() AND session_key = $1
                 ORDER BY seq DESC, ts DESC, legacy_seq DESC
                 LIMIT 40",
            )
            .bind(key)
            .fetch_all(self.connection())
            .await
            .map_err(db_error)?;
        }

        let mut chosen: Option<(String, bool)> = None;
        for sealed in raw_items {
            let Ok(item) = cipher.decrypt_json::<Value>(&sealed) else {
                continue;
            };
            let ts = item["ts"].as_i64().unwrap_or(0);
            if device_ended_at > 0 && ts > device_ended_at {
                continue;
            }
            if ts > 0 && (ts <= after || fallback_started.is_some_and(|st| ts < st)) {
                break;
            }
            if exact_ledger_reply.is_none()
                && let (Some(fe), Some(fr)) = (fallback_ended, fallback_reply.as_ref())
                && ts > 0
                && ts <= fe
            {
                let truncated = fr.chars().count() > LEDGER_REPLY_LIMIT;
                chosen = Some((fr.clone(), truncated));
                break;
            }
            let kind = item["kind"].as_str().unwrap_or("");
            if (kind == "user" && item["queued"] != true)
                || (kind == "turn" && item["phase"] == "started")
            {
                if let Some(exact) = exact_ledger_reply.as_ref() {
                    let truncated = exact.chars().count() > LEDGER_REPLY_LIMIT;
                    chosen = Some((exact.clone(), truncated));
                } else if fallback_started.is_some_and(|st| ts > st) {
                    return Ok(None);
                }
                break;
            }
            if kind == "assistant" {
                let reply_phase = item["replyPhase"].as_str().unwrap_or("");
                if matches!(reply_phase, "commentary" | "artifact") {
                    continue;
                }
                let text = item["text"].as_str().unwrap_or("");
                if text.trim().is_empty() {
                    continue;
                }
                if let Some(exact) = exact_ledger_reply.as_ref() {
                    if text.len() >= exact.len() && text.trim_end().ends_with(exact.trim_end()) {
                        chosen = Some((text.to_owned(), false));
                    } else {
                        let truncated = exact.chars().count() > LEDGER_REPLY_LIMIT;
                        chosen = Some((exact.clone(), truncated));
                    }
                } else {
                    chosen = Some((text.to_owned(), false));
                }
                break;
            }
        }

        let Some((full_text, truncated_head)) = chosen.or_else(|| {
            exact_ledger_reply.or(fallback_reply).map(|text| {
                let truncated = text.chars().count() > LEDGER_REPLY_LIMIT;
                (text, truncated)
            })
        }) else {
            return Ok(None);
        };
        if full_text.trim().is_empty() {
            return Ok(None);
        }
        let asked = reply_question(&full_text);
        let stored = cap_chars(&full_text, MAX_STORED_REPLY_CHARS);
        Ok(Some(ExtractedReply {
            text: stored,
            asked,
            truncated_head,
        }))
    }
}

impl PgWrite {
    /// Opportunistically backfills `asked` + encrypted `reply` on an unseen
    /// finished turn when transcript/turns arrive shortly after `cli.turn`.
    pub(super) async fn backfill_turn_reply(
        &mut self,
        key: &str,
        cipher: &WorkspaceCipher,
    ) -> Result<bool> {
        let pending: Option<(i64, Option<i64>, i64)> = sqlx::query_as(
            "SELECT turn_ended_at, turn_device_ended_at, turn_by_bot
             FROM app.cli_session_attention
             WHERE wid = app.current_wid() AND session_key = $1
               AND turn_reason = 'end' AND reply IS NULL
               AND turn_ended_at IS NOT NULL AND turn_ended_at > seen_at",
        )
        .bind(key)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?;
        let Some((ended_at, dev_end, turn_by_bot)) = pending else {
            return Ok(false);
        };
        let Some(extracted) = self
            .extract_turn_reply(key, dev_end.unwrap_or(ended_at), None, ended_at, cipher)
            .await?
        else {
            return Ok(false);
        };
        let sealed = cipher.encrypt(&extracted.text)?;
        let n = sqlx::query(
            "UPDATE app.cli_session_attention
             SET asked = $3, reply = $4
             WHERE wid = app.current_wid() AND session_key = $1
               AND turn_ended_at = $2 AND reply IS NULL",
        )
        .bind(key)
        .bind(ended_at)
        .bind(extracted.asked)
        .bind(&sealed)
        .execute(self.connection())
        .await
        .map_err(db_error)?;
        if n.rows_affected() == 1 {
            if extracted.asked && turn_by_bot == 0 {
                let now = now_ms();
                let _ = self
                    .maybe_queue_immediate_turn_push(key, ended_at, dev_end, "asked", now)
                    .await?;
            }
            self.notify_push_activity();
            return Ok(true);
        }
        Ok(false)
    }

    /// Queues an immediate APNs push for phases that bypass the 20s grace
    /// window (`asked` and `lead_error`), provided the session is an eligible
    /// mobile root, not draining/running/supervised, and within the 2-minute
    /// freshness window.
    pub(super) async fn maybe_queue_immediate_turn_push(
        &mut self,
        key: &str,
        ended_at: i64,
        device_ended_at: Option<i64>,
        phase: &str,
        at: i64,
    ) -> Result<bool> {
        if at.saturating_sub(ended_at) > 120_000 {
            return Ok(false);
        }
        let roots = self.cli_mobile_roots(&[key.to_owned()]).await?;
        if !roots.contains(key) {
            return Ok(false);
        }
        let ready: bool = sqlx::query_scalar(
            "SELECT EXISTS (
               SELECT 1
               FROM app.cli_agent_sessions s
               JOIN app.cli_session_attention a
                 ON (a.wid, a.session_key) = (s.wid, s.key)
               WHERE s.wid = app.current_wid() AND s.key = $1
                 AND s.hidden = 0 AND NOT s.derived
                 AND s.state NOT IN ('running', 'waiting', 'stopped')
                 AND a.turn_ended_at = $2 AND a.turn_by_bot = 0
                 AND a.seen_at < $2
                 AND NOT EXISTS (
                   SELECT 1 FROM app.cli_agent_requests r
                   WHERE r.wid = s.wid AND r.session_key = s.key
                     AND r.status = 'pending' AND r.expires_at > $3
                     AND NOT r.team_held
                     AND NOT EXISTS (
                       SELECT 1 FROM app.approval_reviews ar
                       WHERE (ar.wid, ar.source, ar.request_id)
                             = (r.wid, split_part(r.session_key, ':', 2), r.id)
                         AND ar.deadline > $3
                     )
                 )
                 AND NOT EXISTS (
                   SELECT 1 FROM app.cli_agent_supervision_actions sa
                   WHERE sa.wid = s.wid AND sa.session_key = s.key
                     AND sa.status IN ('pending', 'sent')
                     AND ($4::bigint IS NULL OR sa.ended_at = $4)
                 )
                 AND NOT EXISTS (
                   SELECT 1 FROM app.cli_agent_workbench w
                   JOIN app.cli_agent_outbox q ON (q.wid, q.workbench_id) = (w.wid, w.id)
                   LEFT JOIN app.cli_agent_queue_state qs ON (qs.wid, qs.workbench_id) = (w.wid, w.id)
                   WHERE w.wid = s.wid AND w.session_key = s.key
                     AND w.deleted_at IS NULL AND w.archived = 0
                     AND q.status IN ('pending', 'claimed', 'uncertain')
                     AND COALESCE(qs.paused, 0) = 0
                 )
             )",
        )
        .bind(key)
        .bind(ended_at)
        .bind(at)
        .bind(device_ended_at)
        .fetch_one(self.connection())
        .await
        .map_err(db_error)?;
        if !ready {
            return Ok(false);
        }
        sqlx::query(
            "DELETE FROM app.cli_mobile_pending
             WHERE wid = app.current_wid() AND session_key = $1",
        )
        .bind(key)
        .execute(self.connection())
        .await
        .map_err(db_error)?;
        self.queue_apple_if_enabled(
            &format!("{key}:{phase}:{ended_at}"),
            crate::domains::sync_push::Audience::Cli,
            at,
        )
        .await?;
        self.notify_push_activity();
        Ok(true)
    }
}

impl<M> PgTx<M> {
    /// Returns true if `key` is the lead of an active team run that still has
    /// active/starting non-parked workers or pending non-pull lead mail.
    pub(super) async fn cli_lead_team_working(&mut self, key: &str, at: i64) -> Result<bool> {
        let paused = self.cli_paused().await?;
        let working: bool = sqlx::query_scalar(
            "SELECT EXISTS (
               SELECT 1
               FROM app.cli_team_runs r
               JOIN app.cli_agent_sessions ls ON (ls.wid, ls.key) = (r.wid, r.lead_key)
               JOIN app.devices ld ON (ld.wid, ld.id) = (ls.wid, ls.device_id) AND ld.status = 'bound'
               JOIN app.cli_links ll ON (ll.wid, ll.device_id, ll.socket) = (ld.wid, ld.id, ld.connection)
               WHERE r.wid = app.current_wid()
                 AND r.lead_key = $1
                 AND r.status = 'active'
                 AND ls.hidden = 0 AND ls.state <> 'stopped'
                 AND (
                   EXISTS (
                     SELECT 1 FROM app.cli_team_mail m
                     WHERE m.wid = r.wid AND m.run_id = r.id AND m.recipient = 'lead'
                       AND m.status IN ('pending', 'queued')
                       AND m.hold_reason IS DISTINCT FROM 'pull'
                   )
                   OR EXISTS (
                     SELECT 1
                     FROM app.cli_team_workers w
                     LEFT JOIN app.cli_agent_sessions ws ON (ws.wid, ws.key) = (w.wid, w.session_key)
                     LEFT JOIN app.cli_session_attention wa ON (wa.wid, wa.session_key) = (w.wid, w.session_key)
                     LEFT JOIN LATERAL (
                       SELECT x.status, x.updated_at
                       FROM app.cli_team_dispatches x
                       WHERE x.wid = w.wid AND x.worker_id = w.id
                       ORDER BY x.created_at DESC, x.legacy_seq DESC
                       LIMIT 1
                     ) d ON true
                     WHERE w.wid = r.wid AND w.run_id = r.id
                       AND NOT COALESCE(w.parked, false)
                       AND w.status NOT IN ('stopped', 'failed')
                       AND (
                         (d.status IN ('starting', 'running') AND (
                           (ws.key IS NOT NULL
                             AND ws.state IN ('running', 'waiting')
                             AND EXISTS (
                               SELECT 1 FROM app.devices wd
                               JOIN app.cli_links wl ON (wl.wid, wl.device_id, wl.socket) = (wd.wid, wd.id, wd.connection)
                               WHERE wd.wid = ws.wid AND wd.id = ws.device_id AND wd.status = 'bound'
                             ))
                           OR GREATEST(
                                COALESCE(d.updated_at, 0),
                                COALESCE(wa.turn_ended_at, 0),
                                CASE WHEN COALESCE(ws.last_activity_at, 0) <= $2 THEN COALESCE(ws.last_activity_at, 0) ELSE 0 END
                              ) + $3 > $2
                         ))
                         OR (w.status = 'starting' AND NOT $4
                           AND EXISTS (
                             SELECT 1 FROM app.devices wd
                             JOIN app.cli_links wl ON (wl.wid, wl.device_id, wl.socket) = (wd.wid, wd.id, wd.connection)
                             WHERE wd.wid = w.wid AND wd.id = w.device_id AND wd.status = 'bound'
                           )
                           AND EXISTS (
                             SELECT 1 FROM app.cli_team_tasks t
                             WHERE t.wid = r.wid AND t.run_id = r.id AND t.worker_id = w.id
                               AND t.status = 'ready' AND t.updated_at + $3 > $2
                               AND NOT EXISTS (
                                 SELECT 1 FROM app.cli_team_dispatches x
                                 WHERE x.wid = r.wid AND x.task_id = t.id
                                   AND x.status IN ('starting', 'running', 'unknown')
                               )
                           ))
                       )
                   )
                 )
             )",
        )
        .bind(key)
        .bind(at)
        .bind(TEAM_PROGRESS_GRACE_MS)
        .bind(paused)
        .fetch_one(self.connection())
        .await
        .map_err(db_error)?;
        Ok(working)
    }

    /// Returns true if `key` is the lead of an active or just-finished team run
    /// so a lead error bypasses the 20s grace window.
    pub(super) async fn cli_is_lead_error(&mut self, key: &str, turn_ended_at: i64) -> Result<bool> {
        sqlx::query_scalar(
            "SELECT EXISTS (
               SELECT 1 FROM app.cli_team_runs r
               WHERE r.wid = app.current_wid() AND r.lead_key = $1
                 AND (r.status = 'active'
                      OR (r.status = 'finished'
                          AND r.created_at <= $2
                          AND COALESCE(r.finished_at, r.updated_at) >= (
                            SELECT MAX(o.created_at) FROM app.cli_agent_ops o
                            WHERE o.wid = r.wid AND o.session_key = $1
                              AND o.op IN ('send', 'steer') AND o.status <> 'failed'
                              AND o.created_at <= $2
                          )))
             )",
        )
        .bind(key)
        .bind(turn_ended_at)
        .fetch_one(self.connection())
        .await
        .map_err(db_error)
    }

    /// Computes the authoritative CLI attention view for the current workspace.
    ///
    /// Scales with active/unseen sessions rather than total sessions in a 5000-row
    /// workspace, and omits pure `idle` rows that have neither an active dispatch
    /// nor a watched grace-period pending result.
    pub async fn compute_cli_attention(
        &mut self,
        input: &AttentionInput<'_>,
    ) -> Result<AttentionOutput> {
        let at = input.now_ms;
        let default_masks = Masks::default();
        let masks = input.masks.unwrap_or(&default_masks);

        let db_online: Option<HashSet<String>> = if input.online_devices.is_some() {
            None
        } else {
            let ids: Vec<String> = sqlx::query_scalar(
                "SELECT d.id
                 FROM app.devices d
                 JOIN app.cli_links l
                   ON (l.wid, l.device_id, l.socket) = (d.wid, d.id, d.connection)
                 WHERE d.wid = app.current_wid() AND d.status = 'bound'",
            )
            .fetch_all(self.connection())
            .await
            .map_err(db_error)?;
            Some(ids.into_iter().collect())
        };
        let online_devices = input
            .online_devices
            .or(db_online.as_ref())
            .expect("online_devices resolved");
        let paused = self.cli_paused().await?;

        // 1. Pending CLI requests (separate visible vs held by team or auto-approval).
        let req_rows = sqlx::query(
            "SELECT r.id, r.session_key, r.kind, r.tool, r.summary_json, r.options_json,
                    r.created_at, r.expires_at,
                    (r.team_held OR EXISTS(
                      SELECT 1 FROM app.approval_reviews ar
                      WHERE (ar.wid, ar.source, ar.request_id)
                            = (r.wid, split_part(r.session_key, ':', 2), r.id)
                        AND ar.deadline > $1
                    )) AS is_held
             FROM app.cli_agent_requests r
             WHERE r.wid = app.current_wid() AND r.status = 'pending' AND r.expires_at > $1
             ORDER BY r.created_at ASC, r.id ASC
             LIMIT 500",
        )
        .bind(at)
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?;

        let mut visible_reqs: HashMap<String, Vec<PendingCard>> = HashMap::new();
        let mut held_req_keys: HashSet<String> = HashSet::new();
        for row in req_rows {
            let key: String = row.try_get("session_key").map_err(db_error)?;
            let is_held: bool = row.try_get("is_held").map_err(db_error)?;
            let kind: String = row.try_get("kind").map_err(db_error)?;
            if is_held {
                held_req_keys.insert(key);
                continue;
            }
            visible_reqs.entry(key).or_default().push(PendingCard {
                id: row.try_get("id").map_err(db_error)?,
                kind,
                tool: row.try_get("tool").map_err(db_error)?,
                summary_enc: row.try_get("summary_json").map_err(db_error)?,
                options_enc: row.try_get("options_json").map_err(db_error)?,
                created_at: row.try_get("created_at").map_err(db_error)?,
                expires_at: row.try_get("expires_at").map_err(db_error)?,
            });
        }

        // 1b. Pending CLI vault secret cards (always visible).
        let vault_rows: Vec<(String, String, String, i64, i64)> = sqlx::query_as(
            "SELECT r.cli_request_id, substr(r.requester, 5) AS session_key,
                    r.kind, r.created_at, r.expires_at
             FROM app.vault_requests r
             WHERE r.wid = app.current_wid()
               AND r.status = 'pending' AND r.expires_at > $1
               AND r.cli_request_id IS NOT NULL AND r.cli_request_id <> ''
               AND r.requester LIKE 'cli:%'
             ORDER BY r.created_at ASC, r.id ASC
             LIMIT 500",
        )
        .bind(at)
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?;
        for (cli_id, sess_key, kind, created_at, expires_at) in vault_rows {
            if session_key(&sess_key).is_none() {
                continue;
            }
            let reveal = kind == "reveal";
            visible_reqs.entry(sess_key).or_default().push(PendingCard {
                id: cli_id,
                kind: if reveal {
                    "secret-reveal".into()
                } else {
                    "secret-fill".into()
                },
                tool: if reveal {
                    "nexbot:secret:reveal".into()
                } else {
                    "nexbot:secret:fill".into()
                },
                summary_enc: None,
                options_enc: None,
                created_at,
                expires_at,
            });
        }
        for cards in visible_reqs.values_mut() {
            cards.sort_by(|a, b| a.created_at.cmp(&b.created_at).then_with(|| a.id.cmp(&b.id)));
        }

        // 2. Active Bot dispatches.
        let dispatch_rows = sqlx::query(
            "SELECT d.id, d.bot_id, d.session_key, d.title, d.status, d.rework_count,
                    d.question, d.question_id, d.options_json, d.done_when_json,
                    (d.answer_ref IS NOT NULL) AS answer_pending, d.updated_at
             FROM app.bot_cli_dispatches d
             JOIN app.bots b ON (b.wid, b.id) = (d.wid, d.bot_id)
             WHERE d.wid = app.current_wid() AND b.status <> 'deleted'
               AND d.status IN ('running', 'needs_user')
             ORDER BY d.created_at ASC, d.legacy_seq ASC",
        )
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?;
        let mut dispatches: HashMap<String, ActiveDispatch> = HashMap::new();
        let mut pending_answers: HashSet<String> = HashSet::new();
        for row in dispatch_rows {
            let id: String = row.try_get("id").map_err(db_error)?;
            let key: String = row.try_get("session_key").map_err(db_error)?;
            let answer_pending: bool = row.try_get("answer_pending").map_err(db_error)?;
            if answer_pending {
                pending_answers.insert(id.clone());
            }
            dispatches.insert(
                key,
                ActiveDispatch {
                    id,
                    bot_id: row.try_get("bot_id").map_err(db_error)?,
                    title: row.try_get("title").map_err(db_error)?,
                    status: row.try_get("status").map_err(db_error)?,
                    rework_count: row.try_get("rework_count").map_err(db_error)?,
                    question: row.try_get("question").map_err(db_error)?,
                    question_id: row.try_get("question_id").map_err(db_error)?,
                    options_json: row.try_get("options_json").map_err(db_error)?,
                    done_when_json: row.try_get("done_when_json").map_err(db_error)?,
                    answer_pending,
                    updated_at: row.try_get("updated_at").map_err(db_error)?,
                },
            );
        }

        // 3. Failed outbox queues.
        let failed_rows: Vec<(String, i64)> = sqlx::query_as(
            "SELECT w.session_key, MAX(o.updated_at) AS failed_at
             FROM app.cli_agent_outbox o
             JOIN app.cli_agent_workbench w ON (w.wid, w.id) = (o.wid, o.workbench_id)
             WHERE o.wid = app.current_wid() AND o.status = 'failed' AND o.seq <> 0
               AND w.deleted_at IS NULL AND w.session_key IS NOT NULL
             GROUP BY w.session_key",
        )
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?;
        let failed_queue: HashMap<String, i64> = failed_rows.into_iter().collect();

        // 4. Team review gates awaiting user decision.
        let decide_rows: Vec<(String, Option<String>, Option<String>, i64)> = sqlx::query_as(
            "SELECT r.lead_key, g.decision_id, g.decision_reason, g.updated_at
             FROM app.cli_team_reviews g
             JOIN app.cli_team_runs r ON (r.wid, r.id) = (g.wid, g.run_id)
             WHERE g.wid = app.current_wid()
               AND r.status IN ('active', 'paused')
               AND g.phase = 'needs_decision'
             ORDER BY g.updated_at DESC, g.implementer ASC",
        )
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?;
        let mut team_decides: HashMap<String, TeamDecide> = HashMap::new();
        for (lead_key, decision_id, reason_enc, updated_at) in decide_rows {
            team_decides.entry(lead_key).or_insert(TeamDecide {
                decision_id,
                reason_enc,
                updated_at,
            });
        }

        // 5. Team runs & workers (active runs + runs whose worker has a visible pending request).
        let pending_req_keys_vec: Vec<String> = visible_reqs.keys().cloned().collect();
        let team_rows = sqlx::query(
            "WITH runs AS (
               SELECT r.wid, r.id, r.lead_key, r.status, r.created_at,
                 EXISTS (
                   SELECT 1 FROM app.cli_team_mail m
                   WHERE m.wid = r.wid AND m.run_id = r.id AND m.recipient = 'lead'
                     AND m.status IN ('pending', 'queued')
                     AND m.hold_reason IS DISTINCT FROM 'pull'
                 ) AS mail
               FROM app.cli_team_runs r
               WHERE r.wid = app.current_wid()
                 AND (r.status = 'active'
                      OR (cardinality($1::text[]) > 0 AND r.id IN (
                        SELECT tw.run_id FROM app.cli_team_workers tw
                        WHERE tw.wid = app.current_wid() AND tw.session_key = ANY($1)
                      )))
             )
             SELECT r.lead_key, r.status AS run_status, r.created_at AS run_created_at, r.mail,
                    w.id AS worker_id, w.name AS worker_name, w.session_key AS worker_key,
                    w.device_id AS worker_device_id, w.status AS worker_status,
                    COALESCE(w.parked, false) AS worker_parked,
                    d.status AS dispatch_status, d.updated_at AS dispatch_changed_at,
                    (SELECT MAX(t.updated_at)
                     FROM app.cli_team_tasks t
                     WHERE t.wid = r.wid AND t.run_id = r.id AND t.worker_id = w.id
                       AND t.status = 'ready'
                       AND NOT EXISTS (
                         SELECT 1 FROM app.cli_team_settings ts
                         WHERE ts.wid = r.wid AND ts.id = 1
                           AND pg_input_is_valid(ts.settings_json, 'jsonb')
                           AND (ts.settings_json::jsonb->>'dispatchMode' = 'off'
                                OR (jsonb_typeof(ts.settings_json::jsonb->'enabledEngines') = 'array'
                                    AND NOT EXISTS (
                                      SELECT 1
                                      FROM jsonb_array_elements_text(ts.settings_json::jsonb->'enabledEngines') e(v)
                                      WHERE e.v = w.engine
                                    )))
                       )
                       AND NOT EXISTS (
                         SELECT 1 FROM app.cli_team_dispatches x
                         WHERE x.wid = r.wid AND x.task_id = t.id
                           AND x.status IN ('starting', 'running', 'unknown')
                       )) AS ready_at
             FROM runs r
             LEFT JOIN app.cli_team_workers w ON (w.wid, w.run_id) = (r.wid, r.id)
             LEFT JOIN LATERAL (
               SELECT x.status, x.updated_at
               FROM app.cli_team_dispatches x
               WHERE x.wid = r.wid AND x.worker_id = w.id
               ORDER BY x.created_at DESC, x.legacy_seq DESC
               LIMIT 1
             ) d ON true
             ORDER BY (r.status = 'active') DESC, COALESCE(w.parked, false) ASC, w.created_at DESC",
        )
        .bind(&pending_req_keys_vec)
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?;

        // 6. Bounded union of candidate session keys.
        let mut candidate_keys: HashSet<String> = HashSet::new();
        let active_keys: Vec<String> = sqlx::query_scalar(
            "SELECT key FROM app.cli_agent_sessions
             WHERE wid = app.current_wid() AND hidden = 0 AND state IN ('running', 'waiting')
             UNION
             SELECT session_key FROM app.cli_session_attention
             WHERE wid = app.current_wid() AND turn_ended_at IS NOT NULL AND turn_ended_at > seen_at
             UNION
             SELECT session_key FROM app.cli_mobile_pending
             WHERE wid = app.current_wid() AND desktop_seen",
        )
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?;
        candidate_keys.extend(active_keys);
        candidate_keys.extend(visible_reqs.keys().cloned());
        candidate_keys.extend(held_req_keys.iter().cloned());
        candidate_keys.extend(dispatches.keys().cloned());
        candidate_keys.extend(failed_queue.keys().cloned());
        candidate_keys.extend(team_decides.keys().cloned());
        for row in &team_rows {
            let lead: String = row.try_get("lead_key").map_err(db_error)?;
            candidate_keys.insert(lead);
            if let Some(wk) = row
                .try_get::<Option<String>, _>("worker_key")
                .map_err(db_error)?
            {
                candidate_keys.insert(wk);
            }
        }

        if candidate_keys.is_empty() {
            return Ok(AttentionOutput {
                frame: json!({"type":"attention","sessions":[],"needsYou":0,"unread":0}),
                needs_you: 0,
                unread: 0,
                next_grace_at: None,
                online_devices: online_devices.clone(),
            });
        }

        let candidate_vec: Vec<String> = candidate_keys.into_iter().collect();

        // 7. Load visible candidate sessions + attention (including asked & reply) + spans + pending.
        let session_rows = sqlx::query(
            "SELECT s.key, s.device_id, s.cwd, s.title, s.state, s.last_activity_at, s.derived,
                    a.phase AS att_phase, a.phase_since, a.turn_ended_at,
                    a.turn_reason, a.turn_error, a.turn_by_bot, a.seen_at,
                    COALESCE(a.asked, false) AS att_asked, a.reply AS att_reply,
                    CASE WHEN a.turn_ended_at IS NOT NULL THEN COALESCE(
                      (SELECT GREATEST(0::bigint, COALESCE(t.ended_at, a.turn_ended_at) - t.started_at)
                       FROM app.cli_agent_turns t
                       WHERE t.wid = s.wid AND t.session_key = s.key
                         AND t.started_at <= a.turn_ended_at
                       ORDER BY t.started_at DESC, t.legacy_seq DESC LIMIT 1),
                      (SELECT GREATEST(0::bigint, COALESCE(sp2.ended_at, a.turn_ended_at) - sp2.started_at)
                       FROM app.cli_agent_spans sp2
                       WHERE sp2.wid = s.wid AND sp2.session_key = s.key
                         AND sp2.started_at <= a.turn_ended_at
                       ORDER BY sp2.started_at DESC, sp2.id DESC LIMIT 1)
                    ) END AS turn_duration_ms,
                    sp.state AS span_state, sp.started_at AS span_started_at,
                    mp.due_at AS mp_due_at, mp.ended_at AS mp_ended_at,
                    COALESCE(mp.desktop_seen, false) AS mp_desktop_seen
             FROM app.cli_agent_sessions s
             LEFT JOIN app.cli_session_attention a
               ON (a.wid, a.session_key) = (s.wid, s.key)
             LEFT JOIN app.cli_agent_spans sp
               ON (sp.wid, sp.session_key) = (s.wid, s.key) AND sp.ended_at IS NULL
             LEFT JOIN app.cli_mobile_pending mp
               ON (mp.wid, mp.session_key) = (s.wid, s.key)
             WHERE s.wid = app.current_wid()
               AND s.key = ANY($1)
               AND s.hidden = 0
               AND NOT EXISTS (
                 SELECT 1 FROM app.cli_agent_workbench w
                 WHERE w.wid = s.wid AND w.session_key = s.key
                   AND (w.archived = 1 OR w.deleted_at IS NOT NULL)
               )
               AND NOT EXISTS (
                 SELECT 1 FROM app.cli_agent_workbench_segments seg
                 JOIN app.cli_agent_workbench w
                   ON (w.wid, w.id) = (seg.wid, seg.workbench_id)
                 WHERE seg.wid = s.wid AND seg.session_key = s.key
                   AND w.session_key IS DISTINCT FROM s.key
               )",
        )
        .bind(&candidate_vec)
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?;

        let mut sessions: HashMap<String, CandidateSession> =
            HashMap::with_capacity(session_rows.len());
        for row in session_rows {
            let key: String = row.try_get("key").map_err(db_error)?;
            if input.live_sessions.get(&key).is_some_and(|l| l.archived) {
                continue;
            }
            sessions.insert(
                key.clone(),
                CandidateSession {
                    key,
                    device_id: row.try_get("device_id").map_err(db_error)?,
                    cwd: row.try_get("cwd").map_err(db_error)?,
                    title: row.try_get("title").map_err(db_error)?,
                    state: row.try_get("state").map_err(db_error)?,
                    last_activity_at: row.try_get("last_activity_at").map_err(db_error)?,
                    derived: row.try_get("derived").map_err(db_error)?,
                    att_phase: row.try_get("att_phase").map_err(db_error)?,
                    phase_since: row.try_get("phase_since").map_err(db_error)?,
                    turn_ended_at: row.try_get("turn_ended_at").map_err(db_error)?,
                    turn_reason: row.try_get("turn_reason").map_err(db_error)?,
                    turn_error: row.try_get("turn_error").map_err(db_error)?,
                    turn_by_bot: row
                        .try_get::<Option<i64>, _>("turn_by_bot")
                        .map_err(db_error)?
                        .unwrap_or(0)
                        != 0,
                    seen_at: row
                        .try_get::<Option<i64>, _>("seen_at")
                        .map_err(db_error)?
                        .unwrap_or(0),
                    asked: row.try_get("att_asked").map_err(db_error)?,
                    reply_enc: row.try_get("att_reply").map_err(db_error)?,
                    turn_duration_ms: row.try_get("turn_duration_ms").map_err(db_error)?,
                    span_state: row.try_get("span_state").map_err(db_error)?,
                    span_started_at: row.try_get("span_started_at").map_err(db_error)?,
                    mobile_pending_due: row.try_get("mp_due_at").map_err(db_error)?,
                    mobile_pending_ended: row.try_get("mp_ended_at").map_err(db_error)?,
                    mobile_desktop_seen: row.try_get("mp_desktop_seen").map_err(db_error)?,
                },
            );
        }

        if sessions.is_empty() {
            return Ok(AttentionOutput {
                frame: json!({"type":"attention","sessions":[],"needsYou":0,"unread":0}),
                needs_you: 0,
                unread: 0,
                next_grace_at: None,
                online_devices: online_devices.clone(),
            });
        }

        // 8. Build team attention map (lead progress, worker cards, parked/stopped exclusion).
        let mut leads: HashMap<String, LeadAttention> = HashMap::new();
        let mut forwarded: HashSet<String> = HashSet::new();
        let mut next_grace_at: Option<i64> = None;
        let mut consider_grace = |due: i64| {
            if due > at {
                next_grace_at = Some(next_grace_at.map_or(due, |prev| prev.min(due)));
            }
        };

        for row in team_rows {
            let lead_key: String = row.try_get("lead_key").map_err(db_error)?;
            let Some(lead_sess) = sessions.get(&lead_key) else {
                continue;
            };
            let lead_online = online_devices.contains(&lead_sess.device_id);
            let run_status: String = row.try_get("run_status").map_err(db_error)?;
            let run_created_at: i64 = row.try_get("run_created_at").map_err(db_error)?;
            let has_mail: bool = row.try_get("mail").map_err(db_error)?;
            let worker_id: Option<String> = row.try_get("worker_id").map_err(db_error)?;
            let worker_name: Option<String> = row.try_get("worker_name").map_err(db_error)?;
            let worker_key: Option<String> = row.try_get("worker_key").map_err(db_error)?;
            let worker_device: Option<String> = row.try_get("worker_device_id").map_err(db_error)?;
            let worker_status: Option<String> = row.try_get("worker_status").map_err(db_error)?;
            let worker_parked: bool = row.try_get("worker_parked").map_err(db_error)?;
            let dispatch_status: Option<String> = row.try_get("dispatch_status").map_err(db_error)?;
            let dispatch_changed_at: Option<i64> =
                row.try_get("dispatch_changed_at").map_err(db_error)?;
            let ready_at: Option<i64> = row.try_get("ready_at").map_err(db_error)?;

            let team = leads.entry(lead_key.clone()).or_insert_with(|| LeadAttention {
                active: false,
                working: false,
                working_since: None,
                workers: 0,
                completed: 0,
                cards: Vec::new(),
            });

            if let Some(wk) = worker_key.as_deref()
                && !forwarded.contains(wk)
                && let Some(ws) = sessions.get(wk)
                && online_devices.contains(&ws.device_id)
                && let Some(cards) = visible_reqs.get(wk)
            {
                let mut any = false;
                for card in cards {
                    if card.expires_at <= at {
                        continue;
                    }
                    let base =
                        assess_pending_card(card, Some(ws.cwd.as_str()), input.cipher, masks);
                    let wrapped = assess_worker_request(masks, worker_name.as_deref(), &base);
                    team.cards.push((card.id.clone(), wrapped, card.created_at));
                    any = true;
                }
                if any {
                    forwarded.insert(wk.to_owned());
                }
            }

            if run_status != "active" {
                continue;
            }
            team.active = true;
            if worker_id.is_some() {
                team.workers += 1;
            }
            if dispatch_status.as_deref() == Some("reported") {
                team.completed += 1;
            }
            if !lead_online || lead_sess.state == "stopped" {
                continue;
            }
            if has_mail {
                team.working = true;
                team.working_since = Some(
                    team.working_since
                        .map_or(run_created_at, |p| p.min(run_created_at)),
                );
            }
            if worker_parked
                || matches!(worker_status.as_deref(), Some("stopped" | "failed") | None)
            {
                continue;
            }

            let mut until: i64 = 0;
            let worker_sess = worker_key.as_deref().and_then(|k| sessions.get(k));
            if matches!(dispatch_status.as_deref(), Some("starting" | "running")) {
                if let Some(ws) = worker_sess
                    && online_devices.contains(&ws.device_id)
                    && matches!(ws.state.as_str(), "running" | "waiting")
                {
                    team.working = true;
                    let since_cand = dispatch_changed_at.unwrap_or(run_created_at);
                    team.working_since = Some(
                        team.working_since
                            .map_or(since_cand, |p| p.min(since_cand)),
                    );
                }
                let changed = dispatch_changed_at.unwrap_or(0);
                let ended = worker_sess.and_then(|ws| ws.turn_ended_at).unwrap_or(0);
                let act = worker_sess
                    .filter(|ws| ws.last_activity_at <= at)
                    .map_or(0, |ws| ws.last_activity_at);
                until = changed.max(ended).max(act).saturating_add(TEAM_PROGRESS_GRACE_MS);
            } else if let Some(ready) = ready_at
                && worker_status.as_deref() == Some("starting")
                && !paused
                && worker_device
                    .as_deref()
                    .is_some_and(|dev| online_devices.contains(dev))
            {
                until = ready.saturating_add(TEAM_PROGRESS_GRACE_MS);
            }
            if until > at {
                consider_grace(until);
                team.working = true;
                let since_cand = dispatch_changed_at.or(ready_at).unwrap_or(run_created_at);
                team.working_since = Some(
                    team.working_since
                        .map_or(since_cand, |p| p.min(since_cand)),
                );
            }
        }

        // 9. Turn routing + auto-sending + mobile roots.
        let visible_keys: Vec<String> = sessions.keys().cloned().collect();
        let unseen_keys: Vec<String> = sessions
            .values()
            .filter(|s| s.turn_ended_at.is_some_and(|end| end > s.seen_at))
            .map(|s| s.key.clone())
            .collect();

        let mut routing: HashMap<String, TurnRoute> = HashMap::new();
        let mut auto_sending: HashSet<String> = HashSet::new();
        if !unseen_keys.is_empty() {
            let route_rows = sqlx::query(
                "SELECT a.session_key, a.turn_reason,
                   CASE WHEN a.turn_reason = 'error' THEN EXISTS (
                     SELECT 1 FROM app.cli_team_runs r
                     WHERE r.wid = a.wid AND r.lead_key = a.session_key AND r.status = 'finished'
                       AND r.created_at <= a.turn_ended_at
                       AND COALESCE(r.finished_at, r.updated_at) >= (
                         SELECT MAX(o.created_at) FROM app.cli_agent_ops o
                         WHERE o.wid = a.wid AND o.session_key = a.session_key
                           AND o.op IN ('send', 'steer') AND o.status <> 'failed'
                           AND o.created_at <= a.turn_ended_at
                       )
                   ) ELSE false END AS finished_lead,
                   (SELECT CASE WHEN r.status = 'active' THEN r.lead_key ELSE '' END
                    FROM app.cli_team_workers w
                    JOIN app.cli_team_runs r ON (r.wid, r.id) = (w.wid, w.run_id)
                    WHERE w.wid = a.wid AND w.session_key = a.session_key
                    ORDER BY (r.status IN ('active', 'paused')) DESC,
                             COALESCE(w.parked, false) ASC,
                             w.created_at DESC
                    LIMIT 1) AS worker_lead,
                   bd.status AS dispatch_status,
                   bd.result_reason AS dispatch_result_reason,
                   EXISTS (
                     SELECT 1 FROM app.cli_agent_supervision_actions sa
                     WHERE sa.wid = a.wid AND sa.session_key = a.session_key
                       AND sa.ended_at = a.turn_device_ended_at
                       AND sa.status IN ('pending', 'sent')
                   ) AS supervised
                 FROM app.cli_session_attention a
                 LEFT JOIN LATERAL (
                   SELECT d.status, d.result_reason
                   FROM app.bot_cli_dispatches d
                   JOIN app.bots b ON (b.wid, b.id) = (d.wid, d.bot_id)
                   WHERE d.wid = a.wid AND d.session_key = a.session_key
                     AND d.created_at <= a.turn_ended_at AND d.updated_at >= a.turn_ended_at
                   ORDER BY d.created_at DESC, d.legacy_seq DESC
                   LIMIT 1
                 ) bd ON true
                 WHERE a.wid = app.current_wid() AND a.session_key = ANY($1)",
            )
            .bind(&unseen_keys)
            .fetch_all(self.connection())
            .await
            .map_err(db_error)?;
            for row in route_rows {
                let key: String = row.try_get("session_key").map_err(db_error)?;
                let raw_status: Option<String> = row.try_get("dispatch_status").map_err(db_error)?;
                let raw_reason: Option<String> =
                    row.try_get("dispatch_result_reason").map_err(db_error)?;
                let turn_reason: Option<String> = row.try_get("turn_reason").map_err(db_error)?;
                let dispatch_status = raw_status.as_deref().and_then(|st| {
                    normalize_dispatch_status(st, raw_reason.as_deref().or(turn_reason.as_deref()))
                });
                routing.insert(
                    key,
                    TurnRoute {
                        finished_lead: row
                            .try_get::<Option<bool>, _>("finished_lead")
                            .map_err(db_error)?
                            .unwrap_or(false),
                        worker_lead: row.try_get("worker_lead").map_err(db_error)?,
                        dispatch_status,
                        supervised: row.try_get("supervised").map_err(db_error)?,
                    },
                );
            }

            let draining_rows: Vec<String> = sqlx::query_scalar(
                "SELECT DISTINCT w.session_key
                 FROM app.cli_agent_workbench w
                 JOIN app.cli_agent_outbox o ON (o.wid, o.workbench_id) = (w.wid, w.id)
                 LEFT JOIN app.cli_agent_queue_state q ON (q.wid, q.workbench_id) = (w.wid, w.id)
                 WHERE w.wid = app.current_wid()
                   AND w.deleted_at IS NULL AND w.archived = 0
                   AND w.session_key = ANY($1)
                   AND o.status IN ('pending', 'claimed', 'uncertain')
                   AND COALESCE(q.paused, 0) = 0",
            )
            .bind(&unseen_keys)
            .fetch_all(self.connection())
            .await
            .map_err(db_error)?;
            auto_sending.extend(draining_rows);
        }

        let mobile_roots = self.cli_mobile_roots(&visible_keys).await?;
        let running_leads: HashSet<&str> = sessions
            .values()
            .filter(|s| {
                online_devices.contains(&s.device_id)
                    && s.state == "running"
                    && !visible_reqs.contains_key(&s.key)
            })
            .map(|s| s.key.as_str())
            .collect();

        // 10. Compute per-session attention phase, rank, counted, and stable `since`.
        struct ComputedView {
            key: String,
            phase: &'static str,
            rank: i32,
            counted: bool,
            since: i64,
            pending_result: bool,
            mobile_pending_result: bool,
            dispatch: Option<Value>,
            error: Option<String>,
            is_mobile_root: bool,
        }

        let mut views: Vec<ComputedView> = Vec::new();
        let mut needs_you: i64 = 0;
        let mut unread: i64 = 0;

        for session in sessions.values() {
            let key = &session.key;
            let online = online_devices.contains(&session.device_id);
            let live = input.live_sessions.get(key);
            let dispatch = dispatches.get(key);
            let team = leads.get(key);
            let team_decide = team_decides.get(key);
            let route = routing.get(key);
            let direct_cards = visible_reqs.get(key);
            let has_visible_req = direct_cards.is_some_and(|c| !c.is_empty());
            let has_held_req = held_req_keys.contains(key);
            let turn_reason = session.turn_reason.as_deref();
            let turn_error = session
                .turn_error
                .as_deref()
                .filter(|s| !s.is_empty())
                .map(str::to_owned);

            let is_live_derived = live.is_some_and(|l| l.fork_of || l.side_of);
            let is_root = !is_live_derived
                && !live.is_some_and(|l| l.archived)
                && mobile_roots.contains(key);

            let is_child_session = session.derived
                || is_live_derived
                || (route.is_some() && !mobile_roots.contains(key))
                || route.is_some_and(|r| r.worker_lead.is_some());
            let dispatch_open = dispatch.is_some()
                || route.is_some_and(|r| r.dispatch_status.is_some_and(is_dispatch_open));
            let dispatch_ended = !dispatch_open
                && route.is_some_and(|r| r.dispatch_status.is_some_and(|s| !is_dispatch_open(s)));
            let child = is_child_session || dispatch_open;
            // A settled Bot dispatch turn (including legacy reviewing/accepted
            // normalized to completed/failed/cancelled) is history per 04519bebf:
            // never surface it as unread done/asked/error or draining working.
            let has_result = route.is_some()
                && !dispatch_ended
                && turn_reason != Some("interrupted")
                && (!session.turn_by_bot || child);
            let handling = route.is_some_and(|r| {
                !paused
                    && (r.supervised
                        || r.worker_lead.as_deref().is_some_and(|lead| {
                            !lead.is_empty() && running_leads.contains(lead)
                        }))
            });
            let draining = online && session.state != "stopped" && auto_sending.contains(key);
            let asked = !is_child_session
                && has_result
                && turn_reason != Some("error")
                && !draining
                && session.state != "running"
                && session.asked;
            let failed_queue_at = failed_queue.get(key).copied();
            let queue_failed = failed_queue_at.is_some() && session.state != "running";

            let lead_error = (team.is_some_and(|t| t.active)
                || route.is_some_and(|r| r.finished_lead))
                && has_result
                && !child
                && !handling
                && turn_reason == Some("error")
                && session.state != "running";

            let has_worker_cards = team.is_some_and(|t| !t.cards.is_empty());

            let mut from_direct_card = false;
            let mut from_worker_card = false;
            let mut from_team_decide = false;
            let mut from_dispatch_decide = false;
            let mut is_queue_failed_error = false;
            let mut from_team_working = false;

            let phase: &'static str =
                if online && (has_visible_req || (session.state == "waiting" && !has_held_req)) {
                    from_direct_card = has_visible_req;
                    "needs_you"
                } else if team_decide.is_some() {
                    from_team_decide = true;
                    "decide"
                } else if dispatch.is_some_and(|d| d.effective_status() == "needs_user")
                    && session.state != "running"
                {
                    from_dispatch_decide = true;
                    "decide"
                } else if queue_failed {
                    is_queue_failed_error = true;
                    "error"
                } else if dispatch.is_some_and(|d| pending_answers.contains(&d.id)) {
                    "dispatched"
                } else if asked {
                    "asked"
                } else if lead_error {
                    "error"
                } else if has_worker_cards {
                    from_worker_card = true;
                    "needs_you"
                } else if dispatch.is_some_and(|d| d.effective_status() == "running") {
                    "dispatched"
                } else if session.state == "running" {
                    "working"
                } else if team.is_some_and(|t| t.working) || (has_result && draining) {
                    from_team_working = team.is_some_and(|t| t.working);
                    "working"
                } else if has_result && turn_reason == Some("error") && !handling {
                    "error"
                } else if has_result && !child && !handling && turn_reason != Some("error") {
                    "done"
                } else {
                    "idle"
                };

            let mut display_phase = phase;
            let mut pending_result = false;
            if matches!(display_phase, "done" | "error") && !is_queue_failed_error && !lead_error {
                if let Some(ended) = session.turn_ended_at {
                    let due = ended.saturating_add(ATTENTION_GRACE_MS);
                    if at < due {
                        consider_grace(due);
                        display_phase = "idle";
                        pending_result = true;
                    }
                }
            }

            let mut mobile_pending_result = false;
            if display_phase == "idle"
                && !pending_result
                && session.mobile_desktop_seen
                && is_root
                && !session.turn_by_bot
                && !session.asked
                && session.state != "running"
                && let (Some(due), Some(_ended)) =
                    (session.mobile_pending_due, session.mobile_pending_ended)
                && at < due
            {
                consider_grace(due);
                mobile_pending_result = true;
            }

            let is_watched = input.watched_keys.map_or(true, |set| set.contains(key));
            let in_snapshot = display_phase != "idle"
                || dispatch.is_some()
                || ((pending_result || mobile_pending_result) && is_watched);
            if !in_snapshot {
                continue;
            }

            let since = if mobile_pending_result {
                session
                    .mobile_pending_ended
                    .or(session.turn_ended_at)
                    .unwrap_or(at)
            } else if is_queue_failed_error {
                failed_queue_at.unwrap_or(at)
            } else if from_direct_card {
                direct_cards
                    .and_then(|c| c.first())
                    .map_or(session.last_activity_at, |c| c.created_at)
            } else if from_worker_card {
                team.and_then(|t| t.cards.iter().map(|c| c.2).min())
                    .unwrap_or(at)
            } else if from_team_decide {
                team_decide.map_or(at, |d| d.updated_at)
            } else if from_dispatch_decide {
                dispatch.map_or(at, |d| d.updated_at)
            } else if matches!(phase, "done" | "error" | "asked") {
                session.turn_ended_at.unwrap_or(at)
            } else if phase == "working" {
                if session.state == "running" {
                    (session.att_phase.as_deref() == Some("working"))
                        .then_some(session.phase_since)
                        .flatten()
                        .or_else(|| {
                            (session.span_state.as_deref() == Some("running"))
                                .then_some(session.span_started_at)
                                .flatten()
                        })
                        .unwrap_or(session.last_activity_at)
                } else if from_team_working {
                    (session.att_phase.as_deref() == Some("working"))
                        .then_some(session.phase_since)
                        .flatten()
                        .or_else(|| team.and_then(|t| t.working_since))
                        .or(session.turn_ended_at)
                        .unwrap_or(at)
                } else {
                    session.turn_ended_at.unwrap_or(at)
                }
            } else if phase == "needs_you" {
                (session.span_state.as_deref() == Some("waiting"))
                    .then_some(session.span_started_at)
                    .flatten()
                    .or_else(|| {
                        (session.att_phase.as_deref() == Some("needs_you"))
                            .then_some(session.phase_since)
                            .flatten()
                    })
                    .unwrap_or(session.last_activity_at)
            } else if phase == "dispatched" {
                dispatch.map_or(at, |d| d.updated_at)
            } else {
                session.phase_since.unwrap_or(at)
            };

            let counted = (is_counted_phase(display_phase) || has_worker_cards)
                && !forwarded.contains(key);
            if counted {
                needs_you += 1;
            }
            if matches!(display_phase, "done" | "asked") {
                unread += 1;
            }
            let error_text = if is_queue_failed_error {
                Some("消息发送失败".to_owned())
            } else if display_phase == "error" {
                turn_error
            } else {
                None
            };

            views.push(ComputedView {
                key: key.clone(),
                phase: display_phase,
                rank: phase_rank(display_phase),
                counted,
                since,
                pending_result,
                mobile_pending_result,
                dispatch: dispatch.map(ActiveDispatch::to_json),
                error: error_text,
                is_mobile_root: is_root,
            });
        }

        // 11. Sort: rank ASC, since DESC, key ASC.
        views.sort_by(|a, b| {
            a.rank
                .cmp(&b.rank)
                .then_with(|| b.since.cmp(&a.since))
                .then_with(|| a.key.cmp(&b.key))
        });

        // 12. Resolve sanitized workbench-preferred mobile titles & device subtitles.
        let mobile_keys: Vec<String> = views
            .iter()
            .filter(|v| v.dispatch.is_none() && v.phase != "idle" && v.is_mobile_root)
            .map(|v| v.key.clone())
            .collect();
        let fallback_titles: HashMap<String, String> = sessions
            .iter()
            .map(|(k, s)| (k.clone(), s.title.clone()))
            .collect();
        let titles = self
            .cli_mobile_titles(&mobile_keys, Some(&fallback_titles), masks)
            .await?;
        let subtitles = self.cli_mobile_subtitles(&mobile_keys, masks).await?;

        // 13. Serialize views with strictly sanitized mobile* fields.
        let mut out_sessions = Vec::with_capacity(views.len());
        for v in views {
            let mut obj = json!({
                "key": v.key,
                "phase": v.phase,
                "rank": v.rank,
                "counted": v.counted,
                "since": v.since,
            });
            if v.pending_result {
                obj["pendingResult"] = json!(true);
            }
            if v.mobile_pending_result {
                obj["mobilePendingResult"] = json!(true);
            }
            if let Some(d) = v.dispatch.as_ref() {
                obj["dispatch"] = d.clone();
            }
            if v.phase == "error"
                && let Some(err) = v.error.as_deref()
            {
                obj["error"] = json!(err);
            }
            if v.dispatch.is_none() && v.phase != "idle" && v.is_mobile_root {
                let title = titles
                    .get(&v.key)
                    .cloned()
                    .unwrap_or_else(|| "Agent 会话".to_owned());
                obj["mobileTitle"] = json!(title);
                if let Some(sub) = subtitles.get(&v.key) {
                    obj["mobileSubtitle"] = json!(sub);
                }
                if let Some(team) = leads.get(&v.key) {
                    if !team.cards.is_empty() {
                        let cards: Vec<Value> = team
                            .cards
                            .iter()
                            .map(|(id, assessed, _)| {
                                json!({
                                    "id": id,
                                    "preview": assessed.preview,
                                    "kind": assessed.kind,
                                    "quick": assessed.quick,
                                    "command": assessed.command,
                                })
                            })
                            .collect();
                        obj["workerCards"] = json!(cards);
                    }
                    if v.phase == "working" && team.active && team.workers > 0 {
                        obj["mobileTeam"] = json!({"total": team.workers, "done": team.completed});
                    }
                }
                if v.since < input.boot_ms && matches!(v.phase, "done" | "error" | "asked") {
                    obj["mobileSilent"] = json!(true);
                }
                if matches!(v.phase, "done" | "error" | "asked")
                    && let Some(dur) = sessions.get(&v.key).and_then(|s| s.turn_duration_ms)
                {
                    obj["turnDurationMs"] = json!(dur);
                }
                let mut active_request: Option<Value> = None;
                let detail = match v.phase {
                    "error" => v
                        .error
                        .as_deref()
                        .map(|e| notification_text(masks, e, false, false)),
                    "needs_you" => {
                        if let Some((cid, assessed, _)) =
                            leads.get(&v.key).and_then(|t| t.cards.first())
                        {
                            active_request = Some(json!({
                                "id": cid,
                                "kind": assessed.kind,
                                "quick": assessed.quick,
                                "command": assessed.command,
                            }));
                            Some(assessed.preview.clone())
                        } else if let Some(card) = visible_reqs.get(&v.key).and_then(|c| c.first())
                        {
                            let sess_cwd = sessions.get(&v.key).map(|s| s.cwd.as_str());
                            let assessed = assess_pending_card(card, sess_cwd, input.cipher, masks);
                            active_request = Some(json!({
                                "id": card.id,
                                "kind": assessed.kind,
                                "quick": assessed.quick,
                                "command": assessed.command,
                            }));
                            Some(assessed.preview)
                        } else {
                            None
                        }
                    }
                    "decide" => team_decides.get(&v.key).and_then(|d| {
                        let enc = d.reason_enc.as_deref()?;
                        let raw = input.cipher?.decrypt(enc).ok()?;
                        let cleaned = notification_text(masks, &raw, false, false);
                        (!cleaned.is_empty()).then_some(cleaned)
                    }),
                    "done" | "asked" => sessions.get(&v.key).and_then(|s| {
                        let enc = s.reply_enc.as_deref()?;
                        let raw = input.cipher?.decrypt(enc).ok()?;
                        let is_asked = v.phase == "asked";
                        Some(notification_text_with_options(
                            masks,
                            &raw,
                            is_asked,
                            NotificationTextOptions {
                                truncated_head: false,
                                skip_hollow: !is_asked,
                            },
                        ))
                    }),
                    _ => None,
                };
                if let Some(req) = active_request {
                    obj["request"] = req;
                }
                if let Some(p) = detail.filter(|s| !s.is_empty()) {
                    obj["mobilePreview"] = json!(p);
                }
            }
            out_sessions.push(obj);
        }

        let frame = json!({
            "type": "attention",
            "sessions": out_sessions,
            "needsYou": needs_you,
            "unread": unread,
        });
        Ok(AttentionOutput {
            frame,
            needs_you,
            unread,
            next_grace_at,
            online_devices: online_devices.clone(),
        })
    }
}
