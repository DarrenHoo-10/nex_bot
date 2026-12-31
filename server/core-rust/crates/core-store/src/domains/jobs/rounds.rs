use super::*;
impl PgWrite {
    pub(super) async fn job_sources(
        &mut self,
        port: &dyn Runtime<Self>,
        origin: &str,
        args: &Value,
        exclude: Option<&str>,
    ) -> Result<Sources> {
        let refs = refs(args)?;
        let device = optional(&args["deviceId"], 100)?;
        let mut sources = port.sources(self, origin, &refs, exclude, device).await?;
        for id in refs {
            if !sources.messages.iter().any(|m| m.id == id) {
                return Err(CoreError::Legacy {
                    status: 400,
                    message: format!("message:{id} 不存在、不是用户原话或已遗忘").into(),
                    code: None,
                });
            }
        }
        let mut ids = std::collections::HashSet::new();
        sources.messages.sort_by_key(|m| (!m.trigger, m.seq));
        sources.messages.retain(|m| ids.insert(m.id.clone()));
        if exclude.is_some() && sources.messages.iter().any(|m| !m.forwarded || m.trigger) {
            sources.messages.retain(|m| !m.forwarded || m.trigger)
        }
        if sources.messages.len() > 5 {
            sources.messages.remove(1);
        }
        sources.messages.sort_by_key(|m| m.seq);
        Ok(sources)
    }
    async fn job_generation(&mut self, task: Option<&str>) -> Result<i64> {
        let Some(task) = task else { return Ok(0) };
        sqlx::query_scalar("SELECT run_generation FROM app.tasks WHERE wid=$1 AND id=$2 FOR UPDATE")
            .bind(self.context().wid())
            .bind(task)
            .fetch_optional(self.connection())
            .await
            .map_err(db_error)?
            .ok_or(CoreError::StaleFence)
    }
    /// Internal only. Callers construct the input from trusted task facts, not a raw tool object.
    pub async fn start_job(&mut self, port: &dyn Runtime<Self>, input: &Value) -> Result<Value> {
        let now = self.job_now().await?;
        let wid = self.context().wid();
        let bot = text(&input["botId"], 100)?;
        let source = text(&input["sourceKey"], 200)?;
        if let Some(id) = sqlx::query_scalar::<_, String>(
            "SELECT id FROM app.agent_jobs WHERE wid=$1 AND source_key=$2 AND bot_id=$3",
        )
        .bind(wid)
        .bind(source)
        .bind(bot)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?
        {
            return Ok(json!({"jobId":id,"taskId":self.job(port,&id).await?.view["taskId"]}));
        }
        let name = title(&input["title"], 40)?;
        let origin = input["originTaskId"].as_str();
        let generation = self.job_generation(origin).await?;
        let todo = input["todoId"].as_str();
        let sources = if input.get("prompt").is_some() {
            Sources {
                hint: String::new(),
                messages: vec![],
            }
        } else {
            self.job_sources(port, origin.ok_or(CoreError::Forbidden)?, input, None)
                .await?
        };
        let (prompt, meta) = brief(input, &sources, &name)?;
        let id = Uuid::new_v4().to_string();
        let (conversation, task) = port
            .start(
                self,
                Start {
                    id: &id,
                    bot,
                    client: &format!("job:{id}:1"),
                    title: &name,
                    prompt: &prompt,
                    origin,
                    session: input["sessionId"].as_str(),
                    todo,
                },
            )
            .await?;
        let split = &input["split"];
        sqlx::query("INSERT INTO app.agent_jobs(wid,id,bot_id,conversation_id,origin_task_id,todo_id,title,brief_json,source_key,created_at,split_id,split_position)
            VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12)")
            .bind(wid).bind(&id).bind(bot).bind(conversation).bind(origin).bind(todo).bind(&name).bind(meta.to_string()).bind(source).bind(now)
            .bind(split["id"].as_str()).bind(split["position"].as_i64()).execute(self.connection()).await.map_err(db_error)?;
        if split.is_null() {
            port.publish(
                self,
                Message {
                    generation,
                    bot,
                    task: origin,
                    source: &format!("job-start:{id}"),
                    role: "system",
                    kind: "activity",
                    content: format!("已交给后台：{name}"),
                },
            )
            .await?;
        }
        self.notify_on_commit("jobs.started");
        Ok(json!({"jobId":id,"taskId":task}))
    }
    pub async fn start_todo_job(
        &mut self,
        port: &dyn Runtime<Self>,
        run: core_domain::domains::todos::Run<'_>,
    ) -> Result<String> {
        self.job_now().await?;
        let old:Option<String>=sqlx::query_scalar("SELECT id FROM app.agent_jobs WHERE wid=$1 AND todo_id=$2 AND bot_id=$3 AND stopped_at IS NULL ORDER BY created_at DESC,legacy_seq DESC,id DESC LIMIT 1")
            .bind(self.context().wid()).bind(run.todo_id).bind(run.bot_id).fetch_optional(self.connection()).await.map_err(db_error)?;
        let result = if let Some(id) = old {
            let feedback = !run.feedback.is_empty();
            self.job_input(port,&json!({"jobId":id,"text":if feedback{format!("修改要求：{}",run.feedback)}else{run.prompt},"clientId":run.client_key}),if feedback{"direct"}else{"system"},Some(run.session),true).await?
        } else {
            self.start_job(port,&json!({"botId":run.bot_id,"title":run.title,"prompt":run.prompt,"todoId":run.todo_id,"sourceKey":run.source_key,"sessionId":run.session})).await?
        };
        Ok(get(&result, "taskId")?.into())
    }
    pub async fn job_input(
        &mut self,
        port: &dyn Runtime<Self>,
        args: &Value,
        via: &str,
        session: Option<&str>,
        owns_todo: bool,
    ) -> Result<Value> {
        let now = self.job_now().await?;
        let id = text(&args["jobId"], 100)?;
        let job = self.job(port, id).await?;
        let row = &job.raw;
        if !row["stopped_at"].is_null() {
            return Err(invalid("后台任务已停止，不能再补充"));
        }
        let conversation = get(row, "conversation_id")?;
        let content = text(&args["text"], 30000)?;
        let client = text(&args["clientId"], 100)?;
        let input = Input {
            conversation,
            content,
            client,
            session,
            system: via == "system",
        };
        if let Some(task) = port.prior_input(self, &input).await? {
            return Ok(json!({"jobId":id,"taskId":task}));
        }
        if !args["taskId"].is_null()
            && (job.view["taskId"] != args["taskId"]
                || integer(&args["version"]) != job.view["version"].as_i64())
        {
            return Err(invalid(STALE));
        }
        let task = port.accept(self, input).await?;
        let wid = self.context().wid();
        // Publish the admission on the job row only after the task write.
        // A concurrent stop either observes our new revision or makes this
        // conditional write fail, rolling back the newly accepted input.
        if !self.advance_job_revision(row).await? {
            return Err(CoreError::Busy);
        }
        sqlx::query("DELETE FROM app.job_archive_state WHERE wid=$1 AND job_id=$2")
            .bind(wid)
            .bind(id)
            .execute(self.connection())
            .await
            .map_err(db_error)?;
        if !owns_todo && let Some(todo) = row["todo_id"].as_str() {
            let status:Option<String>=sqlx::query_scalar("SELECT status FROM app.todos WHERE wid=$1 AND id=$2 AND owner_user_id='local-owner' AND deleted_at IS NULL
              AND status IN ('todo','running') AND (task_id IS NULL OR task_id IN(SELECT id FROM app.tasks WHERE wid=$1 AND conversation_id=$3))
              AND (task_id IS DISTINCT FROM $4 OR status<>'running') FOR UPDATE")
                .bind(wid).bind(todo).bind(conversation).bind(&task).fetch_optional(self.connection()).await.map_err(db_error)?;
            if let Some(old) = status {
                sqlx::query("UPDATE app.todos SET task_id=$3,status='running',version=version+1,updated_at=$4 WHERE wid=$1 AND id=$2")
                    .bind(wid).bind(todo).bind(&task).bind(now).execute(self.connection()).await.map_err(db_error)?;
                if old == "todo" {
                    self.todo_event(todo, "继续执行", now).await?
                }
            }
        }
        if via == "direct" {
            let generation = self.job_generation(Some(&task)).await?;
            port.publish(
                self,
                Message {
                    generation,
                    bot: get(row, "bot_id")?,
                    task: Some(&task),
                    source: &format!("job-input:{id}:{client}"),
                    role: "user",
                    kind: "message",
                    content: content.to_string(),
                },
            )
            .await?;
        }
        self.notify_on_commit("jobs.started");
        Ok(json!({"jobId":id,"taskId":task}))
    }
    // Input, archive changes and split closure all invalidate decisions
    // based on the previous round snapshot, including an absent archive row.
    // This internal token is independent of the client-visible archive version.
    pub(super) async fn advance_job_revision(&mut self, row: &Value) -> Result<bool> {
        let changed = sqlx::query(
            "UPDATE app.agent_jobs SET admission_revision=admission_revision+1
             WHERE wid=$1 AND id=$2 AND stopped_at IS NULL AND admission_revision=$3",
        )
        .bind(self.context().wid())
        .bind(get(row, "id")?)
        .bind(num(row, "admission_revision")?)
        .execute(self.connection())
        .await
        .map_err(db_error)?;
        Ok(changed.rows_affected() == 1)
    }
    pub async fn stop_job(
        &mut self,
        port: &dyn Runtime<Self>,
        args: &Value,
        reason: &str,
    ) -> Result<Value> {
        let now = self.job_now().await?;
        let id = text(&args["jobId"], 100)?;
        let j = self.job(port, id).await?;
        if !args["taskId"].is_null()
            && (j.view["taskId"] != args["taskId"]
                || j.view["version"] != args["version"]
                || j.view["canStop"] != true)
        {
            return Err(invalid(STALE));
        }
        self.stop_job_round(port, &j, reason, now).await?;
        Ok(json!({"stopped":true}))
    }
    async fn stop_job_round(
        &mut self,
        port: &dyn Runtime<Self>,
        j: &Job,
        reason: &str,
        now: i64,
    ) -> Result<()> {
        if j.raw["stopped_at"].is_null() {
            // Make the real task transition first, in settlement order.
            // An admission that changed the current round must roll back
            // the whole stop including the tentative cancellation.
            let active = j.raw["task_id"]
                .as_str()
                .filter(|_| j.raw["round_end"].is_null());
            if let Some(task) = active {
                port.cancel(self, task, reason).await?;
            }
            if self.mark_job_stopped(&j.raw, now).await? {
                if let Some(task) = active {
                    port.release_leases(self, task).await?;
                }
                self.notify_on_commit(RECOVER);
            }
        }
        Ok(())
    }
    pub async fn stop_todo_job(
        &mut self,
        port: &dyn Runtime<Self>,
        task: &str,
        reason: &str,
    ) -> Result<bool> {
        self.job_now().await?;
        let job:Option<String>=sqlx::query_scalar("SELECT j.id FROM app.agent_jobs j JOIN app.tasks t ON t.wid=j.wid AND t.conversation_id=j.conversation_id WHERE j.wid=$1 AND t.id=$2 AND j.stopped_at IS NULL")
            .bind(self.context().wid()).bind(task).fetch_optional(self.connection()).await.map_err(db_error)?;
        if let Some(id) = job {
            self.stop_job(port, &json!({"jobId":id}), reason).await?;
            return Ok(true);
        }
        Ok(false)
    }
    pub async fn split_jobs(
        &mut self,
        port: &dyn Runtime<Self>,
        bot: &str,
        origin: &str,
        source: &str,
        args: &Value,
    ) -> Result<Value> {
        let now = self.job_now().await?;
        let wid = self.context().wid();
        let prior: Option<String> = sqlx::query_scalar(
            "SELECT id FROM app.job_splits WHERE wid=$1 AND source_key=$2 AND bot_id=$3",
        )
        .bind(wid)
        .bind(source)
        .bind(bot)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?;
        if let Some(id) = prior {
            return self.split_view(port, &id).await;
        }
        let name = title(&args["title"], 40)?;
        let parts = parts(args)?;
        let generation = self.job_generation(Some(origin)).await?;
        let id = Uuid::new_v4().to_string();
        let inserted=sqlx::query("INSERT INTO app.job_splits(wid,id,bot_id,conversation_id,origin_task_id,title,source_key,created_at)
            SELECT $1,$2,$3,conversation_id,$4,$5,$6,$7 FROM app.tasks WHERE wid=$1 AND id=$4 AND bot_id=$3 AND owner_user_id='local-owner'")
            .bind(wid).bind(&id).bind(bot).bind(origin).bind(&name).bind(source).bind(now).execute(self.connection()).await.map_err(db_error)?;
        if inserted.rows_affected() != 1 {
            return Err(CoreError::Forbidden);
        }
        let titles: Vec<_> = parts.iter().map(|(s, _)| s.as_str()).collect();
        for (index, (title, note)) in parts.iter().enumerate() {
            let others = titles
                .iter()
                .copied()
                .filter(|t| t != title)
                .collect::<Vec<_>>()
                .join("、");
            let mut input = json!({"botId":bot,"originTaskId":origin,"title":title,"sourceKey":format!("job-split:{id}:{index}"),
                "done":args["done"],"deviceId":args["deviceId"],"split":{"id":id,"note":note,"position":index,"others":others}});
            if let Some(refs) = args.get("sources") {
                input["sources"] = refs.clone()
            }
            self.start_job(port, &input).await?;
        }
        port.publish(
            self,
            Message {
                generation,
                bot,
                task: Some(origin),
                source: &format!("job-split:{id}"),
                role: "system",
                kind: "activity",
                content: format!(
                    "{name}：拆成 {} 份同时做（{}）",
                    titles.len(),
                    titles.join("、")
                ),
            },
        )
        .await?;
        self.split_view(port, &id).await
    }
}
impl<M: Send> PgTx<M> {
    pub async fn split_view(&mut self, port: &dyn Reader<Self>, id: &str) -> Result<Value> {
        let (title, stopped): (String, bool) = sqlx::query_as(
            "SELECT title,stopped_at IS NOT NULL FROM app.job_splits WHERE wid=$1 AND id=$2",
        )
        .bind(self.context().wid())
        .bind(id)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?
        .ok_or_else(|| invalid(MISSING))?;
        let parts = self
            .jobs(port, None, None, Some(id))
            .await?
            .into_iter()
            .map(|j| j.view)
            .collect::<Vec<_>>();
        Ok(json!({"id":id,"title":title,"stopped":stopped,"parts":parts}))
    }
}
impl PgWrite {
    pub async fn stop_split(&mut self, port: &dyn Runtime<Self>, id: &str) -> Result<Value> {
        let now = self.job_now().await?;
        let changed = sqlx::query(
            "UPDATE app.job_splits SET stopped_at=$3
             WHERE wid=$1 AND id=$2 AND merged_at IS NULL AND stopped_at IS NULL",
        )
        .bind(self.context().wid())
        .bind(id)
        .bind(now)
        .execute(self.connection())
        .await
        .map_err(db_error)?;
        if changed.rows_affected() == 0 {
            let exists: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT FROM app.job_splits WHERE wid=$1 AND id=$2)",
            )
            .bind(self.context().wid())
            .bind(id)
            .fetch_one(self.connection())
            .await
            .map_err(db_error)?;
            if !exists {
                return Err(invalid(MISSING));
            }
            return Ok(json!({"stopped":true}));
        }
        // Read after winning the split transition. Finished parts keep their
        // results, but even these must reject an in-flight pre-stop admission.
        for mut part in self.jobs(port, None, None, Some(id)).await? {
            for attempt in 0..2 {
                if !part.raw["stopped_at"].is_null() {
                    break;
                }
                if part.view["archivedAt"].is_null()
                    && matches!(
                        part.view["stage"].as_str(),
                        Some("running" | "queued" | "approval" | "question" | "blocked")
                    )
                {
                    self.stop_job_round(port, &part, "用户停止了后台任务", now)
                        .await?;
                    break;
                }
                if self.advance_job_revision(&part.raw).await? {
                    break;
                }
                // Only retry a lost conditional write, never a cancellation.
                if attempt == 1 {
                    return Err(CoreError::Busy);
                }
                part = self.job(port, get(&part.raw, "id")?).await?;
            }
        }
        Ok(json!({"stopped":true}))
    }
    pub async fn keep_job(
        &mut self,
        port: &dyn Runtime<Self>,
        args: &Value,
        creator: Option<&str>,
    ) -> Result<Value> {
        self.job_now().await?;
        let id = text(&args["jobId"], 100)?;
        let job = self.job(port, id).await?;
        if creator.is_some_and(|b| job.raw["bot_id"] != b) {
            return Err(invalid(MISSING));
        }
        if let Some(bot) = job.raw["kept_bot_id"].as_str()
            && let Some(name) = port.active_name(self, bot).await?
        {
            return Ok(json!({"botId":bot,"name":name,"alreadyKept":true}));
        }
        if !matches!(job.view["stage"].as_str(), Some("done" | "review")) {
            return Err(invalid("这一份还没做好，做好了再留下"));
        }
        let name = title(
            if args["name"].is_null() {
                &job.raw["title"]
            } else {
                &args["name"]
            },
            80,
        )?;
        let note = optional(&args["note"], 1000)?;
        let (bot, name) = port
            .recruit(
                self,
                &job.raw,
                &name,
                &args["appearance"],
                job.view["latestReport"]["summary"].as_str().unwrap_or(""),
            )
            .await?;
        let kept=sqlx::query("UPDATE app.agent_jobs SET kept_bot_id=$3,brief_json=(brief_json::jsonb||$4::jsonb)::text WHERE wid=$1 AND id=$2 AND kept_bot_id IS NOT DISTINCT FROM $5")
            .bind(self.context().wid()).bind(id).bind(&bot).bind(json!({"kept":note,"keptReport":job.view["latestReport"]["id"].as_str().unwrap_or("")}))
            .bind(job.raw["kept_bot_id"].as_str()).execute(self.connection()).await.map_err(db_error)?;
        if kept.rows_affected() != 1 {
            return Err(CoreError::Conflict);
        }
        Ok(json!({"botId":bot,"name":name}))
    }
}
