//! Periodic memory health inspection (NexBot-native only; no Hindsight checks).
//! Mirrors `server/personal-os/memory-health.ts`: detects repeated background
//! step failures, recall embed/rerank degradation, extraction stalls, coding
//! session matter failures/stalls, and invalid session summaries, persists
//! active alerts in `app.memory_alerts`, and creates deduplicated owner notice
//! todos with Vault secret redaction.
use super::*;
use core_domain::domains::{
    library::projects::folder,
    todos::Hooks as TodoHooks,
    vault::{Masks, VaultKey},
};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

pub const HEALTH_INTERVAL_MS: i64 = 10 * 60_000;
const HOUR_MS: i64 = 3_600_000;
const DAY_MS: i64 = 86_400_000;
/// A background step failing this many times in a row.
pub const STEP_FAILURES: i64 = 3;
/// Query-time embedding or rerank failing more than 20% of at least 5 calls in the last hour.
pub const DEGRADED_MIN_CALLS: i64 = 5;
/// Session summaries ending invalid more than 50% of at least 10 calls in a day.
pub const SUMMARY_MIN_CALLS: i64 = 10;
const MATTER_PURPOSE: &str = "nexagent-matters";
const DAILY: &str = "日常";
const MATTER_TITLE_PREFIX: &str = "事项 · ";
const STALLED_BOT_BATCH: usize = 128;
const STALLED_SESSION_BATCH: usize = 256;

type SessionRow = (String, String, String, Option<String>);
type MatterStateRow = (i64, String, i64, i64);
type StalledBatch<'a> = (
    Vec<&'a str>,
    Vec<i64>,
    Vec<&'a str>,
    HashMap<&'a str, &'a str>,
);

struct StalledSessionCandidate<'a> {
    session_key: &'a str,
    folder_key: &'a str,
    covered_until: i64,
    covered_turn: &'a str,
}

fn collect_stalled_candidates<'a>(
    folders: &'a BTreeMap<String, Vec<SessionRow>>,
    states: &'a HashMap<String, MatterStateRow>,
    fallback: &'a (i64, String),
    day_ago: i64,
) -> Vec<StalledSessionCandidate<'a>> {
    let mut candidates = Vec::new();
    for (folder_key, list) in folders {
        let (covered_until, covered_turn) = states
            .get(folder_key)
            .map(|(u, t, _, _)| (*u, t.as_str()))
            .unwrap_or((fallback.0, fallback.1.as_str()));
        // `(ended_at, turn_id) > (covered_until, covered_turn)` implies `ended_at >= covered_until`,
        // so no turn can simultaneously satisfy `ended_at <= day_ago` when `covered_until > day_ago`.
        if covered_until > day_ago {
            continue;
        }
        for row in list {
            candidates.push(StalledSessionCandidate {
                session_key: row.0.as_str(),
                folder_key: folder_key.as_str(),
                covered_until,
                covered_turn,
            });
        }
    }
    candidates
}

fn next_stalled_batch<'a>(
    candidates: &[StalledSessionCandidate<'a>],
    cursor: &mut usize,
    stalled_folders: &HashSet<&'a str>,
    batch_size: usize,
) -> StalledBatch<'a> {
    let mut session_keys = Vec::new();
    let mut covered_untils = Vec::new();
    let mut covered_turns = Vec::new();
    let mut session_folders = HashMap::new();
    while *cursor < candidates.len() && session_keys.len() < batch_size {
        let item = &candidates[*cursor];
        *cursor += 1;
        if stalled_folders.contains(item.folder_key) {
            continue;
        }
        session_keys.push(item.session_key);
        covered_untils.push(item.covered_until);
        covered_turns.push(item.covered_turn);
        session_folders.insert(item.session_key, item.folder_key);
    }
    (session_keys, covered_untils, covered_turns, session_folders)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryAlert {
    pub key: String,
    pub title: String,
    pub detail: String,
}

fn clip_utf16(raw: &str, max_units: usize) -> String {
    let trimmed = raw.trim();
    let mut out = String::new();
    let mut units = 0usize;
    for ch in trimmed.chars() {
        let len = ch.len_utf16();
        if units + len > max_units {
            break;
        }
        out.push(ch);
        units += len;
    }
    out.trim().to_owned()
}

fn clip_chars(raw: &str, max_chars: usize) -> String {
    raw.chars().take(max_chars).collect()
}

fn format_project_names(
    folders: &[&Vec<SessionRow>],
    resolver: &project::ProjectMap,
    books: &HashMap<String, String>,
) -> String {
    let mut seen = BTreeSet::new();
    let mut names = Vec::new();
    for sessions in folders {
        let Some((_, device, cwd, repo_root)) = sessions.first() else {
            continue;
        };
        let key = resolver
            .resolve(cwd, repo_root.as_deref(), Some(device.as_str()))
            .unwrap_or_else(|| DAILY.to_owned());
        let label = books.get(&key).cloned().unwrap_or(key);
        if seen.insert(label.clone()) {
            names.push(label);
        }
    }
    names.join("、")
}

impl<M: Send> PgTx<M> {
    async fn waiting_stalled_sessions(
        &mut self,
        session_keys: &[&str],
        covered_untils: &[i64],
        covered_turns: &[&str],
        day_ago: i64,
    ) -> Result<Vec<String>> {
        sqlx::query_scalar(
            "WITH candidates AS MATERIALIZED (
               SELECT c.session_key
               FROM unnest($1::text[], $2::bigint[], $3::text[])
                 AS c(session_key, covered_until, covered_turn)
               JOIN LATERAL (
                 SELECT 1
                 FROM app.cli_agent_sessions s
                 WHERE s.wid = app.current_wid()
                   AND s.key = c.session_key
                   AND s.hidden = 0
                 LIMIT 1
               ) live ON true
               JOIN LATERAL (
                 SELECT 1
                 FROM app.cli_agent_turns t
                 WHERE t.wid = app.current_wid()
                   AND t.session_key = c.session_key
                   AND t.ended_at IS NOT NULL
                   AND t.ended_at >= c.covered_until
                   AND t.ended_at <= $4
                   AND (
                     t.ended_at > c.covered_until
                     OR t.turn_id COLLATE \"C\" > c.covered_turn
                   )
                 LIMIT 1
               ) hit ON true
             )
             SELECT c.session_key
             FROM candidates c
             WHERE NOT EXISTS (
                 SELECT 1 FROM app.group_cli_sessions g
                 WHERE g.wid = app.current_wid() AND g.session_key = c.session_key
               )
               AND NOT EXISTS (
                 SELECT 1 FROM app.cli_team_workers w
                 WHERE w.wid = app.current_wid() AND w.session_key = c.session_key
               )
               AND NOT EXISTS (
                 SELECT 1 FROM app.cli_agent_ops o
                 WHERE o.wid = app.current_wid()
                   AND o.session_key = c.session_key
                   AND o.op = 'start'
                   AND o.status = 'succeeded'
                   AND (
                     o.created_by LIKE 'team:%'
                     OR o.created_by LIKE 'group:%'
                     OR EXISTS (
                       SELECT 1 FROM app.cli_team_dispatches d
                       WHERE d.wid = o.wid AND d.start_op_id = o.id
                     )
                   )
               )
               AND NOT EXISTS (
                 SELECT 1 FROM app.cli_agent_workbench b
                 WHERE b.wid = app.current_wid()
                   AND b.deleted_at IS NOT NULL
                   AND b.session_key = c.session_key
               )
               AND NOT EXISTS (
                 SELECT 1
                 FROM app.cli_agent_workbench_segments x
                 JOIN app.cli_agent_workbench b
                   ON b.wid = x.wid AND b.id = x.workbench_id
                 WHERE x.wid = app.current_wid()
                   AND x.session_key = c.session_key
                   AND b.deleted_at IS NOT NULL
               )",
        )
        .bind(session_keys)
        .bind(covered_untils)
        .bind(covered_turns)
        .bind(day_ago)
        .fetch_all(self.connection())
        .await
        .map_err(db_error)
    }

    /// Collect all currently active NexBot memory health alerts for this workspace.
    /// Does not perform any external or Hindsight checks.
    pub async fn memory_health_alerts(
        &mut self,
        owner: &str,
        masks: &Masks,
        at: i64,
    ) -> Result<Vec<MemoryAlert>> {
        self.check_manager(owner)?;
        let mut alerts = Vec::new();

        // 1. Background memory step repeatedly failing (>= 3).
        let failing_steps: Vec<(String, String, String, i64, Option<String>)> = sqlx::query_as(
            "SELECT s.bot_id, coalesce(nullif(trim(b.name),''), s.bot_id), s.step, s.failures, s.error
             FROM app.assistant_memory_steps s
             JOIN app.bots b ON b.wid = s.wid AND b.id = s.bot_id
             WHERE s.wid = app.current_wid()
               AND b.owner_user_id = $1
               AND b.status = 'active'
               AND s.failures >= $2
             ORDER BY s.bot_id, s.step",
        )
        .bind(owner)
        .bind(STEP_FAILURES)
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?;
        for (bot_id, bot_name, step, failures, error) in failing_steps {
            let safe_error = clip_chars(&masks.redact(error.as_deref().unwrap_or("未知")), 200);
            alerts.push(MemoryAlert {
                key: format!("step:{bot_id}:{step}"),
                title: format!("记忆整理连续失败：{bot_name}"),
                detail: format!("「{step}」步骤已连续失败 {failures} 次，最近的错误：{safe_error}"),
            });
        }

        // 2. Recall degraded: embed or rerank failing > 20% of >= 5 task calls in the last hour.
        let hour_ago = at.saturating_sub(HOUR_MS);
        let recall_stats: HashMap<String, (i64, i64)> = sqlx::query_as::<_, (String, i64, i64)>(
            "SELECT purpose,
                    count(*)::bigint,
                    coalesce(sum(CASE WHEN status = 'failed' THEN 1 ELSE 0 END), 0)::bigint
             FROM app.assistant_usage
             WHERE wid = app.current_wid()
               AND purpose IN ('embed', 'rerank')
               AND task_id IS NOT NULL
               AND created_at >= $1
             GROUP BY purpose",
        )
        .bind(hour_ago)
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?
        .into_iter()
        .map(|(purpose, total, failed)| (purpose, (total, failed)))
        .collect();
        for (purpose, label) in [("embed", "查询向量"), ("rerank", "重排")] {
            let (total, failed) = recall_stats.get(purpose).copied().unwrap_or((0, 0));
            // failed / total > 0.2  <=>  failed * 5 > total
            if total >= DEGRADED_MIN_CALLS && failed.saturating_mul(5) > total {
                alerts.push(MemoryAlert {
                    key: format!("recall:{purpose}"),
                    title: format!("记忆召回降级：{label}失败"),
                    detail: format!(
                        "最近一小时 {total} 次{label}请求中有 {failed} 次失败，失败时召回只能用关键词检索。请检查 Mac 上的向量与重排服务。"
                    ),
                });
            }
        }

        // 3 & 4. Extraction stalled (> 24h) and coding-session matter failures/stalls.
        let workspace_enabled: bool = opt!(
            self,
            "SELECT enabled = 1 FROM app.workspace_memory_settings WHERE wid = app.current_wid() AND id = 1"
        )
        .unwrap_or(false);
        if workspace_enabled {
            let bots: Vec<(String, String, i64)> = sqlx::query_as(
                "SELECT s.bot_id, coalesce(nullif(trim(b.name),''), s.bot_id), s.cursor_seq
                 FROM app.assistant_memory_settings s
                 JOIN app.bots b ON b.wid = s.wid AND b.id = s.bot_id
                 WHERE s.wid = app.current_wid()
                   AND b.owner_user_id = $1
                   AND s.enabled = 1
                   AND b.status = 'active'
                 ORDER BY s.bot_id",
            )
            .bind(owner)
            .fetch_all(self.connection())
            .await
            .map_err(db_error)?;
            if !bots.is_empty() {
                let mut stale_bots: HashSet<String> = HashSet::new();
                if let Some(cutoff) = at.checked_sub(DAY_MS) {
                    for chunk in bots.chunks(STALLED_BOT_BATCH) {
                        let bot_ids: Vec<&str> = chunk.iter().map(|b| b.0.as_str()).collect();
                        let cursors: Vec<i64> = chunk.iter().map(|b| b.2).collect();
                        let hits: Vec<String> = sqlx::query_scalar(
                            "SELECT b.bot_id
                             FROM unnest($1::text[], $2::bigint[]) AS b(bot_id, cursor_seq)
                             JOIN LATERAL (
                               SELECT 1
                               FROM app.chat_visible m
                               WHERE m.bot_id = b.bot_id
                                 AND m.seq > b.cursor_seq
                                 AND m.created_at <= $3
                                 AND m.role IN ('user', 'assistant', 'peer')
                                 AND m.source_key NOT LIKE 'stock-history:%'
                                 AND NOT EXISTS (
                                   SELECT 1
                                   FROM app.memory_pending_targets p
                                   WHERE p.wid = app.current_wid()
                                     AND p.kind = 'tasks'
                                     AND p.target_id = m.task_id
                                 )
                                 AND NOT EXISTS (
                                   SELECT 1
                                   FROM app.memory_blocked h
                                   WHERE h.kind = 'messages' AND h.id = m.id
                                 )
                               LIMIT 1
                             ) hit ON true",
                        )
                        .bind(&bot_ids)
                        .bind(&cursors)
                        .bind(cutoff)
                        .fetch_all(self.connection())
                        .await
                        .map_err(db_error)?;
                        stale_bots.extend(hits);
                    }
                } else {
                    for (bot_id, _, cursor_seq) in &bots {
                        let first: Option<i64> = sqlx::query_scalar(
                            "SELECT min(m.created_at)
                             FROM app.chat_visible m
                             WHERE m.bot_id = $1
                               AND m.seq > $2
                               AND m.role IN ('user','assistant','peer')
                               AND m.source_key NOT LIKE 'stock-history:%'
                               AND NOT EXISTS(
                                 SELECT FROM app.memory_pending_targets p
                                 WHERE p.wid = app.current_wid() AND p.kind = 'tasks' AND p.target_id = m.task_id
                               )
                               AND NOT EXISTS(
                                 SELECT FROM app.memory_blocked h
                                 WHERE h.kind = 'messages' AND h.id = m.id
                               )",
                        )
                        .bind(bot_id)
                        .bind(*cursor_seq)
                        .fetch_one(self.connection())
                        .await
                        .map_err(db_error)?;
                        if let Some(first) = first
                            && at.saturating_sub(first) >= DAY_MS
                        {
                            stale_bots.insert(bot_id.clone());
                        }
                    }
                }
                if !stale_bots.is_empty() {
                    let stale_ids: Vec<&str> = bots
                        .iter()
                        .filter(|(bot_id, _, _)| stale_bots.contains(bot_id))
                        .map(|(bot_id, _, _)| bot_id.as_str())
                        .collect();
                    let last_retain: HashMap<String, i64> = sqlx::query_as::<_, (String, i64)>(
                        "SELECT bot_id, coalesce(max(created_at), 0)::bigint
                         FROM app.assistant_usage
                         WHERE wid = app.current_wid()
                           AND bot_id = ANY($1::text[])
                           AND purpose = 'retain'
                           AND status = 'succeeded'
                         GROUP BY bot_id",
                    )
                    .bind(&stale_ids)
                    .fetch_all(self.connection())
                    .await
                    .map_err(db_error)?
                    .into_iter()
                    .collect();
                    for (bot_id, bot_name, _) in &bots {
                        if !stale_bots.contains(bot_id) {
                            continue;
                        }
                        let last = last_retain.get(bot_id).copied().unwrap_or(0);
                        if at.saturating_sub(last) >= DAY_MS {
                            alerts.push(MemoryAlert {
                                key: format!("stalled:{bot_id}"),
                                title: format!("记忆提取停滞：{bot_name}"),
                                detail: "有超过一天的新对话还没有提取成长期记忆，最近一天也没有成功的提取。请检查记忆模型配置与服务状态。".to_owned(),
                            });
                        }
                    }
                }
            }

            // 4. Coding session matter pages: consecutive failures (>= 3) or stalled (> 24h without success in 6h).
            let has_cli: bool = val!(
                self,
                "SELECT to_regclass('app.cli_agent_sessions') IS NOT NULL
                    AND to_regclass('app.cli_agent_turns') IS NOT NULL"
            );
            if has_cli {
                let sessions: Vec<SessionRow> = sqlx::query_as(
                    "SELECT key, device_id, cwd, repo_root
                     FROM app.cli_agent_sessions
                     WHERE wid = app.current_wid() AND hidden = 0
                     ORDER BY last_activity_at, key",
                )
                .fetch_all(self.connection())
                .await
                .map_err(db_error)?;
                let mut folders: BTreeMap<String, Vec<SessionRow>> = BTreeMap::new();
                for row in sessions {
                    let (key, _) = folder(&row.2);
                    let Some(key) = key else { continue };
                    if validate_content("", &key).is_err() || permission_memory(&key) {
                        continue;
                    }
                    folders.entry(key).or_default().push(row);
                }
                if !folders.is_empty() {
                    let fallback: (i64, String) = sqlx::query_as(
                        "SELECT covered_until, covered_turn
                         FROM app.cli_memory_state
                         WHERE wid = app.current_wid() AND id = 1",
                    )
                    .fetch_optional(self.connection())
                    .await
                    .map_err(db_error)?
                    .unwrap_or((0, String::new()));

                    let states: HashMap<String, MatterStateRow> =
                        sqlx::query_as::<_, (String, i64, String, i64, i64)>(
                            "SELECT project_key, covered_until, covered_turn, failures, coalesce(last_success, 0)::bigint
                         FROM app.matter_state
                         WHERE wid = app.current_wid()",
                        )
                        .fetch_all(self.connection())
                        .await
                        .map_err(db_error)?
                        .into_iter()
                        .map(|(k, until, turn, failures, last_success)| {
                            (k, (until, turn, failures, last_success))
                        })
                        .collect();

                    let mut failing = Vec::new();
                    for (key, list) in &folders {
                        let failures = states.get(key).map_or(0, |s| s.2);
                        if failures >= STEP_FAILURES {
                            failing.push(list);
                        }
                    }

                    let last_matter_usage: i64 = sqlx::query_scalar(
                        "SELECT coalesce(max(created_at), 0)::bigint
                         FROM app.assistant_usage
                         WHERE wid = app.current_wid()
                           AND purpose = $1
                           AND status = 'succeeded'",
                    )
                    .bind(MATTER_PURPOSE)
                    .fetch_one(self.connection())
                    .await
                    .map_err(db_error)?;
                    let last_matter_state = states.values().map(|s| s.3).max().unwrap_or(0);
                    let last_matter = last_matter_usage.max(last_matter_state);

                    let mut stalled = Vec::new();
                    if at.saturating_sub(last_matter) >= 6 * HOUR_MS {
                        let day_ago = at.saturating_sub(DAY_MS);
                        let candidates =
                            collect_stalled_candidates(&folders, &states, &fallback, day_ago);
                        let mut stalled_folders: HashSet<&str> = HashSet::new();
                        let mut cursor = 0usize;
                        while cursor < candidates.len() {
                            let (session_keys, covered_untils, covered_turns, session_folders) =
                                next_stalled_batch(
                                    &candidates,
                                    &mut cursor,
                                    &stalled_folders,
                                    STALLED_SESSION_BATCH,
                                );
                            if session_keys.is_empty() {
                                break;
                            }
                            let waiting_sessions = self
                                .waiting_stalled_sessions(
                                    &session_keys,
                                    &covered_untils,
                                    &covered_turns,
                                    day_ago,
                                )
                                .await?;
                            for session_key in waiting_sessions {
                                if let Some(&folder_key) = session_folders.get(session_key.as_str())
                                {
                                    stalled_folders.insert(folder_key);
                                }
                            }
                        }
                        for (key, list) in &folders {
                            if stalled_folders.contains(key.as_str()) {
                                stalled.push(list);
                            }
                        }
                    }

                    if !failing.is_empty() || !stalled.is_empty() {
                        let resolver = self.project_map().await?;
                        let books: HashMap<String, String> = sqlx::query_as::<_, (String, String)>(
                            "SELECT project_key, title
                             FROM app.kb_books
                             WHERE wid = app.current_wid()
                               AND workspace_id = 'personal'
                               AND owner_user_id = $1
                               AND scope = 'workspace'
                               AND status = 'active'
                               AND project_key IS NOT NULL
                             ORDER BY created_at, id",
                        )
                        .bind(owner)
                        .fetch_all(self.connection())
                        .await
                        .map_err(db_error)?
                        .into_iter()
                        .map(|(k, title)| {
                            let name = title
                                .strip_prefix(MATTER_TITLE_PREFIX)
                                .unwrap_or(&title)
                                .to_owned();
                            (k, name)
                        })
                        .collect();

                        if !failing.is_empty() {
                            let names = format_project_names(&failing, &resolver, &books);
                            alerts.push(MemoryAlert {
                                key: "nexagent:failures".to_owned(),
                                title: "编码会话整理连续失败".to_owned(),
                                detail: format!(
                                    "以下项目的编码会话已连续 {STEP_FAILURES} 次没有整理成功：{names}。请检查记忆模型配置与服务状态。"
                                ),
                            });
                        }
                        if !stalled.is_empty() {
                            let names = format_project_names(&stalled, &resolver, &books);
                            alerts.push(MemoryAlert {
                                key: "nexagent:stalled".to_owned(),
                                title: "编码会话整理停滞".to_owned(),
                                detail: format!(
                                    "以下项目有超过一天的编码会话还没有整理，且最近 6 小时没有成功的整理：{names}。请检查记忆模型配置与服务状态。"
                                ),
                            });
                        }
                    }
                }
            }
        }

        // 5. Session summaries ending invalid > 50% of >= 10 calls in the last 24h.
        let (total, invalid): (i64, i64) = sqlx::query_as(
            "SELECT count(*)::bigint,
                    coalesce(sum(CASE WHEN status='invalid' THEN 1 ELSE 0 END), 0)::bigint
             FROM app.assistant_usage
             WHERE wid = app.current_wid()
               AND purpose = 'cli-session-summary'
               AND created_at >= $1",
        )
        .bind(at.saturating_sub(DAY_MS))
        .fetch_one(self.connection())
        .await
        .map_err(db_error)?;
        // invalid / total > 0.5  <=>  invalid * 2 > total
        if total >= SUMMARY_MIN_CALLS && invalid.saturating_mul(2) > total {
            alerts.push(MemoryAlert {
                key: "summaries".to_owned(),
                title: "会话摘要多数没有生成".to_owned(),
                detail: format!(
                    "最近一天 {total} 次会话摘要中有 {invalid} 次没有正常结束。请检查摘要模型的输出上限与超时。"
                ),
            });
        }

        Ok(alerts)
    }
}

impl PgWrite {
    /// Persist a lightweight query-time `embed` or `rerank` outcome in
    /// `app.assistant_usage` for
    /// `memory_health_alerts`'s `purpose` + `task_id IS NOT NULL` query.
    pub async fn record_recall_usage(
        &mut self,
        owner: &str,
        bot: &str,
        purpose: &str,
        model: &str,
        status: &str,
        at: i64,
    ) -> Result<()> {
        self.check_owner(owner)?;
        if !matches!(purpose, "embed" | "rerank") || !matches!(status, "succeeded" | "failed") {
            return Err(CoreError::Invalid);
        }
        let bot_id = if bot.trim().is_empty() {
            "workspace"
        } else {
            bot.trim()
        };
        let task_id = format!("recall:{}", self.context().request_id());
        let boot = self.fence().owner_boot();
        sqlx::query(
            "INSERT INTO app.assistant_usage(
               wid, id, bot_id, task_id, purpose, model, status,
               reserved_tokens, input_tokens, output_tokens,
               created_at, finished_at, owner_boot
             )
             VALUES(app.current_wid(), $1, $2, $3, $4, $5, $6, 0, 0, 0, $7, $7, $8)",
        )
        .bind(id())
        .bind(bot_id)
        .bind(task_id)
        .bind(purpose)
        .bind(model)
        .bind(status)
        .bind(at)
        .bind(boot)
        .execute(self.connection())
        .await
        .map_err(db_error)?;
        Ok(())
    }

    /// Run one MemoryHealth check cycle: inspect conditions, upsert newly raised
    /// alerts into `app.memory_alerts` with deduplicated Vault-redacted owner
    /// notice todos, and mark cleared alerts. Returns newly raised alert keys.
    pub async fn check_memory_health(
        &mut self,
        owner: &str,
        todos: &dyn TodoHooks<PgWrite>,
        vault: &VaultKey,
        at: i64,
    ) -> Result<Vec<String>> {
        self.check_manager(owner)?;
        let masks = self.vault_masks(vault).await?;
        let alerts = self.memory_health_alerts(owner, &masks, at).await?;
        let mut raised = Vec::new();
        for alert in &alerts {
            let active: bool = val!(
                self,
                "SELECT EXISTS(
                   SELECT 1 FROM app.memory_alerts
                   WHERE wid = app.current_wid() AND key = $1 AND cleared_at IS NULL
                 )",
                &alert.key
            );
            if active {
                continue;
            }
            let safe_title = clip_utf16(&masks.redact(&alert.title), 120);
            let safe_detail = clip_utf16(&masks.redact(&alert.detail), 4000);
            let title = if safe_title.is_empty() {
                "记忆健康提醒".to_owned()
            } else {
                safe_title
            };
            let todo_id = self.todo_notice(todos, &title, &safe_detail).await?;
            exec!(
                self,
                "INSERT INTO app.memory_alerts(wid, key, todo_id, raised_at, cleared_at)
                 VALUES(app.current_wid(), $1, $2, $3, NULL)
                 ON CONFLICT(wid, key) DO UPDATE
                   SET todo_id = excluded.todo_id,
                       raised_at = excluded.raised_at,
                       cleared_at = NULL",
                &alert.key,
                &todo_id,
                at
            );
            raised.push(alert.key.clone());
        }
        let active_keys: Vec<&str> = alerts.iter().map(|a| a.key.as_str()).collect();
        exec!(
            self,
            "UPDATE app.memory_alerts
             SET cleared_at = $1
             WHERE wid = app.current_wid()
               AND cleared_at IS NULL
               AND NOT (key = ANY($2::text[]))",
            at,
            &active_keys
        );
        Ok(raised)
    }
}

#[cfg(test)]
mod unit_tests {
    use super::*;

    #[test]
    fn utf16_clipping_keeps_multibyte_boundaries_and_fits_todo_limits() {
        let long = "记忆整理连续失败：".to_owned() + &"测".repeat(200);
        let clipped = clip_utf16(&long, 120);
        assert!(clipped.encode_utf16().count() <= 120);
        assert!(!clipped.is_empty());
        let emoji = "🚨".repeat(70);
        let clipped_emoji = clip_utf16(&emoji, 120);
        assert_eq!(clipped_emoji.encode_utf16().count(), 120);
    }

    #[test]
    fn stalled_candidates_preserve_cursors_and_skip_resolved_folders() {
        let mut folders: BTreeMap<String, Vec<SessionRow>> = BTreeMap::new();
        folders.insert(
            "alpha".into(),
            vec![
                ("s-a1".into(), "d1".into(), "/work/alpha".into(), None),
                ("s-a2".into(), "d1".into(), "/work/alpha".into(), None),
                ("s-a3".into(), "d1".into(), "/work/alpha".into(), None),
            ],
        );
        folders.insert(
            "beta".into(),
            vec![("s-b1".into(), "d1".into(), "/work/beta".into(), None)],
        );
        folders.insert(
            "gamma".into(),
            vec![("s-g1".into(), "d1".into(), "/work/gamma".into(), None)],
        );
        let mut states: HashMap<String, MatterStateRow> = HashMap::new();
        states.insert("alpha".into(), (1000, "t-1".into(), 0, 0));
        // Strictly after `day_ago`: cannot have any turn with ended_at <= day_ago.
        states.insert("beta".into(), (1001, "t-0".into(), 0, 0));
        let fallback = (500, "t-fb".into());

        let candidates = collect_stalled_candidates(&folders, &states, &fallback, 1000);
        let summary: Vec<(&str, &str, i64, &str)> = candidates
            .iter()
            .map(|c| (c.session_key, c.folder_key, c.covered_until, c.covered_turn))
            .collect();
        assert_eq!(
            summary,
            vec![
                ("s-a1", "alpha", 1000, "t-1"),
                ("s-a2", "alpha", 1000, "t-1"),
                ("s-a3", "alpha", 1000, "t-1"),
                ("s-g1", "gamma", 500, "t-fb"),
            ]
        );

        let mut cursor = 0;
        let mut stalled = HashSet::new();
        let (keys1, untils1, turns1, map1) =
            next_stalled_batch(&candidates, &mut cursor, &stalled, 2);
        assert_eq!(keys1, vec!["s-a1", "s-a2"]);
        assert_eq!(untils1, vec![1000, 1000]);
        assert_eq!(turns1, vec!["t-1", "t-1"]);
        assert_eq!(map1.get("s-a1").copied(), Some("alpha"));

        stalled.insert("alpha");
        let (keys2, untils2, turns2, map2) =
            next_stalled_batch(&candidates, &mut cursor, &stalled, 2);
        // `s-a3` is skipped because `alpha` is already confirmed stalled.
        assert_eq!(keys2, vec!["s-g1"]);
        assert_eq!(untils2, vec![500]);
        assert_eq!(turns2, vec!["t-fb"]);
        assert_eq!(map2.get("s-g1").copied(), Some("gamma"));
        assert_eq!(cursor, candidates.len());
    }
}

#[cfg(all(test, feature = "test-support"))]
mod pg_tests {
    use super::*;
    use crate::{
        Store, WriteTx,
        postgres::fixture::{call, isolated},
        test_support::workspace,
    };

    #[tokio::test]
    async fn batched_cli_stalled_check_preserves_cursors_order_and_exclusions() {
        isolated(|db| async move {
            let store = db.store().await;
            let ctx = workspace(db.wid, 1).0;
            let fence = ctx.claim(&store, &call()).await.unwrap();
            let now_ms: i64 = 10 * DAY_MS;
            let day_ago: i64 = now_ms - DAY_MS;
            let recent: i64 = day_ago + HOUR_MS;
            let seed = format!(
                r#"
                INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
                INSERT INTO app.users VALUES(app.current_wid(),'fixture','active');
                INSERT INTO app.workspace_memory_settings(wid,id,enabled) VALUES(app.current_wid(),1,1);
                INSERT INTO app.cli_memory_state(wid,id,covered_until,covered_turn,failures,next_at)
                  VALUES(app.current_wid(),1,1000,'t-mid',0,0);

                -- Per-folder matter_state cursors: alpha uses C-collation tie-break ('a' > 'Z'),
                -- beta is already fully covered at its exact (ended_at, turn_id).
                INSERT INTO app.matter_state(wid,project_key,covered_until,covered_turn,failures,next_at,retry_until,retry_turn,last_success)
                  VALUES
                    (app.current_wid(),'alpha',{day_ago},'Z',0,0,0,'',0),
                    (app.current_wid(),'beta',{day_ago},'t-2',0,0,0,'',0);

                INSERT INTO app.cli_agent_sessions(wid,key,device_id,engine,native_id,config_dir,cwd,state,last_activity_at,first_seen_at,updated_at,hidden)
                  VALUES
                    (app.current_wid(),'s:alpha','d1','codex','n1','','/work/alpha','idle',10,1,10,0),
                    (app.current_wid(),'s:beta','d1','codex','n2','','/work/beta','idle',11,1,11,0),
                    (app.current_wid(),'s:gamma:deleted-seg','d1','codex','n3','','/work/gamma','idle',12,1,12,0),
                    (app.current_wid(),'s:gamma:live','d1','codex','n4','','/work/gamma','idle',13,1,13,0),
                    (app.current_wid(),'s:delta:hidden','d1','codex','n5','','/work/delta','idle',14,1,14,1),
                    (app.current_wid(),'s:delta:group','d1','codex','n6','','/work/delta','idle',15,1,15,0),
                    (app.current_wid(),'s:delta:worker','d1','codex','n7','','/work/delta','idle',16,1,16,0),
                    (app.current_wid(),'s:delta:team-op','d1','codex','n8','','/work/delta','idle',17,1,17,0),
                    (app.current_wid(),'s:delta:dispatch-op','d1','codex','n9','','/work/delta','idle',18,1,18,0),
                    (app.current_wid(),'s:delta:wb-direct','d1','codex','n10','','/work/delta','idle',19,1,19,0),
                    (app.current_wid(),'s:delta:wb-seg','d1','codex','n11','','/work/delta','idle',20,1,20,0),
                    (app.current_wid(),'s:epsilon:live','d1','codex','n12','','/work/epsilon','idle',21,1,21,0);

                -- Zeta spans more than one STALLED_SESSION_BATCH (256), with only the last session waiting.
                INSERT INTO app.cli_agent_sessions(wid,key,device_id,engine,native_id,config_dir,cwd,state,last_activity_at,first_seen_at,updated_at,hidden)
                  SELECT app.current_wid(),'s:zeta:'||lpad(i::text,3,'0'),'d1','codex','z'||i,'','/work/zeta','idle',100+i,1,100+i,0
                  FROM generate_series(1,280) i;

                INSERT INTO app.cli_agent_turns(wid,session_key,turn_id,started_at,ended_at,outcome,digest_json,updated_at)
                  VALUES
                    (app.current_wid(),'s:alpha','a',1,{day_ago},'end','{{}}',{day_ago}),
                    (app.current_wid(),'s:beta','t-2',1,{day_ago},'end','{{}}',{day_ago}),
                    (app.current_wid(),'s:gamma:deleted-seg','t-z',1,2000,'end','{{}}',2000),
                    (app.current_wid(),'s:gamma:live','t-z',1,1000,'end','{{}}',1000),
                    (app.current_wid(),'s:delta:hidden','t-1',1,2000,'end','{{}}',2000),
                    (app.current_wid(),'s:delta:group','t-1',1,2000,'end','{{}}',2000),
                    (app.current_wid(),'s:delta:worker','t-1',1,2000,'end','{{}}',2000),
                    (app.current_wid(),'s:delta:team-op','t-1',1,2000,'end','{{}}',2000),
                    (app.current_wid(),'s:delta:dispatch-op','t-1',1,2000,'end','{{}}',2000),
                    (app.current_wid(),'s:delta:wb-direct','t-1',1,2000,'end','{{}}',2000),
                    (app.current_wid(),'s:delta:wb-seg','t-1',1,2000,'end','{{}}',2000),
                    (app.current_wid(),'s:epsilon:live','t-1',1,2000,'end','{{}}',2000);

                INSERT INTO app.cli_agent_turns(wid,session_key,turn_id,started_at,ended_at,outcome,digest_json,updated_at)
                  SELECT app.current_wid(),'s:zeta:'||lpad(i::text,3,'0'),'t-1',1,
                    CASE WHEN i=280 THEN 2000 ELSE {recent} END,'end','{{}}',
                    CASE WHEN i=280 THEN 2000 ELSE {recent} END
                  FROM generate_series(1,280) i;

                -- Exclusions for delta and gamma:deleted-seg.
                INSERT INTO app.group_cli_sessions(wid,session_key,group_id)
                  VALUES(app.current_wid(),'s:delta:group','g1');
                INSERT INTO app.cli_team_runs(wid,id,lead_key,device_id,title,cwd,limits_json,status,created_at,updated_at)
                  VALUES(app.current_wid(),'run1','lead','d1','run','/work/delta','{{}}','finished',1,1);
                INSERT INTO app.cli_team_workers(wid,id,run_id,name,engine,device_id,session_key,cwd,permissions,status,created_at,updated_at)
                  VALUES(app.current_wid(),'w1','run1','worker1','codex','d1','s:delta:worker','/work/delta','default','stopped',1,1);
                INSERT INTO app.cli_team_tasks(wid,id,run_id,worker_id,title,spec,status,created_at,updated_at)
                  VALUES(app.current_wid(),'task1','run1','w1','task','spec','succeeded',1,1);
                INSERT INTO app.cli_agent_ops(wid,id,device_id,session_key,op,args_json,status,created_by,created_at)
                  VALUES
                    (app.current_wid(),'op-team','d1','s:delta:team-op','start','{{}}','succeeded','team:run1',1),
                    (app.current_wid(),'op-disp','d1','s:delta:dispatch-op','start','{{}}','succeeded','user:1',1),
                    (app.current_wid(),'op-eps-fail','d1','s:epsilon:live','start','{{}}','failed','team:run1',1);
                INSERT INTO app.cli_team_dispatches(wid,id,task_id,worker_id,start_op_id,status,created_at,updated_at)
                  VALUES(app.current_wid(),'disp1','task1','w1','op-disp','reported',1,1);
                INSERT INTO app.cli_agent_workbench(wid,id,session_key,device_id,engine,cwd,deleted_at,created_at,updated_at)
                  VALUES
                    (app.current_wid(),'wb-del-direct','s:delta:wb-direct','d1','codex','/work/delta',99,1,99),
                    (app.current_wid(),'wb-del-seg',NULL,'d1','codex','/work/delta',99,1,99),
                    (app.current_wid(),'wb-del-gamma',NULL,'d1','codex','/work/gamma',99,1,99),
                    (app.current_wid(),'wb-live-eps','s:epsilon:live','d1','codex','/work/epsilon',NULL,1,1);
                INSERT INTO app.cli_agent_workbench_segments(wid,workbench_id,seq,session_key,created_at)
                  VALUES
                    (app.current_wid(),'wb-del-seg',1,'s:delta:wb-seg',1),
                    (app.current_wid(),'wb-del-gamma',1,'s:gamma:deleted-seg',1);
                "#
            );
            db.seed(&store, &ctx, &fence, &seed).await;

            let mut tx = store.write(&ctx, &fence).await.unwrap();
            let hidden_only = tx
                .waiting_stalled_sessions(&["s:delta:hidden"], &[0], &[""], day_ago)
                .await
                .unwrap();
            assert!(hidden_only.is_empty());

            let alerts = tx
                .memory_health_alerts("fixture", &Masks::default(), now_ms)
                .await
                .unwrap();
            tx.commit().await.unwrap();

            let stalled = alerts
                .iter()
                .find(|a| a.key == "nexagent:stalled")
                .expect("expected nexagent:stalled alert");
            assert!(
                stalled.detail.contains("alpha、epsilon、gamma、zeta"),
                "unexpected stalled projects: {}",
                stalled.detail
            );
            assert!(!stalled.detail.contains("beta"), "{}", stalled.detail);
            assert!(!stalled.detail.contains("delta"), "{}", stalled.detail);

            // Verify 1042 health-related indexes were installed.
            let idx_count: i64 = sqlx::query_scalar(
                "SELECT count(*)::bigint FROM pg_indexes
                 WHERE schemaname = 'app'
                   AND indexname IN (
                     'cli_team_dispatches_start_op',
                     'cli_agent_ops_start_succeeded',
                     'assistant_usage_purpose_created'
                   )",
            )
            .fetch_one(&db.admin)
            .await
            .unwrap();
            assert_eq!(idx_count, 3);
        })
        .await;
    }
}
