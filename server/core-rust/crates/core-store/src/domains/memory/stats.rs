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
