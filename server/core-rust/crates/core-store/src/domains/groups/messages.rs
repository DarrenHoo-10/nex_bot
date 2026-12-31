use super::*;
fn response(row: &Value) -> Value {
    json!({"id":row["id"],"rootId":row["root_id"]})
}
impl PgWrite {
    pub(super) async fn enqueue_group(
        &mut self,
        msg: &Value,
        bot: &str,
        stage: &str,
        dispatch: Option<(&str, i64)>,
    ) -> Result<bool> {
        let n=sqlx::query("INSERT INTO app.group_deliveries(wid,id,group_id,root_id,message_id,bot_id,stage,status,detail,external_unread,attempt,dispatch_id,dispatch_sent_at)
            VALUES($1,gen_random_uuid()::text,$2,$3,$4,$5,$6,$7,'',0,0,$8,$9)
            ON CONFLICT(wid,message_id,bot_id,stage) DO NOTHING")
            .bind(self.context().wid()).bind(get(msg,"group_id")?).bind(get(msg,"root_id")?).bind(get(msg,"id")?).bind(bot).bind(stage)
            .bind(if stage=="summary"{"waiting"}else{"queued"}).bind(dispatch.map(|d|d.0)).bind(dispatch.map(|d|d.1))
            .execute(self.connection()).await.map_err(db_error)?;
        if n.rows_affected() > 0 {
            self.notify_on_commit(DRAIN);
            Ok(true)
        } else {
            Ok(false)
        }
    }
    pub(super) async fn reserve_handoff(&mut self, root: &str) -> Result<bool> {
        Ok(sqlx::query("UPDATE app.group_roots SET used=used+1 WHERE wid=$1 AND id=$2 AND stopped=0 AND used<20")
            .bind(self.context().wid()).bind(root).execute(self.connection()).await.map_err(db_error)?.rows_affected()==1)
    }
    async fn handoff(
        &mut self,
        msg: &Value,
        sender: &str,
        targets: &[String],
        lead: Option<&str>,
    ) -> Result<()> {
        let root = get(msg, "root_id")?;
        let wid = self.context().wid();
        let mut reason = String::new();
        let mut reached = false;
        for to in targets.iter().filter(|s| s.as_str() != sender) {
            let count:i64=sqlx::query_scalar("SELECT count(*) FROM app.group_handoffs WHERE wid=$1 AND root_id=$2 AND sender=$3 AND recipient=$4")
                .bind(wid).bind(root).bind(sender).bind(to).fetch_one(self.connection()).await.map_err(db_error)?;
            if count >= 3 {
                if reason.is_empty() {
                    reason = "同一方向已交接 3 次".into()
                }
            } else if !self.reserve_handoff(root).await? {
                reason = "本轮接力已达 20 次上限".into()
            } else {
                // Direction is a count, not an idempotency key. Each accepted operation creates
                // one message; only a new (message, recipient, stage) can charge that direction.
                if !self.enqueue_group(msg, to, "handoff", None).await? {
                    return Err(CoreError::Conflict);
                }
                sqlx::query("INSERT INTO app.group_handoffs(wid,root_id,sender,recipient) VALUES($1,$2,$3,$4)")
                    .bind(wid).bind(root).bind(sender).bind(to).execute(self.connection()).await.map_err(db_error)?;
                reached |= lead == Some(to.as_str());
            }
        }
        if !reason.is_empty()&&!reached&&let Some(lead)=lead.filter(|l|*l!=sender)&&sqlx::query("UPDATE app.group_roots SET fallback_used=1 WHERE wid=$1 AND id=$2 AND stopped=0 AND fallback_used=0")
            .bind(wid).bind(root).execute(self.connection()).await.map_err(db_error)?.rows_affected()==1{
            self.reserve_handoff(root).await?;
            self.enqueue_group(msg,lead,"fallback",None).await?;
            reason.push_str("，已转交负责助手收尾");
        }
        if reason.is_empty() && targets.iter().any(|t| t == sender) {
            reason = "已忽略自我点名".into()
        }
        sqlx::query("UPDATE app.group_messages SET note=$3,return_pending=CASE WHEN
            EXISTS(SELECT FROM app.group_deliveries WHERE wid=$1 AND message_id=$2 AND stage='handoff' AND bot_id IS DISTINCT FROM $4)
            AND NOT EXISTS(SELECT FROM app.group_deliveries WHERE wid=$1 AND root_id=$5 AND stage IN ('opinion','respond','summary')) THEN 1 ELSE 0 END WHERE wid=$1 AND id=$2")
            .bind(wid).bind(get(msg,"id")?).bind(reason).bind(lead).bind(root).execute(self.connection()).await.map_err(db_error)?;
        Ok(())
    }
    async fn respondents(&mut self, r: &Room, quoted: &Value) -> Result<Vec<String>> {
        let wid = self.context().wid();
        let first:String=sqlx::query_scalar("SELECT m.id FROM app.group_deliveries d JOIN app.group_messages m ON d.wid=m.wid AND d.message_id=m.id
            WHERE d.wid=$1 AND d.task_id=$2 AND d.stage='summary' AND d.status='done' AND m.group_id=$3 AND m.route='discuss' AND m.deleted_at IS NULL
            AND EXISTS(SELECT FROM app.group_deliveries WHERE wid=$1 AND message_id=m.id AND stage='opinion')")
            .bind(wid).bind(quoted["source_task"].as_str()).bind(&r.group).fetch_optional(self.connection()).await.map_err(db_error)?.ok_or_else(||invalid("只能引用本群首次讨论的收尾再碰一轮"))?;
        let replies:Vec<(String,i64)>=sqlx::query_as("SELECT d.bot_id,m.seq FROM app.group_deliveries d JOIN app.group_messages m
            ON m.wid=d.wid AND m.source_task=d.task_id AND m.group_id=d.group_id WHERE d.wid=$1 AND d.message_id=$2 AND d.stage='opinion'
            AND d.status='done' AND m.deleted_at IS NULL AND m.seq<$3 ORDER BY d.legacy_seq,d.id")
            .bind(wid).bind(first).bind(num(quoted,"seq")?).fetch_all(self.connection()).await.map_err(db_error)?;
        Ok(replies
            .into_iter()
            .filter_map(|(bot, seq)| {
                r.member(&bot)
                    .is_some_and(|m| seq > m.joined)
                    .then_some(bot)
            })
            .collect())
    }
    pub(super) async fn group_send(
        &mut self,
        svc: &Services<'_>,
        r: &Room,
        input: &Value,
        a: &Actor<'_>,
        now: i64,
        plan: WorkPlan<'_>,
    ) -> Result<Value> {
        let wid = self.context().wid();
        let group = &r.group;
        let external = a.bot.is_some() && a.task.is_none();
        let joined = r.access(a, false)?;
        let discuss = input["discuss"].as_str();
        if input.get("discuss").is_some() {
            if a.bot.is_some() {
                return Err(error(403, "仅主人能发起讨论"));
            }
            if !matches!(discuss, Some("opinion" | "respond")) {
                return Err(invalid("讨论方式无效"));
            }
            if !input["summaryBotId"].is_null() {
                return Err(invalid("讨论由负责助手收尾，不能另选汇总人"));
            }
        }
        let mentions = ids(input.get("mentions"))?;
        let mut targets = mentions.clone();
        let mut summary = input["summaryBotId"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(|_| text(&input["summaryBotId"], 100))
            .transpose()?;
        if summary.is_some() && (targets.is_empty() || a.bot.is_some()) {
            return Err(invalid("讨论需要显式选择发言人及汇总人"));
        }
        let mut quote = input["quoteId"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(|_| text(&input["quoteId"], 100).map(str::to_string))
            .transpose()?;
        let mut external_delivery = None;
        let mut root = None;
        let mut source = a.task.map(str::to_string);
        if external {
            let delivery:Option<Value>=sqlx::query_scalar("SELECT to_jsonb(d)||jsonb_build_object('route',m.route) FROM app.group_deliveries d JOIN app.group_messages m ON d.wid=m.wid AND d.message_id=m.id
              WHERE d.wid=$1 AND d.group_id=$2 AND d.bot_id=$3 AND d.status='running' AND d.task_id LIKE 'ext:%' AND m.deleted_at IS NULL AND m.seq>$4 AND ($5::text IS NULL OR d.id=$5)
              AND (d.stage<>'board' OR $5 IS NOT NULL)
              ORDER BY d.legacy_seq,d.id LIMIT 1 FOR UPDATE OF d")
                .bind(wid).bind(group).bind(a.bot).bind(joined).bind(input["deliveryId"].as_str()).fetch_optional(self.connection()).await.map_err(db_error)?;
            if let Some(d) = delivery {
                if d["stage"] == "board"
                    && (!mentions.is_empty() || !ids(input.get("fileIds"))?.is_empty())
                {
                    return Err(invalid("工作板提醒只能回复文字"));
                }
                if d["route"] == "discuss"
                    && (!mentions.is_empty() || !ids(input.get("fileIds"))?.is_empty())
                {
                    return Err(invalid("讨论只可回复一条文字，请勿点名或附带文件"));
                }
                external_delivery = Some(get(&d, "id")?.to_string());
                root = Some(get(&d, "root_id")?.to_string());
                source = Some(get(&d, "task_id")?.to_string());
                quote = Some(get(&d, "message_id")?.to_string())
            } else {
                if !input["deliveryId"].is_null() {
                    return Err(error(409, "投递已结束"));
                }
                let notice:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM app.group_deliveries
                    WHERE wid=$1 AND group_id=$2 AND bot_id=$3 AND status='running' AND stage='board')")
                    .bind(wid).bind(group).bind(a.bot).fetch_one(self.connection()).await.map_err(db_error)?;
                if notice {
                    return Err(error(409, "回复工作板提醒请指定 deliveryId"));
                }
                let last:String=sqlx::query_scalar("SELECT root_id FROM app.group_messages WHERE wid=$1 AND group_id=$2 AND deleted_at IS NULL AND seq>$3 ORDER BY seq DESC LIMIT 1")
                    .bind(wid).bind(group).bind(joined).fetch_optional(self.connection()).await.map_err(db_error)?.ok_or_else(||error(409,"群里还没有可回复的消息"))?;
                if sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT FROM app.group_messages WHERE wid=$1 AND root_id=$2 AND route='discuss')").bind(wid).bind(&last).fetch_one(self.connection()).await.map_err(db_error)?{
                    return Err(error(409,"本轮没有待回复的讨论投递"))
                }
                root = Some(last)
            }
        }
        let quoted: Value = if let Some(q) = &quote {
            sqlx::query_scalar("SELECT to_jsonb(m) FROM app.group_messages m WHERE wid=$1 AND group_id=$2 AND id=$3 AND seq>$4 AND deleted_at IS NULL")
                .bind(wid).bind(group).bind(q).bind(joined).fetch_optional(self.connection()).await.map_err(db_error)?.ok_or_else(||invalid("引用消息不在本群"))?
        } else {
            Value::Null
        };
        let lead = r.lead.as_deref();
        if a.bot.is_none() && (input["assign"] == true || discuss == Some("respond")) {
            let later:Option<Value>=sqlx::query_scalar("SELECT to_jsonb(m) FROM app.group_messages m WHERE wid=$1 AND group_id=$2 AND sender_id IS NULL AND deleted_at IS NULL AND seq>$3 ORDER BY seq LIMIT 1")
                .bind(wid).bind(group).bind(quoted["seq"].as_i64()).fetch_optional(self.connection()).await.map_err(db_error)?;
            let moved = || error(409, "这条收尾已经有后续了，请看最新消息");
            if input["assign"] == true
                && let Some(l) = &later
            {
                if l["quote_id"].as_str() != quote.as_deref()
                    || decode(get(l, "mentions")?)? != json!(mentions)
                {
                    return Err(moved());
                }
                return Ok(response(l));
            }
            if discuss == Some("respond") {
                let q = quote
                    .as_deref()
                    .ok_or_else(|| invalid("再碰一轮需要引用本群的首次讨论收尾"))?;
                if let Some(prior)=sqlx::query_scalar::<_,Value>("SELECT to_jsonb(m) FROM app.group_messages m WHERE wid=$1 AND group_id=$2 AND quote_id=$3 AND route='discuss'
                    AND EXISTS(SELECT FROM app.group_deliveries d WHERE d.wid=m.wid AND d.message_id=m.id AND d.stage='respond')")
                    .bind(wid).bind(group).bind(q).fetch_optional(self.connection()).await.map_err(db_error)?{return Ok(response(&prior))}
                if later.is_some() {
                    return Err(moved());
                }
                targets = self.respondents(r, &quoted).await?;
            }
        }
        if let Some(mode) = discuss {
            let lead = r.check_discuss()?;
            if mode == "opinion" && targets.is_empty() {
                targets = r.members.iter().map(|m| m.id.clone()).collect()
            }
            targets.retain(|id| id != lead);
            if mode == "opinion" && !mentions.is_empty() && targets.iter().any(|id| !r.speaker(id))
            {
                return Err(error(409, "被点名的助手已离群或暂不可用，请重新选择"));
            }
            targets.retain(|id| r.speaker(id));
            if targets.is_empty() {
                return Err(invalid("至少需要一位可用的发言成员"));
            }
            summary = Some(lead);
        } else {
            r.candidates(&targets)?;
            if let Some(bot) = summary {
                r.candidates(&[bot.to_owned()])?
            }
        }
        let files = ids(input.get("fileIds"))?;
        if files.len() > 5 {
            return Err(invalid("每条消息最多五个附件"));
        }
        let mut content = if files.is_empty() {
            text(&input["content"], 16000)?
        } else {
            optional(&input["content"], 16000)?
        }
        .to_string();
        let mut ancestor = None;
        if let Some(task) = a.task {
            let origin = self.group_origin(svc.port, task).await?;
            ancestor = Some(origin.ancestor);
            root = origin.root;
            if origin.execution {
                content = self
                    .public_reply(svc, r, origin.group.as_deref(), &content)
                    .await?;
                if quote.is_none() {
                    quote=sqlx::query_scalar("SELECT message_id FROM app.group_deliveries WHERE wid=$1 AND task_id=$2 AND group_id=$3")
                        .bind(wid).bind(task).bind(group).fetch_optional(self.connection()).await.map_err(db_error)?
                }
            }
        }
        let root = if let Some(root) = root {
            root
        } else {
            let root = Uuid::new_v4().to_string();
            sqlx::query("INSERT INTO app.group_roots VALUES($1,$2,0,0,$3,0)")
                .bind(wid)
                .bind(&root)
                .bind(a.session)
                .execute(self.connection())
                .await
                .map_err(db_error)?;
            if let Some(task) = ancestor {
                sqlx::query("INSERT INTO app.group_task_origins VALUES($1,$2,$3,$4,0)")
                    .bind(wid)
                    .bind(task)
                    .bind(&root)
                    .bind(group)
                    .execute(self.connection())
                    .await
                    .map_err(db_error)?;
            }
            root
        };
        if !sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT FROM app.group_roots WHERE wid=$1 AND id=$2 AND stopped=0)",
        )
        .bind(wid)
        .bind(&root)
        .fetch_one(self.connection())
        .await
        .map_err(db_error)?
        {
            return Err(invalid("接力已停止"));
        }
        let automatic = if a.bot.is_none() && targets.is_empty() {
            quoted["sender_id"]
                .as_str()
                .filter(|b| r.member(b).is_some())
                .or(lead)
        } else {
            None
        };
        let route = if discuss.is_some() {
            "discuss"
        } else if !targets.is_empty() {
            "explicit"
        } else if automatic.is_some() {
            "selected"
        } else {
            "quiet"
        };
        let author = a
            .bot
            .and_then(|id| r.member(id))
            .map_or("我", |m| m.bot.name.as_str());
        let id = Uuid::new_v4().to_string();
        let route_work = if a.bot.is_none() {
            self.resolve_work(r, input, &quoted, plan, now).await?
        } else {
            WorkDecision::None
        };
        let msg:Value=sqlx::query_scalar("INSERT INTO app.group_messages AS m(wid,id,group_id,root_id,sender_id,author,content,mentions,quote_id,route,note,source_task,created_at,return_pending)
            VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,'',$11,$12,0) RETURNING to_jsonb(m)")
            .bind(wid).bind(&id).bind(group).bind(&root).bind(a.bot).bind(author).bind(content).bind(if discuss==Some("respond"){"[]".to_owned()}else{json!(mentions).to_string()})
            .bind(quote).bind(route).bind(source).bind(now).fetch_one(self.connection()).await.map_err(db_error)?;
        for file in files {
            if sqlx::query("UPDATE app.group_files SET message_id=$5 WHERE wid=$1 AND group_id=$2 AND session_id=$3 AND id=$4 AND message_id IS NULL")
                .bind(wid).bind(group).bind(a.session).bind(file).bind(&id).execute(self.connection()).await.map_err(db_error)?.rows_affected()!=1{return Err(invalid("附件不属于这条群消息"))}
        }
        sqlx::query("UPDATE app.native_groups SET updated_at=$3 WHERE wid=$1 AND id=$2")
            .bind(wid)
            .bind(group)
            .bind(now)
            .execute(self.connection())
            .await
            .map_err(db_error)?;
        if let Some(bot) = automatic {
            self.enqueue_group(&msg, bot, "reply", None).await?;
        }
        if let Some(sender) = a.bot {
            self.handoff(&msg, sender, &targets, lead).await?;
            if targets.iter().any(|id| id != sender) {
                self.track_handoff(group, &root, &id, now).await?;
            }
        } else {
            for target in &targets {
                self.enqueue_group(
                    &msg,
                    target,
                    discuss.unwrap_or(if summary.is_some() {
                        "opinion"
                    } else {
                        "reply"
                    }),
                    None,
                )
                .await?;
            }
        }
        if let Some(bot) = summary {
            self.enqueue_group(&msg, bot, "summary", None).await?;
        }
        if let Some(d) = external_delivery {
            sqlx::query("UPDATE app.group_deliveries SET status='done',detail='' WHERE wid=$1 AND id=$2 AND status='running'").bind(wid).bind(d).execute(self.connection()).await.map_err(db_error)?;
        }
        let mut result = response(&msg);
        if a.bot.is_none() {
            if let Some(work) = self
                .apply_work(group, &root, &id, route_work, input, now)
                .await?
            {
                result["workId"] = json!(work);
            }
        }
        if external {
            result["seq"] = msg["seq"].clone()
        }
        Ok(result)
    }
}
