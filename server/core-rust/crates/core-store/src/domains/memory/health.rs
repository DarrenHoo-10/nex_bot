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
type Directory<'a> = (&'a str, &'a str, Option<&'a str>);

fn directory(row: &SessionRow) -> Directory<'_> {
    (&row.1, &row.2, row.3.as_deref())
}

type MatterStateRow = (i64, String, i64, i64);
type StalledBatch<'a> = (
    Vec<&'a str>,
    Vec<i64>,
    Vec<&'a str>,
    HashMap<&'a str, Directory<'a>>,
);

struct StalledSessionCandidate<'a> {
    session_key: &'a str,
    directory: Directory<'a>,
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
                directory: directory(row),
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
    stalled: &HashSet<Directory<'a>>,
    batch_size: usize,
) -> StalledBatch<'a> {
    let mut session_keys = Vec::new();
    let mut covered_untils = Vec::new();
    let mut covered_turns = Vec::new();
    let mut directories = HashMap::new();
    while *cursor < candidates.len() && session_keys.len() < batch_size {
        let item = &candidates[*cursor];
        *cursor += 1;
        // Different repositories can have the same leaf name (and cursor).
        // Only skip sessions from a directory that actually had a waiting turn.
        if stalled.contains(&item.directory) {
            continue;
        }
        session_keys.push(item.session_key);
        covered_untils.push(item.covered_until);
        covered_turns.push(item.covered_turn);
        directories.insert(item.session_key, item.directory);
    }
    (session_keys, covered_untils, covered_turns, directories)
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum Issue {
    Failures,
    Stalled,
}

impl Issue {
    fn legacy_key(self) -> &'static str {
        match self {
            Self::Failures => "nexagent:failures",
            Self::Stalled => "nexagent:stalled",
        }
    }

    fn prefix(self) -> String {
        match self {
            Self::Failures => format!("以下项目的编码会话已连续 {STEP_FAILURES} 次没有整理成功："),
            Self::Stalled => {
                "以下项目有超过一天的编码会话还没有整理，且最近 6 小时没有成功的整理：".into()
            }
        }
    }
}

const PROJECT_ADVICE: &str = "。请检查记忆模型配置与服务状态。";

struct ProjectAlert {
    issue: Issue,
    key: String,
    name: String,
}

impl ProjectAlert {
    fn new(issue: Issue, project: &str, title: Option<&str>, masks: &Masks) -> Self {
        let name = title
            .into_iter()
            .chain([project])
            .map(str::trim)
            .find(|s| {
                !s.is_empty()
                    && !s.contains(['/', '\\'])
                    && !s.contains(char::is_control)
                    && validate_content("", s).is_ok()
                    && !permission_memory(s)
            })
            .unwrap_or("未命名项目");
        Self {
            issue,
            key: format!("{}:{}", issue.legacy_key(), hash(project)),
            name: masks.redact(name),
        }
    }

    fn notice(&self) -> MemoryAlert {
        MemoryAlert {
            key: self.key.clone(),
            title: match self.issue {
                Issue::Failures => "编码会话整理连续失败",
                Issue::Stalled => "编码会话整理停滞",
            }
            .into(),
            detail: format!("{}{}{PROJECT_ADVICE}", self.issue.prefix(), self.name),
        }
    }

    fn batch(projects: &[&Self]) -> (String, String) {
        if let [project] = projects {
            let notice = project.notice();
            return (notice.title, notice.detail);
        }
        let mut lines = Vec::new();
        for issue in [Issue::Failures, Issue::Stalled] {
            let names: Vec<_> = projects
                .iter()
                .filter(|p| p.issue == issue)
                .map(|p| p.name.as_str())
                .collect();
            if !names.is_empty() {
                // Leave room in the 4000-unit todo for both issue types.
                let mut list = String::new();
                let mut units = 0;
                for name in &names {
                    units += name.encode_utf16().count() + 1;
                    if units > 1800 {
                        list.push_str(&format!("…（共 {} 个项目）", names.len()));
                        break;
                    }
                    if !list.is_empty() {
                        list.push('、');
                    }
                    list.push_str(name);
                }
                lines.push(format!("{}{list}", issue.prefix()));
            }
        }
        (
            "编码会话整理异常".into(),
            format!("{}{PROJECT_ADVICE}", lines.join("。\n")),
        )
    }
}

fn project_alerts(
    issue: Issue,
    directories: HashSet<Directory<'_>>,
    resolver: &project::ProjectMap,
    books: &HashMap<String, String>,
    masks: &Masks,
) -> Vec<ProjectAlert> {
    // Identity follows repository roots and aliases, never the display name.
    let projects: BTreeSet<_> = directories
        .into_iter()
        .map(|(device, cwd, root)| {
            resolver
                .resolve(cwd, root, Some(device))
                .unwrap_or_else(|| DAILY.to_owned())
        })
        .collect();
    projects
        .into_iter()
        .map(|project| {
            ProjectAlert::new(
                issue,
                &project,
                books.get(&project).map(String::as_str),
                masks,
            )
        })
        .collect()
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
        let (mut alerts, projects) = self.inspect_memory_health(owner, masks, at).await?;
        alerts.extend(projects.iter().map(ProjectAlert::notice));
        Ok(alerts)
    }

    async fn inspect_memory_health(
        &mut self,
        owner: &str,
        masks: &Masks,
        at: i64,
    ) -> Result<(Vec<MemoryAlert>, Vec<ProjectAlert>)> {
        self.check_manager(owner)?;
        let mut alerts = Vec::new();
        let mut projects = Vec::new();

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

        // 2. Recall degraded: embed or rerank failing/timing out > 20% of >= 5 recall calls in the last hour.
        let hour_ago = at.saturating_sub(HOUR_MS);
        let recall_stats: HashMap<String, (i64, i64, i64)> =
            sqlx::query_as::<_, (String, i64, i64, i64)>(
                "SELECT purpose,
                        count(*)::bigint,
                        coalesce(
                          sum(CASE WHEN status IN ('failed', 'timeout') OR degraded THEN 1 ELSE 0 END),
                          0
                        )::bigint,
                        coalesce(sum(CASE WHEN status = 'timeout' THEN 1 ELSE 0 END), 0)::bigint
                 FROM app.assistant_usage
                 WHERE wid = app.current_wid()
                   AND purpose IN ('embed', 'rerank')
                   AND status <> 'cancelled'
                   AND (task_id IS NOT NULL OR degraded)
                   AND created_at >= $1
                 GROUP BY purpose",
            )
            .bind(hour_ago)
            .fetch_all(self.connection())
            .await
            .map_err(db_error)?
            .into_iter()
            .map(|(purpose, total, failed, timed_out)| (purpose, (total, failed, timed_out)))
            .collect();
        for (purpose, label) in [("embed", "查询向量"), ("rerank", "重排")] {
            let (total, failed, timed_out) =
                recall_stats.get(purpose).copied().unwrap_or((0, 0, 0));
            // failed / total > 0.2  <=>  failed * 5 > total
            if total >= DEGRADED_MIN_CALLS && failed.saturating_mul(5) > total {
                let timeout_note = if timed_out > 0 {
                    format!("（其中 {timed_out} 次超时）")
                } else {
                    String::new()
                };
                alerts.push(MemoryAlert {
                    key: format!("recall:{purpose}"),
                    title: format!("记忆召回降级：{label}失败"),
                    detail: format!(
                        "最近一小时 {total} 次{label}请求中有 {failed} 次失败{timeout_note}，失败时召回只能用关键词检索。请检查 Mac 上的向量与重排服务。"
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

                    let mut failing = HashSet::new();
                    for (key, list) in &folders {
                        let failures = states.get(key).map_or(0, |s| s.2);
                        if failures >= STEP_FAILURES {
                            failing.extend(list.iter().map(directory));
                        }
                    }

                    // Only a legacy workspace without any folder cursors can
                    // use global success. Once partitioned, one project's last
                    // run says nothing about a new folder without a state row.
                    let last_matter_usage: i64 = if states.is_empty() {
                        val!(
                            self,
                            "SELECT coalesce(max(created_at), 0)::bigint
                             FROM app.assistant_usage
                             WHERE wid = app.current_wid()
                               AND purpose = $1
                               AND status = 'succeeded'",
                            MATTER_PURPOSE
                        )
                    } else {
                        0
                    };
                    let mut stalled = HashSet::new();
                    {
                        let day_ago = at.saturating_sub(DAY_MS);
                        let mut candidates =
                            collect_stalled_candidates(&folders, &states, &fallback, day_ago);
                        candidates.retain(|c| {
                            let last = states.get(c.folder_key).map_or(last_matter_usage, |s| s.3);
                            at.saturating_sub(last) >= 6 * HOUR_MS
                        });
                        let mut cursor = 0usize;
                        while cursor < candidates.len() {
                            let (session_keys, covered_untils, covered_turns, directories) =
                                next_stalled_batch(
                                    &candidates,
                                    &mut cursor,
                                    &stalled,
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
                                if let Some(&directory) = directories.get(session_key.as_str()) {
                                    stalled.insert(directory);
                                }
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

                        for (issue, directories) in
                            [(Issue::Failures, failing), (Issue::Stalled, stalled)]
                        {
                            projects.extend(project_alerts(
                                issue,
                                directories,
                                &resolver,
                                &books,
                                masks,
                            ));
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

        Ok((alerts, projects))
    }
}

impl PgWrite {
    /// Persist an `embed` or `rerank` provider call outcome (status, latency,
    /// provider origin, caller source, degradation flag, and token counts) in
    /// `app.assistant_usage`. Never records raw prompt or document text.
    #[allow(clippy::too_many_arguments)]
    pub async fn record_retrieval_usage(
        &mut self,
        owner: &str,
        bot: &str,
        purpose: &str,
        model: &str,
        provider_source: &str,
        call_source: &str,
        status: &str,
        degraded: bool,
        recall: bool,
        reserved_tokens: i64,
        input_tokens: i64,
        duration_ms: i64,
        started_at: i64,
    ) -> Result<()> {
        let row = super::stats::RetrievalUsage {
            id: Uuid::new_v4(),
            request_id: self.context().request_id(),
            bot,
            purpose,
            model,
            provider_source,
            call_source,
            status,
            degraded,
            recall,
            reserved_tokens,
            input_tokens,
            duration_ms,
            started_at,
        };
        self.record_retrieval_usage_batch(owner, &[row]).await
    }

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
        if !matches!(purpose, "embed" | "rerank")
            || !matches!(status, "succeeded" | "failed" | "timeout")
        {
            return Err(CoreError::Invalid);
        }
        let bot_id = {
            let trimmed = bot.trim();
            if trimmed.is_empty() {
                "workspace"
            } else {
                trimmed
            }
        };
        let model = {
            let trimmed = model.trim();
            if trimmed.is_empty() {
                "(default)"
            } else {
                trimmed
            }
        };
        let task_id = format!("recall:{}", self.context().request_id());
        let degraded = status != "succeeded";
        let boot = self.fence().owner_boot();
        sqlx::query(
            "INSERT INTO app.assistant_usage(
               wid, id, bot_id, task_id, purpose, model, status,
               reserved_tokens, input_tokens, output_tokens,
               created_at, finished_at, owner_boot,
               call_source, degraded
             )
             VALUES(app.current_wid(), $1, $2, $3, $4, $5, $6, 0, 0, 0, $7, $7, $8, 'recall', $9)",
        )
        .bind(id())
        .bind(bot_id)
        .bind(task_id)
        .bind(purpose)
        .bind(model)
        .bind(status)
        .bind(at)
        .bind(boot)
        .bind(degraded)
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
        let (epoch, masks) = self.vault_mask_snapshot(vault).await?;
        let (alerts, projects) = self.inspect_memory_health(owner, &masks, at).await?;
        let active_keys: Vec<_> = alerts
            .iter()
            .map(|a| a.key.as_str())
            .chain(projects.iter().map(|p| p.key.as_str()))
            .collect();

        // Only the writer that activated a key may make its todo. Both steps
        // commit together. Avoid a round trip per ongoing project.
        let activated: Vec<String> = vals!(
            self,
            "INSERT INTO app.memory_alerts AS a(wid,key,raised_at)
             SELECT app.current_wid(), k, $1 FROM unnest($2::text[]) k
             WHERE NOT EXISTS (
               SELECT FROM app.memory_alerts old
               WHERE old.wid=app.current_wid() AND old.key=k AND old.cleared_at IS NULL
             )
             ORDER BY k
             ON CONFLICT (wid,key) DO UPDATE SET
               raised_at=excluded.raised_at, cleared_at=NULL, todo_id=NULL
             WHERE a.cleared_at IS NOT NULL
             RETURNING key",
            at,
            &active_keys
        );
        let mut new: HashSet<_> = activated.iter().map(String::as_str).collect();
        if projects.iter().any(|p| new.contains(p.key.as_str())) {
            self.inherit_project_notices(&projects, &mut new).await?;
        }

        let mut notices: Vec<_> = alerts
            .iter()
            .filter(|a| new.contains(a.key.as_str()))
            .map(|a| (vec![a.key.as_str()], a.title.clone(), a.detail.clone()))
            .collect();
        // A shared todo is the durable delivery receipt for this round. Each
        // project can clear or recur independently of its original siblings.
        let pending: Vec<_> = projects
            .iter()
            .filter(|p| new.contains(p.key.as_str()))
            .collect();
        if !pending.is_empty() {
            let (title, detail) = ProjectAlert::batch(&pending);
            notices.push((
                pending.iter().map(|p| p.key.as_str()).collect(),
                title,
                detail,
            ));
        }
        if !notices.is_empty() {
            self.check_vault_mask_epoch(epoch).await?;
        }
        let mut raised = Vec::new();
        for (keys, title, detail) in notices {
            let safe_title = clip_utf16(&masks.redact(&title), 120);
            let safe_detail = clip_utf16(&masks.redact(&detail), 4000);
            let title = if safe_title.is_empty() {
                "记忆健康提醒".to_owned()
            } else {
                safe_title
            };
            let todo_id = self.todo_notice(todos, &title, &safe_detail).await?;
            self.link_memory_alerts(&keys, &todo_id, at).await?;
            raised.extend(keys.into_iter().map(str::to_owned));
        }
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

    async fn link_memory_alerts(&mut self, keys: &[&str], todo: &str, at: i64) -> Result<()> {
        let linked = exec!(
            self,
            "UPDATE app.memory_alerts SET todo_id=$1, raised_at=$2
             WHERE wid=app.current_wid() AND key=ANY($3::text[])
               AND cleared_at IS NULL AND todo_id IS NULL",
            todo,
            at,
            keys
        );
        if linked != keys.len() as u64 {
            return Err(CoreError::Conflict);
        }
        Ok(())
    }

    // The legacy key has no membership data. Only inherit the receipt for
    // unambiguous names in the original todo. A blanket transfer would hide
    // new projects that appeared while that alert was already active.
    async fn inherit_project_notices(
        &mut self,
        projects: &[ProjectAlert],
        new: &mut HashSet<&str>,
    ) -> Result<()> {
        let previous: Vec<(String, String, i64, String)> = sqlx::query_as(
            "SELECT a.key,t.id,a.raised_at,t.description
             FROM app.memory_alerts a JOIN app.todos t ON (t.wid,t.id)=(a.wid,a.todo_id)
             WHERE a.wid=app.current_wid() AND a.cleared_at IS NULL
               AND a.key IN ('nexagent:stalled','nexagent:failures')
               AND t.workspace_id='personal' AND t.owner_user_id='local-owner'",
        )
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?;
        for (key, todo, at, detail) in previous {
            let issue = if key == Issue::Stalled.legacy_key() {
                Issue::Stalled
            } else {
                Issue::Failures
            };
            let Some(names) = detail
                .strip_prefix(&issue.prefix())
                .and_then(|s| s.strip_suffix(PROJECT_ADVICE))
            else {
                continue;
            };
            let mut by_name = HashMap::new();
            for p in projects.iter().filter(|p| p.issue == issue) {
                by_name
                    .entry(p.name.as_str())
                    .and_modify(|e| *e = None)
                    .or_insert(Some(p.key.as_str()));
            }
            let mut keys = Vec::new();
            for name in names.split('、') {
                if let Some(&Some(project)) = by_name.get(name)
                    && new.remove(project)
                {
                    keys.push(project);
                }
            }
            if !keys.is_empty() {
                self.link_memory_alerts(&keys, &todo, at).await?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod unit_tests {
    use super::*;

    #[test]
    fn project_identity_ignores_titles_and_notices_hide_paths_and_vault_values() {
        let mut masks = Masks::default();
        masks.include_injected("fixture-private");
        let alert = |key, title| ProjectAlert::new(Issue::Failures, key, Some(title), &masks);
        let original = alert("repo", "fixture-private");
        assert!(!original.notice().detail.contains("fixture-private"));
        assert!(!original.key.contains("repo"));
        assert_eq!(original.key, alert("repo", "new title").key);
        assert_ne!(original.key, alert("other", "fixture-private").key);
        for path in ["/work/private/repo", r"C:\work\private\repo"] {
            assert_eq!(alert("repo", path).name, "repo");
        }
        let oversized = alert("bulk", &"测".repeat(2000));
        let stalled = ProjectAlert::new(Issue::Stalled, "visible", None, &masks);
        let (_, detail) = ProjectAlert::batch(&[&original, &oversized, &stalled]);
        assert!(detail.contains("共 2 个项目") && detail.contains("visible"));
        assert!(detail.encode_utf16().count() <= 4000);
    }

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
        assert_eq!(map1.get("s-a1").copied(), Some(("d1", "/work/alpha", None)));

        stalled.insert(("d1", "/work/alpha", None));
        let (keys2, untils2, turns2, map2) =
            next_stalled_batch(&candidates, &mut cursor, &stalled, 2);
        // `s-a3` is skipped because `alpha` is already confirmed stalled.
        assert_eq!(keys2, vec!["s-g1"]);
        assert_eq!(untils2, vec![500]);
        assert_eq!(turns2, vec!["t-fb"]);
        assert_eq!(map2.get("s-g1").copied(), Some(("d1", "/work/gamma", None)));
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

                -- A global success from beta cannot cover folders without state.
                INSERT INTO app.assistant_usage(wid,id,bot_id,purpose,model,status,reserved_tokens,created_at)
                  VALUES(app.current_wid(),'last','workspace','nexagent-matters','m','succeeded',0,{now_ms});
                -- Per-folder matter_state cursors: alpha uses C-collation tie-break ('a' > 'Z'),
                -- beta is already fully covered at its exact (ended_at, turn_id).
                INSERT INTO app.matter_state(wid,project_key,covered_until,covered_turn,failures,next_at,retry_until,retry_turn,last_success)
                  VALUES
                    (app.current_wid(),'alpha',{day_ago},'Z',0,0,0,'',0),
                    (app.current_wid(),'beta',{day_ago},'t-2',0,0,0,'',{now_ms});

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

            let stalled = alerts.iter()
                .filter(|a| a.key.starts_with("nexagent:stalled:"))
                .collect::<Vec<_>>();
            let expected = ["alpha", "epsilon", "gamma", "zeta"];
            assert_eq!(stalled.len(), expected.len());
            for (alert, name) in stalled.iter().zip(expected) {
                assert_eq!(alert.key, format!("nexagent:stalled:{}", hash(name)));
                assert!(alert.detail.contains(name));
                assert!(!alert.detail.contains("/work/"));
            }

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
