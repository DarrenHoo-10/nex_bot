use super::*;
use Op::*;
impl PgWrite {
    pub async fn external_api(
        &mut self,
        svc: &Services<'_>,
        digest: &str,
        r: &Request,
    ) -> Result<Response> {
        let op = r.op;
        let (object, sub, v) = (r.object.as_str(), r.sub.as_str(), &r.data);
        if !matches!(op, Me | Inbox | Bots | Groups | Task | Mcp) {
            self.lock_workflow().await?;
        }
        let row = self.credentials(digest, false, false).await?;
        if op == Mcp {
            return Ok(Response::Json(Value::Null));
        }
        if op == Fetch {
            return self.queue_external_fetch(svc, &row, v).await;
        }
        let bot = actor(&row)?;
        let wid = self.context().wid();
        let out = match op {
            Me | UpdateMe | Rotate | SetWake | Checkin | Link => {
                return self.external_profile(svc, &row, op, v).await;
            }
            Inbox => self.external_inbox(svc, &row, false).await?,
            ReadChat => {
                self.external_read(svc, &row, object, clamp(&v["limit"], 30, 1, 100))
                    .await?
            }
            SendChat => self.external_send(svc, &bot, object, v).await?,
            Peer => self.peer(svc, &bot, text(&json!(object), 100)?, v).await?,
            Task => self.external_task(object).await?,
            DeviceWake => return self.external_hold(svc, object, false).await,
            Bots => {
                let rows:Vec<Value>=sqlx::query_scalar("SELECT jsonb_strip_nulls(jsonb_build_object('id',b.id,'name',to_jsonb(b)->>'name',
 'intro',left(coalesce(nullif(e.intro,''),to_jsonb(b)->>'instructions',''),600),'external',e.platform IS NOT NULL,'platform',e.platform,'isSelf',b.id=$2))
 FROM app.bots b LEFT JOIN app.external_bots e ON (e.wid,e.bot_id)=(b.wid,b.id) WHERE b.wid=$1 AND b.status='active' AND b.owner_user_id='local-owner' ORDER BY (to_jsonb(b)->>'created_at')::bigint,b.id")
 .bind(wid).bind(&bot.id).fetch_all(self.connection()).await.map_err(db_error)?;
                json!({"bots":rows})
            }
            Groups => {
                let rows:Vec<Value>=sqlx::query_scalar("SELECT jsonb_build_object('id',g.id,'chatId','group:'||g.id,'name',g.name,'leadId',g.lead_bot_id,
 'isMember',EXISTS(SELECT FROM app.group_members x WHERE x.wid=g.wid AND x.group_id=g.id AND x.bot_id=$2),
 'members',coalesce((SELECT jsonb_agg(jsonb_build_object('id',b.id,'name',to_jsonb(b)->>'name','external',e.bot_id IS NOT NULL) ORDER BY m.position,b.id)
 FROM app.group_members m JOIN app.bots b ON (m.wid,m.bot_id)=(b.wid,b.id) LEFT JOIN app.external_bots e ON (b.wid,b.id)=(e.wid,e.bot_id) WHERE m.wid=g.wid AND m.group_id=g.id AND b.status='active' AND b.owner_user_id='local-owner'),'[]'::jsonb))
 FROM app.native_groups g WHERE g.wid=$1 AND g.archived=0 ORDER BY g.updated_at DESC,g.id")
 .bind(wid).bind(&bot.id).fetch_all(self.connection()).await.map_err(db_error)?;
                json!({"groups":rows})
            }
            GroupUpload => {
                let mut f = self
                    .group_external(&svc.group()?, &bot.id, object, "upload", v)
                    .await?;
                f["groupId"] = json!(object);
                f["downloadPath"] = json!(format!(
                    "/api/ext/v1/groups/{}/files/{}",
                    path(object),
                    path(get(&f, "id")?)
                ));
                f
            }
            GroupRead | GroupDownload => {
                let file = self
                    .group_external(
                        &svc.group()?,
                        &bot.id,
                        object,
                        "file",
                        &json!({"attachmentId":sub,"download":true}),
                    )
                    .await?;
                let f = file_from_group(&file)?;
                if op == GroupDownload {
                    return Ok(Response::File(f));
                }
                if let Some(img) = file_read(sub, &f) {
                    img
                } else {
                    let mut result = self
                        .group_external(
                            &svc.group()?,
                            &bot.id,
                            object,
                            "file",
                            &json!({"attachmentId":sub}),
                        )
                        .await?;
                    result["id"] = json!(sub);
                    result["name"] = json!(f.name);
                    result["mime"] = json!(f.mime);
                    result["size"] = json!(f.bytes.len());
                    result["isImage"] = json!(false);
                    result
                }
            }
            Pair | Signal | PairStart | PairStatus | Remove | Sleep | Wake => {
                return Err(CoreError::Forbidden);
            }
            _ => {
                self.scope_external(op, object, v).await?;
                let mut data = v.clone();
                if matches!(op, Recall | Search | Books | Secrets)
                    && let Some(q) = v.get("q")
                {
                    data["query"] = q.clone()
                }
                if op == Recall && v["includeKb"].is_string() {
                    data["includeKb"] = json!(matches!(v["includeKb"].as_str(), Some("true" | "1")))
                }
                if matches!(op, NewMemory | SaveMemory) {
                    data["scope"] = json!(if data["scope"] == "project"
                        || ["project", "projectKey"]
                            .iter()
                            .any(|k| data[*k].as_str().is_some_and(|s| !s.trim().is_empty()))
                    {
                        "project"
                    } else {
                        "workspace"
                    });
                    data["sourceKind"] = json!("external_bot");
                    data["sourceRef"] = json!(format!("ext-bot:{}", bot.id));
                }
                if let Some(attrs) = data.as_object_mut() {
                    for k in [
                        "actor",
                        "requester",
                        "authorizedSessionId",
                        "ownerUserId",
                        "workspaceId",
                        "sessionId",
                        "permissions",
                        "allowPrivateNetwork",
                        "wid",
                        "botId",
                    ] {
                        attrs.remove(k);
                    }
                }
                let res = svc
                    .port
                    .resource(
                        self,
                        Resource {
                            actor: &bot,
                            operation: op,
                            object,
                            sub,
                            input: &data,
                        },
                    )
                    .await?;
                return self.scoped_response(op, object, res).await;
            }
        };
        Ok(Response::Json(out))
    }
    async fn scope_external(&mut self, op: Op, object: &str, v: &Value) -> Result<()> {
        match op{
 Session|SendCli|Interrupt=>{
 if object.trim().is_empty()||object.len()>300||sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT FROM app.group_cli_sessions WHERE wid=$1 AND session_key=$2)").bind(self.context().wid()).bind(object).fetch_one(self.connection()).await.map_err(db_error)?{return Err(error(404,"NexAgent 会话不存在"))}
 }
 Start=>{if text(&v["cwd"],4096)?.split(['\\','/']).any(|p|matches!(p,"."|"..")){return Err(invalid("目录不能包含 . 或 .. 段"))}}
 Find=>{
 if v.get("source").is_some(){return Err(invalid("外部助手不支持查看原话"))}
 let q=v["query"].as_str().is_some_and(|s|!s.trim().is_empty());let open=v["open"].as_str().is_some_and(|s|!s.trim().is_empty());
 if q==open||["query","open"].iter().any(|k|v.get(*k).is_some_and(|n|!n.is_string())){return Err(invalid("query 和 open 必须且只能提供一个非空字符串"))}
 if open&&v.get("project").is_some(){return Err(invalid("open 模式不接受 project 参数"))}
 }
 Fetch=>net::validate_fetch(v)?,
 EditTodo if v["action"].as_str().is_some_and(|a|!matches!(a.trim(),""|"complete"|"reopen"))=>return Err(invalid("仅支持 complete 或 reopen 操作")),
 Todos if v["status"].as_str().is_some_and(|s|!matches!(s.trim().to_ascii_lowercase().as_str(),""|"open"|"all"|"todo"|"running"|"review"|"done"))=>return Err(invalid("待办状态筛选无效")),
 _=>{}
 }
        Ok(())
    }
    async fn scoped_response(
        &mut self,
        op: Op,
        object: &str,
        mut response: Response,
    ) -> Result<Response> {
        if let Response::Json(ref mut v) = response {
            if matches!(op, Memory | EditMemory)
                && v["sensitivity"].as_str().is_some_and(|s| s != "normal")
            {
                return Err(error(403, "受限记忆不支持外部读取"));
            }
            if op == Memories
                && let Some(items) = v["items"].as_array_mut()
            {
                items.retain(|item| item["sensitivity"] == "normal")
            }
            if matches!(op, Session | SendCli | Interrupt) {
                self.scope_external(op, object, &Value::Null).await?
            }
            if op == Sessions
                && let Some(items) = v["sessions"].as_array_mut()
            {
                let hidden: Vec<String> = sqlx::query_scalar(
                    "SELECT session_key FROM app.group_cli_sessions WHERE wid=$1",
                )
                .bind(self.context().wid())
                .fetch_all(self.connection())
                .await
                .map_err(db_error)?;
                items.retain(|item| {
                    item["key"]
                        .as_str()
                        .is_some_and(|s| !hidden.iter().any(|h| h == s))
                });
                v["total"] = json!(items.len());
            }
        }
        Ok(response)
    }
    pub async fn external_pending(
        &mut self,
        svc: &Services<'_>,
        digest: &str,
        r: &Request,
        ticket: &str,
    ) -> Result<Response> {
        let bot = actor(&self.credentials(digest, false, true).await?)?;
        self.scope_external(r.op, &r.object, &r.data).await?;
        let res = svc.port.result(self, &bot, ticket).await?;
        self.scoped_response(r.op, &r.object, res).await
    }
    pub async fn external_task_wait(&mut self, digest: &str, task: &str) -> Result<Value> {
        self.credentials(digest, false, true).await?;
        self.external_task(task).await
    }
    async fn external_task(&mut self, id: &str) -> Result<Value> {
        sqlx::query_scalar("SELECT jsonb_build_object('taskId',t.id,'botId',t.bot_id,'conversationId',t.conversation_id,'status',t.status,'result',nullif(t.result_summary,''),'createdAt',t.created_at,'endedAt',t.ended_at)
 FROM app.tasks t WHERE t.wid=$1 AND t.id=$2 AND t.owner_user_id='local-owner'
 AND NOT EXISTS (SELECT FROM app.memory_forgotten_tasks f WHERE f.wid=t.wid AND f.task_id=t.id)
 AND NOT EXISTS (SELECT FROM app.group_task_origins o WHERE o.wid=t.wid AND o.task_id=t.id AND o.execution=1)")
 .bind(self.context().wid()).bind(id).fetch_optional(self.connection()).await.map_err(db_error)?.ok_or_else(||error(404,"任务不存在"))
    }
}
