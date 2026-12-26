use super::*;
impl PgWrite {
    pub(super) async fn match_external_reply(
        &mut self,
        port: &Port,
        bot: &str,
        reply: &str,
        v: &Value,
    ) -> Result<()> {
        let explicit = v
            .get("replyTo")
            .filter(|x| !x.is_null())
            .or_else(|| v.get("replyToMessageId").filter(|x| !x.is_null()))
            .or_else(|| v.get("replyToSeq"));
        let reference = match explicit {
            Some(Value::String(s)) => Some(s.trim().to_owned()),
            Some(n) if n.is_number() && integer(n).is_some() => Some(n.to_string()),
            Some(_) => return Ok(()),
            None => None,
        };
        let wid = self.context().wid();
        let Some((call,msg,seq,at))=sqlx::query_as::<_,(String,String,i64,i64)>("SELECT call_id,message_id,message_seq,created_at FROM app.external_bot_delegations WHERE wid=$1 AND bot_id=$2 AND closed_at IS NULL AND reply_id IS NULL
 AND ($3::text IS NULL OR message_id=$3 OR message_seq::text=$3) ORDER BY message_seq LIMIT 1 FOR UPDATE")
 .bind(wid).bind(bot).bind(&reference).fetch_optional(self.connection()).await.map_err(db_error)? else{return Ok(())};
        if at + DAY <= self.external_now().await?
            || port.mail(self, bot, Mail::Visible(&msg)).await?.is_null()
        {
            return Ok(());
        }
        if reference.is_none() && port.mail(self, bot, Mail::Intervening(seq)).await? != false {
            return Ok(());
        }
        sqlx::query("UPDATE app.external_bot_delegations SET reply_id=$3 WHERE wid=$1 AND call_id=$2 AND reply_id IS NULL AND closed_at IS NULL").bind(wid).bind(call).bind(reply).execute(self.connection()).await.map_err(db_error)?;
        self.notify_on_commit(SWEEP);
        Ok(())
    }
    pub async fn external_notice(
        &mut self,
        svc: &Services<'_>,
        bot: &str,
        content: &str,
        source: &str,
    ) -> Result<Value> {
        self.lock_workflow().await?;
        trusted(self.context())?;
        if !(source.starts_with("secret-submit:") || source.starts_with("secret-dismiss:")) {
            return Err(CoreError::Forbidden);
        }
        self.publish_external(svc, bot, content, source, None).await
    }
    pub async fn external_owner_message(
        &mut self,
        svc: &Services<'_>,
        bot: &str,
        content: &str,
        client: &str,
    ) -> Result<Value> {
        self.lock_workflow().await?;
        owner(self, "无权发送消息")?;
        let source = format!("agent-input:{bot}:{client}");
        let msg = self
            .publish_external(svc, bot, content, &source, None)
            .await?;
        Ok(
            json!({"taskId":null,"conversationId":msg["conversationId"],"messageId":msg["messageId"]}),
        )
    }
    async fn publish_external(
        &mut self,
        svc: &Services<'_>,
        bot: &str,
        content: &str,
        source: &str,
        from: Option<(&str, &str)>,
    ) -> Result<Value> {
        let ext = self
            .ext_row(bot)
            .await?
            .filter(|r| r["status"] == "active")
            .ok_or_else(|| error(404, "目标外部助手不存在或已停用"))?;
        let role = if source.starts_with("secret-") {
            "system"
        } else {
            "user"
        };
        let body = if let Some((_, name)) = from {
            format!("[来自 NexBot 助手「{name}」的消息]\n{content}")
        } else {
            content.to_string()
        };
        let mut msg = svc
            .port
            .mail(
                self,
                bot,
                Mail::Publish {
                    role,
                    content: &body,
                    source,
                    sender: from.map(|s| s.0),
                    files: &[],
                },
            )
            .await?;
        if msg["duplicate"] != true {
            let p = Payload::Chat {
                bot_id: bot,
                chat_id: "dm",
                group_id: None,
                message_id: Some(get(&msg, "messageId")?),
                from_bot_id: from.map(|s| s.0),
                from_bot_name: from.map(|s| s.1),
                preview: Some(prefix(&body, 400)),
            };
            self.external_wake(svc, bot, source, &p, false).await?;
            self.notify_on_commit(SIGNAL);
        }
        msg["platform"] = ext["platform"].clone();
        msg["targetName"] = ext["bot_name"].clone();
        Ok(msg)
    }
    pub(super) async fn peer(
        &mut self,
        svc: &Services<'_>,
        bot: &Bot,
        target: &str,
        v: &Value,
    ) -> Result<Value> {
        if target == bot.id {
            return Err(invalid("不能给自己发消息"));
        }
        let op = optional(&v["opKey"], 120)?;
        let op = if op.is_empty() { id() } else { op.into() };
        let content = text(&v["text"], 16000)?;
        let name:String=sqlx::query_scalar("SELECT to_jsonb(b)->>'name' FROM app.bots b WHERE wid=$1 AND id=$2 AND status='active' AND owner_user_id='local-owner' FOR SHARE").bind(self.context().wid()).bind(target).fetch_optional(self.connection()).await.map_err(db_error)?.ok_or_else(||error(404,"目标助手不存在或已停用"))?;
        if self.ext_row(target).await?.is_some() {
            let key = format!("ext-peer:{}:{target}:{op}", bot.id);
            let m = self
                .publish_external(svc, target, content, &key, Some((&bot.id, &bot.name)))
                .await?;
            return Ok(
                json!({"ok":true,"targetBotId":target,"targetName":name,"external":true,"platform":m["platform"],"messageId":m["messageId"],"seq":m["seq"],"duplicate":m["duplicate"]==true}),
            );
        }
        let client = prefix(&format!("ext-bot:{}:{op}", bot.id), 180);
        let label = format!("[来自外部助手「{}」的消息]\n{content}", bot.name);
        let m = svc
            .port
            .mail(
                self,
                target,
                Mail::Start {
                    client: &client,
                    content: &label,
                },
            )
            .await?;
        Ok(
            json!({"ok":true,"targetBotId":target,"targetName":name,"external":false,"taskId":m["taskId"],"conversationId":m["conversationId"],"messageId":m["messageId"],"status":"running"}),
        )
    }
    /// D08 calls this in the same transaction as the originating tool receipt.
    pub async fn delegate_external(
        &mut self,
        svc: &Services<'_>,
        call: &str,
        task: &str,
        sender: &str,
        target: &str,
        message: &str,
    ) -> Result<Value> {
        trusted(self.context())?;
        let now = self.ext_lock().await?;
        let wid = self.context().wid();
        let (name,conversation,session):(String,String,String)=sqlx::query_as("SELECT to_jsonb(b)->>'name',t.conversation_id,to_jsonb(t)->>'authorized_session_id'
 FROM app.tasks t JOIN app.bots b ON (b.wid,b.id)=(t.wid,t.bot_id)
 WHERE t.wid=$1 AND t.id=$2 AND t.bot_id=$3 AND t.ended_at IS NULL AND b.status='active' AND NOT EXISTS(SELECT FROM app.group_task_origins g WHERE g.wid=t.wid AND g.task_id=t.id AND g.execution=1) FOR SHARE")
 .bind(wid).bind(task).bind(sender).fetch_optional(self.connection()).await.map_err(db_error)?.ok_or_else(||invalid("此任务无法委派外部助手"))?;
        let label = text(&json!(message), 16000)?.to_string();
        let m = self
            .publish_external(
                svc,
                target,
                &label,
                &format!("ext-a2a:{target}:{call}"),
                Some((sender, &name)),
            )
            .await?;
        let dot = m["platform"] == "dot";
        let wait = if dot { 0 } else { 45000 };
        let msg = get(&m, "messageId")?;
        let saved=sqlx::query("INSERT INTO app.external_bot_delegations(wid,call_id,bot_id,sender_id,conversation_id,session_id,message_id,message_seq,created_at,wait_until)
 VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10) ON CONFLICT(wid,call_id) DO UPDATE SET call_id=excluded.call_id
 WHERE (external_bot_delegations.bot_id,external_bot_delegations.message_id,external_bot_delegations.sender_id,external_bot_delegations.conversation_id)=(excluded.bot_id,excluded.message_id,excluded.sender_id,excluded.conversation_id)")
 .bind(wid).bind(call).bind(target).bind(sender).bind(&conversation).bind(session).bind(msg).bind(num(&m,"seq")?).bind(now).bind(now+wait).execute(self.connection()).await.map_err(db_error)?;
        if saved.rows_affected() != 1 {
            return Err(CoreError::Conflict);
        }
        let name = get(&m, "targetName")?;
        let result = if dot {
            format!(
                "消息已送达 {name} 的收件箱（定时巡检模式，对方下次巡检后将自动回复到对应对话）。"
            )
        } else {
            format!(
                "消息已送达 {name} 并触发唤醒；对方暂未在等待窗口内回复，收到回复后会通知你继续处理。"
            )
        };
        Ok(
            json!({"agentId":target,"name":name,"external":true,"platform":m["platform"],"status":"delivered","async":true,"messageId":msg,"result":result}),
        )
    }
    pub async fn take_external_reply(
        &mut self,
        port: &Port,
        call: &str,
        target: &str,
    ) -> Result<Option<Value>> {
        self.lock_workflow().await?;
        trusted(self.context())?;
        let wid = self.context().wid();
        let reply:Option<String>=sqlx::query_scalar("SELECT reply_id FROM app.external_bot_delegations WHERE wid=$1 AND call_id=$2 AND bot_id=$3 AND closed_at IS NULL AND reply_id IS NOT NULL FOR UPDATE")
 .bind(wid).bind(call).bind(target).fetch_optional(self.connection()).await.map_err(db_error)?;
        let Some(reply) = reply else { return Ok(None) };
        let Some(ext) = self.ext_row(target).await? else {
            return Ok(None);
        };
        let name = get(&ext, "bot_name")?;
        let body = port.mail(self, target, Mail::Visible(&reply)).await?;
        let Some(content) = body.as_str() else {
            return Ok(None);
        };
        self.close_external_delegation(call).await?;
        Ok(Some(
            json!({"agentId":target,"name":name,"external":true,"platform":ext["platform"],"status":"succeeded","messageId":reply,"result":material(name,content)}),
        ))
    }
    async fn close_external_delegation(&mut self, call: &str) -> Result<()> {
        sqlx::query("UPDATE app.external_bot_delegations SET closed_at=floor(extract(epoch FROM clock_timestamp())*1000) WHERE wid=$1 AND call_id=$2 AND closed_at IS NULL").bind(self.context().wid()).bind(call).execute(self.connection()).await.map_err(db_error)?;
        Ok(())
    }
    pub async fn sweep_delegations(&mut self, port: &Port, restart: bool) -> Result<()> {
        trusted(self.context())?;
        let now = self.ext_lock().await?;
        let wid = self.context().wid();
        let due:Vec<Value>=sqlx::query_scalar("SELECT to_jsonb(d)||jsonb_build_object('name',coalesce(nullif(to_jsonb(b)->>'name',''),'外部助手')) FROM app.external_bot_delegations d LEFT JOIN app.bots b ON (b.wid,b.id)=(d.wid,d.bot_id)
 WHERE d.wid=$1 AND closed_at IS NULL AND ((reply_id IS NOT NULL AND ($3 OR coalesce(wait_until,0)<=$2)) OR d.created_at<=$2::bigint-86400000) ORDER BY d.created_at,d.message_seq LIMIT 50 FOR UPDATE OF d SKIP LOCKED")
 .bind(wid).bind(now).bind(restart).fetch_all(self.connection()).await.map_err(db_error)?;
        for r in due {
            let call = get(&r, "call_id")?;
            let sender = get(&r, "sender_id")?;
            let conversation = get(&r, "conversation_id")?;
            let name = get(&r, "name")?;
            let state:Option<bool>=sqlx::query_scalar("SELECT EXISTS(SELECT FROM app.tasks t WHERE t.wid=c.wid AND t.conversation_id=c.id AND t.ended_at IS NULL) FROM app.conversations c JOIN app.bots b ON (b.wid,b.id)=(c.wid,c.bot_id)
 WHERE c.wid=$1 AND c.id=$2 AND c.bot_id=$3 AND c.status='open' AND b.status='active' AND NOT EXISTS(SELECT FROM app.agent_jobs j WHERE j.wid=c.wid AND j.conversation_id=c.id AND j.stopped_at IS NOT NULL)
 AND NOT EXISTS(SELECT FROM app.tasks t JOIN app.group_task_origins o ON (o.wid,o.task_id)=(t.wid,t.id) AND o.execution=1 WHERE t.wid=c.wid AND t.conversation_id=c.id) FOR UPDATE OF c")
 .bind(wid).bind(conversation).bind(sender).fetch_optional(self.connection()).await.map_err(db_error)?;
            if let Some(busy) = state {
                let notice = r["reply_id"].is_null();
                let content = if notice {
                    format!("外部 Bot「{name}」超过 24 小时未回复，本次委派已结束。")
                } else {
                    if busy {
                        continue;
                    }
                    let reply = port
                        .mail(
                            self,
                            get(&r, "bot_id")?,
                            Mail::Visible(get(&r, "reply_id")?),
                        )
                        .await?;
                    let Some(body) = reply.as_str() else {
                        self.close_external_delegation(call).await?;
                        continue;
                    };
                    material(name, body)
                };
                if port
                    .mail(
                        self,
                        sender,
                        Mail::Return {
                            conversation,
                            session: get(&r, "session_id")?,
                            source: &format!("ext-return:{call}"),
                            content: &content,
                            notice,
                        },
                    )
                    .await?
                    != true
                {
                    continue;
                }
            }
            self.close_external_delegation(call).await?
        }
        Ok(())
    }
}
