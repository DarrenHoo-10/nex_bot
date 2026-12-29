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
use std::collections::{BTreeMap, BTreeSet, HashMap};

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
    folders: &[&Vec<(String, String, String, Option<String>)>],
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
        for (purpose, label) in [("embed", "查询向量"), ("rerank", "重排")] {
            let (total, failed): (i64, i64) = sqlx::query_as(
                "SELECT count(*)::bigint,
                        coalesce(sum(CASE WHEN status='failed' THEN 1 ELSE 0 END), 0)::bigint
                 FROM app.assistant_usage
                 WHERE wid = app.current_wid()
                   AND purpose = $1
                   AND task_id IS NOT NULL
                   AND created_at >= $2",
            )
            .bind(purpose)
            .bind(hour_ago)
            .fetch_one(self.connection())
            .await
            .map_err(db_error)?;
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
            for (bot_id, bot_name, cursor_seq) in bots {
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
                       AND m.id NOT IN (SELECT id FROM app.memory_blocked WHERE kind = 'messages')",
                )
                .bind(&bot_id)
                .bind(cursor_seq)
                .fetch_one(self.connection())
                .await
                .map_err(db_error)?;
                let Some(first) = first else { continue };
                if at.saturating_sub(first) < DAY_MS {
                    continue;
                }
                let last: i64 = sqlx::query_scalar(
                    "SELECT coalesce(max(created_at), 0)::bigint
                     FROM app.assistant_usage
                     WHERE wid = app.current_wid()
                       AND bot_id = $1
                       AND purpose = 'retain'
                       AND status = 'succeeded'",
                )
                .bind(&bot_id)
                .fetch_one(self.connection())
                .await
                .map_err(db_error)?;
                if at.saturating_sub(last) >= DAY_MS {
                    alerts.push(MemoryAlert {
                        key: format!("stalled:{bot_id}"),
                        title: format!("记忆提取停滞：{bot_name}"),
                        detail: "有超过一天的新对话还没有提取成长期记忆，最近一天也没有成功的提取。请检查记忆模型配置与服务状态。".to_owned(),
                    });
                }
            }

            // 4. Coding session matter pages: consecutive failures (>= 3) or stalled (> 24h without success in 6h).
            let has_cli: bool = val!(
                self,
                "SELECT to_regclass('app.cli_agent_sessions') IS NOT NULL
                    AND to_regclass('app.cli_agent_turns') IS NOT NULL"
            );
            if has_cli {
                let sessions: Vec<(String, String, String, Option<String>)> = sqlx::query_as(
                    "SELECT key, device_id, cwd, repo_root
                     FROM app.cli_agent_sessions
                     WHERE wid = app.current_wid() AND hidden = 0
                     ORDER BY last_activity_at, key",
                )
                .fetch_all(self.connection())
                .await
                .map_err(db_error)?;
                let mut folders: BTreeMap<String, Vec<(String, String, String, Option<String>)>> =
                    BTreeMap::new();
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

                    let states: HashMap<String, (i64, String, i64, i64)> =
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
                        for (key, list) in &folders {
                            let (covered_until, covered_turn) = states
                                .get(key)
                                .map(|(u, t, _, _)| (*u, t.as_str()))
                                .unwrap_or((fallback.0, fallback.1.as_str()));
                            let keys: Vec<&str> = list.iter().map(|r| r.0.as_str()).collect();
                            let waiting: bool = sqlx::query_scalar(
                                "SELECT EXISTS(
                                   SELECT 1
                                   FROM app.cli_agent_turns t
                                   JOIN app.cli_agent_sessions s ON s.wid = t.wid AND s.key = t.session_key
                                   WHERE t.wid = app.current_wid()
                                     AND s.hidden = 0
                                     AND t.ended_at IS NOT NULL
                                     AND t.session_key = ANY($1::text[])
                                     AND (t.ended_at, t.turn_id COLLATE \"C\") > ($2, $3)
                                     AND t.ended_at <= $4
                                     AND NOT EXISTS(SELECT FROM app.group_cli_sessions g WHERE g.wid = t.wid AND g.session_key = t.session_key)
                                     AND NOT EXISTS(SELECT FROM app.cli_team_workers w WHERE w.wid = t.wid AND w.session_key = t.session_key)
                                     AND NOT EXISTS(SELECT FROM app.cli_agent_ops o WHERE o.wid = t.wid AND o.session_key = t.session_key
                                       AND o.op = 'start' AND o.status = 'succeeded'
                                       AND (o.created_by LIKE 'team:%' OR o.created_by LIKE 'group:%'
                                         OR EXISTS(SELECT FROM app.cli_team_dispatches d WHERE d.wid = o.wid AND d.start_op_id = o.id)))
                                     AND NOT EXISTS(SELECT FROM app.cli_agent_workbench b WHERE b.wid = t.wid AND b.deleted_at IS NOT NULL
                                       AND (b.session_key = t.session_key OR EXISTS(SELECT FROM app.cli_agent_workbench_segments x
                                         WHERE x.wid = b.wid AND x.workbench_id = b.id AND x.session_key = t.session_key)))
                                 )",
                            )
                            .bind(&keys)
                            .bind(covered_until)
                            .bind(covered_turn)
                            .bind(day_ago)
                            .fetch_one(self.connection())
                            .await
                            .map_err(db_error)?;
                            if waiting {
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
    /// `app.assistant_usage` without taking `lock_workflow()`, aligned with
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
        self.lock_workflow().await?;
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
}
