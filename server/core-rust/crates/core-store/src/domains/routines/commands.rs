use super::*;
impl PgWrite {
    async fn close_pending(
        &mut self,
        id: &str,
        reason: &str,
        now: i64,
        manual: bool,
    ) -> Result<()> {
        sqlx::query("UPDATE app.routine_occurrences SET status='cancelled',reason=$3,retry_at=NULL,finished_at=$4
            WHERE wid=$1 AND routine_id=$2 AND status IN ('pending','retrying') AND ($5 OR trigger_source='schedule')")
            .bind(self.context().wid()).bind(id).bind(reason).bind(now).bind(manual).execute(self.connection()).await.map_err(db_error)?;
        Ok(())
    }
    pub async fn configure_routine(
        &mut self,
        port: &dyn Runtime<Self>,
        data: &Value,
        default_zone: &str,
    ) -> Result<Value> {
        let now = self.routines_lock().await?;
        let bot = text(&data["botId"], 100)?;
        let name = text(&data["name"], 100)?;
        let prompt = text(&data["prompt"], 16000)?;
        if sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT FROM app.external_bots WHERE wid=$1 AND bot_id=$2)",
        )
        .bind(self.context().wid())
        .bind(bot)
        .fetch_one(self.connection())
        .await
        .map_err(db_error)?
        {
            return Err(invalid("外部助手不支持例行任务"));
        }
        port.ensure(self, bot).await?;
        let id = if data["id"].is_string() {
            text(&data["id"], 100)?.to_owned()
        } else {
            Uuid::new_v4().to_string()
        };
        let old = self.plan(&id).await?.unwrap_or(Value::Null);
        if !old.is_null() {
            if old["bot_id"] != bot || integer(&data["version"]) != old["version"].as_i64() {
                return Err(invalid(MODIFIED));
            }
            if !old["deleted_at"].is_null() {
                return Err(invalid("例行任务已删除"));
            }
        }
        let kind = text(&data["scheduleKind"], 20)?;
        let zone = if data["timeZone"].is_null() {
            old["time_zone"].as_str().unwrap_or(default_zone)
        } else {
            text(&data["timeZone"], 100)?
        };
        let task = if data["taskKind"].is_null() {
            old["task_kind"].as_str().unwrap_or(match kind {
                "once" => "reminder",
                "interval" => "monitor",
                _ => "report",
            })
        } else {
            text(&data["taskKind"], 20)?
        };
        if !matches!(task, "reminder" | "monitor" | "report" | "action") {
            return Err(invalid("任务类型无效"));
        }
        let calendar = Zone::parse(zone)?;
        let mut interval = None;
        let mut local = None;
        let mut run_at = None;
        let initial = match kind {
            "interval" => {
                let v = &data["intervalMinutes"];
                let ms = v
                    .as_f64()
                    .or_else(|| v.as_str()?.trim().parse().ok())
                    .unwrap_or(0.)
                    * 60000.;
                if ms.fract() != 0. || !(300000.0..=31536000000.0).contains(&ms) {
                    return Err(invalid("间隔须为 5 分钟至 365 天"));
                }
                interval = Some(ms as i64);
                Some(now + ms as i64)
            }
            "once" => {
                run_at = if data["runAt"].is_null() {
                    old["run_at"]
                        .as_i64()
                        .or_else(|| old["next_due_at"].as_i64())
                } else {
                    integer(&data["runAt"])
                };
                run_at
            }
            "daily" => {
                let time = text(&data["localTime"], 5)?;
                local = Some(time);
                Some(calendar.next(time, now)?)
            }
            _ => return Err(invalid("不支持的执行计划")),
        };
        let changed = old.is_null()
            || old["schedule_kind"] != kind
            || old["time_zone"] != zone
            || old["local_time"].as_str() != local
            || old["interval_ms"].as_i64() != interval
            || (kind == "once" && old["run_at"].as_i64() != run_at);
        if kind == "once" && changed && initial.is_none_or(|t| t <= now) {
            return Err(invalid("执行时间须在未来"));
        }
        let due = if changed {
            initial
        } else {
            old["next_due_at"].as_i64()
        };
        let wrote=sqlx::query("INSERT INTO app.agent_routines AS r(wid,id,bot_id,name,prompt,schedule_kind,interval_ms,local_time,time_zone,enabled,next_due_at,version,created_at,task_kind,run_at)
            VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$15,$10,1,$11,$12,$13)
            ON CONFLICT(wid,id) DO UPDATE SET name=$4,prompt=$5,schedule_kind=$6,interval_ms=$7,local_time=$8,time_zone=$9,next_due_at=$10,task_kind=$12,run_at=$13,version=r.version+1
            WHERE r.bot_id=$3 AND r.version=$14 AND r.deleted_at IS NULL")
            .bind(self.context().wid()).bind(&id).bind(bot).bind(name).bind(prompt).bind(kind).bind(interval).bind(local).bind(zone).bind(due)
            .bind(now).bind(task).bind(run_at).bind(old["version"].as_i64()).bind(old["enabled"].as_i64().unwrap_or(1)).execute(self.connection()).await.map_err(db_error)?;
        if wrote.rows_affected() != 1 {
            return Err(invalid(MODIFIED));
        }
        if changed && !old.is_null() {
            self.close_pending(&id, "计划时间已修改", now, false)
                .await?
        }
        port.audit(
            self,
            "routine.configure",
            &id,
            json!({"botId":bot,"scheduleKind":kind}),
        )
        .await?;
        self.notify_on_commit(DUE);
        Ok(json!({"id":id}))
    }
    pub async fn change_routine(
        &mut self,
        port: &dyn Runtime<Self>,
        action: &str,
        data: &Value,
        zone: &str,
    ) -> Result<Value> {
        if action == "save" {
            return self.configure_routine(port, data, zone).await;
        }
        if action == "toggle" && !data["enabled"].is_boolean() {
            return Err(invalid("启用状态无效"));
        }
        let id = text(&data["id"], 100)?;
        let now = self.routines_lock().await?;
        let row = self.plan(id).await?.ok_or_else(|| {
            invalid(if action == "run" {
                "例行任务不存在"
            } else {
                MODIFIED
            })
        })?;
        if action != "run" && integer(&data["version"]) != row["version"].as_i64() {
            return Err(invalid(MODIFIED));
        }
        if !row["deleted_at"].is_null() {
            return Err(invalid("例行任务已删除"));
        }
        let wid = self.context().wid();
        match action {
            "run" => {
                let client = text(&data["clientId"], 100)?;
                let bot = s(&row, "bot_id")?;
                port.ensure(self, bot).await?;
                let active:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM app.bots WHERE wid=$1 AND id=$2 AND status='active' AND NOT EXISTS(SELECT FROM app.external_bots WHERE wid=$1 AND bot_id=$2))")
                    .bind(wid).bind(bot).fetch_one(self.connection()).await.map_err(db_error)?;
                if !active {
                    return Err(invalid("助手已归档"));
                }
                let rid = format!("manual:{id}:{client}");
                let due:i64=sqlx::query_scalar("SELECT min(t) FROM generate_series($3::bigint,$3::bigint+10000) t WHERE NOT EXISTS(SELECT FROM app.routine_occurrences WHERE wid=$1 AND routine_id=$2 AND scheduled_at=t)")
                    .bind(wid).bind(id).bind(now).fetch_one(self.connection()).await.map_err(db_error)?;
                self.enqueue_occurrence(&row, due, now, Some(&rid)).await?;
            }
            "delete" => {
                sqlx::query("UPDATE app.agent_routines SET enabled=0,version=version+1,deleted_at=$3 WHERE wid=$1 AND id=$2")
                    .bind(wid).bind(id).bind(now).execute(self.connection()).await.map_err(db_error)?;
                self.close_pending(id, "计划已删除", now, true).await?;
                port.audit(self, "routine.delete", id, json!({"botId":row["bot_id"]}))
                    .await?
            }
            "toggle" => {
                let enabled = data["enabled"] == true;
                let mut due = row["next_due_at"].as_i64();
                if enabled && due.is_none_or(|t| t <= now) {
                    due = Some(match s(&row, "schedule_kind")? {
                        "once" => return Err(invalid("一次性任务已到期，请重新设置执行时间")),
                        "daily" => next_daily(s(&row, "local_time")?, s(&row, "time_zone")?, now)?,
                        _ => now + n(&row, "interval_ms")?,
                    })
                }
                sqlx::query("UPDATE app.agent_routines SET enabled=$3,next_due_at=$4,version=version+1 WHERE wid=$1 AND id=$2")
                    .bind(wid).bind(id).bind(i64::from(enabled)).bind(due).execute(self.connection()).await.map_err(db_error)?;
                if !enabled {
                    self.close_pending(id, "计划已暂停", now, false).await?
                }
                port.audit(self, "routine.toggle", id, json!({"enabled":enabled}))
                    .await?
            }
            _ => return Err(invalid("未知的例行任务能力")),
        }
        self.notify_on_commit(DUE);
        Ok(json!({"ok":true}))
    }
    pub async fn routine_tool(
        &mut self,
        port: &dyn Runtime<Self>,
        call: &Value,
        args: &Value,
        zone: &str,
    ) -> Result<Value> {
        if call["tool_name"] == "routine.list" {
            return self.routine_list_tool(call).await;
        }
        let now = self.routines_lock().await?;
        let wid = self.context().wid();
        let key = s(call, "id")?;
        let hash = s(call, "argument_hash")?;
        let action = s(call, "tool_name")?
            .strip_prefix("routine.")
            .ok_or(CoreError::Invalid)?;
        let old:Option<(String,Value)>=sqlx::query_as("SELECT argument_hash,result_json::jsonb FROM app.routine_tool_receipts WHERE wid=$1 AND call_id=$2")
            .bind(wid).bind(key).fetch_optional(self.connection()).await.map_err(db_error)?;
        if let Some((digest, v)) = old {
            if digest != hash {
                return Err(invalid("例行任务调用身份冲突"));
            }
            if let Some(id) = v["routine"]["id"].as_str()
                && self
                    .plan(id)
                    .await?
                    .is_some_and(|r| !r["deleted_at"].is_null())
            {
                return Err(invalid("例行任务已删除"));
            }
            return Ok(v);
        }
        let result = {
            let mut input = args.clone();
            let id = if action == "save" && args["routineId"].is_null() {
                format!("tool:{key}")
            } else {
                text(&args["routineId"], 100)?.to_owned()
            };
            let old = self.plan(&id).await?;
            if action != "save" && old.is_none() {
                return Err(invalid("例行任务不存在"));
            }
            input["id"] = json!(id);
            input["version"] = args["expectedVersion"].clone();
            input["clientId"] = json!(key);
            if action == "save" {
                if let Some(delay) = args.get("delaySeconds") {
                    let seconds = integer(delay)
                        .filter(|s| {
                            delay.is_number()
                                && (1..=31536000).contains(s)
                                && args.get("runAt").is_none()
                        })
                        .ok_or_else(|| {
                            invalid("延迟须为 1 秒至 365 天，并且不能同时指定绝对时间")
                        })?;
                    input["runAt"] = json!(now + seconds * 1000);
                }
                if args["botId"].as_str().is_none_or(|b| b.trim().is_empty()) {
                    input["botId"] =
                        old.map_or_else(|| call["bot_id"].clone(), |o| o["bot_id"].clone())
                }
            } else if action == "delete"
                && (!input["version"].is_number() || integer(&input["version"]).is_none())
            {
                return Err(invalid("请提供定时任务的当前版本"));
            }
            self.change_routine(port, action, &input, zone).await?;
            match action {
                "save" => {
                    sqlx::query(
                        "INSERT INTO app.routine_origins VALUES($1,$2,$3) ON CONFLICT DO NOTHING",
                    )
                    .bind(wid)
                    .bind(&id)
                    .bind(s(call, "task_id")?)
                    .execute(self.connection())
                    .await
                    .map_err(db_error)?;
                    json!({"routine":self.plan(&id).await?,"scheduled":true})
                }
                "delete" => json!({"routineId":id,"deleted":true}),
                _ => json!({"routine":self.plan(&id).await?}),
            }
        };
        sqlx::query("INSERT INTO app.routine_tool_receipts VALUES($1,$2,$3,$4,$5)")
            .bind(wid)
            .bind(key)
            .bind(hash)
            .bind(result.to_string())
            .bind(now)
            .execute(self.connection())
            .await
            .map_err(db_error)?;
        Ok(result)
    }
}

impl PgWrite {
    pub(in crate::domains) const REDACT_ROUTINES: &'static str = r#"WITH origins AS MATERIALIZED (
            SELECT routine_id, regexp_replace(routine_id,'^tool:','') AS call_id
            FROM app.routine_origins WHERE wid=$1 AND task_id=ANY($2)
          )
          UPDATE app.routine_tool_receipts SET result_json='{"forgotten":true}'
          WHERE wid=$1 AND result_json<>'{"forgotten":true}' AND call_id IN (
            SELECT id FROM app.tool_calls WHERE wid=$1 AND task_id=ANY($2)
            UNION ALL
            SELECT c.id FROM origins o CROSS JOIN LATERAL (
                SELECT id FROM app.tool_calls WHERE wid=$1 AND target_id=o.routine_id
                    AND tool_name IN ('routine.save','routine.toggle','routine.run') OFFSET 0
            ) c
            UNION ALL
            SELECT c.id FROM origins o CROSS JOIN LATERAL (
                SELECT id FROM app.tool_calls WHERE wid=$1 AND id=o.call_id AND tool_name='routine.save' LIMIT 1
            ) c
          )"#;
    /// D27 calls within the same locked transaction as the forget plan.
    pub async fn redact_routine_receipts(&mut self, task_ids: &[String]) -> Result<()> {
        trusted(self.context())?;
        if task_ids.is_empty() {
            return Ok(());
        }
        self.lock_workflow().await?;
        sqlx::query(Self::REDACT_ROUTINES)
            .bind(self.context().wid())
            .bind(task_ids)
            .execute(self.connection())
            .await
            .map_err(db_error)?;
        Ok(())
    }
}

impl<M: Send> PgTx<M> {
    pub async fn routine_list_tool(&mut self, call: &Value) -> Result<Value> {
        trusted(self.context())?;
        if call["tool_name"] != "routine.list" {
            return Err(CoreError::Forbidden);
        }
        let previous: Option<String> = sqlx::query_scalar(
            "SELECT argument_hash FROM app.routine_tool_receipts WHERE wid=$1 AND call_id=$2",
        )
        .bind(self.context().wid())
        .bind(s(call, "id")?)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?;
        if previous.is_some_and(|old| call["argument_hash"] != old) {
            return Err(invalid("例行任务调用身份冲突"));
        }
        Ok(json!({"routines":self.routines().await?}))
    }
}

impl PgWrite {
    pub(crate) async fn archive_routines(&mut self, bot: &str, now: i64) -> Result<()> {
        let ids:Vec<String>=sqlx::query_scalar("UPDATE app.agent_routines SET enabled=0,version=version+1 WHERE wid=$1 AND bot_id=$2 RETURNING id").bind(self.context().wid()).bind(bot).fetch_all(self.connection()).await.map_err(db_error)?;
        for id in ids {
            self.close_pending(&id, "助手已归档", now, true).await?
        }
        Ok(())
    }
}
