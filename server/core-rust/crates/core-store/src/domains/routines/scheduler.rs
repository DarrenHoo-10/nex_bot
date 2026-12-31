use super::*;
#[derive(Default)]
struct Calendars(std::collections::HashMap<String, Zone>);
impl Calendars {
    fn get(&mut self, name: &str) -> Result<&Zone> {
        if !self.0.contains_key(name) {
            self.0.insert(name.to_owned(), Zone::parse(name)?);
        }
        self.0.get(name).ok_or(CoreError::Internal)
    }
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum ReadyStep {
    Done,
    Stale,
}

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
    // At admission also check an imported pending row, which may already
    // exist alongside an executed slot at a different UTC offset.
    async fn date_consumed(
        &mut self,
        zone: &Zone,
        plan: &str,
        due: i64,
        admitting: Option<&str>,
    ) -> Result<bool> {
        let previous:Vec<i64>=sqlx::query_scalar("SELECT scheduled_at FROM app.routine_occurrences
            WHERE wid=$1 AND routine_id=$2 AND trigger_source='schedule' AND scheduled_at BETWEEN $3 AND $4
            AND (attempt>0 OR status IN ('succeeded','running','failed','retrying')) AND ($5::text IS NULL OR id<>$5)")
            .bind(self.context().wid()).bind(plan).bind(due-2*DAY).bind(due+2*DAY).bind(admitting)
            .fetch_all(self.connection()).await.map_err(db_error)?;
        for at in previous {
            if zone.same_day(at, due)? {
                return Ok(true);
            }
        }
        Ok(false)
    }
    async fn advance(&mut self, r: &Value, now: i64, zones: &mut Calendars) -> Result<bool> {
        let wid = self.context().wid();
        let id = s(r, "id")?;
        let version = n(r, "version")?;
        let scheduled_due = n(r, "next_due_at")?;
        if scheduled_due > now {
            return Ok(false);
        }
        let mut due = scheduled_due;
        let mut daily_zone = None;
        let next = match s(r, "schedule_kind")? {
            "once" => None,
            "interval" => {
                let step = n(r, "interval_ms")?;
                due += (now - due) / step * step;
                Some(due + step)
            }
            "daily" => {
                let time = s(r, "local_time")?;
                let zone_name = s(r, "time_zone")?;
                let zone = zones.get(zone_name)?;
                let mut candidate = zone.next(time, (due - 1).max(now - 176400000))?;
                while candidate <= now {
                    due = candidate;
                    candidate = zone.next(time, candidate)?;
                }
                // A cursor imported from a different tzdata release may not
                // coincide with today's wall minute. Consume the local date.
                if zone.same_day(due, candidate)? {
                    candidate = zone.next(time, candidate)?;
                }
                daily_zone = Some(zone_name);
                Some(candidate)
            }
            _ => return Err(CoreError::Internal),
        };
        let updated = sqlx::query(
            "UPDATE app.agent_routines r
             SET next_due_at=$3, enabled=$4
             WHERE r.wid=$1 AND r.id=$2
               AND r.version=$5
               AND r.enabled=1
               AND r.deleted_at IS NULL
               AND r.next_due_at=$6
               AND r.next_due_at<=$7
               AND EXISTS(
                   SELECT FROM app.bots b
                   WHERE b.wid=r.wid AND b.id=r.bot_id
                     AND b.status='active' AND b.owner_user_id='local-owner'
               )
               AND NOT EXISTS(
                   SELECT FROM app.external_bots e
                   WHERE e.wid=r.wid AND e.bot_id=r.bot_id
               )",
        )
        .bind(wid)
        .bind(id)
        .bind(next)
        .bind(i64::from(next.is_some()))
        .bind(version)
        .bind(scheduled_due)
        .bind(now)
        .execute(self.connection())
        .await
        .map_err(db_error)?;
        if updated.rows_affected() != 1 {
            return Ok(false);
        }
        let consumed = if let Some(zone_name) = daily_zone {
            let zone = zones.get(zone_name)?;
            self.date_consumed(zone, id, due, None).await?
        } else {
            false
        };
        if !consumed {
            sqlx::query(
                "UPDATE app.routine_occurrences
                 SET status='skipped', reason='已合并到最新一次执行', retry_at=NULL, finished_at=$3
                 WHERE wid=$1 AND routine_id=$2
                   AND status IN ('pending','retrying')
                   AND trigger_source='schedule'
                   AND scheduled_at<$4",
            )
            .bind(wid)
            .bind(id)
            .bind(now)
            .bind(due)
            .execute(self.connection())
            .await
            .map_err(db_error)?;
            self.enqueue_occurrence(r, due, now, None).await?;
        }
        Ok(true)
    }
    pub async fn settle_routine(&mut self, port: &dyn Runtime<Self>, task: &str) -> Result<bool> {
        self.routines_now().await?;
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
        let now = self.routines_now().await?;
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
            if retry {
                port.report(self, task).await?;
            }
            return Ok(false);
        }
        if mark_started {
            sqlx::query("UPDATE app.routine_occurrences SET started_at=$3 WHERE wid=$1 AND task_id=$2 AND started_at IS NULL")
            .bind(wid).bind(task).bind(now).execute(self.connection()).await.map_err(db_error)?;
        }
        Ok(true)
    }
    pub async fn tick_routines(&mut self, port: &dyn Runtime<Self>) -> Result<u64> {
        let now = self.routines_now().await?;
        self.routine_tick_at(port, now).await
    }
    async fn routine_tick_at(&mut self, port: &dyn Runtime<Self>, now: i64) -> Result<u64> {
        let wid = self.context().wid();
        if self.batch_full() {
            return Ok(1);
        }
        let mut page = self.workflow_page("routines.advance").await?;
        let plans:Vec<Value>=sqlx::query_scalar("SELECT to_jsonb(r)-'wid' FROM app.agent_routines r JOIN app.bots b ON b.wid=r.wid AND b.id=r.bot_id
            WHERE r.wid=$1 AND b.owner_user_id='local-owner' AND r.deleted_at IS NULL AND b.status='active' AND NOT EXISTS(SELECT FROM app.external_bots e WHERE e.wid=r.wid AND e.bot_id=r.bot_id) AND r.enabled=1 AND r.next_due_at<=$2
            AND ($3::bigint IS NULL OR (r.next_due_at,r.legacy_seq)>($3,$4)) ORDER BY r.next_due_at,r.legacy_seq LIMIT 32")
            .bind(wid).bind(now).bind(page.after[0].as_i64()).bind(page.after[1].as_i64()).fetch_all(self.connection()).await.map_err(db_error)?;
        let full = plans.len() == 32;
        let mut zones = Calendars::default();
        let mut more = false;
        for plan in plans {
            if self.batch_full() {
                break;
            }
            self.begin_item().await?;
            let result = self.advance(&plan, now, &mut zones).await;
            let item = self.finish_workflow_item(result).await?;
            let position = json!([plan["next_due_at"], plan["legacy_seq"]]);
            if item.failed() {
                if self.batch_full() {
                    break;
                }
                let plan_id = s(&plan, "id")?;
                let plan_version = n(&plan, "version")?;
                let plan_due = n(&plan, "next_due_at")?;
                self.begin_item().await?;
                let failed = async {
                    let updated = sqlx::query(
                        "UPDATE app.agent_routines r
                         SET enabled=0
                         WHERE r.wid=$1 AND r.id=$2
                           AND r.version=$3
                           AND r.enabled=1
                           AND r.deleted_at IS NULL
                           AND r.next_due_at=$4
                           AND EXISTS(
                               SELECT FROM app.bots b
                               WHERE b.wid=r.wid AND b.id=r.bot_id
                                 AND b.status='active' AND b.owner_user_id='local-owner'
                           )
                           AND NOT EXISTS(
                               SELECT FROM app.external_bots e
                               WHERE e.wid=r.wid AND e.bot_id=r.bot_id
                           )",
                    )
                    .bind(wid)
                    .bind(plan_id)
                    .bind(plan_version)
                    .bind(plan_due)
                    .execute(self.connection())
                    .await
                    .map_err(db_error)?;
                    if updated.rows_affected() == 1 {
                        port.audit(
                            self,
                            "routine.advance_failed",
                            plan_id,
                            json!({"reason":"无法推进计划"}),
                        )
                        .await?;
                    }
                    Ok(())
                }
                .await;
                let reported = self.finish_workflow_item(failed).await?;
                page.advance(position, &reported);
                continue;
            }
            if matches!(item, WorkflowItem::Done(false)) {
                more = true;
            }
            page.advance(position, &item);
        }
        more |= page.finish(self, full).await?;
        if self.batch_full() {
            return Ok(1);
        }
        let mut page = self.workflow_page("routines.expire").await?;
        let expired: Vec<(String, i64, i64)> = sqlx::query_as(
            "SELECT o.id, o.expires_at, o.legacy_seq
             FROM app.routine_occurrences o
             JOIN app.agent_routines r ON r.wid=o.wid AND r.id=o.routine_id
             WHERE o.wid=$1 AND o.status IN ('pending','retrying') AND o.expires_at<$2
               AND r.deleted_at IS NULL
               AND ($3::bigint IS NULL OR (o.expires_at,o.legacy_seq)>($3,$4))
             ORDER BY o.expires_at, o.legacy_seq LIMIT 32",
        )
        .bind(wid)
        .bind(now)
        .bind(page.after[0].as_i64())
        .bind(page.after[1].as_i64())
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?;
        let full = expired.len() == 32;
        for (id, expires, seq) in expired {
            if self.batch_full() {
                break;
            }
            self.begin_item().await?;
            let result = async {
                let updated: Option<(String, Option<String>)> = sqlx::query_as(
                    "UPDATE app.routine_occurrences o
                     SET status=CASE o.status WHEN 'pending' THEN 'skipped' ELSE 'failed' END,
                         reason=CASE WHEN o.status='pending' THEN $3 ELSE o.reason END,
                         retry_at=NULL,
                         finished_at=$2
                     FROM app.agent_routines r
                     WHERE o.wid=$1 AND o.id=$4
                       AND o.status IN ('pending','retrying')
                       AND o.expires_at<$2
                       AND r.wid=o.wid AND r.id=o.routine_id
                       AND r.deleted_at IS NULL
                     RETURNING o.status, o.task_id",
                )
                .bind(wid)
                .bind(now)
                .bind(MISSED)
                .bind(&id)
                .fetch_optional(self.connection())
                .await
                .map_err(db_error)?;
                if let Some((status, Some(task))) = updated
                    && status == "failed"
                {
                    port.report(self, &task).await?;
                }
                Ok(())
            }
            .await;
            let item = self.finish_workflow_item(result).await?;
            page.advance(json!([expires, seq]), &item);
        }
        more |= page.finish(self, full).await?;
        if self.batch_full() {
            return Ok(1);
        }
        let mut page = self.workflow_page("routines.active").await?;
        let active:Vec<(String,Option<i64>,i64)>=sqlx::query_as("SELECT t.id,t.ended_at,o.legacy_seq FROM app.routine_occurrences o JOIN app.tasks t ON t.wid=o.wid AND t.id=o.task_id
            WHERE o.wid=$1 AND o.status='running' AND (t.ended_at IS NOT NULL OR (o.expires_at<$2 AND o.started_at IS NULL))
            AND ($3::bigint IS NULL OR (coalesce(t.ended_at,9223372036854775807),o.legacy_seq)>($3,$4))
            ORDER BY t.ended_at NULLS LAST,o.legacy_seq LIMIT 64")
            .bind(wid).bind(now).bind(page.after[0].as_i64()).bind(page.after[1].as_i64()).fetch_all(self.connection()).await.map_err(db_error)?;
        let full = active.len() == 64;
        for (task, end, seq) in active {
            if self.batch_full() {
                break;
            }
            self.begin_item().await?;
            let ended = end.is_some();
            let result = async {
                if ended {
                    self.settle_routine(port, &task).await?;
                } else {
                    self.routine_can_start(port, &task, false).await?;
                }
                Ok(())
            }
            .await;
            let item = self.finish_workflow_item(result).await?;
            page.advance(json!([end.unwrap_or(i64::MAX), seq]), &item);
        }
        more |= page.finish(self, full).await?;
        if self.batch_full() {
            return Ok(1);
        }
        let mut page = self.workflow_page("routines.ready").await?;
        let ready: Vec<Value> = sqlx::query_scalar(
            "WITH head AS (
                SELECT DISTINCT ON (r.bot_id)
                    r.bot_id,
                    r.schedule_kind,
                    r.time_zone,
                    r.version AS plan_version,
                    r.enabled AS plan_enabled,
                    r.next_due_at AS plan_due,
                    o.id,
                    coalesce(o.retry_at, o.scheduled_at) AS due,
                    o.legacy_seq
                FROM app.routine_occurrences o
                JOIN app.agent_routines r ON r.wid=o.wid AND r.id=o.routine_id
                JOIN app.bots b ON b.wid=r.wid AND b.id=r.bot_id
                WHERE o.wid=$1
                  AND o.status IN ('pending','retrying')
                  AND coalesce(o.retry_at, o.scheduled_at)<=$2
                  AND (o.expires_at IS NULL OR o.expires_at>=$2)
                  AND r.deleted_at IS NULL
                  AND b.status='active'
                  AND b.owner_user_id='local-owner'
                  AND NOT EXISTS(SELECT FROM app.external_bots e WHERE e.wid=r.wid AND e.bot_id=r.bot_id)
                  AND NOT EXISTS(
                      SELECT FROM app.routine_occurrences busy
                      JOIN app.agent_routines plan ON plan.wid=busy.wid AND plan.id=busy.routine_id
                      WHERE busy.wid=o.wid AND busy.status='running' AND plan.bot_id=r.bot_id
                  )
                ORDER BY r.bot_id, due, o.legacy_seq
            )
            SELECT to_jsonb(o) || jsonb_build_object(
                'due', head.due,
                'bot', head.bot_id,
                'daily_zone', CASE WHEN head.schedule_kind='daily' THEN head.time_zone END,
                'plan_version', head.plan_version,
                'plan_enabled', head.plan_enabled,
                'plan_due', head.plan_due
            )
            FROM head
            JOIN app.routine_occurrences o ON o.wid=$1 AND o.id=head.id
            WHERE $3::bigint IS NULL OR (head.due, head.legacy_seq)>($3, $4)
            ORDER BY head.due, head.legacy_seq LIMIT 32",
        )
        .bind(wid)
        .bind(now)
        .bind(page.after[0].as_i64())
        .bind(page.after[1].as_i64())
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?;
        let full = ready.len() == 32;
        for o in ready {
            if self.batch_full() {
                break;
            }
            let bot = s(&o, "bot")?;
            let id = s(&o, "id")?;
            let routine_id = s(&o, "routine_id")?;
            let old_status = s(&o, "status")?;
            let old_attempt = n(&o, "attempt")?;
            let attempt = old_attempt + 1;
            let scheduled_at = n(&o, "scheduled_at")?;
            let retry_at = o["retry_at"].as_i64();
            let expires_at = o["expires_at"].as_i64();
            let trigger_source = s(&o, "trigger_source")?;
            let plan_version = n(&o, "plan_version")?;
            let plan_enabled = n(&o, "plan_enabled")?;
            let plan_due = o["plan_due"].as_i64();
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
                expires: expires_at,
            };
            let mut stale = false;
            self.begin_item().await?;
            let result = async {
                let eligible: bool = sqlx::query_scalar(
                    "SELECT EXISTS(
                        SELECT FROM app.routine_occurrences o
                        JOIN app.agent_routines r ON r.wid=o.wid AND r.id=o.routine_id
                        JOIN app.bots b ON b.wid=r.wid AND b.id=r.bot_id
                        WHERE o.wid=$1 AND o.id=$2
                          AND o.status=$3
                          AND o.attempt=$4
                          AND o.scheduled_at=$5
                          AND o.retry_at IS NOT DISTINCT FROM $6
                          AND o.expires_at IS NOT DISTINCT FROM $7
                          AND coalesce(o.retry_at, o.scheduled_at)<=$8
                          AND (o.expires_at IS NULL OR o.expires_at>=$8)
                          AND r.deleted_at IS NULL
                          AND r.version=$9
                          AND r.enabled=$10
                          AND ($11::text='manual' OR r.next_due_at IS NOT DISTINCT FROM $12)
                          AND b.status='active'
                          AND b.owner_user_id='local-owner'
                          AND NOT EXISTS(SELECT FROM app.external_bots e WHERE e.wid=r.wid AND e.bot_id=r.bot_id)
                          AND NOT EXISTS(
                              SELECT FROM app.routine_occurrences busy
                              JOIN app.agent_routines plan ON plan.wid=busy.wid AND plan.id=busy.routine_id
                              WHERE busy.wid=o.wid AND busy.status='running' AND plan.bot_id=r.bot_id
                          )
                    )",
                )
                .bind(wid)
                .bind(id)
                .bind(old_status)
                .bind(old_attempt)
                .bind(scheduled_at)
                .bind(retry_at)
                .bind(expires_at)
                .bind(now)
                .bind(plan_version)
                .bind(plan_enabled)
                .bind(trigger_source)
                .bind(plan_due)
                .fetch_one(self.connection())
                .await
                .map_err(db_error)?;
                if !eligible {
                    return Ok(ReadyStep::Stale);
                }
                if trigger_source == "schedule"
                    && let Some(name) = o["daily_zone"].as_str()
                    && self
                        .date_consumed(zones.get(name)?, routine_id, scheduled_at, Some(id))
                        .await?
                {
                    let updated = sqlx::query(
                        "UPDATE app.routine_occurrences o
                         SET status='skipped', reason='当天已执行', retry_at=NULL, finished_at=$3
                         FROM app.agent_routines r
                         WHERE o.wid=$1 AND o.id=$2
                           AND o.status=$4
                           AND o.attempt=$5
                           AND o.scheduled_at=$6
                           AND o.retry_at IS NOT DISTINCT FROM $7
                           AND r.wid=o.wid AND r.id=o.routine_id
                           AND r.deleted_at IS NULL
                           AND r.version=$8
                           AND r.enabled=$9",
                    )
                    .bind(wid)
                    .bind(id)
                    .bind(now)
                    .bind(old_status)
                    .bind(old_attempt)
                    .bind(scheduled_at)
                    .bind(retry_at)
                    .bind(plan_version)
                    .bind(plan_enabled)
                    .execute(self.connection())
                    .await
                    .map_err(db_error)?;
                    return Ok(if updated.rows_affected() == 1 {
                        ReadyStep::Done
                    } else {
                        ReadyStep::Stale
                    });
                }
                match port.start(self, work).await? {
                    Admission::Busy => {
                        let updated = sqlx::query(
                            "UPDATE app.routine_occurrences o
                             SET retry_at=$3
                             FROM app.agent_routines r
                             WHERE o.wid=$1 AND o.id=$2
                               AND o.status=$4
                               AND o.attempt=$5
                               AND o.scheduled_at=$6
                               AND o.retry_at IS NOT DISTINCT FROM $7
                               AND r.wid=o.wid AND r.id=o.routine_id
                               AND r.deleted_at IS NULL
                               AND r.version=$8
                               AND r.enabled=$9",
                        )
                        .bind(wid)
                        .bind(id)
                        .bind(now + 5000)
                        .bind(old_status)
                        .bind(old_attempt)
                        .bind(scheduled_at)
                        .bind(retry_at)
                        .bind(plan_version)
                        .bind(plan_enabled)
                        .execute(self.connection())
                        .await
                        .map_err(db_error)?;
                        if updated.rows_affected() != 1 {
                            stale = true;
                            return Err(CoreError::Conflict);
                        }
                        return Ok(ReadyStep::Done);
                    }
                    Admission::Failed => return Err(CoreError::Invalid),
                    Admission::Started(task) => {
                        let updated = sqlx::query(
                            "UPDATE app.routine_occurrences o
                             SET status='running', task_id=$3, attempt=$4, retry_at=NULL, reason=NULL
                             FROM app.agent_routines r, app.bots b
                             WHERE o.wid=$1 AND o.id=$2
                               AND o.status=$5
                               AND o.attempt=$6
                               AND o.scheduled_at=$7
                               AND o.retry_at IS NOT DISTINCT FROM $8
                               AND o.expires_at IS NOT DISTINCT FROM $9
                               AND coalesce(o.retry_at, o.scheduled_at)<=$10
                               AND (o.expires_at IS NULL OR o.expires_at>=$10)
                               AND r.wid=o.wid AND r.id=o.routine_id
                               AND r.deleted_at IS NULL
                               AND r.version=$11
                               AND r.enabled=$12
                               AND ($13::text='manual' OR r.next_due_at IS NOT DISTINCT FROM $14)
                               AND b.wid=r.wid AND b.id=r.bot_id
                               AND b.status='active'
                               AND b.owner_user_id='local-owner'
                               AND NOT EXISTS(SELECT FROM app.external_bots e WHERE e.wid=r.wid AND e.bot_id=r.bot_id)
                               AND NOT EXISTS(
                                   SELECT FROM app.routine_occurrences busy
                                   JOIN app.agent_routines plan ON plan.wid=busy.wid AND plan.id=busy.routine_id
                                   WHERE busy.wid=o.wid AND busy.status='running' AND plan.bot_id=r.bot_id
                               )",
                        )
                        .bind(wid)
                        .bind(id)
                        .bind(&task)
                        .bind(attempt)
                        .bind(old_status)
                        .bind(old_attempt)
                        .bind(scheduled_at)
                        .bind(retry_at)
                        .bind(expires_at)
                        .bind(now)
                        .bind(plan_version)
                        .bind(plan_enabled)
                        .bind(trigger_source)
                        .bind(plan_due)
                        .execute(self.connection())
                        .await
                        .map_err(db_error)?;
                        if updated.rows_affected() != 1 {
                            stale = true;
                            return Err(CoreError::Conflict);
                        }
                        sqlx::query(
                            "INSERT INTO app.routine_occurrence_attempts
                             VALUES($1,$2,$3,$4,'running',NULL,$5,NULL)",
                        )
                        .bind(wid)
                        .bind(id)
                        .bind(attempt)
                        .bind(task)
                        .bind(now)
                        .execute(self.connection())
                        .await
                        .map_err(db_error)?;
                        self.notify_on_commit("routines.started");
                    }
                }
                Ok(ReadyStep::Done)
            }
            .await;
            let item = self.finish_workflow_item(result).await?;
            let position = json!([o["due"], o["legacy_seq"]]);
            if stale {
                more = true;
                page.advance(position, &WorkflowItem::Done(()));
                continue;
            }
            if item.failed() {
                if self.batch_full() {
                    break;
                }
                self.begin_item().await?;
                let failed = async {
                    let task: Option<Option<String>> = sqlx::query_scalar(
                        "UPDATE app.routine_occurrences o
                         SET status='failed', reason='无法派发任务', retry_at=NULL, finished_at=$3
                         FROM app.agent_routines r
                         WHERE o.wid=$1 AND o.id=$2
                           AND o.status=$4
                           AND o.attempt=$5
                           AND o.scheduled_at=$6
                           AND o.retry_at IS NOT DISTINCT FROM $7
                           AND r.wid=o.wid AND r.id=o.routine_id
                           AND r.deleted_at IS NULL
                           AND r.version=$8
                           AND r.enabled=$9
                         RETURNING o.task_id",
                    )
                    .bind(wid)
                    .bind(id)
                    .bind(now)
                    .bind(old_status)
                    .bind(old_attempt)
                    .bind(scheduled_at)
                    .bind(retry_at)
                    .bind(plan_version)
                    .bind(plan_enabled)
                    .fetch_optional(self.connection())
                    .await
                    .map_err(db_error)?;
                    if let Some(Some(task)) = task {
                        port.report(self, &task).await?;
                    }
                    Ok(())
                }
                .await;
                let reported = self.finish_workflow_item(failed).await?;
                page.advance(position, &reported);
                continue;
            }
            if matches!(item, WorkflowItem::Done(ReadyStep::Stale)) {
                more = true;
            }
            page.advance(position, &item);
        }
        more |= page.finish(self, full).await?;
        if more {
            return Ok(1);
        }
        let next:Option<i64>=sqlx::query_scalar("SELECT min(at_ms) FROM (
            SELECT next_due_at AS at_ms FROM app.agent_routines r JOIN app.bots b ON r.wid=b.wid AND b.id=r.bot_id
                WHERE r.wid=$1 AND enabled=1 AND r.deleted_at IS NULL AND b.status='active' AND NOT EXISTS(SELECT FROM app.external_bots e WHERE e.wid=r.wid AND e.bot_id=r.bot_id)
            UNION ALL SELECT retry_at FROM app.routine_occurrences WHERE wid=$1 AND status='retrying' AND retry_at>$2) q")
            .bind(wid).bind(now).fetch_one(self.connection()).await.map_err(db_error)?;
        // Only unfinished instances need the short recovery probe (late
        // completion, expiry or a blocked head). Plan edits wake DUE on commit.
        let active: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM app.routine_occurrences
            WHERE wid=$1 AND status IN ('pending','running','retrying'))",
        )
        .bind(wid)
        .fetch_one(self.connection())
        .await
        .map_err(db_error)?;
        let fallback = if active { 5_000 } else { 300_000 };
        Ok(next.map_or(fallback, |t| t.saturating_sub(now).clamp(1, fallback)) as u64)
    }
}
#[cfg(all(test, feature = "test-support"))]
#[path = "tests.rs"]
mod tests;
