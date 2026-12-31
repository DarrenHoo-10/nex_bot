use super::*;
impl PgWrite {
    /// The D23 claim checks the stored result and round under the dispatch
    /// lock. The claim and the group delivery must commit together.
    pub async fn queue_group_dispatch(&mut self, port: &Port, dispatch: &Value) -> Result<bool> {
        trusted(self.context())?;
        let group = get(dispatch, "group_id")?;
        let bot = get(dispatch, "bot_id")?;
        let message = get(dispatch, "group_message_id")?;
        let root = get(dispatch, "group_root_id")?;
        let id = get(dispatch, "id")?;
        let sent = num(dispatch, "sent_at")?;
        let wid = self.context().wid();
        let msg:Option<Value>=sqlx::query_scalar("SELECT to_jsonb(m) FROM app.group_messages m JOIN app.group_roots r ON m.wid=r.wid AND m.root_id=r.id
            JOIN app.native_groups g ON m.wid=g.wid AND m.group_id=g.id WHERE m.wid=$1 AND m.id=$2 AND m.group_id=$3 AND m.root_id=$4
            AND m.deleted_at IS NULL AND r.stopped=0 AND g.archived=0 AND g.lead_bot_id=$5")
            .bind(wid).bind(message).bind(group).bind(root).bind(bot).fetch_optional(self.connection()).await.map_err(db_error)?;
        let Some(msg) = msg.filter(|_| dispatch["delivered_at"].is_null()) else {
            return Ok(false);
        };
        if self
            .room(port, group)
            .await?
            .member(bot)
            .is_none_or(|b| b.bot.external)
        {
            return Ok(false);
        }
        let prior:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM app.group_deliveries WHERE wid=$1 AND dispatch_id=$2 AND dispatch_sent_at=$3 AND bot_id=$4)")
            .bind(wid).bind(id).bind(sent).bind(bot).fetch_one(self.connection()).await.map_err(db_error)?;
        if prior
            || !port
                .dispatch(
                    self,
                    group,
                    "claim-review",
                    json!({"id":id,"botId":bot,"sentAt":sent,"rootId":root,"messageId":message}),
                )
                .await?
        {
            return Ok(false);
        }
        if !self
            .enqueue_group(
                &msg,
                bot,
                &format!("review:{}", Uuid::new_v4()),
                Some((id, sent)),
            )
            .await?
        {
            // Never commit a claim without the corresponding delivery.
            return Err(CoreError::Conflict);
        }
        Ok(true)
    }
    /// D07 calls this in its withdrawal transaction. No deleted task may remain
    /// the source of a queued reply, a worker assignment or a cached projection.
    pub async fn group_messages_deleted(
        &mut self,
        port: &Port,
        group: &str,
        messages: &[String],
    ) -> Result<()> {
        trusted(self.context())?;
        let wid = self.context().wid();
        for id in messages {
            // Wait for the withdrawal and serialize work cleanup with this group's writers.
            let (root, owner, deleted): (String, bool, bool) = sqlx::query_as(
                "SELECT m.root_id,m.sender_id IS NULL,m.deleted_at IS NOT NULL FROM app.group_messages m
                 JOIN app.native_groups g ON (g.wid,g.id)=(m.wid,m.group_id)
                 WHERE m.wid=$1 AND m.group_id=$2 AND m.id=$3 FOR UPDATE OF m,g",
            )
            .bind(wid)
            .bind(group)
            .bind(id)
            .fetch_optional(self.connection())
            .await
            .map_err(db_error)?
            .ok_or(CoreError::NotFound)?;
            if !deleted {
                return Err(CoreError::NotFound);
            }
            let deliveries:Vec<String>=sqlx::query_scalar("SELECT id FROM app.group_deliveries WHERE wid=$1 AND group_id=$2 AND message_id=$3 AND status IN ('waiting','queued','running')")
                .bind(wid).bind(group).bind(id).fetch_all(self.connection()).await.map_err(db_error)?;
            for d in deliveries {
                self.cancel_deliveries(port, group, None, None, Some(&d))
                    .await?
            }
            port.dispatch(
                self,
                group,
                "withdraw",
                json!({"rootId":root,"messageId":id}),
            )
            .await?;
            if owner {
                self.end_group_work(port, group, Some(&root)).await?
            }
        }
        self.board_forget_messages(group, messages).await?;
        self.forget_work_messages(group, messages).await?;
        self.invalidate_group(port, group, false).await
    }
    async fn transfer_answer(
        &mut self,
        port: &Port,
        group: &str,
        lead: &str,
        row: &PendingAnswer,
    ) -> Result<Option<String>> {
        let wid = self.context().wid();
        let state:Option<(bool,bool)>=sqlx::query_as("SELECT m.deleted_at IS NULL AND r.stopped=0, EXISTS(
            SELECT FROM app.group_dispatch_waits w WHERE w.wid=m.wid AND w.group_id=m.group_id AND w.message_id=m.id AND w.root_id=m.root_id AND w.bot_id=$5)
            FROM app.group_messages m JOIN app.group_roots r ON r.wid=m.wid AND r.id=m.root_id
            WHERE m.wid=$1 AND m.group_id=$2 AND m.id=$3 AND m.sender_id IS NULL AND m.quote_id=$4")
            .bind(wid).bind(group).bind(&row.answer).bind(&row.message).bind(&row.bot).fetch_optional(self.connection()).await.map_err(db_error)?;
        let Some((valid, waiting)) = state else {
            return Ok(None);
        };
        let deliveries:Vec<(String,String)>=sqlx::query_as("SELECT id,status FROM app.group_deliveries
            WHERE wid=$1 AND group_id=$2 AND message_id=$3 AND bot_id=$4 AND (stage='reply' OR stage LIKE 'consent:%')
            AND status IN ('queued','running') ORDER BY legacy_seq DESC FOR UPDATE")
            .bind(wid).bind(group).bind(&row.answer).bind(&row.bot).fetch_all(self.connection()).await.map_err(db_error)?;
        let mut moved = valid && waiting;
        for (index, (id, status)) in deliveries.into_iter().enumerate() {
            let next = valid && !waiting && index == 0;
            if !next || status == "running" {
                self.cancel_deliveries(port, group, None, None, Some(&id))
                    .await?;
            }
            if next {
                moved=sqlx::query("UPDATE app.group_deliveries d SET bot_id=$3,status='queued',task_id=NULL,attempt=attempt+$4,detail='',external_unread=0
                    WHERE d.wid=$1 AND d.id=$2 AND d.status IN ('queued','stopped') AND NOT EXISTS(
                    SELECT FROM app.group_deliveries x WHERE x.wid=d.wid AND x.message_id=d.message_id AND x.stage=d.stage AND x.bot_id=$3 AND x.id<>d.id)")
                    .bind(wid).bind(&id).bind(lead).bind(i64::from(status=="running")).execute(self.connection()).await.map_err(db_error)?.rows_affected()==1;
                if !moved {
                    self.cancel_deliveries(port, group, None, None, Some(&id))
                        .await?;
                }
            }
        }
        Ok(moved.then(|| row.answer.clone()))
    }
    pub(super) async fn transfer_group_work(
        &mut self,
        port: &Port,
        r: &Room,
        lead: &str,
    ) -> Result<()> {
        let wid = self.context().wid();
        let group = &r.group;
        let waits: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM app.group_dispatch_waits WHERE wid=$1 AND group_id=$2)",
        )
        .bind(wid)
        .bind(group)
        .fetch_one(self.connection())
        .await
        .map_err(db_error)?;
        if r.member(lead).is_none_or(|m| m.bot.external)
            && (waits || port.dispatch(self, group, "has-open", Value::Null).await?)
        {
            return Err(error(409, "群协作进行中，请选择本地负责助手"));
        }
        let mut answers = Vec::new();
        for row in port.pending_answers(self, group).await? {
            let reference = self.transfer_answer(port, group, lead, &row).await?;
            answers.push(json!({"id":row.id,"answerRef":reference}));
        }
        let cancel:Vec<String>=sqlx::query_scalar("SELECT id FROM app.group_deliveries WHERE wid=$1 AND group_id=$2 AND bot_id<>$3
            AND ((dispatch_id IS NOT NULL AND status IN ('waiting','queued','running')) OR (stage LIKE 'consent:%' AND status='running')) ORDER BY legacy_seq FOR UPDATE")
            .bind(wid).bind(group).bind(lead).fetch_all(self.connection()).await.map_err(db_error)?;
        for id in cancel {
            self.cancel_deliveries(port, group, None, None, Some(&id))
                .await?;
        }
        // Only open work moves to the new lead. Finished results stay with the original bot.
        if !port
            .dispatch(
                self,
                group,
                "transfer",
                json!({"leadId":lead,"answers":answers}),
            )
            .await?
        {
            return Err(CoreError::Conflict);
        }
        sqlx::query("UPDATE app.group_dispatch_waits SET bot_id=$3 WHERE wid=$1 AND group_id=$2")
            .bind(wid)
            .bind(group)
            .bind(lead)
            .execute(self.connection())
            .await
            .map_err(db_error)?;
        sqlx::query("UPDATE app.group_deliveries SET bot_id=$3 WHERE wid=$1 AND group_id=$2 AND stage LIKE 'consent:%' AND status='queued'")
            .bind(wid).bind(group).bind(lead).execute(self.connection()).await.map_err(db_error)?;
        Ok(())
    }
    pub async fn retire_group_lead(&mut self, port: &Port, bot: &str) -> Result<()> {
        trusted(self.context())?;
        let groups: Vec<String> = sqlx::query_scalar(
            "SELECT group_id FROM app.group_members WHERE wid=$1 AND bot_id=$2 ORDER BY group_id",
        )
        .bind(self.context().wid())
        .bind(bot)
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?;
        for id in groups {
            let mut room = self.room(port, &id).await?;
            self.board_release_bot(&id, bot).await?;
            if room.lead.as_deref() == Some(bot) {
                room.members.retain(|m| m.id != bot);
                if let Some(lead) = room.select_lead(None)? {
                    self.transfer_summaries(port, &id, &lead).await?
                }
                self.end_group_work(port, &id, None).await?;
            }
            self.cancel_deliveries(port, &id, None, Some(bot), None)
                .await?
        }
        self.notify_on_commit(DRAIN);
        Ok(())
    }
    /// D23 calls this inside `team_bot_command("decide")` when answering a group dispatch.
    /// Verifies the group, lead bot and quoted dispatch card are still live before delegating
    /// to D13's owner `send` command.
    pub async fn group_dispatch_answer(
        &mut self,
        svc: &Services<'_>,
        group: &str,
        bot: &str,
        quote: &str,
        client_id: &str,
        answer: &str,
    ) -> Result<String> {
        match self.context().principal() {
            Principal::User(id) if id == "local-owner" => {
                self.context().session().ok_or(CoreError::Unauthorized)?;
            }
            _ => return Err(error(403, "群聊不属于此账号")),
        }
        let unavailable = || error(409, "这段对话已经结束，请直接在对话里回复");
        let r = match self.room(svc.port, group).await {
            Ok(r) => r,
            Err(e) if e == error(404, GROUP_MISSING) => return Err(unavailable()),
            Err(e) => return Err(e),
        };
        if r.archived()
            || r.lead.as_deref() != Some(bot)
            || r.member(bot).is_none_or(|m| m.bot.external)
        {
            return Err(unavailable());
        }
        let card_live: bool = sqlx::query_scalar(
            "SELECT EXISTS(
                SELECT FROM app.native_groups g
                JOIN app.group_messages m ON m.wid=g.wid AND m.group_id=g.id
                WHERE g.wid=$1 AND g.id=$2 AND g.lead_bot_id=$3 AND g.archived=0
                  AND m.id=$4 AND m.deleted_at IS NULL
            )",
        )
        .bind(self.context().wid())
        .bind(group)
        .bind(bot)
        .bind(quote)
        .fetch_one(self.connection())
        .await
        .map_err(db_error)?;
        if !card_live {
            return Err(unavailable());
        }
        let sent = self
            .group_command(
                svc,
                "send",
                &json!({
                    "groupId": group,
                    "mentions": [bot],
                    "quoteId": quote,
                    "clientId": client_id,
                    "content": answer,
                }),
            )
            .await?;
        Ok(get(&sent, "id")?.to_owned())
    }
}

impl PgWrite {
    /// A card belongs to the lead's live delivery. Quiet progress must not
    /// trigger another delivery or consume the lead's eventual reply.
    pub async fn group_dispatch_card(&mut self, svc: &Services<'_>, v: &Value) -> Result<String> {
        let now = self.group_now().await?;
        let group = get(v, "groupId")?;
        let task = get(v, "taskId")?;
        let bot = get(v, "botId")?;
        let root = get(v, "rootId")?;
        let room = self.room(svc.port, group).await?;
        let member = room.member(bot).ok_or(CoreError::Forbidden)?;
        if room.archived() || member.bot.external || room.lead.as_deref() != Some(bot) {
            return Err(CoreError::Forbidden);
        }
        let wid = self.context().wid();
        let live:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM app.group_deliveries d JOIN app.group_roots r ON (r.wid,r.id)=(d.wid,d.root_id)
         JOIN app.group_messages m ON (m.wid,m.id,m.group_id,m.root_id)=(d.wid,d.message_id,d.group_id,d.root_id)
         JOIN app.tasks t ON (t.wid,t.id,t.bot_id)=(d.wid,d.task_id,d.bot_id)
         WHERE d.wid=$1 AND d.group_id=$2 AND d.root_id=$3 AND d.bot_id=$4 AND d.task_id=$5 AND d.status='running' AND t.ended_at IS NULL AND m.deleted_at IS NULL AND r.stopped=0)")
           .bind(wid).bind(group).bind(root).bind(bot).bind(task).fetch_one(self.connection()).await.map_err(db_error)?;
        if !live {
            return Err(CoreError::Forbidden);
        }
        self.ensure_work(group, root, now).await?;
        let raw = get(v, "title")?;
        let redacted = self.vault_redact(svc.key, raw).await?;
        let content = dispatch_card_content(raw, &redacted, !room.outsiders().is_empty(), |s| {
            svc.port.public_prose(s)
        });
        let id = Uuid::new_v4().to_string();
        sqlx::query("INSERT INTO app.group_messages(wid,id,group_id,root_id,sender_id,author,content,mentions,route,note,created_at,return_pending)
            VALUES($1,$2,$3,$4,$5,$6,$7,'[]','quiet','',$8,0)").bind(wid).bind(&id).bind(group).bind(root).bind(bot).bind(&member.bot.name).bind(&content).bind(now).execute(self.connection()).await.map_err(db_error)?;
        sqlx::query("UPDATE app.native_groups SET updated_at=$3 WHERE wid=$1 AND id=$2")
            .bind(wid)
            .bind(group)
            .bind(now)
            .execute(self.connection())
            .await
            .map_err(db_error)?;
        Ok(id)
    }
}
