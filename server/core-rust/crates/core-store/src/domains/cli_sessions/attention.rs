//! Unified CLI mobile-root eligibility and attention snapshot computation.
//!
//! Single source of truth for:
//! - `mobileNotify` on HTTP/WS session lists and `list.delta`
//! - `attention` WebSocket frames and `/api/state` `cliAgents.needsYou`
//! - APNs alert eligibility and Live Activity CLI items
use super::*;
use sqlx::Row;
use std::collections::{HashMap, HashSet};

pub const ATTENTION_GRACE_MS: i64 = 20_000;
pub const TEAM_PROGRESS_GRACE_MS: i64 = 120_000;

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
}

#[derive(Debug, Clone)]
pub struct AttentionOutput {
    pub frame: Value,
    pub needs_you: i64,
    pub unread: i64,
    pub next_grace_at: Option<i64>,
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
    updated_at: i64,
}

struct LeadAttention {
    active: bool,
    working: bool,
    working_since: Option<i64>,
    workers: i64,
    completed: i64,
    cards: Vec<(String, String, i64)>, // (card_id, preview, created_at)
}

struct CandidateSession {
    key: String,
    device_id: String,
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
    span_state: Option<String>,
    span_started_at: Option<i64>,
    mobile_pending_due: Option<i64>,
    mobile_pending_ended: Option<i64>,
    mobile_desktop_seen: bool,
}

struct TurnRoute {
    finished_lead: bool,
    worker_lead: Option<String>,
    dispatch_status: Option<String>,
    supervised: bool,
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
        "reviewing" => 32,
        _ => 40,
    }
}

fn is_counted_phase(phase: &str) -> bool {
    matches!(phase, "error" | "needs_you" | "decide")
}

fn clip_simple(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        text.to_owned()
    } else {
        format!(
            "{}…",
            text.chars()
                .take(limit.saturating_sub(1))
                .collect::<String>()
        )
    }
}

fn basic_card_preview(card: &PendingCard, cipher: Option<&WorkspaceCipher>) -> String {
    if card.kind.starts_with("secret-") || card.tool.starts_with("nexbot:secret:") {
        return if card.kind == "secret-fill" || card.tool == "nexbot:secret:fill" {
            "请填写密钥".to_owned()
        } else {
            "允许使用密钥吗？".to_owned()
        };
    }
    if card.kind == "question" {
        if let Some(c) = cipher {
            if let Some(opts) = card
                .options_enc
                .as_deref()
                .and_then(|s| c.decrypt_json::<Value>(s).ok())
                && let Some(q) = opts["questions"]
                    .as_array()
                    .and_then(|a| a.first())
                    .and_then(|v| v["question"].as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            {
                return clip_simple(q, 140);
            }
            if let Some(s) = card
                .summary_enc
                .as_deref()
                .and_then(|s| c.decrypt_json::<Value>(s).ok())
                && let Some(sum) = s["summary"]
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            {
                return clip_simple(sum, 140);
            }
        }
        return "有个问题等你确认".to_owned();
    }
    "需要你确认一下".to_owned()
}

impl<M> PgTx<M> {
    /// Returns the subset of `keys` that are eligible mobile main sessions.
    ///
    /// Mirrors legacy `markMobileRoots`: excludes hidden, derived (`forkOf`/`sideOf`),
    /// team workers (including pooled/reused workers), non-main / child / archived /
    /// deleted workbench rows, superseded workbench segments, sessions started by
    /// `team:*` / `bot:*` / `forkFrom`, and sessions with an open Bot dispatch
    /// (`running`/`reviewing`/`needs_user`).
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
                   AND bd.status IN ('running', 'reviewing', 'needs_user')
               )",
        )
        .bind(keys)
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?;
        Ok(rows.into_iter().collect())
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
            if is_held && kind == "permission" {
                held_req_keys.insert(key);
                continue;
            }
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
               AND d.status IN ('running', 'reviewing', 'needs_user')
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
        let decide_rows: Vec<(String, Option<String>, i64)> = sqlx::query_as(
            "SELECT r.lead_key, g.decision_id, g.updated_at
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
        for (lead_key, decision_id, updated_at) in decide_rows {
            team_decides.entry(lead_key).or_insert(TeamDecide {
                decision_id,
                updated_at,
            });
        }

        // 5. Team runs & workers (active runs + runs whose worker has a visible pending request).
        let pending_req_keys_vec: Vec<String> = visible_reqs.keys().cloned().collect();
        let team_rows = sqlx::query(
            "WITH runs AS (
               SELECT r.id, r.lead_key, r.status, r.created_at,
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
                                    AND NOT (ts.settings_json::jsonb->'enabledEngines' ? w.engine)))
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

        // 6. Collect the bounded union of candidate session keys so a 5000-session
        // workspace never scans idle rows.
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
            });
        }

        let candidate_vec: Vec<String> = candidate_keys.into_iter().collect();

        // 7. Load visible candidate sessions + attention + open spans + mobile pending.
        let session_rows = sqlx::query(
            "SELECT s.key, s.device_id, s.title, s.state, s.last_activity_at, s.derived,
                    a.phase AS att_phase, a.phase_since, a.turn_ended_at, a.turn_device_ended_at,
                    a.turn_reason, a.turn_error, a.turn_by_bot, a.seen_at,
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
                    let name = worker_name.as_deref().unwrap_or("").trim();
                    let prefix = if name.is_empty() {
                        "工人：".to_owned()
                    } else {
                        format!("工人 {name}：")
                    };
                    let preview =
                        clip_simple(&format!("{prefix}{}", basic_card_preview(card, input.cipher)), 140);
                    team.cards.push((card.id.clone(), preview, card.created_at));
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
            // Parked or released/stopped/failed workers must never count as still working.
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

        // 9. Turn routing + auto-sending + mobile roots (single batched query each).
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
                "SELECT a.session_key,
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
                   (SELECT d.status
                    FROM app.bot_cli_dispatches d
                    JOIN app.bots b ON (b.wid, b.id) = (d.wid, d.bot_id)
                    WHERE d.wid = a.wid AND d.session_key = a.session_key
                      AND d.created_at <= a.turn_ended_at AND d.updated_at >= a.turn_ended_at
                    ORDER BY d.created_at DESC, d.legacy_seq DESC
                    LIMIT 1) AS dispatch_status,
                   EXISTS (
                     SELECT 1 FROM app.cli_agent_supervision_actions sa
                     WHERE sa.wid = a.wid AND sa.session_key = a.session_key
                       AND sa.ended_at = a.turn_device_ended_at
                       AND sa.status IN ('pending', 'sent')
                   ) AS supervised
                 FROM app.cli_session_attention a
                 WHERE a.wid = app.current_wid() AND a.session_key = ANY($1)",
            )
            .bind(&unseen_keys)
            .fetch_all(self.connection())
            .await
            .map_err(db_error)?;
            for row in route_rows {
                let key: String = row.try_get("session_key").map_err(db_error)?;
                routing.insert(
                    key,
                    TurnRoute {
                        finished_lead: row
                            .try_get::<Option<bool>, _>("finished_lead")
                            .map_err(db_error)?
                            .unwrap_or(false),
                        worker_lead: row.try_get("worker_lead").map_err(db_error)?,
                        dispatch_status: row.try_get("dispatch_status").map_err(db_error)?,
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
            device_id: String,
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
            let child = is_child_session
                || dispatch.is_some()
                || route.is_some_and(|r| r.dispatch_status.is_some());
            let has_result = route.is_some()
                && turn_reason != Some("interrupted")
                && (!session.turn_by_bot || child);
            let handling = route.is_some_and(|r| {
                r.dispatch_status.as_deref() == Some("accepted")
                    || (!paused
                        && (r.supervised
                            || r.worker_lead
                                .as_deref()
                                .is_some_and(|lead| !lead.is_empty() && running_leads.contains(lead))))
            });
            let draining =
                online && session.state != "stopped" && auto_sending.contains(key);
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

            // Exact phase priority from compute() + spec B:
            // needs_you > decide > queue_failed error > Bot pending_answer dispatched >
            // (asked in Step D) > lead_error > worker_cards needs_you > dispatched >
            // working > reviewing > team.working / draining > error > done > idle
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
                } else if lead_error {
                    "error"
                } else if has_worker_cards {
                    from_worker_card = true;
                    "needs_you"
                } else if dispatch.is_some_and(|d| d.effective_status() == "running") {
                    "dispatched"
                } else if session.state == "running" {
                    "working"
                } else if dispatch.is_some_and(|d| d.effective_status() == "reviewing") {
                    "reviewing"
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
                && session.state != "running"
                && let (Some(due), Some(_ended)) =
                    (session.mobile_pending_due, session.mobile_pending_ended)
                && at < due
            {
                consider_grace(due);
                mobile_pending_result = true;
            }

            let is_watched = input
                .watched_keys
                .map_or(true, |set| set.contains(key));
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
            } else if matches!(phase, "dispatched" | "reviewing") {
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
                device_id: session.device_id.clone(),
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

        // 11. Sort: rank ASC, since DESC, key ASC (exact match with old attention.ts).
        views.sort_by(|a, b| {
            a.rank
                .cmp(&b.rank)
                .then_with(|| b.since.cmp(&a.since))
                .then_with(|| a.key.cmp(&b.key))
        });

        // 12. Batch-fetch workbench titles & device names for eligible mobile roots.
        let mobile_keys: Vec<String> = views
            .iter()
            .filter(|v| v.dispatch.is_none() && v.phase != "idle" && v.is_mobile_root)
            .map(|v| v.key.clone())
            .collect();
        let mut wb_titles: HashMap<String, String> = HashMap::new();
        let mut device_names: HashMap<String, String> = HashMap::new();
        if !mobile_keys.is_empty() {
            let wb_rows: Vec<(String, String)> = sqlx::query_as(
                "SELECT session_key, title
                 FROM app.cli_agent_workbench
                 WHERE wid = app.current_wid()
                   AND session_key = ANY($1)
                   AND deleted_at IS NULL AND btrim(title) <> ''
                 ORDER BY updated_at DESC, legacy_seq DESC",
            )
            .bind(&mobile_keys)
            .fetch_all(self.connection())
            .await
            .map_err(db_error)?;
            for (k, t) in wb_rows {
                wb_titles.entry(k).or_insert(t);
            }

            let dev_ids: Vec<String> = views
                .iter()
                .filter(|v| v.dispatch.is_none() && v.phase != "idle" && v.is_mobile_root)
                .map(|v| v.device_id.clone())
                .collect::<HashSet<_>>()
                .into_iter()
                .collect();
            if !dev_ids.is_empty() {
                let dev_rows: Vec<(String, String)> = sqlx::query_as(
                    "SELECT id, name FROM app.devices
                     WHERE wid = app.current_wid() AND status <> 'revoked' AND id = ANY($1)",
                )
                .bind(&dev_ids)
                .fetch_all(self.connection())
                .await
                .map_err(db_error)?;
                for (id, name) in dev_rows {
                    device_names.insert(id, name);
                }
            }
        }

        // 13. Serialize views with mobile metadata.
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
                let raw_title = wb_titles
                    .get(&v.key)
                    .map(String::as_str)
                    .or_else(|| sessions.get(&v.key).map(|s| s.title.as_str()))
                    .unwrap_or("")
                    .trim();
                let title = if raw_title.is_empty() {
                    "Agent 会话".to_owned()
                } else {
                    clip_simple(raw_title, 28)
                };
                obj["mobileTitle"] = json!(title);
                if let Some(name) = device_names
                    .get(&v.device_id)
                    .map(|s| s.trim())
                    .filter(|s| !s.is_empty())
                {
                    obj["mobileSubtitle"] = json!(clip_simple(name, 32));
                }
                if let Some(team) = leads.get(&v.key) {
                    if !team.cards.is_empty() {
                        let cards: Vec<Value> = team
                            .cards
                            .iter()
                            .map(|(id, preview, _)| json!({"id": id, "preview": preview}))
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
                let preview = match v.phase {
                    "needs_you" => leads
                        .get(&v.key)
                        .and_then(|t| t.cards.first())
                        .map(|c| c.1.clone())
                        .or_else(|| {
                            visible_reqs
                                .get(&v.key)
                                .and_then(|c| c.first())
                                .map(|card| basic_card_preview(card, input.cipher))
                        }),
                    _ => None,
                };
                if let Some(p) = preview.filter(|s| !s.is_empty()) {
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
        })
    }
}
