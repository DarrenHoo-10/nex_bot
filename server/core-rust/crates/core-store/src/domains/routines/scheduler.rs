use super::*;
impl PgWrite {
    pub(super) async fn enqueue_occurrence(
        &mut self,
        r: &Value,
        due: i64,
        now: i64,
        manual: Option<&str>,
    ) -> Result<()> {
        let id = manual.map_or_else(|| Uuid::new_v4().to_string(), str::to_owned);
        let kind = s(r, "task_kind")?;
        let expires = manual
            .is_none()
            .then(|| due + grace(kind, r["interval_ms"].as_i64()));
        sqlx::query("INSERT INTO app.routine_occurrences(wid,id,routine_id,routine_version,scheduled_at,status,created_at,name,prompt,task_kind,trigger_source,expires_at,attempt,max_attempts)
            SELECT $1,$2,$3,$4,$5,'pending',$6,$7,$8,$9,$10,$11,0,5
            WHERE NOT EXISTS(SELECT FROM app.routine_occurrences WHERE wid=$1 AND id=$2)
            ON CONFLICT(wid,routine_id,scheduled_at) DO NOTHING")
            .bind(self.context().wid()).bind(id).bind(s(r,"id")?).bind(n(r,"version")?).bind(due).bind(now)
            .bind(s(r,"name")?).bind(s(r,"prompt")?).bind(kind).bind(if manual.is_some(){"manual"}else{"schedule"}).bind(expires)
            .execute(self.connection()).await.map_err(db_error)?;
        Ok(())
    }
    async fn advance(&mut self, r: &Value, now: i64) -> Result<()> {
        let wid = self.context().wid();
        let id = s(r, "id")?;
        let mut due = n(r, "next_due_at")?;
        let next = match s(r, "schedule_kind")? {
            "once" => None,
            "interval" => {
                let step = n(r, "interval_ms")?;
                due += (now - due) / step * step;
                Some(due + step)
            }
            "daily" => {
                let time = s(r, "local_time")?;
                let zone = s(r, "time_zone")?;
                let mut candidate = self
                    .next_daily(time, zone, (due - 1).max(now - 176400000))
                    .await?;
                while candidate <= now {
                    due = candidate;
                    candidate = self.next_daily(time, zone, candidate).await?
                }
                // A wake in the repeated hour must not issue this local date a second time.
                Some(self.next_daily(time, zone, now).await?.max(candidate))
            }
            _ => return Err(CoreError::Internal),
        };
        sqlx::query("UPDATE app.routine_occurrences SET status='skipped',reason='已合并到最新一次执行',retry_at=NULL,finished_at=$3
          WHERE wid=$1 AND routine_id=$2 AND status IN ('pending','retrying') AND trigger_source='schedule' AND scheduled_at<$4")
            .bind(wid).bind(id).bind(now).bind(due).execute(self.connection()).await.map_err(db_error)?;
        self.enqueue_occurrence(r, due, now, None).await?;
        sqlx::query(
            "UPDATE app.agent_routines SET next_due_at=$3,enabled=$4 WHERE wid=$1 AND id=$2",
        )
        .bind(wid)
        .bind(id)
        .bind(next)
        .bind(i64::from(next.is_some()))
        .execute(self.connection())
        .await
        .map_err(db_error)?;
        Ok(())
    }
    pub async fn settle_routine(&mut self, port: &dyn Runtime<Self>, task: &str) -> Result<bool> {
        self.routines_lock().await?;
        let wid = self.context().wid();
        let Some(row)=sqlx::query_scalar::<_,Value>("SELECT to_jsonb(o)||jsonb_build_object('active',b.status='active' AND r.deleted_at IS NULL,
            'ended',t.ended_at,'summary',CASE WHEN f.task_id IS NULL THEN t.result_summary END,
            'forgotten',f.task_id IS NOT NULL,'result',t.status) FROM app.routine_occurrences o
            JOIN app.agent_routines r ON r.wid=o.wid AND r.id=o.routine_id JOIN app.bots b ON b.wid=r.wid AND b.id=r.bot_id
            JOIN app.tasks t ON t.wid=o.wid AND t.id=o.task_id
            LEFT JOIN app.memory_forgotten_tasks f ON f.wid=t.wid AND f.task_id=t.id
            WHERE o.wid=$1 AND o.task_id=$2 FOR UPDATE OF o")
            .bind(wid).bind(task).fetch_optional(self.connection()).await.map_err(db_error)? else{return Ok(false)};
        if row["status"] != "running" || row["ended"].is_null() {
            return Ok(true);
        }
        let ended = n(&row, "ended")?;
        let result = s(&row, "result")?;
        let attempt = n(&row, "attempt")?.max(1);
        let reason = row["summary"].as_str().unwrap_or("").trim();
        let public = (result == "failed").then(|| {
            failure(if reason.is_empty() {
                "执行失败"
            } else {
                reason
            })
        });
        sqlx::query("UPDATE app.routine_occurrence_attempts SET status=$3,error=$4,finished_at=$5 WHERE wid=$1 AND task_id=$2")
            .bind(wid).bind(task).bind(result).bind(&public).bind(ended).execute(self.connection()).await.map_err(db_error)?;
        let retry = ended + retry_delay(attempt);
        let again = row["forgotten"] != true
            && result == "failed"
            && row["active"] == true
            && attempt < n(&row, "max_attempts")?
            && row["expires_at"].as_i64().is_none_or(|e| retry <= e)
            && port.evidence(self, task).await?.retryable(reason);
        sqlx::query("UPDATE app.routine_occurrences SET status=$3,reason=$4,retry_at=$5,finished_at=$6 WHERE wid=$1 AND task_id=$2 AND status='running'")
            .bind(wid).bind(task).bind(if again{"retrying"}else{result}).bind(public).bind(again.then_some(retry)).bind((!again).then_some(ended))
            .execute(self.connection()).await.map_err(db_error)?;
        if again {
            port.audit(self,"routine.retry_scheduled",s(&row,"routine_id")?,json!({"occurrenceId":row["id"],"taskId":task,"attempt":attempt,"maxAttempts":row["max_attempts"],"delayMs":retry_delay(attempt),"retryAt":retry})).await?
        } else if row["forgotten"] != true {
            port.report(self, task).await?
        }
        self.notify_on_commit(DUE);
        Ok(true)
    }
    /// Called by D08 after capacity and identity checks, before the first task run.
    pub async fn routine_can_start(
        &mut self,
        port: &dyn Runtime<Self>,
        task: &str,
        mark_started: bool,
    ) -> Result<bool> {
        let now = self.routines_lock().await?;
        let wid = self.context().wid();
        let Some((attempt,expires,status))=sqlx::query_as::<_,(i64,Option<i64>,String)>("SELECT attempt,expires_at,status FROM app.routine_occurrences WHERE wid=$1 AND task_id=$2 FOR UPDATE")
            .bind(wid).bind(task).fetch_optional(self.connection()).await.map_err(db_error)? else{
                let previous:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM app.routine_occurrence_attempts WHERE wid=$1 AND task_id=$2)")
                    .bind(wid).bind(task).fetch_one(self.connection()).await.map_err(db_error)?;
                return Ok(!previous)
            };
        if status != "running" {
            return Ok(false);
        }
        if expires.is_some_and(|at| at < now) && !port.evidence(self, task).await?.has_run {
            let retry = attempt > 1;
            sqlx::query("UPDATE app.routine_occurrences SET status=$3,reason=coalesce($4,reason),finished_at=$5,retry_at=NULL WHERE wid=$1 AND task_id=$2")
                .bind(wid).bind(task).bind(if retry{"failed"}else{"skipped"}).bind((!retry).then_some(MISSED)).bind(now)
                .execute(self.connection()).await.map_err(db_error)?;
            sqlx::query("UPDATE app.routine_occurrence_attempts SET status=$3,finished_at=$4 WHERE wid=$1 AND task_id=$2")
                .bind(wid).bind(task).bind(if retry{"cancelled"}else{"skipped"}).bind(now).execute(self.connection()).await.map_err(db_error)?;
            port.cancel(
                self,
                task,
                if retry {
                    "已超过允许重试时间，本次定时任务未完成"
                } else {
                    "已超过允许迟到时间，本次定时任务未执行"
                },
            )
            .await?;
            return Ok(false);
        }
        if mark_started {
            sqlx::query("UPDATE app.routine_occurrences SET started_at=$3 WHERE wid=$1 AND task_id=$2 AND started_at IS NULL")
            .bind(wid).bind(task).bind(now).execute(self.connection()).await.map_err(db_error)?;
        }
        Ok(true)
    }
    pub async fn tick_routines(&mut self, port: &dyn Runtime<Self>) -> Result<u64> {
        let now = self.routines_lock().await?;
        self.routine_tick_at(port, now).await
    }
    async fn routine_tick_at(&mut self, port: &dyn Runtime<Self>, now: i64) -> Result<u64> {
        let wid = self.context().wid();
        let plans:Vec<Value>=sqlx::query_scalar(&format!("{LIVE} AND r.deleted_at IS NULL AND r.enabled=1 AND r.next_due_at<=$2 ORDER BY r.next_due_at,r.legacy_seq,r.id LIMIT 32 FOR UPDATE OF r"))
            .bind(wid).bind(now).fetch_all(self.connection()).await.map_err(db_error)?;
        for plan in plans {
            self.advance(&plan, now).await?
        }
        sqlx::query("UPDATE app.routine_occurrences SET status=CASE status WHEN 'pending' THEN 'skipped' ELSE 'failed' END,
            reason=CASE WHEN status='pending' THEN $3 ELSE reason END,retry_at=NULL,finished_at=$2
            WHERE wid=$1 AND status IN ('pending','retrying') AND expires_at<$2")
            .bind(wid).bind(now).bind(MISSED).execute(self.connection()).await.map_err(db_error)?;
        let active:Vec<(String,bool)>=sqlx::query_as("SELECT t.id,t.ended_at IS NOT NULL FROM app.routine_occurrences o JOIN app.tasks t ON t.wid=o.wid AND t.id=o.task_id
            WHERE o.wid=$1 AND o.status='running' AND (t.ended_at IS NOT NULL OR o.expires_at<$2) ORDER BY t.ended_at NULLS LAST LIMIT 64")
            .bind(wid).bind(now).fetch_all(self.connection()).await.map_err(db_error)?;
        for (task, ended) in active {
            if ended {
                self.settle_routine(port, &task).await?;
            } else {
                self.routine_can_start(port, &task, false).await?;
            }
        }
        let ready:Vec<Value>=sqlx::query_scalar("SELECT to_jsonb(o)||jsonb_build_object('bot',r.bot_id) FROM app.routine_occurrences o
            JOIN app.agent_routines r ON r.wid=o.wid AND r.id=o.routine_id JOIN app.bots b ON b.wid=r.wid AND b.id=r.bot_id
            WHERE o.wid=$1 AND (o.status='pending' OR (o.status='retrying' AND o.retry_at<=$2))
            AND r.deleted_at IS NULL AND b.status='active' AND b.owner_user_id='local-owner'
            ORDER BY coalesce(o.retry_at,o.scheduled_at),o.legacy_seq,o.id FOR UPDATE OF o")
            .bind(wid).bind(now).fetch_all(self.connection()).await.map_err(db_error)?;
        let mut seen = std::collections::HashSet::new();
        for o in ready {
            let bot = s(&o, "bot")?;
            if !seen.insert(bot.to_string()) {
                continue;
            }
            let busy:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM app.routine_occurrences o JOIN app.agent_routines r
                ON r.wid=o.wid AND r.id=o.routine_id WHERE o.wid=$1 AND r.bot_id=$2 AND o.status='running')")
                .bind(wid).bind(bot).fetch_one(self.connection()).await.map_err(db_error)?;
            if busy {
                continue;
            }
            let id = s(&o, "id")?;
            let attempt = n(&o, "attempt")? + 1;
            let source = if attempt == 1 {
                format!("routine:{id}")
            } else {
                format!("routine:{id}:attempt:{attempt}")
            };
            let work = Work {
                bot,
                name: s(&o, "name")?,
                prompt: s(&o, "prompt")?,
                source: &source,
                expires: o["expires_at"].as_i64(),
            };
            match port.start(self, work).await? {
                Admission::Busy => continue,
                Admission::Failed => {
                    sqlx::query("UPDATE app.routine_occurrences SET status='failed',reason='无法派发任务',retry_at=NULL,finished_at=$3 WHERE wid=$1 AND id=$2")
                        .bind(wid).bind(id).bind(now).execute(self.connection()).await.map_err(db_error)?;
                }
                Admission::Started(task) => {
                    sqlx::query("UPDATE app.routine_occurrences SET status='running',task_id=$3,attempt=$4,retry_at=NULL,reason=NULL WHERE wid=$1 AND id=$2")
                        .bind(wid).bind(id).bind(&task).bind(attempt).execute(self.connection()).await.map_err(db_error)?;
                    sqlx::query("INSERT INTO app.routine_occurrence_attempts VALUES($1,$2,$3,$4,'running',NULL,$5,NULL)")
                        .bind(wid).bind(id).bind(attempt).bind(task).bind(now).execute(self.connection()).await.map_err(db_error)?;
                    self.notify_on_commit("routines.started");
                }
            }
        }
        let next:Option<i64>=sqlx::query_scalar("SELECT min(at_ms) FROM (
            SELECT next_due_at AS at_ms FROM app.agent_routines r JOIN app.bots b ON r.wid=b.wid AND b.id=r.bot_id
                WHERE r.wid=$1 AND enabled=1 AND r.deleted_at IS NULL AND b.status<>'deleted'
            UNION ALL SELECT retry_at FROM app.routine_occurrences WHERE wid=$1 AND status='retrying' AND retry_at>$2) q")
            .bind(wid).bind(now).fetch_one(self.connection()).await.map_err(db_error)?;
        Ok(next.map_or(5000, |t| t.saturating_sub(now).clamp(1, 5000) as u64))
    }
}
#[cfg(all(test, feature = "test-support"))]
#[path = "tests.rs"]
mod tests;
