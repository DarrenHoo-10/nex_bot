use super::*;

fn version(row: &Value) -> Result<i64> {
    row["version"].as_i64().ok_or(CoreError::Internal)
}

fn one_change(change: sqlx::postgres::PgQueryResult) -> Result<()> {
    if change.rows_affected() != 1 {
        return Err(conflict("待办已在其他设备更新，请刷新后重试"));
    }
    Ok(())
}

impl<M: Send> PgTx<M> {
    pub(super) async fn todo_view(&mut self, id: &str, today: &str) -> Result<Value> {
        self.todo_views(today, Some(id))
            .await?
            .pop()
            .ok_or_else(|| invalid(MISSING))
    }
    pub async fn todo_summary(&mut self, today: &str) -> Result<Value> {
        owner(self.context())?;
        let wid = self.context().wid();
        let (versions,overdue,due,review,last,pref):(i64,i64,i64,i64,i64,Option<String>)=sqlx::query_as(
            "SELECT coalesce(sum(version),0)::bigint,
              count(*) FILTER (WHERE deleted_at IS NULL AND status IN ('todo','running') AND NOT undated AND due_date<>'' AND due_date<$3),
              count(*) FILTER (WHERE deleted_at IS NULL AND status IN ('todo','running') AND NOT undated AND due_date IN ('',$3)),
              count(*) FILTER (WHERE deleted_at IS NULL AND status='review'),
              (SELECT coalesce(max(e.id),0) FROM app.todo_events e JOIN app.todos t ON e.wid=t.wid AND e.todo_id=t.id
                WHERE e.wid=$1 AND t.owner_user_id=$2),
              (SELECT value_json FROM app.user_preferences WHERE wid=$1 AND key='todo.dailyPanel')
            FROM app.todos WHERE wid=$1 AND owner_user_id=$2")
            .bind(wid).bind(OWNER).bind(today).fetch_one(self.connection()).await.map_err(db_error)?;
        let tasks:Vec<Value>=sqlx::query_scalar("SELECT jsonb_build_array(k.id,k.status,k.version,coalesce(length(k.result_summary),-1),(f.task_id IS NOT NULL)::int)
            FROM app.tasks k LEFT JOIN app.memory_forgotten_tasks f ON f.wid=k.wid AND f.task_id=k.id
            WHERE k.wid=$1 AND k.id IN(SELECT task_id FROM app.todos WHERE wid=$1 AND owner_user_id=$2 AND deleted_at IS NULL AND task_id IS NOT NULL)
            ORDER BY k.id COLLATE \"C\"")
            .bind(wid).bind(OWNER).fetch_all(self.connection()).await.map_err(db_error)?;
        let pref: Value = serde_json::from_str(pref.as_deref().unwrap_or("{}"))
            .map_err(|_| CoreError::Internal)?;
        let rev = revision(&json!([versions, last, tasks]));
        let total = overdue + due + review;
        let enabled = pref["enabled"] != false;
        Ok(
            json!({"date":today,"rev":rev,"overdue":overdue,"dueToday":due,"review":review,"total":total,
            "attention":overdue+review>0,"dailyPanelEnabled":enabled,"dailyPanel":enabled&&total>0&&pref["shownOn"]!=today}),
        )
    }
}

impl PgWrite {
    async fn todo_now(&mut self) -> Result<i64> {
        sqlx::query_scalar("SELECT floor(extract(epoch FROM clock_timestamp())*1000)::bigint")
            .fetch_one(self.connection())
            .await
            .map_err(db_error)
    }
    pub async fn daily_panel(&mut self, action: &Value, today: &str) -> Result<Value> {
        owner(self.context())?;
        let patch = match action.as_str() {
            Some("shown") => json!({"shownOn":today}),
            Some("enable" | "disable") => json!({"enabled":action=="enable"}),
            _ => return Err(invalid("未知的每日面板操作")),
        };
        let now = self.todo_now().await?;
        sqlx::query("INSERT INTO app.user_preferences AS p(wid,key,value_json,updated_at)
            VALUES($1,'todo.dailyPanel',('{\"enabled\":true,\"shownOn\":\"\"}'::jsonb||$2::jsonb)::text,$3)
            ON CONFLICT(wid,key) DO UPDATE SET value_json=(p.value_json::jsonb||$2)::text,
            version=p.version+1,updated_at=$3 WHERE p.value_json::jsonb IS DISTINCT FROM (p.value_json::jsonb||$2)")
            .bind(self.context().wid()).bind(patch).bind(now).execute(self.connection()).await.map_err(db_error)?;
        Ok(json!({"ok":true}))
    }
    pub(in crate::domains) async fn todo_event(
        &mut self,
        id: &str,
        label: &str,
        at: i64,
    ) -> Result<()> {
        sqlx::query(
            "INSERT INTO app.todo_events(wid,todo_id,label,created_at) VALUES($1,$2,$3,$4)",
        )
        .bind(self.context().wid())
        .bind(id)
        .bind(label)
        .bind(at)
        .execute(self.connection())
        .await
        .map_err(db_error)?;
        self.notify_on_commit("todos");
        Ok(())
    }
    pub async fn todo_notice(
        &mut self,
        port: &dyn Hooks<PgWrite>,
        title: &str,
        description: &str,
    ) -> Result<String> {
        let id = Uuid::new_v4().to_string();
        let now = self.todo_now().await?;
        sqlx::query("INSERT INTO app.todos(wid,id,workspace_id,owner_user_id,title,description,undated,priority,status,created_at,updated_at)
            VALUES($1,$2,'personal',$3,$4,$5,true,'高','todo',$6,$6)")
            .bind(self.context().wid()).bind(&id).bind(OWNER).bind(text(&json!(title),120)?)
            .bind(optional(&json!(description),4000)?).bind(now).execute(self.connection()).await.map_err(db_error)?;
        self.todo_event(&id, "NexBot 提醒", now).await?;
        port.audit(self, &id, "todo.notice").await?;
        Ok(id)
    }
    async fn todo_row(&mut self, id: &str) -> Result<Option<Value>> {
        sqlx::query_scalar("SELECT to_jsonb(t)-'wid' FROM app.todos t WHERE wid=$1 AND id=$2")
            .bind(self.context().wid())
            .bind(id)
            .fetch_optional(self.connection())
            .await
            .map_err(db_error)
    }
    fn checked(row: &Value, version: &Value) -> Result<()> {
        if row["owner_user_id"] != OWNER || !row["deleted_at"].is_null() {
            return Err(invalid(MISSING));
        }
        if version.as_f64() != row["version"].as_f64() {
            return Err(conflict("待办已在其他设备更新，请刷新后重试"));
        }
        Ok(())
    }
    pub async fn save_todo(
        &mut self,
        port: &dyn Hooks<PgWrite>,
        data: &Value,
        today: &str,
    ) -> Result<Value> {
        owner(self.context())?;
        self.save_for(port, data, None, today).await
    }
    pub(in crate::domains) async fn save_for(
        &mut self,
        port: &dyn Hooks<PgWrite>,
        data: &Value,
        actor: Option<&str>,
        today: &str,
    ) -> Result<Value> {
        let save = Save::parse(data)?;
        let id = save.id;
        let now = self.todo_now().await?;
        let wid = self.context().wid();
        if let Some(bot) = save.bot {
            let status: Option<String> = sqlx::query_scalar(
                "SELECT status FROM app.bots WHERE wid=$1 AND id=$2 AND owner_user_id=$3 FOR SHARE",
            )
            .bind(wid)
            .bind(bot)
            .bind(OWNER)
            .fetch_optional(self.connection())
            .await
            .map_err(db_error)?;
            if status.as_deref() != Some("active") {
                return Err(invalid("请选择可用的助手"));
            }
        }
        let steps = steps(&data["steps"])?;
        let prior = self.todo_row(id).await?;
        if let Some(old) = &prior {
            Self::checked(old, &data["version"])?;
            if old["status"] == "running" && old["task_id"].is_string() {
                return Err(conflict("请先停止执行，再编辑待办"));
            }
        } else if data["version"].as_f64() != Some(0.) {
            return Err(conflict("待办已变化，请刷新"));
        }
        if let Some(ids) = &save.attachments {
            let old: Vec<String> = sqlx::query_scalar(
                "SELECT attachment_id FROM app.todo_attachments WHERE wid=$1 AND todo_id=$2",
            )
            .bind(wid)
            .bind(id)
            .fetch_all(self.connection())
            .await
            .map_err(db_error)?;
            for file in ids {
                if !old.contains(file) {
                    port.authorize(self, file, actor).await?
                }
            }
        }
        let (due, undated) = save.due(
            prior
                .as_ref()
                .map(|r| (r["due_date"].as_str().unwrap_or(""), r["undated"] == true)),
            today,
        );
        // A missing row and an existing row are different preconditions.
        // A concurrent create must never turn into an unconditional edit.
        let changed = if let Some(old) = &prior {
            let owner_changed = old["bot_id"].as_str() != save.bot;
            let previous = old["status"].as_str().ok_or(CoreError::Internal)?;
            let status = if owner_changed && matches!(previous, "review" | "running") {
                "todo"
            } else {
                previous
            };
            let task = if owner_changed {
                None
            } else {
                old["task_id"].as_str()
            };
            sqlx::query("UPDATE app.todos SET title=$4,description=$5,bot_id=$6,due_date=$7,undated=$8,
                    priority=$9,steps_json=$10,updated_at=$11,task_id=$12,status=$13,version=version+1
                    WHERE wid=$1 AND id=$2 AND owner_user_id=$3 AND deleted_at IS NULL AND version=$14")
                .bind(wid).bind(id).bind(OWNER).bind(save.title).bind(save.description).bind(save.bot)
                .bind(&due).bind(undated).bind(save.priority).bind(&steps).bind(now).bind(task).bind(status)
                .bind(version(old)?).execute(self.connection()).await.map_err(db_error)?
        } else {
            sqlx::query("INSERT INTO app.todos(wid,id,workspace_id,owner_user_id,title,description,bot_id,due_date,undated,priority,status,steps_json,created_at,updated_at)
                VALUES($1,$2,'personal',$3,$4,$5,$6,$7,$8,$9,'todo',$10,$11,$11)
                ON CONFLICT(wid,id) DO NOTHING")
                .bind(wid).bind(id).bind(OWNER).bind(save.title).bind(save.description).bind(save.bot)
                .bind(&due).bind(undated).bind(save.priority).bind(&steps).bind(now)
                .execute(self.connection()).await.map_err(db_error)?
        };
        one_change(changed)?;
        self.todo_event(
            id,
            if prior.is_some() {
                "你更新了待办"
            } else {
                "你添加了待办"
            },
            now,
        )
        .await?;
        if let Some(ids) = &save.attachments {
            sqlx::query("DELETE FROM app.todo_attachments WHERE wid=$1 AND todo_id=$2")
                .bind(wid)
                .bind(id)
                .execute(self.connection())
                .await
                .map_err(db_error)?;
            if !ids.is_empty() {
                sqlx::query("INSERT INTO app.todo_attachments(wid,todo_id,attachment_id,sort_order,created_at)
                    SELECT $1,$2,file,n-1,$4 FROM unnest($3::text[]) WITH ORDINALITY AS input(file,n)")
                    .bind(wid).bind(id).bind(ids).bind(now).execute(self.connection()).await.map_err(db_error)?;
                port.propagate(self, id, None, ids).await?
            }
        }
        port.audit(self, id, "todo.save").await?;
        self.todo_view(id, today).await
    }
    pub async fn act_todo(
        &mut self,
        port: &dyn Hooks<PgWrite>,
        data: &Value,
        today: &str,
    ) -> Result<Value> {
        owner(self.context())?;
        let session = self
            .context()
            .session()
            .ok_or(CoreError::Unauthorized)?
            .id
            .clone();
        self.act_for(port, data, today, &session).await
    }
    async fn replay_todo_run(
        &mut self,
        client: &str,
        id: &str,
        hash: &str,
        today: &str,
    ) -> Result<Option<Value>> {
        let receipt: Option<(String, String)> = sqlx::query_as(
            "SELECT todo_id,request_hash FROM app.todo_runs WHERE wid=$1 AND client_id=$2",
        )
        .bind(self.context().wid())
        .bind(client)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?;
        let Some((old, digest)) = receipt else {
            return Ok(None);
        };
        if old != id || hash != digest {
            return Err(conflict("执行请求已变化"));
        }
        Ok(Some(self.todo_view(id, today).await?))
    }
    pub(in crate::domains) async fn act_for(
        &mut self,
        port: &dyn Hooks<PgWrite>,
        data: &Value,
        today: &str,
        session: &str,
    ) -> Result<Value> {
        let id = text(&data["id"], 100)?;
        let action = text(&data["action"], 20)?;
        let wid = self.context().wid();
        let now = self.todo_now().await?;
        if action == "start" {
            let client = text(&data["clientId"], 100)?;
            let hash = request_hash(data);
            if let Some(view) = self.replay_todo_run(client, id, &hash, today).await? {
                return Ok(view);
            }
            for attempt in 0..3 {
                self.begin_item().await?;
                let started = async {
                    let row = self.todo_row(id).await?.ok_or_else(|| invalid(MISSING))?;
                    Self::checked(&row, &data["version"])?;
                    let status = row["status"].as_str().ok_or(CoreError::Internal)?;
                    let bot = row["bot_id"]
                        .as_str()
                        .filter(|_| matches!(status, "todo" | "review"))
                        .ok_or_else(|| conflict("请选择助手，并确认待办尚未完成"))?;
                    let feedback = optional(&data["feedback"], 2000)?;
                    let item = self.todo_view(id, today).await?;
                    let hint = port
                        .channel(self, id)
                        .await?
                        .map(|(_, hint)| hint)
                        .unwrap_or_default();
                    let run = Run {
                        todo_id: id,
                        bot_id: bot,
                        session,
                        title: row["title"].as_str().ok_or(CoreError::Internal)?,
                        prompt: prompt(
                            &item,
                            row["due_date"].as_str().unwrap_or(""),
                            &hint,
                            feedback,
                        )?,
                        feedback,
                        source_key: format!("todo-job:{client}"),
                        client_key: format!("todo:{client}"),
                    };
                    // The task and receipt are created by this same transaction.
                    // A failed CAS or duplicate clientId rolls both back before
                    // rechecking the durable receipt.
                    let task = port.start(self, run).await?;
                    one_change(
                        sqlx::query(
                            "UPDATE app.todos SET status='running',task_id=$3,version=version+1,updated_at=$4
                             WHERE wid=$1 AND id=$2 AND version=$5 AND deleted_at IS NULL AND owner_user_id=$6
                               AND status IN ('todo','review') AND bot_id=$7",
                        )
                        .bind(wid)
                        .bind(id)
                        .bind(&task)
                        .bind(now)
                        .bind(version(&row)?)
                        .bind(OWNER)
                        .bind(bot)
                        .execute(self.connection())
                        .await
                        .map_err(db_error)?,
                    )?;
                    sqlx::query("INSERT INTO app.todo_runs VALUES($1,$2,$3,$4,$5)")
                        .bind(wid)
                        .bind(client)
                        .bind(id)
                        .bind(&hash)
                        .bind(task)
                        .execute(self.connection())
                        .await
                        .map_err(db_error)?;
                    self.todo_event(
                        id,
                        if feedback.is_empty() {
                            "已交给 AI 执行"
                        } else {
                            "已提交修改要求"
                        },
                        now,
                    )
                    .await?;
                    port.audit(self, id, "todo.start").await?;
                    self.todo_view(id, today).await
                }
                .await;
                match self.end_item(started).await? {
                    Ok(view) => return Ok(view),
                    Err(err) => {
                        if let Some(view) = self.replay_todo_run(client, id, &hash, today).await? {
                            return Ok(view);
                        }
                        if err == CoreError::Busy && attempt < 2 {
                            continue;
                        }
                        return Err(err);
                    }
                }
            }
            return Err(CoreError::Busy);
        }
        let row = self.todo_row(id).await?.ok_or_else(|| invalid(MISSING))?;
        Self::checked(&row, &data["version"])?;
        let status = row["status"].as_str().ok_or(CoreError::Internal)?;
        let bot = row["bot_id"].as_str();
        let task = row["task_id"].as_str();
        let next = match action {
            "begin" if status != "todo" || bot.is_some() => {
                return Err(conflict("只能开始自己的未开始待办"));
            }
            "begin" => Some(("running", "你开始处理待办")),
            "stop" if status != "running" => {
                return Err(conflict("这条待办没有正在执行的任务"));
            }
            "stop" => {
                if let Some(task) = task {
                    port.stop(self, task, "用户停止了待办执行").await?;
                    None
                } else {
                    Some(("todo", "你暂停了待办"))
                }
            }
            _ if status == "running" && task.is_some() => return Err(conflict("请先停止执行")),
            "delete" => {
                one_change(sqlx::query("UPDATE app.todos SET deleted_at=$3,version=version+1
                    WHERE wid=$1 AND id=$2 AND version=$4 AND owner_user_id=$5 AND deleted_at IS NULL")
                    .bind(wid).bind(id).bind(now).bind(version(&row)?).bind(OWNER)
                    .execute(self.connection()).await.map_err(db_error)?)?;
                None
            }
            "complete" => Some(("done", "你确认完成了待办")),
            "reopen" if status != "done" => return Err(conflict("待办尚未完成")),
            "reopen" => Some(("todo", "你重新打开了待办")),
            _ => return Err(invalid("未知的待办操作")),
        };
        if let Some((status, label)) = next {
            let task = if status == "running" { None } else { task };
            one_change(
                sqlx::query(
                    "UPDATE app.todos SET status=$3,updated_at=$4,task_id=$5,version=version+1
                WHERE wid=$1 AND id=$2 AND version=$6 AND owner_user_id=$7 AND deleted_at IS NULL",
                )
                .bind(wid)
                .bind(id)
                .bind(status)
                .bind(now)
                .bind(task)
                .bind(version(&row)?)
                .bind(OWNER)
                .execute(self.connection())
                .await
                .map_err(db_error)?,
            )?;
            self.todo_event(id, label, now).await?
        }
        port.audit(self, id, &format!("todo.{action}")).await?;
        if action == "delete" {
            Ok(json!({"deleted":true}))
        } else {
            self.todo_view(id, today).await
        }
    }
    /// D08 locks the task and reads its origin.
    /// D12 settles jobs through their own acceptance workflow.
    pub async fn todo_task_ended(&mut self, task: &str, origin: Option<&str>) -> Result<usize> {
        if origin == Some("job") {
            return Ok(0);
        }
        let wid = self.context().wid();
        let Some((status, ended)) = sqlx::query_as::<_, (String, i64)>(
            "SELECT status,ended_at FROM app.tasks
            WHERE wid=$1 AND id=$2 AND ended_at IS NOT NULL AND owner_user_id=$3 FOR SHARE",
        )
        .bind(wid)
        .bind(task)
        .bind(OWNER)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?
        else {
            return Ok(0);
        };
        let (state, label) = match status.as_str() {
            "succeeded" => ("review", "AI 已交付，等待验收"),
            "cancelled" => ("todo", "执行已停止"),
            _ => ("todo", "执行未完成，可重试"),
        };
        let ids: Vec<String> = sqlx::query_scalar(
            "UPDATE app.todos SET status=$3,updated_at=$4,version=version+1
            WHERE wid=$1 AND task_id=$2 AND status='running' AND owner_user_id=$5 RETURNING id",
        )
        .bind(wid)
        .bind(task)
        .bind(state)
        .bind(ended)
        .bind(OWNER)
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?;
        if !ids.is_empty() {
            sqlx::query(
                "INSERT INTO app.todo_events(wid,todo_id,label,created_at)
                SELECT $1,id,$3,$4 FROM unnest($2::text[]) AS affected(id)",
            )
            .bind(wid)
            .bind(&ids)
            .bind(label)
            .bind(ended)
            .execute(self.connection())
            .await
            .map_err(db_error)?;
            self.notify_on_commit("todos");
        }
        Ok(ids.len())
    }

    fn require_nex_caller(&self) -> Result<()> {
        if !matches!(
            self.context().principal(),
            core_domain::access::Principal::Device(_) | core_domain::access::Principal::Job(_)
        ) {
            return Err(CoreError::Forbidden);
        }
        Ok(())
    }

    async fn resolve_nex_owner(&mut self, raw: &str) -> Result<Option<String>> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(invalid("请选择可用的助手"));
        }
        if trimmed.eq_ignore_ascii_case("me") || trimmed == "我" {
            return Ok(None);
        }
        let wid = self.context().wid();
        if let Some(id) = sqlx::query_scalar::<_, String>(
            "SELECT id FROM app.bots WHERE wid=$1 AND id=$2 AND owner_user_id=$3 AND status='active' FOR SHARE",
        )
        .bind(wid)
        .bind(trimmed)
        .bind(OWNER)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?
        {
            return Ok(Some(id));
        }
        let matches: Vec<String> = sqlx::query_scalar(
            "SELECT id FROM app.bots WHERE wid=$1 AND owner_user_id=$2 AND status='active' AND lower(trim(name))=lower($3) ORDER BY id LIMIT 2 FOR SHARE",
        )
        .bind(wid)
        .bind(OWNER)
        .bind(trimmed)
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?;
        match matches.as_slice() {
            [id] => Ok(Some(id.clone())),
            [_, ..] => Err(invalid("找到多个同名助手，请改用助手 ID 指定 --owner")),
            [] => Err(invalid("请选择可用的助手")),
        }
    }

    pub async fn nex_todo_create(
        &mut self,
        id: &str,
        input: &nex::CreateInput<'_>,
        today: &str,
        actor: &str,
    ) -> Result<Value> {
        self.require_nex_caller()?;
        let id_val = json!(id);
        let id = text(&id_val, 100)?;
        let now = self.todo_now().await?;
        let wid = self.context().wid();
        let bot = self.resolve_nex_owner(input.owner).await?;
        let (due_date, undated) = match &input.date {
            None => (today, false),
            Some(d) => d.resolve(today),
        };
        one_change(sqlx::query(
            "INSERT INTO app.todos(wid,id,workspace_id,owner_user_id,title,description,bot_id,due_date,undated,priority,status,steps_json,created_at,updated_at)
             VALUES($1,$2,'personal',$3,$4,$5,$6,$7,$8,$9,$10,'[]',$11,$11) ON CONFLICT(wid,id) DO NOTHING",
        )
        .bind(wid)
        .bind(id)
        .bind(OWNER)
        .bind(input.title)
        .bind(input.description)
        .bind(bot.as_deref())
        .bind(due_date)
        .bind(undated)
        .bind(input.priority)
        .bind(input.status)
        .bind(now)

        .execute(self.connection())
        .await
        .map_err(db_error)?)?;
        self.todo_event(id, "你添加了待办", now).await?;
        self.audit_run(
            "todo.save",
            "todo",
            id,
            json!({"actor": actor, "source": "cli"}),
        )
        .await?;
        self.nex_todo_item(id, today).await
    }

    pub async fn nex_todo_update(
        &mut self,
        input: &nex::UpdateInput<'_>,
        today: &str,
        actor: &str,
    ) -> Result<Value> {
        self.require_nex_caller()?;
        let now = self.todo_now().await?;
        let wid = self.context().wid();
        let row = self
            .todo_row(input.id)
            .await?
            .ok_or_else(|| invalid(MISSING))?;
        if row["owner_user_id"] != OWNER || !row["deleted_at"].is_null() {
            return Err(invalid(MISSING));
        }
        if let Some(expected) = input.expected_version
            && row["version"].as_i64() != Some(expected)
        {
            return Err(conflict("待办已在其他设备更新，请刷新后重试"));
        }
        if row["status"] == "running" && row["task_id"].is_string() {
            return Err(conflict("请先停止执行，再编辑待办"));
        }
        let title = input
            .title
            .unwrap_or_else(|| row["title"].as_str().unwrap_or(""));
        let description = input
            .description
            .unwrap_or_else(|| row["description"].as_str().unwrap_or(""));
        let priority = input
            .priority
            .unwrap_or_else(|| row["priority"].as_str().unwrap_or("普通"));
        let old_bot = row["bot_id"].as_str().map(str::to_owned);
        let bot = match input.owner {
            Some(raw) => self.resolve_nex_owner(raw).await?,
            None => old_bot.clone(),
        };
        let owner_changed = bot != old_bot;
        let (due_date, undated) = match &input.date {
            Some(d) => d.resolve(today),
            None => (
                row["due_date"].as_str().unwrap_or(""),
                row["undated"] == true,
            ),
        };
        let old_status = row["status"].as_str().ok_or(CoreError::Internal)?;
        let next_status = match input.status {
            Some(s) => s,
            None if owner_changed && matches!(old_status, "review" | "running") => "todo",
            None => old_status,
        };
        let clear_task = owner_changed || next_status == "running";
        one_change(sqlx::query(
            "UPDATE app.todos SET title=$3,description=$4,bot_id=$5,due_date=$6,undated=$7,priority=$8,status=$9,
               task_id=$10,
               version=version+1,updated_at=$11
             WHERE wid=$1 AND id=$2 AND version=$12 AND owner_user_id=$13 AND deleted_at IS NULL",
        )
        .bind(wid)
        .bind(input.id)
        .bind(title)
        .bind(description)
        .bind(bot.as_deref())
        .bind(due_date)
        .bind(undated)
        .bind(priority)
        .bind(next_status)
        .bind(if clear_task {None} else {row["task_id"].as_str()})
        .bind(now)
        .bind(version(&row)?).bind(OWNER)
        .execute(self.connection())
        .await
        .map_err(db_error)?)?;
        let label = if input.status_only() && next_status == "done" {
            "你确认完成了待办"
        } else if input.status_only() && old_status == "done" && next_status == "todo" {
            "你重新打开了待办"
        } else {
            "你更新了待办"
        };
        self.todo_event(input.id, label, now).await?;
        self.audit_run(
            "todo.save",
            "todo",
            input.id,
            json!({"actor": actor, "source": "cli"}),
        )
        .await?;
        self.nex_todo_item(input.id, today).await
    }

    pub async fn nex_todo_done(
        &mut self,
        input: &nex::DoneInput<'_>,
        today: &str,
        actor: &str,
    ) -> Result<(Value, bool)> {
        self.require_nex_caller()?;
        let now = self.todo_now().await?;
        let wid = self.context().wid();
        let row = self
            .todo_row(input.id)
            .await?
            .ok_or_else(|| invalid(MISSING))?;
        if row["owner_user_id"] != OWNER || !row["deleted_at"].is_null() {
            return Err(invalid(MISSING));
        }
        if let Some(expected) = input.expected_version
            && row["version"].as_i64() != Some(expected)
        {
            return Err(conflict("待办已在其他设备更新，请刷新后重试"));
        }
        if row["status"] == "done" {
            return Ok((self.nex_todo_item(input.id, today).await?, true));
        }
        if row["status"] == "running" && row["task_id"].is_string() {
            return Err(conflict("请先停止执行"));
        }
        one_change(sqlx::query(
            "UPDATE app.todos SET status='done',updated_at=$3,version=version+1 WHERE wid=$1 AND id=$2 AND version=$4 AND owner_user_id=$5 AND deleted_at IS NULL",
        )
        .bind(wid)
        .bind(input.id)
        .bind(now)
        .bind(version(&row)?).bind(OWNER)
        .execute(self.connection())
        .await
        .map_err(db_error)?)?;
        self.todo_event(input.id, "你确认完成了待办", now).await?;
        self.audit_run(
            "todo.complete",
            "todo",
            input.id,
            json!({"actor": actor, "source": "cli"}),
        )
        .await?;
        Ok((self.nex_todo_item(input.id, today).await?, false))
    }

    pub async fn nex_todo_delete(
        &mut self,
        id: &str,
        approved_version: i64,
        actor: &str,
    ) -> Result<String> {
        self.require_nex_caller()?;
        let now = self.todo_now().await?;
        let wid = self.context().wid();
        let row = self.todo_row(id).await?.ok_or_else(|| invalid(MISSING))?;
        if row["owner_user_id"] != OWNER || !row["deleted_at"].is_null() {
            return Err(invalid(MISSING));
        }
        if row["version"].as_i64() != Some(approved_version) {
            return Err(conflict(
                "审批期间待办版本已发生变化，已中止删除，请重新发起确认",
            ));
        }
        if row["status"] == "running" && row["task_id"].is_string() {
            return Err(conflict("请先停止执行"));
        }
        let title = row["title"].as_str().unwrap_or("").to_owned();
        one_change(sqlx::query(
            "UPDATE app.todos SET deleted_at=$3,version=version+1 WHERE wid=$1 AND id=$2 AND version=$4 AND owner_user_id=$5 AND deleted_at IS NULL",
        )
        .bind(wid)
        .bind(id)
        .bind(now)
        .bind(version(&row)?).bind(OWNER)
        .execute(self.connection())
        .await
        .map_err(db_error)?)?;
        self.notify_on_commit("todos");
        self.audit_run(
            "todo.delete",
            "todo",
            id,
            json!({"actor": actor, "source": "cli"}),
        )
        .await?;
        Ok(title)
    }
}
