use super::*;
impl PgWrite {
    /// D23 calls this with the dispatch row locked. Only the current sent_at can claim
    /// a review. The corresponding D23 update is in this very same transaction.
    pub async fn queue_group_dispatch(&mut self, port: &Port, dispatch: &Value) -> Result<bool> {
        trusted(self.context())?;
        self.lock_workflow().await?;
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
        let Some(msg) =
            msg.filter(|_| dispatch["status"] == "reviewing" && dispatch["delivered_at"].is_null())
        else {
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
        let prior:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM app.group_deliveries WHERE wid=$1 AND dispatch_id=$2 AND dispatch_sent_at=$3 AND bot_id=$4 AND status<>'stopped')")
            .bind(wid).bind(id).bind(sent).bind(bot).fetch_one(self.connection()).await.map_err(db_error)?;
        if prior
            || !port
                .dispatch(
                    self,
                    group,
                    "claim-review",
                    json!({"id":id,"botId":bot,"sentAt":sent}),
                )
                .await?
        {
            return Ok(false);
        }
        self.enqueue_group(
            &msg,
            bot,
            &format!("review:{}", Uuid::new_v4()),
            Some((id, sent)),
        )
        .await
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
        self.lock_workflow().await?;
        let wid = self.context().wid();
        for id in messages {
            let (root, owner): (String, bool) = sqlx::query_as(
                "SELECT root_id,sender_id IS NULL FROM app.group_messages
                WHERE wid=$1 AND group_id=$2 AND id=$3 AND deleted_at IS NOT NULL",
            )
            .bind(wid)
            .bind(group)
            .bind(id)
            .fetch_optional(self.connection())
            .await
            .map_err(db_error)?
            .ok_or(CoreError::NotFound)?;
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
        self.invalidate_group(port, group, false).await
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
        // D23 withdraws screenshots and updates its own answer and dispatch rows.
        if !port
            .dispatch(self, group, "transfer", json!({"leadId":lead}))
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
        self.lock_workflow().await?;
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
}
