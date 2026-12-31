use super::*;

use core_domain::zone::Zone;

/// Metadata for one provider attempt. The caller retains the same ID across
/// retries, including retries after a lost COMMIT acknowledgement.
pub struct RetrievalUsage<'a> {
    pub id: Uuid,
    pub request_id: Uuid,
    pub bot: &'a str,
    pub purpose: &'a str,
    pub model: &'a str,
    pub provider_source: &'a str,
    pub call_source: &'a str,
    pub status: &'a str,
    pub degraded: bool,
    pub recall: bool,
    pub reserved_tokens: i64,
    pub input_tokens: i64,
    pub duration_ms: i64,
    pub started_at: i64,
}

impl RetrievalUsage<'_> {
    pub const MAX_BATCH: usize = 64;

    pub fn validate(&self) -> Result<()> {
        let source = self.call_source.trim();
        if self.id.is_nil()
            || !matches!(self.purpose, "embed" | "rerank")
            || !matches!(self.provider_source, "default" | "custom")
            || !matches!(
                self.status,
                "succeeded" | "failed" | "timeout" | "cancelled"
            )
            || source.is_empty()
            || source.len() > 64
            || source.contains('\0')
            || self.model.contains('\0')
            || self.bot.contains('\0')
            || self.reserved_tokens < 0
            || self.input_tokens < 0
            || self.duration_ms < 0
        {
            return Err(CoreError::Invalid);
        }
        Ok(())
    }
}

impl PgWrite {
    pub async fn record_retrieval_usage_batch(
        &mut self,
        owner: &str,
        rows: &[RetrievalUsage<'_>],
    ) -> Result<()> {
        self.check_owner(owner)?;
        if rows.is_empty() || rows.len() > RetrievalUsage::MAX_BATCH {
            return Err(CoreError::Invalid);
        }
        for row in rows {
            row.validate()?;
        }
        let boot = self.fence().owner_boot();
        let mut query = sqlx::QueryBuilder::<sqlx::Postgres>::new(
            "INSERT INTO app.assistant_usage(
               wid, id, bot_id, task_id, purpose, model, status,
               reserved_tokens, input_tokens, output_tokens,
               created_at, finished_at, owner_boot,
               duration_ms, provider_source, call_source, degraded
             ) ",
        );
        query.push_values(rows, |mut values, row| {
            let bot = row.bot.trim();
            let model = row.model.trim();
            let source = row.call_source.trim();
            let task = row.recall.then(|| format!("{source}:{}", row.request_id));
            values
                .push("app.current_wid()")
                .push_bind(row.id.to_string())
                .push_bind(if bot.is_empty() { "workspace" } else { bot })
                .push_bind(task)
                .push_bind(row.purpose)
                .push_bind(if model.is_empty() { "(default)" } else { model })
                .push_bind(row.status)
                .push_bind(row.reserved_tokens)
                .push_bind(row.input_tokens)
                .push("0")
                .push_bind(row.started_at)
                .push_bind(row.started_at.saturating_add(row.duration_ms))
                .push_bind(boot)
                .push_bind(row.duration_ms)
                .push_bind(row.provider_source)
                .push_bind(source)
                .push_bind(row.degraded && row.status != "cancelled");
        });
        query.push(" ON CONFLICT (wid, id) DO NOTHING");
        query
            .build()
            .execute(self.connection())
            .await
            .map_err(db_error)?;
        Ok(())
    }
}

// The offset at midnight can be missing or ambiguous. Check the
// conversion and find the first instant with this local date if needed.
fn local_day(zone: &Zone, at: i64) -> Result<(String, i64)> {
    let date = zone.local_date(at)?;
    let start = zone.at(date, "00:00")?;
    if start <= at && zone.local_date(start)? == date && zone.local_date(start - 1)? != date {
        return Ok((date.to_string(), start));
    }
    let mut lo = at - 48 * 3_600_000;
    let mut hi = at;
    while hi - lo > 1 {
        let mid = lo + (hi - lo) / 2;
        if zone.local_date(mid)? == date {
            hi = mid;
        } else {
            lo = mid;
        }
    }
    Ok((date.to_string(), hi))
}

// Midnight can be a gap, a fold or an entirely skipped civil day.
fn next_boundary(at: i64, zone: &Zone) -> Result<i64> {
    let today = zone.local_date(at)?;
    let mut low = at;
    let mut high = at + 48 * 3_600_000;
    while high - low > 1 {
        let mid = low + (high - low) / 2;
        if zone.local_date(mid)? == today {
            low = mid;
        } else {
            high = mid;
        }
    }
    Ok(high)
}

fn boundaries(mut at: i64, days: i64, zone: &Zone) -> Result<(Vec<String>, Vec<i64>)> {
    let mut starts = Vec::new();
    let mut labels = Vec::new();
    for _ in 0..days.clamp(1, 365) {
        let (label, start) = local_day(zone, at)?;
        if start > at || labels.last().is_some_and(|last| last <= &label) {
            return Err(CoreError::Invalid);
        }
        labels.push(label);
        starts.push(start);
        at = start.checked_sub(1).ok_or(CoreError::Invalid)?;
    }
    starts.reverse();
    labels.reverse();
    Ok((labels, starts))
}
impl PgRead {
    async fn retrieval_statistics_window(
        &mut self,
        owner: &str,
        bot: Option<&str>,
        start: i64,
        upper: i64,
    ) -> Result<Value> {
        Ok(val!(
            self,
            r#"WITH scoped AS (
                SELECT u.purpose,
                       coalesce(u.provider_source, 'unknown') AS provider_source,
                       coalesce(
                         u.call_source,
                         CASE WHEN u.task_id IS NOT NULL THEN 'recall' ELSE 'background' END
                       ) AS call_source,
                       u.model,
                       u.status,
                       (u.status <> 'cancelled' AND (u.degraded OR (u.task_id IS NOT NULL AND u.status IN ('failed', 'timeout')))) AS degraded,
                       coalesce(u.input_tokens, 0)::bigint AS input_tokens,
                       CASE WHEN u.status <> 'cancelled' THEN coalesce(
                         u.duration_ms,
                         CASE
                           WHEN u.finished_at IS NOT NULL AND u.finished_at >= u.created_at
                           THEN u.finished_at - u.created_at
                         END
                       )::bigint END AS duration_ms
                FROM app.assistant_usage u
                WHERE u.wid = app.current_wid()
                  AND u.purpose IN ('embed', 'rerank')
                  AND u.created_at >= $3
                  AND u.created_at < $4
                  AND (
                    ($2::text IS NOT NULL AND u.bot_id = $2)
                    OR (
                      $2::text IS NULL
                      AND (
                        u.bot_id = 'workspace'
                        OR EXISTS (
                          SELECT 1
                          FROM app.bots b
                          WHERE b.wid = u.wid
                            AND b.id = u.bot_id
                            AND b.owner_user_id = $1
                            AND b.status = 'active'
                        )
                      )
                    )
                  )
                  AND NOT EXISTS (
                    SELECT 1 FROM app.memory_forgotten_tasks f
                    WHERE f.wid = u.wid AND f.task_id = u.task_id
                  )
                  AND NOT EXISTS (
                    SELECT 1 FROM app.memory_blocked p
                    WHERE (p.kind = 'tasks' AND p.id = u.task_id)
                       OR (p.kind = 'bots' AND p.id = u.bot_id)
                  )
            )
            SELECT jsonb_build_object(
              'totals', jsonb_build_object(
                'calls', count(*) FILTER (WHERE status <> 'cancelled')::bigint,
                'cancelled', count(*) FILTER (WHERE status = 'cancelled')::bigint,
                'succeeded', count(*) FILTER (WHERE status = 'succeeded')::bigint,
                'failed', count(*) FILTER (WHERE status = 'failed')::bigint,
                'timeout', count(*) FILTER (WHERE status = 'timeout')::bigint,
                'degraded', count(*) FILTER (WHERE degraded)::bigint,
                'input_tokens', coalesce(sum(input_tokens), 0)::bigint,
                'total_duration_ms', coalesce(sum(duration_ms), 0)::bigint,
                'avg_duration_ms', round(avg(duration_ms))::bigint,
                'p95_duration_ms', percentile_disc(0.95::float8) WITHIN GROUP (ORDER BY duration_ms),
                'max_duration_ms', max(duration_ms)
              ),
              'by_purpose', coalesce((
                SELECT jsonb_agg(g ORDER BY g.purpose)
                FROM (
                  SELECT purpose,
                         count(*) FILTER (WHERE status <> 'cancelled')::bigint AS calls,
                         count(*) FILTER (WHERE status = 'cancelled')::bigint AS cancelled,
                         count(*) FILTER (WHERE status = 'succeeded')::bigint AS succeeded,
                         count(*) FILTER (WHERE status = 'failed')::bigint AS failed,
                         count(*) FILTER (WHERE status = 'timeout')::bigint AS timeout,
                         count(*) FILTER (WHERE degraded)::bigint AS degraded,
                         coalesce(sum(input_tokens), 0)::bigint AS input_tokens,
                         round(avg(duration_ms))::bigint AS avg_duration_ms,
                         percentile_disc(0.95::float8) WITHIN GROUP (ORDER BY duration_ms) AS p95_duration_ms,
                         max(duration_ms) AS max_duration_ms
                  FROM scoped
                  GROUP BY purpose
                ) g
              ), '[]'::jsonb),
              'by_provider', coalesce((
                SELECT jsonb_agg(g ORDER BY g.purpose, g.provider_source, g.model)
                FROM (
                  SELECT purpose,
                         provider_source,
                         model,
                         count(*) FILTER (WHERE status <> 'cancelled')::bigint AS calls,
                         count(*) FILTER (WHERE status = 'cancelled')::bigint AS cancelled,
                         count(*) FILTER (WHERE status = 'succeeded')::bigint AS succeeded,
                         count(*) FILTER (WHERE status = 'failed')::bigint AS failed,
                         count(*) FILTER (WHERE status = 'timeout')::bigint AS timeout,
                         count(*) FILTER (WHERE degraded)::bigint AS degraded,
                         coalesce(sum(input_tokens), 0)::bigint AS input_tokens,
                         round(avg(duration_ms))::bigint AS avg_duration_ms,
                         percentile_disc(0.95::float8) WITHIN GROUP (ORDER BY duration_ms) AS p95_duration_ms,
                         max(duration_ms) AS max_duration_ms
                  FROM scoped
                  GROUP BY purpose, provider_source, model
                ) g
              ), '[]'::jsonb),
              'by_source', coalesce((
                SELECT jsonb_agg(g ORDER BY g.purpose, g.call_source)
                FROM (
                  SELECT purpose,
                         call_source,
                         count(*) FILTER (WHERE status <> 'cancelled')::bigint AS calls,
                         count(*) FILTER (WHERE status = 'cancelled')::bigint AS cancelled,
                         count(*) FILTER (WHERE status = 'succeeded')::bigint AS succeeded,
                         count(*) FILTER (WHERE status = 'failed')::bigint AS failed,
                         count(*) FILTER (WHERE status = 'timeout')::bigint AS timeout,
                         count(*) FILTER (WHERE degraded)::bigint AS degraded,
                         coalesce(sum(input_tokens), 0)::bigint AS input_tokens,
                         round(avg(duration_ms))::bigint AS avg_duration_ms,
                         percentile_disc(0.95::float8) WITHIN GROUP (ORDER BY duration_ms) AS p95_duration_ms,
                         max(duration_ms) AS max_duration_ms
                  FROM scoped
                  GROUP BY purpose, call_source
                ) g
              ), '[]'::jsonb)
            )
            FROM scoped"#,
            owner,
            bot,
            start,
            upper
        ))
    }

    async fn bot_latency_statistics_window(
        &mut self,
        owner: &str,
        bot: Option<&str>,
        start: i64,
        upper: i64,
    ) -> Result<Value> {
        Ok(val!(
            self,
            r#"WITH runs AS (
                SELECT r.id, r.bot_id, r.task_id,
                       r.queue_ms, r.recall_ms, r.context_ms,
                       r.first_answer_call_ms, r.model_first_text_ms,
                       r.client_first_visible_ms, r.client_platform, r.total_ms
                FROM app.task_runs r
                JOIN app.bots b ON (b.wid, b.id) = (r.wid, r.bot_id)
                WHERE r.wid = app.current_wid()
                  AND r.started_at >= $3
                  AND r.started_at < $4
                  AND b.owner_user_id = $1
                  AND b.status = 'active'
                  AND ($2::text IS NULL OR r.bot_id = $2)
                  AND NOT EXISTS (
                    SELECT 1 FROM app.memory_forgotten_tasks f
                    WHERE f.wid = r.wid AND f.task_id = r.task_id
                  )
                  AND NOT EXISTS (
                    SELECT 1 FROM app.memory_blocked p
                    WHERE (p.kind = 'tasks' AND p.id = r.task_id)
                       OR (p.kind = 'bots' AND p.id = r.bot_id)
                  )
            ),
            invocations AS (
                SELECT m.purpose,
                       m.status,
                       m.usage_known,
                       (m.cache_read IS NOT NULL) AS cache_known,
                       coalesce(m.input_tokens, 0)::bigint AS input_tokens,
                       m.cache_read::bigint AS cache_read,
                       coalesce(m.cache_write, 0)::bigint AS cache_write,
                       greatest(
                         coalesce(m.input_tokens, 0),
                         coalesce(m.cache_read, 0) + coalesce(m.cache_write, 0)
                       )::bigint AS total_input
                FROM app.model_invocations m
                LEFT JOIN app.task_runs tr ON (tr.wid, tr.id) = (m.wid, m.run_id)
                LEFT JOIN app.maintenance_runs mr ON (mr.wid, mr.id) = (m.wid, m.run_id)
                JOIN app.bots b ON (b.wid, b.id) = (m.wid, coalesce(tr.bot_id, mr.bot_id))
                WHERE m.wid = app.current_wid()
                  AND m.created_at >= $3
                  AND m.created_at < $4
                  AND b.owner_user_id = $1
                  AND b.status = 'active'
                  AND ($2::text IS NULL OR b.id = $2)
                  AND (tr.task_id IS NULL OR NOT EXISTS (
                    SELECT 1 FROM app.memory_forgotten_tasks f
                    WHERE f.wid = m.wid AND f.task_id = tr.task_id
                  ))
                  AND NOT EXISTS (
                    SELECT 1 FROM app.memory_blocked p
                    WHERE (tr.task_id IS NOT NULL AND p.kind = 'tasks' AND p.id = tr.task_id)
                       OR (p.kind = 'bots' AND p.id = b.id)
                  )
            ),
            maint AS (
                SELECT mr.status, mr.outcome, mr.saved_tokens
                FROM app.maintenance_runs mr
                JOIN app.bots b ON (b.wid, b.id) = (mr.wid, mr.bot_id)
                WHERE mr.wid = app.current_wid()
                  AND mr.started_at >= $3
                  AND mr.started_at < $4
                  AND b.owner_user_id = $1
                  AND b.status = 'active'
                  AND ($2::text IS NULL OR mr.bot_id = $2)
            ),
            compaction_audits AS (
                SELECT a.action,
                       CASE
                         WHEN a.details_json IS JSON THEN a.details_json::jsonb->>'reason'
                       END AS reason
                FROM app.audit_records a
                JOIN app.conversations c ON (c.wid, c.id) = (a.wid, a.entity_id)
                JOIN app.bots b ON (b.wid, b.id) = (c.wid, c.bot_id)
                WHERE a.wid = app.current_wid()
                  AND a.entity_type = 'conversation'
                  AND a.action IN (
                    'compaction.prepare',
                    'compaction.activate',
                    'compaction.activate_prepared',
                    'compaction.defer',
                    'compaction.discard'
                  )
                  AND a.created_at >= $3
                  AND a.created_at < $4
                  AND b.owner_user_id = $1
                  AND b.status = 'active'
                  AND ($2::text IS NULL OR c.bot_id = $2)
            ),
            staged_handovers AS (
                SELECT count(*)::bigint AS staged_now,
                       count(*) FILTER (WHERE h.created_at >= $3 AND h.created_at < $4)::bigint AS staged_created_in_window
                FROM app.conversation_handovers h
                JOIN app.bots b ON (b.wid, b.id) = (h.wid, h.bot_id)
                WHERE h.wid = app.current_wid()
                  AND b.owner_user_id = $1
                  AND b.status = 'active'
                  AND ($2::text IS NULL OR h.bot_id = $2)
                  AND NOT EXISTS (
                    SELECT 1 FROM app.memory_blocked p
                    WHERE p.kind = 'bots' AND p.id = h.bot_id
                  )
            ),
            recent_activations AS (
                SELECT cp.conversation_id, cp.created_at
                FROM app.context_checkpoints cp
                JOIN app.bots b ON (b.wid, b.id) = (cp.wid, cp.bot_id)
                WHERE cp.wid = app.current_wid()
                  AND cp.created_at >= $3
                  AND cp.created_at < $4
                  AND b.owner_user_id = $1
                  AND b.status = 'active'
                  AND ($2::text IS NULL OR cp.bot_id = $2)
                  AND NOT EXISTS (
                    SELECT 1 FROM app.memory_blocked p
                    WHERE p.kind = 'bots' AND p.id = cp.bot_id
                  )
                ORDER BY cp.created_at DESC
                LIMIT 50
            ),
            activation_cache AS (
                SELECT CASE WHEN coalesce(m.finished_at, m.created_at) < ra.created_at THEN 'before' ELSE 'after' END AS side,
                       m.cache_read::bigint AS cache_read,
                       greatest(
                         coalesce(m.input_tokens, 0),
                         coalesce(m.cache_read, 0) + coalesce(m.cache_write, 0)
                       )::bigint AS total_input
                FROM recent_activations ra
                JOIN app.task_runs tr
                  ON tr.wid = app.current_wid()
                 AND tr.conversation_id = ra.conversation_id
                 AND tr.started_at BETWEEN ra.created_at - 1800000 AND ra.created_at + 1800000
                JOIN app.model_invocations m
                  ON (m.wid, m.run_id) = (tr.wid, tr.id)
                WHERE m.purpose = 'answer'
                  AND m.status = 'succeeded'
                  AND m.usage_known = 1
                  AND m.cache_read IS NOT NULL
                  AND greatest(
                        coalesce(m.input_tokens, 0),
                        coalesce(m.cache_read, 0) + coalesce(m.cache_write, 0)
                      ) > 0
                  AND NOT EXISTS (
                    SELECT 1 FROM app.memory_forgotten_tasks f
                    WHERE f.wid = tr.wid AND f.task_id = tr.task_id
                  )
            )
            SELECT jsonb_build_object(
              'runs', (SELECT count(*)::bigint FROM runs),
              'stages', jsonb_build_object(
                'queueMs', (
                  SELECT jsonb_build_object(
                    'samples', count(queue_ms)::bigint,
                    'avgMs', round(avg(queue_ms))::bigint,
                    'p50Ms', percentile_disc(0.5::float8) WITHIN GROUP (ORDER BY queue_ms),
                    'p95Ms', percentile_disc(0.95::float8) WITHIN GROUP (ORDER BY queue_ms),
                    'maxMs', max(queue_ms)
                  ) FROM runs
                ),
                'recallMs', (
                  SELECT jsonb_build_object(
                    'samples', count(recall_ms)::bigint,
                    'avgMs', round(avg(recall_ms))::bigint,
                    'p50Ms', percentile_disc(0.5::float8) WITHIN GROUP (ORDER BY recall_ms),
                    'p95Ms', percentile_disc(0.95::float8) WITHIN GROUP (ORDER BY recall_ms),
                    'maxMs', max(recall_ms)
                  ) FROM runs
                ),
                'contextMs', (
                  SELECT jsonb_build_object(
                    'samples', count(context_ms)::bigint,
                    'avgMs', round(avg(context_ms))::bigint,
                    'p50Ms', percentile_disc(0.5::float8) WITHIN GROUP (ORDER BY context_ms),
                    'p95Ms', percentile_disc(0.95::float8) WITHIN GROUP (ORDER BY context_ms),
                    'maxMs', max(context_ms)
                  ) FROM runs
                ),
                'firstAnswerCallMs', (
                  SELECT jsonb_build_object(
                    'samples', count(first_answer_call_ms)::bigint,
                    'avgMs', round(avg(first_answer_call_ms))::bigint,
                    'p50Ms', percentile_disc(0.5::float8) WITHIN GROUP (ORDER BY first_answer_call_ms),
                    'p95Ms', percentile_disc(0.95::float8) WITHIN GROUP (ORDER BY first_answer_call_ms),
                    'maxMs', max(first_answer_call_ms)
                  ) FROM runs
                ),
                'modelFirstTextMs', (
                  SELECT jsonb_build_object(
                    'samples', count(model_first_text_ms)::bigint,
                    'avgMs', round(avg(model_first_text_ms))::bigint,
                    'p50Ms', percentile_disc(0.5::float8) WITHIN GROUP (ORDER BY model_first_text_ms),
                    'p95Ms', percentile_disc(0.95::float8) WITHIN GROUP (ORDER BY model_first_text_ms),
                    'maxMs', max(model_first_text_ms)
                  ) FROM runs
                ),
                'clientFirstVisibleMs', (
                  SELECT jsonb_build_object(
                    'samples', count(client_first_visible_ms)::bigint,
                    'avgMs', round(avg(client_first_visible_ms))::bigint,
                    'p50Ms', percentile_disc(0.5::float8) WITHIN GROUP (ORDER BY client_first_visible_ms),
                    'p95Ms', percentile_disc(0.95::float8) WITHIN GROUP (ORDER BY client_first_visible_ms),
                    'maxMs', max(client_first_visible_ms)
                  ) FROM runs
                ),
                'totalMs', (
                  SELECT jsonb_build_object(
                    'samples', count(total_ms)::bigint,
                    'avgMs', round(avg(total_ms))::bigint,
                    'p50Ms', percentile_disc(0.5::float8) WITHIN GROUP (ORDER BY total_ms),
                    'p95Ms', percentile_disc(0.95::float8) WITHIN GROUP (ORDER BY total_ms),
                    'maxMs', max(total_ms)
                  ) FROM runs
                )
              ),
              'clientByPlatform', coalesce((
                SELECT jsonb_agg(g ORDER BY g.platform)
                FROM (
                  SELECT coalesce(client_platform, 'unknown') AS platform,
                         count(*)::bigint AS samples,
                         round(avg(client_first_visible_ms))::bigint AS avg_ms,
                         percentile_disc(0.5::float8) WITHIN GROUP (ORDER BY client_first_visible_ms) AS p50_ms,
                         percentile_disc(0.95::float8) WITHIN GROUP (ORDER BY client_first_visible_ms) AS p95_ms,
                         max(client_first_visible_ms) AS max_ms
                  FROM runs
                  WHERE client_first_visible_ms IS NOT NULL
                  GROUP BY coalesce(client_platform, 'unknown')
                ) g
              ), '[]'::jsonb),
              'cache', jsonb_build_object(
                'answer', (
                  SELECT jsonb_build_object(
                    'knownSamples', count(*) FILTER (WHERE status='succeeded' AND usage_known=1 AND cache_known AND total_input>0)::bigint,
                    'cacheHitSamples', count(*) FILTER (WHERE status='succeeded' AND usage_known=1 AND cache_known AND total_input>0 AND cache_read>0)::bigint,
                    'cacheReadTokens', coalesce(sum(cache_read) FILTER (WHERE status='succeeded' AND usage_known=1 AND cache_known AND total_input>0), 0)::bigint,
                    'totalInputTokens', coalesce(sum(total_input) FILTER (WHERE status='succeeded' AND usage_known=1 AND cache_known AND total_input>0), 0)::bigint,
                    'cacheReadRatio', CASE
                      WHEN coalesce(sum(total_input) FILTER (WHERE status='succeeded' AND usage_known=1 AND cache_known AND total_input>0), 0) > 0
                      THEN round((sum(cache_read) FILTER (WHERE status='succeeded' AND usage_known=1 AND cache_known AND total_input>0))::numeric
                                 / (sum(total_input) FILTER (WHERE status='succeeded' AND usage_known=1 AND cache_known AND total_input>0))::numeric, 4)
                      ELSE NULL
                    END,
                    'unmeasuredOrFailedSamples', count(*) FILTER (WHERE status<>'succeeded' OR usage_known<>1 OR NOT cache_known OR total_input<=0)::bigint
                  ) FROM invocations WHERE purpose='answer'
                ),
                'compact', (
                  SELECT jsonb_build_object(
                    'knownSamples', count(*) FILTER (WHERE status='succeeded' AND usage_known=1 AND cache_known AND total_input>0)::bigint,
                    'cacheHitSamples', count(*) FILTER (WHERE status='succeeded' AND usage_known=1 AND cache_known AND total_input>0 AND cache_read>0)::bigint,
                    'cacheReadTokens', coalesce(sum(cache_read) FILTER (WHERE status='succeeded' AND usage_known=1 AND cache_known AND total_input>0), 0)::bigint,
                    'totalInputTokens', coalesce(sum(total_input) FILTER (WHERE status='succeeded' AND usage_known=1 AND cache_known AND total_input>0), 0)::bigint,
                    'cacheReadRatio', CASE
                      WHEN coalesce(sum(total_input) FILTER (WHERE status='succeeded' AND usage_known=1 AND cache_known AND total_input>0), 0) > 0
                      THEN round((sum(cache_read) FILTER (WHERE status='succeeded' AND usage_known=1 AND cache_known AND total_input>0))::numeric
                                 / (sum(total_input) FILTER (WHERE status='succeeded' AND usage_known=1 AND cache_known AND total_input>0))::numeric, 4)
                      ELSE NULL
                    END,
                    'unmeasuredOrFailedSamples', count(*) FILTER (WHERE status<>'succeeded' OR usage_known<>1 OR NOT cache_known OR total_input<=0)::bigint
                  ) FROM invocations WHERE purpose='compact'
                )
              ),
              'compaction', jsonb_build_object(
                'maintenance', (
                  SELECT jsonb_build_object(
                    'succeeded', count(*) FILTER (WHERE outcome='succeeded' OR (outcome IS NULL AND status='ended'))::bigint,
                    'localOnly', count(*) FILTER (WHERE outcome='local_only')::bigint,
                    'notNeeded', count(*) FILTER (WHERE outcome='not_needed')::bigint,
                    'interrupted', count(*) FILTER (WHERE outcome='interrupted' OR (outcome IS NULL AND status='interrupted'))::bigint,
                    'retryableFailure', count(*) FILTER (WHERE outcome='retryable_failure')::bigint,
                    'failed', count(*) FILTER (WHERE outcome='failed' OR (outcome IS NULL AND status='failed'))::bigint,
                    'savedTokens', coalesce(sum(saved_tokens), 0)::bigint
                  ) FROM maint
                ),
                'activations', (
                  SELECT jsonb_build_object(
                    'prepared', count(*) FILTER (WHERE action='compaction.prepare')::bigint,
                    'activatedDirect', count(*) FILTER (WHERE action='compaction.activate')::bigint,
                    'activatedPrepared', count(*) FILTER (WHERE action='compaction.activate_prepared')::bigint,
                    'discardedInWindow', count(*) FILTER (WHERE action='compaction.discard')::bigint,
                    'preparedNotActivatedInWindow', greatest(
                      0,
                      count(*) FILTER (WHERE action='compaction.prepare')
                        - count(*) FILTER (WHERE action='compaction.activate_prepared')
                    )::bigint,
                    'byReason', coalesce((
                      SELECT jsonb_agg(g ORDER BY g.reason)
                      FROM (
                        SELECT coalesce(reason, 'unspecified') AS reason, count(*)::bigint AS count
                        FROM compaction_audits
                        WHERE action IN ('compaction.activate', 'compaction.activate_prepared')
                        GROUP BY coalesce(reason, 'unspecified')
                      ) g
                    ), '[]'::jsonb)
                  ) FROM compaction_audits
                ),
                'stagedNow', (SELECT staged_now FROM staged_handovers),
                'stagedCreatedInWindow', (SELECT staged_created_in_window FROM staged_handovers),
                'deferred', jsonb_build_object(
                  'total', (SELECT count(*) FILTER (WHERE action='compaction.defer')::bigint FROM compaction_audits),
                  'byReason', coalesce((
                    SELECT jsonb_agg(g ORDER BY g.reason)
                    FROM (
                      SELECT coalesce(reason, 'unspecified') AS reason, count(*)::bigint AS count
                      FROM compaction_audits
                      WHERE action = 'compaction.defer'
                      GROUP BY coalesce(reason, 'unspecified')
                    ) g
                  ), '[]'::jsonb)
                ),
                'cacheAroundActivation', jsonb_build_object(
                  'activations', (SELECT count(*)::bigint FROM recent_activations),
                  'beforeSamples', (SELECT count(*) FILTER (WHERE side='before')::bigint FROM activation_cache),
                  'beforeCacheReadRatio', (
                    SELECT CASE
                      WHEN coalesce(sum(total_input) FILTER (WHERE side='before'), 0) > 0
                      THEN round((sum(cache_read) FILTER (WHERE side='before'))::numeric
                                 / (sum(total_input) FILTER (WHERE side='before'))::numeric, 4)
                      ELSE NULL
                    END FROM activation_cache
                  ),
                  'afterSamples', (SELECT count(*) FILTER (WHERE side='after')::bigint FROM activation_cache),
                  'afterCacheReadRatio', (
                    SELECT CASE
                      WHEN coalesce(sum(total_input) FILTER (WHERE side='after'), 0) > 0
                      THEN round((sum(cache_read) FILTER (WHERE side='after'))::numeric
                                 / (sum(total_input) FILTER (WHERE side='after'))::numeric, 4)
                      ELSE NULL
                    END FROM activation_cache
                  )
                )
              )
            )"#,
            owner,
            bot,
            start,
            upper
        ))
    }

    pub async fn retrieval_statistics(
        &mut self,
        owner: &str,
        bot: Option<&str>,
        days: i64,
        zone: &Zone,
    ) -> Result<Value> {
        self.check_owner(owner)?;
        if let Some(bot) = bot {
            self.memory_bot(owner, bot).await?;
        }
        let at = now();
        let window_days = if days <= 0 { 7 } else { days };
        let (_, starts) = boundaries(at, window_days, zone)?;
        let start = *starts.first().ok_or(CoreError::Invalid)?;
        let upper = next_boundary(at, zone)?;
        self.retrieval_statistics_window(owner, bot, start, upper)
            .await
    }

    pub async fn memory_statistics(
        &mut self,
        owner: &str,
        bot: Option<&str>,
        days: i64,
        zone: &Zone,
    ) -> Result<Value> {
        self.check_owner(owner)?;
        if let Some(bot) = bot {
            self.memory_bot(owner, bot).await?;
            let at = now();
            let (labels, starts) = boundaries(at, days, zone)?;
            let start = *starts.first().ok_or(CoreError::Invalid)?;
            let upper = next_boundary(at, zone)?;
            let mut totals: Value = val!(
                self,
                r#"WITH attempts AS (
                SELECT u.* FROM app.assistant_usage u WHERE wid=app.current_wid() AND bot_id=$1 AND created_at>=($2::bigint[])[1] AND created_at<$4
                AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks f WHERE f.task_id=u.task_id)
                AND NOT EXISTS(SELECT FROM app.memory_blocked p WHERE (p.kind='tasks' AND p.id=u.task_id) OR (p.kind='bots' AND p.id=u.bot_id))
            ), usage AS (
                SELECT * FROM attempts WHERE purpose NOT IN ('embed','rerank') OR status <> 'cancelled'
            ) SELECT jsonb_build_object('totals',jsonb_build_object('input_tokens',sum(input_tokens),'output_tokens',sum(output_tokens),'cache_read',sum(cache_read),'cache_write',sum(cache_write),'calls',count(*),'unknown_calls',count(*) FILTER(WHERE input_tokens IS NULL OR output_tokens IS NULL)),
             'groups',coalesce((SELECT jsonb_agg(g ORDER BY g.purpose) FROM (SELECT purpose,count(*) calls,sum(input_tokens) input_tokens,sum(output_tokens) output_tokens,count(*) FILTER(WHERE status='succeeded') succeeded,count(*) FILTER(WHERE status='failed') failed,count(*) FILTER(WHERE status='timeout') timeout,count(*) FILTER(WHERE degraded OR (purpose IN ('embed','rerank') AND task_id IS NOT NULL AND status IN ('failed','timeout'))) degraded,round(avg(coalesce(duration_ms,CASE WHEN finished_at IS NOT NULL AND finished_at>=created_at THEN finished_at-created_at END)))::bigint avg_duration_ms,max(coalesce(duration_ms,CASE WHEN finished_at IS NOT NULL AND finished_at>=created_at THEN finished_at-created_at END)) max_duration_ms FROM usage GROUP BY purpose) g),'[]'),
             'trend',coalesce((SELECT jsonb_agg(g ORDER BY g.day) FROM (SELECT ($3::text[])[width_bucket(created_at,$2::bigint[])] AS day,sum(input_tokens+output_tokens) tokens,count(*) calls FROM usage GROUP BY day) g),'[]'),
             'calls',coalesce((SELECT jsonb_agg(to_jsonb(c)-'wid'-'owner_boot' ORDER BY c.created_at DESC,c.id) FROM (SELECT * FROM attempts ORDER BY created_at DESC,id LIMIT 100)c),'[]'),
             'memoryTokens',(SELECT sum(m.memory_tokens) FROM app.model_invocations m JOIN app.task_runs r ON m.run_id=r.id WHERE r.bot_id=$1 AND m.created_at>=($2::bigint[])[1] AND m.created_at<$4
               AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks f WHERE f.task_id=r.task_id)
               AND NOT EXISTS(SELECT FROM app.memory_blocked p WHERE (p.kind='tasks' AND p.id=r.task_id) OR (p.kind='bots' AND p.id=$1))),
             'working',EXISTS(SELECT FROM app.memory_work WHERE bot_id=$1),'cost',NULL) FROM usage"#,
                bot,
                &starts,
                &labels,
                upper
            );
            totals["work"]=opt!(self,"SELECT jsonb_build_object('id',id,'kind',kind,'uncertain',uncertain,'createdAt',created_at) FROM app.memory_work WHERE bot_id=$1",bot).unwrap_or(Value::Null);
            totals["retrieval"] = self
                .retrieval_statistics_window(owner, Some(bot), start, upper)
                .await?;
            totals["botLatency"] = self
                .bot_latency_statistics_window(owner, Some(bot), start, upper)
                .await?;
            return Ok(totals);
        }
        let mut summary:Value=val!(self,"SELECT jsonb_build_object('totalTokens',coalesce(sum(coalesce(u.input_tokens,0)+coalesce(u.output_tokens,0)),0),
            'incomplete',coalesce(bool_or(u.input_tokens IS NULL OR u.output_tokens IS NULL),false))
            FROM app.assistant_usage u JOIN app.bots b ON b.id=u.bot_id WHERE b.owner_user_id=$1 AND b.status='active'
            AND u.purpose NOT IN ('compact','maintain','cli-session-summary','cli-next-step')
            AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks f WHERE f.task_id=u.task_id)
            AND NOT EXISTS(SELECT FROM app.memory_blocked p WHERE (p.kind='tasks' AND p.id=u.task_id) OR (p.kind='bots' AND p.id=u.bot_id))",owner);
        let external: bool = val!(self, "SELECT to_regclass('app.external_bots') IS NOT NULL");
        let organizers: Vec<Value> = if external {
            vals!(self,"SELECT jsonb_build_object('id',b.id,'name',coalesce(to_jsonb(b)->>'name',b.id),'platform',e.platform)
             FROM app.external_bots e JOIN app.bots b ON b.id=e.bot_id WHERE b.owner_user_id=$1 AND b.status='active' ORDER BY e.created_at,b.id",owner)
        } else {
            vec![]
        };
        summary["organizers"] = json!(organizers);
        summary["pendingForget"] = val!(
            self,
            "SELECT coalesce(jsonb_agg(jsonb_build_object('id',f.id,'status',f.status,'phase',coalesce(p.phase,CASE WHEN EXISTS(SELECT FROM app.memory_journal_intents j WHERE j.wid=f.wid AND j.rule_id=f.id) THEN 'journal' ELSE 'queued' END),'processed',coalesce(p.processed,0),'pages',coalesce(p.pages,0),'attempts',coalesce(r.attempts,0),'paused',coalesce(r.attempts>=8,false),'lastFailure',r.last_failure,'lastError',r.last_error,'rescans',coalesce(p.rescan_count,0),'nextAttempt',CASE WHEN r.attempts<8 THEN r.due END) ORDER BY f.created_at,f.id),'[]') FROM app.memory_forget_rules f LEFT JOIN app.memory_erasure_progress p ON p.wid=f.wid AND p.rule_id=f.id LEFT JOIN app.memory_forget_retry r ON r.wid=f.wid AND f.id=r.rule_id WHERE f.status<>'completed'"
        );
        summary["retrieval"] = self.retrieval_statistics(owner, None, days, zone).await?;
        let at = now();
        let window_days = if days <= 0 { 7 } else { days };
        let (_, starts) = boundaries(at, window_days, zone)?;
        let start = *starts.first().ok_or(CoreError::Invalid)?;
        let upper = next_boundary(at, zone)?;
        summary["botLatency"] = self
            .bot_latency_statistics_window(owner, None, start, upper)
            .await?;
        Ok(summary)
    }
}

#[test]
fn usage_starts_at_first_real_instant_of_day() {
    for (name, day, first) in [
        ("America/Sao_Paulo", "2018-11-04", 1),
        ("America/Havana", "2020-11-01", 0),
        ("Pacific/Apia", "2011-12-31", 0),
    ] {
        let zone = Zone::parse(name).unwrap();
        let noon = zone.at(day.parse().unwrap(), "12:00").unwrap();
        let (labels, times) = boundaries(noon, 2, &zone).unwrap();
        assert_eq!(labels[1], day);
        assert_eq!(next_boundary(times[1] - 1, &zone).unwrap(), times[1]);
        assert_eq!(zone.wall(times[1]).unwrap().hour(), first);
        assert_eq!(
            zone.local_date(times[1] - 1).unwrap().to_string(),
            labels[0]
        );
        if name == "Pacific/Apia" {
            assert_eq!(labels[0], "2011-12-29");
        }
    }
}

#[test]
fn usage_includes_short_and_long_local_days() {
    let zone = Zone::parse("America/New_York").unwrap();
    for (day, hours) in [("2026-03-09", 23), ("2026-11-02", 25)] {
        let at = zone.at(day.parse().unwrap(), "12:00").unwrap();
        let (labels, starts) = boundaries(at, 3, &zone).unwrap();
        assert_eq!(labels[2], day);
        assert_eq!(starts[2] - starts[1], hours * 3_600_000);
    }
}
