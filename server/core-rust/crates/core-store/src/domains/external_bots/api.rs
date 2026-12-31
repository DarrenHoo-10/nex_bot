use super::*;
use Op::*;
fn memory_visible(row: &Value) -> bool {
    row["sensitivity"] == "normal" && matches!(row["scope"].as_str(), Some("workspace" | "project"))
}
pub(super) fn normalize(op: Op, data: &mut Value) -> Result<()> {
    let page = match op {
        Recall => Some((10, 30)),
        Memories => Some((30, 100)),
        Search => Some((10, 20)),
        _ => None,
    };
    if let Some((default, max)) = page {
        data["limit"] = json!(clamp(&data["limit"], default, 1, max));
    }
    if matches!(op, RequestSecret | Rename | DeleteSecret) {
        let version = data
            .get("expectedVersion")
            .filter(|v| !v.is_null())
            .or_else(|| data.get("version"));
        if let Some(v) = version {
            let n = integer(v)
                .filter(|n| v.is_number() && *n >= 1)
                .ok_or_else(|| invalid("密钥版本号无效"))?;
            data["expectedVersion"] = json!(n);
        } else if let Some(obj) = data.as_object_mut() {
            obj.remove("expectedVersion");
        }
        if let Some(obj) = data.as_object_mut() {
            obj.remove("version");
        }
    }
    if op == SaveMemory && (data["supersede"] == true || data.get("expectedVersion").is_some()) {
        return Err(invalid(
            "supersede 和 expectedVersion 仅用于修改已有记忆，请传入 id",
        ));
    }
    Ok(())
}
impl<M: Send> PgTx<M> {
    async fn cli_exclusions(
        &mut self,
        port: &dyn ExternalReader<Self>,
        op: Op,
    ) -> Result<Vec<String>> {
        if !matches!(op, Sessions | Session | SendCli | Interrupt) {
            return Ok(vec![]);
        }
        let mut hidden: Vec<String> =
            sqlx::query_scalar("SELECT session_key FROM app.group_cli_sessions WHERE wid=$1")
                .bind(self.context().wid())
                .fetch_all(self.connection())
                .await
                .map_err(db_error)?;
        let workers = port.group_workers(self, &hidden).await?;
        hidden.extend(workers);
        hidden.sort_unstable();
        hidden.dedup();
        Ok(hidden)
    }
}
impl PgWrite {
    pub async fn external_group_upload(
        &mut self,
        svc: &Services<'_>,
        hash: &str,
        group: &str,
        file: crate::domains::groups::PreparedUpload,
    ) -> Result<Response> {
        self.lock_workflow().await?;
        self.credentials(hash, false, false).await?;
        let mut f = self.store_group_upload(&svc.group()?, group, file).await?;
        f["groupId"] = json!(group);
        f["downloadPath"] = json!(format!(
            "/api/ext/v1/groups/{}/files/{}",
            path(group),
            path(get(&f, "id")?)
        ));
        Ok(Response::Json(f))
    }
    pub async fn external_api(
        &mut self,
        svc: &Services<'_>,
        digest: &str,
        r: &Request,
    ) -> Result<Response> {
        let op = r.op;
        let (object, v) = (r.object.as_str(), &r.data);
        self.lock_workflow().await?;
        let row = self.credentials(digest, false, false).await?;
        if op == Mcp {
            return Ok(Response::Json(Value::Null));
        }
        if op == Fetch {
            return self.queue_external_fetch(svc, &row, v).await;
        }
        let bot = actor(&row)?;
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
            Bots | Groups => self.external_directory(op, &bot).await?,
            GroupBoardRead | GroupBoardWrite | GroupWork => {
                // Match group files: missing rooms and non-membership both
                // return 403. D13 rechecks the live role and delivery.
                self.external_joined(object, &bot.id).await?;
                let action = match (op, v["action"].as_str()) {
                    (GroupBoardRead, _) => "board/list",
                    (GroupBoardWrite, _) => "board/write",
                    (GroupWork, Some("search")) => "work/search",
                    (GroupWork, Some("create")) => "work/create",
                    (GroupWork, Some("attach")) => "work/attach",
                    (GroupWork, Some("update")) => "work/update",
                    _ => return Err(invalid("群工作操作无效")),
                };
                self.group_external(&svc.group()?, &bot.id, object, action, v)
                    .await?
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
            GroupRead | GroupDownload => return Err(CoreError::Forbidden),
            Pair | Signal | PairStart | PairStatus | Remove | Sleep | Wake => {
                return Err(CoreError::Forbidden);
            }
            _ => return self.external_resource(svc.port, &bot, r).await,
        };
        Ok(Response::Json(out))
    }
}
impl<M: Send> PgTx<M> {
    async fn external_directory(&mut self, op: Op, bot: &Bot) -> Result<Value> {
        let wid = self.context().wid();
        Ok(match op {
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
            _ => return Err(CoreError::Forbidden),
        })
    }
    async fn external_resource(
        &mut self,
        port: &dyn ExternalReader<Self>,
        bot: &Bot,
        r: &Request,
    ) -> Result<Response> {
        let (op, object, sub, v) = (r.op, r.object.as_str(), r.sub.as_str(), &r.data);
        let object = if matches!(op, Memory | EditMemory) {
            memory_id(object)?
        } else {
            object
        };
        let excluded = self.cli_exclusions(port, op).await?;
        self.scope_external(op, object, v, &excluded)?;
        let mut data = v.clone();
        normalize(op, &mut data)?;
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
        }
        if matches!(
            op,
            NewMemory | SaveMemory | EditMemory | Memory | Recall | Memories
        ) {
            data["excludeBotScope"] = json!(true);
            if matches!(op, Memory | EditMemory) {
                data["id"] = json!(object);
            }
        }
        if matches!(op, NewMemory | SaveMemory | EditMemory) {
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
        if op == EditMemory {
            let probe = port
                .resource(
                    self,
                    Resource {
                        actor: bot,
                        operation: Memory,
                        object,
                        sub: "",
                        input: &json!({"excludeBotScope":true,"id":object}),
                        excluded_sessions: &[],
                    },
                )
                .await?;
            if !matches!(probe,Response::Json(ref row) if memory_visible(row)) {
                return Err(error(403, "受限记忆不支持外部修改"));
            }
        }
        let res = port
            .resource(
                self,
                Resource {
                    actor: bot,
                    operation: op,
                    object,
                    sub,
                    input: &data,
                    excluded_sessions: &excluded,
                },
            )
            .await?;
        self.scoped_response(port, op, object, res).await
    }
    fn scope_external(&self, op: Op, object: &str, v: &Value, excluded: &[String]) -> Result<()> {
        match op {
            Session | SendCli | Interrupt => {
                if object.trim().is_empty()
                    || object.len() > 300
                    || excluded.iter().any(|s| s == object.trim())
                {
                    return Err(error(404, "NexAgent 会话不存在"));
                }
            }
            Start => {
                if text(&v["cwd"], 4096)?
                    .split(['\\', '/'])
                    .any(|p| matches!(p, "." | ".."))
                {
                    return Err(invalid("目录不能包含 . 或 .. 段"));
                }
            }
            Find => {
                if v.get("source").is_some() {
                    return Err(invalid("外部助手不支持查看原话"));
                }
                let q = v["query"].as_str().is_some_and(|s| !s.trim().is_empty());
                let open = v["open"].as_str().is_some_and(|s| !s.trim().is_empty());
                if q == open
                    || ["query", "open"]
                        .iter()
                        .any(|k| v.get(*k).is_some_and(|n| !n.is_string()))
                {
                    return Err(invalid("query 和 open 必须且只能提供一个非空字符串"));
                }
                if open && v.get("project").is_some() {
                    return Err(invalid("open 模式不接受 project 参数"));
                }
            }
            Fetch => net::validate_fetch(v)?,
            EditTodo
                if v["action"]
                    .as_str()
                    .is_some_and(|a| !matches!(a.trim(), "" | "complete" | "reopen")) =>
            {
                return Err(invalid("仅支持 complete 或 reopen 操作"));
            }
            Todos
                if v["status"].as_str().is_some_and(|s| {
                    !matches!(
                        s.trim().to_ascii_lowercase().as_str(),
                        "" | "open" | "all" | "todo" | "running" | "review" | "done"
                    )
                }) =>
            {
                return Err(invalid("待办状态筛选无效"));
            }
            _ => {}
        }
        Ok(())
    }
    async fn scoped_response(
        &mut self,
        port: &dyn ExternalReader<Self>,
        op: Op,
        object: &str,
        mut response: Response,
    ) -> Result<Response> {
        if op == Start
            && let Response::Json(v) = &response
        {
            let key = v["key"].as_str().ok_or(CoreError::Forbidden)?;
            let hidden = self.cli_exclusions(port, Session).await?;
            self.scope_external(Session, key, &Value::Null, &hidden)?;
        }
        let excluded = self.cli_exclusions(port, op).await?;
        if matches!(op, Session | SendCli | Interrupt) {
            self.scope_external(op, object, &Value::Null, &excluded)?;
        }
        if matches!(op, Memory | EditMemory | Memories | Sessions)
            && !matches!(response, Response::Json(_))
        {
            return Err(CoreError::Forbidden);
        }
        if let Response::Json(ref mut v) = response {
            if matches!(op, Memory | EditMemory)
                && !memory_visible(if op == EditMemory {
                    v.get("item").unwrap_or(v)
                } else {
                    v
                })
            {
                return Err(error(
                    403,
                    if op == EditMemory {
                        "受限记忆不支持外部修改"
                    } else {
                        "受限记忆不支持外部读取"
                    },
                ));
            }
            if op == Memories {
                v["items"]
                    .as_array_mut()
                    .ok_or(CoreError::Forbidden)?
                    .retain(memory_visible);
            }
            if op == Sessions {
                let rows = v["sessions"].as_array().ok_or(CoreError::Forbidden)?;
                if rows.len() > 40
                    || v["total"]
                        .as_u64()
                        .is_none_or(|n| rows.len() != n.min(40) as usize)
                    || rows.iter().any(|item| {
                        item["key"].as_str().is_none_or(|key| {
                            key.trim().is_empty() || excluded.iter().any(|s| s == key)
                        }) || item["hidden"] == true
                    })
                {
                    return Err(CoreError::Forbidden);
                }
            }
        }
        Ok(response)
    }
}
impl PgRead {
    /// Poll a previously issued resource ticket on an authenticated snapshot.
    pub async fn external_pending(
        &mut self,
        port: &dyn ExternalReader<Self>,
        digest: &str,
        r: &Request,
        ticket: &str,
    ) -> Result<Response> {
        let bot = actor(&self.verify_external(digest, false, true).await?)?;
        let excluded = self.cli_exclusions(port, r.op).await?;
        self.scope_external(r.op, &r.object, &r.data, &excluded)?;
        let res = port.result(self, &bot, ticket).await?;
        self.scoped_response(port, r.op, &r.object, res).await
    }
}
impl<M: Send> PgTx<M> {
    pub async fn external_task_wait(&mut self, digest: &str, task: &str) -> Result<Value> {
        self.verify_external(digest, false, true).await?;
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

impl<M: Send> PgTx<M> {
    pub(crate) async fn external_attachment_record(
        &mut self,
        bot: &str,
        id: &str,
    ) -> Result<core_domain::domains::attachments::Record> {
        if !matches!(self.context().principal(), Principal::ExternalBot(actor) if actor == bot) {
            return Err(CoreError::Forbidden);
        }
        let id = id.trim();
        if id.is_empty() || id.encode_utf16().count() > 100 {
            return Err(core_domain::domains::attachments::bad(
                "附件不存在或不可访问",
            ));
        }
        let row = self
            .attachment(id)
            .await?
            .ok_or_else(|| core_domain::domains::attachments::bad("附件不存在或不可访问"))?;
        let mut allowed = row.file.bot_id == bot
            && row.message.is_none()
            && row.session == format!("ext-bot:{bot}");
        if !allowed
            && row.file.bot_id == bot
            && let Some(message) = &row.message
        {
            allowed = self
                .message_attachments(bot, std::slice::from_ref(message), true)
                .await?
                .iter()
                .any(|v| v.file.id == row.file.id);
        }
        if !allowed {
            allowed = self.todo_has_attachment(&row.file.id, Some(bot)).await?;
        }
        if !allowed {
            allowed = self
                .memory_attachment_visible(
                    &row,
                    crate::domains::memory::MemoryAttachmentScope::ExternalBot { bot },
                )
                .await?;
        }
        if !allowed {
            return Err(core_domain::domains::attachments::bad(
                "附件不存在或不可访问",
            ));
        }
        Ok(row)
    }
}

impl PgRead {
    /// Authorize an external bot's attachment access and load its storage
    /// descriptor (`Blob::Local` or `Blob::Remote`) in one read transaction.
    /// Remote OSS I/O must run after dropping this transaction, followed by
    /// [`Self::recheck_external_attachment`] before returning any bytes.
    pub async fn external_attachment(
        &mut self,
        digest: &str,
        id: &str,
    ) -> Result<(
        core_domain::domains::attachments::Record,
        crate::domains::attachments::Blob,
    )> {
        let bot = actor(&self.verify_external(digest, false, false).await?)?;
        let row = self.external_attachment_record(&bot.id, id).await?;
        let blob = self.attachment_blob(&row.file.id).await?;
        Ok((row, blob))
    }

    /// Re-verify external bot credentials (including token revocation/disable)
    /// and live attachment authorization + row identity after out-of-tx I/O.
    pub async fn recheck_external_attachment(
        &mut self,
        digest: &str,
        expected: &core_domain::domains::attachments::Record,
    ) -> Result<()> {
        let bot = actor(&self.verify_external(digest, false, true).await?)?;
        let current = self
            .external_attachment_record(&bot.id, &expected.file.id)
            .await?;
        if current.file != expected.file
            || current.session != expected.session
            || current.message != expected.message
        {
            return Err(core_domain::domains::attachments::bad(
                "附件不存在或不可访问",
            ));
        }
        Ok(())
    }
    pub async fn check_external_group_upload(
        &mut self,
        reader: &dyn core_domain::domains::groups::Reader<Self>,
        digest: &str,
        group: &str,
    ) -> Result<()> {
        self.verify_external(digest, false, false).await?;
        self.check_group_upload(reader, group).await
    }
    pub async fn external_group_file(
        &mut self,
        reader: &dyn core_domain::domains::groups::Reader<Self>,
        digest: &str,
        r: &Request,
    ) -> Result<crate::domains::groups::SealedFile> {
        self.verify_external(digest, false, false).await?;
        self.group_file_snapshot(reader, &r.object, &r.sub).await
    }
    pub async fn external_query(
        &mut self,
        port: &dyn ExternalReader<Self>,
        digest: Option<&str>,
        r: &Request,
    ) -> Result<Response> {
        let op = r.op;
        if !op.read_only() {
            return Err(CoreError::Forbidden);
        }
        if op == PairStatus {
            return self.pair_status(&r.data).await.map(Response::Json);
        }
        let row = self
            .verify_external(digest.ok_or(CoreError::Forbidden)?, false, false)
            .await?;
        let bot = actor(&row)?;
        let out = match op {
            Me => pairing::profile(&row)?,
            Mcp => Value::Null,
            Bots | Groups => self.external_directory(op, &bot).await?,
            Inbox => self.inbox_view(port, &row, false).await?,
            Task => self.external_task(&r.object).await?,
            GroupRead | GroupDownload => return Err(CoreError::Forbidden),
            Signal => return Err(CoreError::Forbidden),
            _ => return self.external_resource(port, &bot, r).await,
        };
        Ok(Response::Json(out))
    }
}
