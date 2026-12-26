use super::*;

/// Supplied by the workspace composition root using the common zone module.
/// For a millisecond timestamp return the local ISO date and its first
/// instant. Never subtract 24 hours across a DST transition.
pub type LocalDay = dyn Fn(i64) -> Result<(String, i64)> + Send + Sync;

fn boundaries(mut at: i64, days: i64, day: &LocalDay) -> Result<(Vec<String>, Vec<i64>)> {
    let mut starts = Vec::new();
    let mut labels = Vec::new();
    for _ in 0..days.clamp(1, 365) {
        let (label, start) = day(at)?;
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
    pub async fn memory_statistics(
        &mut self,
        owner: &str,
        bot: Option<&str>,
        days: i64,
        day: &LocalDay,
    ) -> Result<Value> {
        self.check_owner(owner)?;
        if let Some(bot) = bot {
            self.memory_bot(owner, bot).await?;
            let (labels, starts) = boundaries(now(), days, day)?;
            let mut totals: Value = val!(
                self,
                r#"WITH usage AS (
                SELECT u.* FROM app.assistant_usage u WHERE bot_id=$1 AND created_at>=($2::bigint[])[1]
                AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks f WHERE f.task_id=u.task_id)
                AND NOT EXISTS(SELECT FROM app.memory_blocked p WHERE (p.kind='tasks' AND p.id=u.task_id) OR (p.kind='bots' AND p.id=u.bot_id))
            ) SELECT jsonb_build_object('totals',jsonb_build_object('input_tokens',sum(input_tokens),'output_tokens',sum(output_tokens),'cache_read',sum(cache_read),'cache_write',sum(cache_write),'calls',count(*),'unknown_calls',count(*) FILTER(WHERE input_tokens IS NULL OR output_tokens IS NULL)),
             'groups',coalesce((SELECT jsonb_agg(g ORDER BY g.purpose) FROM (SELECT purpose,count(*) calls,sum(input_tokens) input_tokens,sum(output_tokens) output_tokens FROM usage GROUP BY purpose) g),'[]'),
             'trend',coalesce((SELECT jsonb_agg(g ORDER BY g.day) FROM (SELECT ($3::text[])[width_bucket(created_at,$2::bigint[])] AS day,sum(input_tokens+output_tokens) tokens,count(*) calls FROM usage GROUP BY day) g),'[]'),
             'calls',coalesce((SELECT jsonb_agg(to_jsonb(c)-'wid'-'owner_boot' ORDER BY c.created_at DESC,c.id) FROM (SELECT * FROM usage ORDER BY created_at DESC,id LIMIT 100)c),'[]'),
             'memoryTokens',(SELECT sum(m.memory_tokens) FROM app.model_invocations m JOIN app.task_runs r ON m.run_id=r.id WHERE r.bot_id=$1 AND m.created_at>=($2::bigint[])[1]
               AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks f WHERE f.task_id=r.task_id)
               AND NOT EXISTS(SELECT FROM app.memory_blocked p WHERE (p.kind='tasks' AND p.id=r.task_id) OR (p.kind='bots' AND p.id=$1))),
             'working',EXISTS(SELECT FROM app.memory_work WHERE bot_id=$1),'cost',NULL) FROM usage"#,
                bot,
                &starts,
                &labels
            );
            totals["work"]=opt!(self,"SELECT jsonb_build_object('id',id,'kind',kind,'uncertain',uncertain,'createdAt',created_at) FROM app.memory_work WHERE bot_id=$1",bot).unwrap_or(Value::Null);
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
            "SELECT coalesce(jsonb_agg(jsonb_build_object('id',f.id,'attempts',coalesce(r.attempts,0),'paused',coalesce(r.attempts>=8,false)) ORDER BY f.created_at,f.id),'[]') FROM app.memory_forget_rules f LEFT JOIN app.memory_forget_retry r ON f.id=r.rule_id WHERE f.status<>'completed'"
        );
        Ok(summary)
    }
}

#[test]
fn usage_includes_short_and_long_local_days() {
    const HOUR: i64 = 3600000;
    for hours in [23, 25] {
        let times = [0, 24 * HOUR, (24 + hours) * HOUR];
        let (labels, starts) = boundaries(times[2] + 1, 3, &move |at| {
            let i = times
                .iter()
                .rposition(|t| *t <= at)
                .ok_or(CoreError::Invalid)?;
            Ok((format!("2026-03-0{}", i + 1), times[i]))
        })
        .unwrap();
        assert_eq!(labels, ["2026-03-01", "2026-03-02", "2026-03-03"]);
        assert_eq!(starts, times);
    }
}
