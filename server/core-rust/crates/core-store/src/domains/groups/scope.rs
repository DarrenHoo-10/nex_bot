use super::*;
pub(super) struct Origin {
    pub ancestor: String,
    pub group: Option<String>,
    pub root: Option<String>,
    pub execution: bool,
}
#[must_use]
pub enum ToolPermission {
    Allowed,
    /// Commit the wait alongside the tool's user-facing rejection, without sending the operation.
    ConsentRequired(&'static str),
}
impl PgWrite {
    pub(super) async fn group_origin(&mut self, port: &Port, task: &str) -> Result<Origin> {
        let mut lineage = vec![task.to_owned()];
        lineage.extend(port.ancestors(self, task).await?);
        let old: Option<(String, String, String, i64)> = sqlx::query_as(
            "SELECT task_id,group_id,root_id,execution FROM app.group_task_origins WHERE wid=$1
            AND task_id=ANY($2) ORDER BY execution DESC,array_position($2,task_id) LIMIT 1",
        )
        .bind(self.context().wid())
        .bind(&lineage)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?;
        if let Some((ancestor, group, root, execution)) = old {
            return Ok(Origin {
                ancestor,
                group: Some(group),
                root: Some(root),
                execution: execution == 1,
            });
        }
        Ok(Origin {
            ancestor: lineage.pop().ok_or(CoreError::Internal)?,
            group: None,
            root: None,
            execution: false,
        })
    }
    pub async fn bind_group_session(&mut self, session: &str, group: &str) -> Result<()> {
        trusted(self.context())?;
        sqlx::query("INSERT INTO app.group_cli_sessions VALUES($1,$2,$3) ON CONFLICT DO NOTHING")
            .bind(self.context().wid())
            .bind(session)
            .bind(group)
            .execute(self.connection())
            .await
            .map_err(db_error)?;
        Ok(())
    }
    pub async fn check_group_tool(
        &mut self,
        port: &Port,
        task: &str,
        action: &str,
        input: &Value,
    ) -> Result<ToolPermission> {
        trusted(self.context())?;
        let wid = self.context().wid();
        let origin = self.group_origin(port, task).await?;
        let board = matches!(action, "group.board.read" | "group.board.write");
        let work = action.starts_with("group.work.");
        let key = input["key"].as_str().unwrap_or("");
        let cli = action.starts_with("cli.");
        let session_group = if cli && !key.is_empty() {
            sqlx::query_scalar::<_, String>(
                "SELECT group_id FROM app.group_cli_sessions WHERE wid=$1 AND session_key=$2",
            )
            .bind(wid)
            .bind(key)
            .fetch_optional(self.connection())
            .await
            .map_err(db_error)?
        } else {
            None
        };
        if !origin.execution {
            // Recovered group conversations without a live delivery cannot
            // fall through to the checks for a personal conversation.
            let group: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT FROM app.tasks t JOIN app.group_conversations g
                ON (t.wid,t.conversation_id)=(g.wid,g.conversation_id) WHERE t.wid=$1 AND t.id=$2)",
            )
            .bind(wid)
            .bind(task)
            .fetch_one(self.connection())
            .await
            .map_err(db_error)?;
            if group || work || (board && (action == "group.board.write" || board::is_work(input)?))
            {
                return Err(CoreError::Forbidden);
            }
            if cli
                && !key.is_empty()
                && (session_group.is_some()
                    || port
                        .dispatch(self, "", "is-group-session", json!({"key":key}))
                        .await?)
            {
                return Err(invalid("这是群协作会话，请交给本群负责助手"));
            }
            return Ok(ToolPermission::Allowed);
        }
        let group = origin.group.as_deref().ok_or(CoreError::Forbidden)?;
        // File reads recheck the delivery and membership after OSS I/O.
        let r = self.load_room(port, group, action != "group.file").await?;
        type LiveDelivery = (String, String, String, String, Option<String>, Option<i64>, bool);
        let (bot, root, route, message_id, bound, sent, notice): LiveDelivery = sqlx::query_as(
          "SELECT d.bot_id,d.root_id,m.route,d.message_id,d.dispatch_id,d.dispatch_sent_at,d.stage='board'
          FROM app.group_deliveries d
          JOIN app.group_roots r ON r.wid=d.wid AND r.id=d.root_id
          JOIN app.group_messages m ON (m.wid,m.group_id,m.root_id,m.id)=(d.wid,d.group_id,d.root_id,d.message_id)
          JOIN app.tasks t ON t.wid=d.wid AND t.id=d.task_id AND t.bot_id=d.bot_id
          WHERE d.wid=$1 AND d.group_id=$2 AND d.task_id=$3 AND d.status='running' AND r.stopped=0 AND m.deleted_at IS NULL AND t.ended_at IS NULL")
          .bind(wid).bind(group).bind(task).fetch_optional(self.connection()).await.map_err(db_error)?.ok_or_else(||error(403,INACTIVE))?;
        if r.archived() || r.member(&bot).is_none() {
            return Err(error(403, INACTIVE));
        }
        if notice {
            // An informational board wake is never a fresh command from the
            // owner. It cannot delegate, launch tools or create another wake.
            if action == "group.board.write" && input["notifyBotId"].is_null() {
                if input["groupId"] != group || origin.root.as_deref() != Some(root.as_str()) {
                    return Err(CoreError::Forbidden);
                }
            } else if !matches!(
                action,
                "tool.search" | "group.history" | "group.file" | "group.get" | "group.board.read"
            ) || (action.starts_with("group.") && input["groupId"] != group)
            {
                return Err(invalid("工作板提醒不允许派活、转发或执行其他操作"));
            }
        }
        if route == "discuss" {
            check_discussion(action, input, group)?
        }
        if board || work {
            if input["groupId"] != group || origin.root.as_deref() != Some(root.as_str()) {
                return Err(CoreError::Forbidden);
            }
            if work && r.lead.as_deref() != Some(bot.as_str()) {
                return Err(CoreError::Forbidden);
            }
            // Board scope is checked against the durable work binding by
            // group_board, not against the authority root of this turn.
        }
        if cli {
            if r.lead.as_ref() != Some(&bot) || r.member(&bot).is_none_or(|m| m.bot.external) {
                return Err(error(403, "请交给本群负责助手操作"));
            }
            let message:String=sqlx::query_scalar("SELECT id FROM app.group_messages WHERE wid=$1 AND group_id=$2 AND root_id=$3 AND sender_id IS NULL AND deleted_at IS NULL ORDER BY seq LIMIT 1")
                .bind(wid).bind(group).bind(&root).fetch_optional(self.connection()).await.map_err(db_error)?.ok_or_else(||error(403,"只能根据主人在本群发起的这一轮消息派活"))?;
            if action == "cli.approve" {
                return Err(invalid("群协作的权限请求只能由主人处理"));
            }
            if !matches!(action, "cli.list" | "cli.start")
                && !(action == "cli.status" && key.is_empty())
                && session_group.as_deref() != Some(group)
            {
                return Err(error(403, "只能操作本群派出的会话，请用 cli.start 新建"));
            }
            if (action == "cli.send" && input["title"].as_str().is_none_or(|s| s.trim().is_empty()))
                || action == "cli.review"
            {
                // A result callback may omit its own dispatchId. Never infer one
                // from the most recent dispatch on an ordinary group turn.
                let dispatch = match input.get("dispatchId") {
                    Some(id) => id.as_str(),
                    None => bound.as_deref(),
                };
                if dispatch.is_none()
                    || (bound.is_some() && (bound.as_deref() != dispatch || sent.is_none()))
                    || !port
                        .dispatch(
                            self,
                            group,
                            "validate-followup",
                            json!({"key":key,"botId":bot,"dispatchId":dispatch,
                                   "sentAt":sent,"rootId":root,"messageId":message_id}),
                        )
                        .await?
                {
                    return Err(invalid("请核对本群 dispatchId，新派活须带 title"));
                }
            }
            if matches!(action, "cli.start" | "cli.send")
                || action == "cli.review" && input["verdict"] == "rework"
            {
                if !r.outsiders().is_empty() {
                    if r.raw["dispatch_consent"] == 0 {
                        return Err(invalid("主人不允许在本群派活，请改用文字方式完成"));
                    }
                    if r.raw["dispatch_consent"].is_null() {
                        sqlx::query("INSERT INTO app.group_dispatch_waits(wid,group_id,bot_id,root_id,message_id) VALUES($1,$2,$3,$4,$5) ON CONFLICT(wid,group_id,root_id) DO NOTHING")
                            .bind(wid).bind(group).bind(bot).bind(&root).bind(message).execute(self.connection()).await.map_err(db_error)?;
                        self.notify_on_commit("groups.consent");
                        self.ensure_work(group, &root, routing::now_ms()).await?;
                        return Ok(ToolPermission::ConsentRequired(
                            "本群有外部 Bot，等主人确认是否允许派活。确认后会自动续投，请先结束本次回复。",
                        ));
                    }
                }
                if input["attachmentIds"]
                    .as_array()
                    .is_some_and(|a| !a.is_empty())
                    || input["text"].as_str().is_some_and(|s| {
                        s.contains("/api/attachments/") || s.contains("/api/cli-agents/images/")
                    })
                {
                    return Err(invalid("群派活不能引用私聊或待办附件"));
                }
            }
        }
        if action == "agent.delegate" || action.starts_with("job.") {
            return Err(invalid(
                "群内交接请使用 group.send 点名，任务将沿同一回合投递",
            ));
        }
        if action.starts_with("memory.") || action == "attachment.read" {
            return Err(invalid("请使用 group.history 和 group.file 查看本群资料"));
        }
        if matches!(action, "group.history" | "group.file") && input["groupId"] != group {
            return Err(error(403, "群任务仅可读取当前群的消息和文件"));
        }
        if action == "group.send" && input["groupId"] != group {
            let target = self.room(port, text(&input["groupId"], 100)?).await?;
            if target.member(&bot).is_none()
                || target.members.iter().any(|m| r.member(&m.id).is_none())
            {
                return Err(error(403, "群资料仅可转交给本群成员"));
            }
        }
        Ok(ToolPermission::Allowed)
    }
    pub async fn group_external(
        &mut self,
        svc: &Services<'_>,
        bot: &str,
        group: &str,
        action: &str,
        input: &Value,
    ) -> Result<Value> {
        match self.context().principal() {
            Principal::ExternalBot(id) if id == bot => {}
            Principal::Job(_)
                if !action.starts_with("work/")
                    && !matches!(action, "board/list" | "board/write") => {}
            _ => return Err(CoreError::Forbidden),
        }
        if !svc.port.bot(self, bot).await?.external {
            return Err(error(403, "外部 Bot 不存在"));
        }
        let session = format!("ext-bot:{bot}");
        let mut a = Actor {
            bot: Some(bot),
            task: None,
            operation: None,
            session: &session,
        };
        let mut data = json!({"groupId":group});
        let key;
        let op = match action {
            "board/list" | "board/write" | "work/search" | "work/create" | "work/attach"
            | "work/update" => {
                if !input.is_object() || input.get("groupId").is_some_and(|id| id != group) {
                    return Err(CoreError::Forbidden);
                }
                data = input.clone();
                data["groupId"] = json!(group);
                action
            }
            "send" => {
                key = format!("ext:{group}:{}", text(&input["opKey"], 200)?);
                a.operation = Some(&key);
                data = json!({"groupId":group,"content":input["content"],"mentions":ids(input.get("mentions"))?,"deliveryId":input["deliveryId"],"fileIds":ids(input.get("fileIds"))?});
                "external-send"
            }
            "upload" | "get" | "list" | "history" | "file" => {
                for field in [
                    "name",
                    "data",
                    "attachmentId",
                    "download",
                    "through",
                    "before",
                    "limit",
                ] {
                    if let Some(v) = input.get(field) {
                        data[field] = v.clone()
                    }
                }
                if action == "file" {
                    "external-file"
                } else {
                    action
                }
            }
            _ => return Err(CoreError::Forbidden),
        };
        self.handle_group(svc, op, &data, &a).await
    }
    pub(super) async fn control_group(
        &mut self,
        port: &Port,
        r: &Room,
        op: &str,
        input: &Value,
    ) -> Result<Value> {
        let id = text(&input["messageId"], 100)?;
        let wid = self.context().wid();
        let msg:Value=sqlx::query_scalar("SELECT to_jsonb(m) FROM app.group_messages m WHERE wid=$1 AND group_id=$2 AND id=$3 AND deleted_at IS NULL FOR UPDATE")
            .bind(wid).bind(&r.group).bind(id).fetch_optional(self.connection()).await.map_err(db_error)?.ok_or_else(||invalid("群消息不存在"))?;
        let root = get(&msg, "root_id")?;
        if op != "stop"
            && sqlx::query_scalar::<_, bool>(
                "SELECT stopped=1 FROM app.group_roots WHERE wid=$1 AND id=$2",
            )
            .bind(wid)
            .bind(root)
            .fetch_one(self.connection())
            .await
            .map_err(db_error)?
        {
            return Err(invalid("本轮已停止"));
        }
        match op {
            "stop" if input["deliveryId"].as_str().is_some_and(|s| !s.is_empty()) => {
                let d = text(&input["deliveryId"], 100)?;
                let exists:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM app.group_deliveries WHERE wid=$1 AND id=$2 AND message_id=$3 AND group_id=$4)")
                    .bind(wid).bind(d).bind(id).bind(&r.group).fetch_one(self.connection()).await.map_err(db_error)?;
                if !exists {
                    return Err(error(404, "投递不存在"));
                }
                self.cancel_deliveries(port, &r.group, None, None, Some(d))
                    .await?
            }
            "stop" => {
                sqlx::query("UPDATE app.group_roots SET stopped=1 WHERE wid=$1 AND id=$2")
                    .bind(wid)
                    .bind(root)
                    .execute(self.connection())
                    .await
                    .map_err(db_error)?;
                self.end_group_work(port, &r.group, Some(root)).await?;
                let groups:Vec<String>=sqlx::query_scalar("SELECT DISTINCT group_id FROM app.group_deliveries WHERE wid=$1 AND root_id=$2").bind(wid).bind(root).fetch_all(self.connection()).await.map_err(db_error)?;
                for group in groups {
                    self.cancel_deliveries(port, &group, Some(root), None, None)
                        .await?
                }
                sqlx::query(
                    "UPDATE app.group_messages SET return_pending=0 WHERE wid=$1 AND root_id=$2",
                )
                .bind(wid)
                .bind(root)
                .execute(self.connection())
                .await
                .map_err(db_error)?;
            }
            "mention" => {
                if !msg["sender_id"].is_null()
                    || !matches!(msg["route"].as_str(), Some("manual" | "choose" | "quiet"))
                {
                    return Err(invalid("这条消息已经投递"));
                }
                let mentions = ids(input.get("mentions"))?;
                if mentions.is_empty() {
                    return Err(invalid("请选择助手"));
                }
                r.candidates(&mentions)?;
                sqlx::query("UPDATE app.group_messages SET route='explicit',mentions=$3,note='' WHERE wid=$1 AND id=$2")
                    .bind(wid).bind(id).bind(json!(mentions).to_string()).execute(self.connection()).await.map_err(db_error)?;
                for bot in mentions {
                    self.enqueue_group(&msg, &bot, "reply", None).await?;
                }
            }
            "resume" => {
                let task:String=sqlx::query_scalar("SELECT d.task_id FROM app.group_deliveries d JOIN app.tasks t ON t.wid=d.wid AND t.id=d.task_id
                    WHERE d.wid=$1 AND d.id=$2 AND d.message_id=$3 AND d.status='running' AND t.status='paused'")
                    .bind(wid).bind(text(&input["deliveryId"],100)?).bind(id).fetch_optional(self.connection()).await.map_err(db_error)?.ok_or_else(||invalid("仅可继续已暂停的回复"))?;
                port.task(self, &task, "resume").await?
            }
            "retry" => {
                let d = text(&input["deliveryId"], 100)?;
                let bot:String=sqlx::query_scalar("SELECT bot_id FROM app.group_deliveries WHERE wid=$1 AND id=$2 AND message_id=$3 AND status='failed' FOR UPDATE")
                    .bind(wid).bind(d).bind(id).fetch_optional(self.connection()).await.map_err(db_error)?.ok_or_else(||invalid("该投递不能重试"))?;
                if r.member(&bot).is_none() {
                    return Err(error(409, "这位助手已离群，不能重试"));
                }
                sqlx::query("UPDATE app.group_deliveries SET status='queued',attempt=attempt+1,task_id=NULL,detail='' WHERE wid=$1 AND id=$2")
                    .bind(wid).bind(d).execute(self.connection()).await.map_err(db_error)?;
                if msg["route"] == "discuss"
                    && let Some(lead) = &r.lead
                {
                    sqlx::query("UPDATE app.group_deliveries SET status='waiting',detail='',bot_id=$3 WHERE wid=$1 AND message_id=$2 AND stage='summary' AND status='stopped' AND detail=$4")
                        .bind(wid).bind(id).bind(lead).bind(NO_OPINIONS).execute(self.connection()).await.map_err(db_error)?;
                }
            }
            "summarize" => {
                let any:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM app.group_deliveries WHERE wid=$1 AND message_id=$2 AND stage IN ('opinion','respond') AND status='done')")
                    .bind(wid).bind(id).fetch_one(self.connection()).await.map_err(db_error)?;
                if !any {
                    return Err(invalid("尚无可汇总的答复"));
                }
                sqlx::query("UPDATE app.group_deliveries SET status='queued' WHERE wid=$1 AND message_id=$2 AND stage='summary' AND status='waiting'").bind(wid).bind(id).execute(self.connection()).await.map_err(db_error)?;
            }
            _ => return Err(invalid("未知群操作")),
        }
        Ok(json!({"id":id}))
    }
}

impl PgRead {
    /// A retained CLI label must not become personal when the group disappears.
    pub async fn cli_group_scope(
        &mut self,
        key: &str,
    ) -> Result<core_domain::domains::cli_environment::calls::GroupScope> {
        use core_domain::domains::cli_environment::calls::GroupScope;
        let row: Option<(bool,bool)> = sqlx::query_as(
            "SELECT g.id IS NULL OR g.archived<>0, EXISTS(
             SELECT FROM app.group_members m JOIN app.external_bots b ON (b.wid,b.bot_id)=(m.wid,m.bot_id)
             WHERE (m.wid,m.group_id)=(c.wid,c.group_id))
             FROM app.group_cli_sessions c LEFT JOIN app.native_groups g ON (g.wid,g.id)=(c.wid,c.group_id)
             WHERE c.wid=app.current_wid() AND c.session_key=$1"
        ).bind(key).fetch_optional(self.connection()).await.map_err(db_error)?;
        Ok(match row {
            None => GroupScope::Personal,
            Some((true, _)) => GroupScope::Deleted,
            Some((false, true)) => GroupScope::External,
            Some((false, false)) => GroupScope::Internal,
        })
    }
}
