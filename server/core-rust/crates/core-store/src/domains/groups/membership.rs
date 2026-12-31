use super::*;
impl PgWrite {
    pub(super) async fn change_members(
        &mut self,
        port: &Port,
        id: &str,
        ids: &[String],
        managers: &[String],
    ) -> Result<()> {
        let wid = self.context().wid();
        if managers.iter().any(|b| !ids.contains(b)) {
            return Err(invalid("管理员必须是群成员"));
        }
        let rows: Vec<String> =
            sqlx::query_scalar("SELECT bot_id FROM app.group_members WHERE wid=$1 AND group_id=$2")
                .bind(wid)
                .bind(id)
                .fetch_all(self.connection())
                .await
                .map_err(db_error)?;
        for bot in &rows {
            if !ids.contains(bot) {
                sqlx::query(
                    "DELETE FROM app.group_members WHERE wid=$1 AND group_id=$2 AND bot_id=$3",
                )
                .bind(wid)
                .bind(id)
                .bind(bot)
                .execute(self.connection())
                .await
                .map_err(db_error)?;
                self.board_release_bot(id, bot).await?;
                port.membership(self, id, bot, None).await?
            }
        }
        // position is a per-group display order (groups.ts), not a cursor.
        // The parent is newly inserted or locked by room() until commit.
        let mut position:i64=sqlx::query_scalar("SELECT position FROM app.group_members WHERE wid=$1 AND group_id=$2 ORDER BY position DESC LIMIT 1")
            .bind(wid).bind(id).fetch_optional(self.connection()).await.map_err(db_error)?.unwrap_or(0);
        for bot in ids {
            let active:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM app.bots WHERE wid=$1 AND id=$2 AND status='active' AND owner_user_id='local-owner' FOR SHARE)")
                .bind(wid).bind(bot).fetch_one(self.connection()).await.map_err(db_error)?;
            if !active {
                return Err(invalid("助手不存在"));
            }
            let manager = i64::from(managers.contains(bot));
            // Never ON CONFLICT here: before-insert would reset consent for a retained member.
            if rows.contains(bot) {
                sqlx::query("UPDATE app.group_members SET manager=$4 WHERE wid=$1 AND group_id=$2 AND bot_id=$3 AND manager<>$4")
                    .bind(wid).bind(id).bind(bot).bind(manager).execute(self.connection()).await.map_err(db_error)?;
            } else {
                let external = port.bot(self, bot).await?.external;
                position = position.checked_add(1).ok_or(CoreError::Internal)?;
                let joined:i64=sqlx::query_scalar("INSERT INTO app.group_members(wid,group_id,bot_id,position,manager,external_join) VALUES($1,$2,$3,$6,$4,$5) RETURNING external_join")
                    .bind(wid).bind(id).bind(bot).bind(manager).bind(if external{0i64}else{-1}).bind(position).fetch_one(self.connection()).await.map_err(db_error)?;
                if external {
                    port.membership(self, id, bot, Some(joined)).await?
                }
            }
        }
        Ok(())
    }
    pub(super) async fn manage_group(
        &mut self,
        port: &Port,
        op: &str,
        input: &Value,
        a: &Actor<'_>,
        r: Option<Room>,
        now: i64,
    ) -> Result<Value> {
        let wid = self.context().wid();
        let operation = a.operation.or_else(|| input["clientId"].as_str());
        if op == "update-defaults" && a.bot.is_none() {
            let current = self.group_defaults().await?;
            if input["version"] != current["version"] {
                return Err(error(409, "工作区规则已变化，请刷新"));
            }
            let next = rules(input.get("rules"), &current["rules"])?;
            sqlx::query("INSERT INTO app.group_defaults VALUES($1,1,$2,2) ON CONFLICT(wid,id) DO UPDATE SET rules=$2,version=group_defaults.version+1")
                .bind(wid).bind(next.to_string()).execute(self.connection()).await.map_err(db_error)?;
            return self.group_defaults().await;
        }
        if op == "create" {
            let id = Uuid::new_v4().to_string();
            let mut members = ids(input.get("memberIds"))?;
            if let Some(bot) = a.bot
                && !members.iter().any(|b| b == bot)
            {
                members.insert(0, bot.into())
            }
            let managers = if let Some(bot) = a.bot {
                vec![bot.into()]
            } else {
                ids(input.get("managerIds"))?
            };
            let name = text(&input["name"], 100)?;
            let rules = if input["rules"].is_null() {
                "{}".into()
            } else {
                rules(input.get("rules"), &self.group_defaults().await?["rules"])?.to_string()
            };
            sqlx::query("INSERT INTO app.native_groups(wid,id,name,rules,version,archived,read_seq,updated_at) VALUES($1,$2,$3,$4,1,0,0,$5)")
                .bind(wid).bind(&id).bind(name).bind(rules).bind(now).execute(self.connection()).await.map_err(db_error)?;
            self.change_members(port, &id, &members, &managers).await?;
            let lead = self
                .room(port, &id)
                .await?
                .select_lead(input.get("leadId"))?;
            sqlx::query("UPDATE app.native_groups SET lead_bot_id=$3 WHERE wid=$1 AND id=$2")
                .bind(wid)
                .bind(&id)
                .bind(a.bot.or(lead.as_deref()))
                .execute(self.connection())
                .await
                .map_err(db_error)?;
            port.audit(
                self,
                "group.create",
                &id,
                json!({"actor":a.who(),"operation":operation,"version":1}),
            )
            .await?;
            return Ok(json!({"id":id}));
        }
        let id = text(&input["groupId"], 100)?;
        let r = match r {
            Some(r) => r,
            None => self.room(port, id).await?,
        };
        if op == "dispatch-consent" {
            let allow = input["allow"] == true;
            if r.raw["dispatch_consent"] == i64::from(allow) {
                return Ok(json!({"ok":true}));
            }
            let ok: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT FROM app.group_dispatch_waits WHERE wid=$1 AND group_id=$2)",
            )
            .bind(wid)
            .bind(id)
            .fetch_one(self.connection())
            .await
            .map_err(db_error)?;
            if !ok {
                return Err(error(409, "当前没有待确认的派活"));
            }
            sqlx::query("UPDATE app.native_groups SET dispatch_consent=$3 WHERE wid=$1 AND id=$2")
                .bind(wid)
                .bind(id)
                .bind(i64::from(allow))
                .execute(self.connection())
                .await
                .map_err(db_error)?;
            self.resume_waiting(&r, allow).await?;
            port.audit(self, "group.dispatch-consent", id, json!({"allow":allow}))
                .await?;
            return Ok(json!({"ok":true}));
        }
        r.access(a, op == "delete")?;
        r.check_version(input)?;
        if op == "delete" {
            self.end_group_work(port, id, None).await?;
            self.cancel_deliveries(port, id, None, None, None).await?;
            self.invalidate_group(port, id, true).await?;
            self.board_remove_group(id).await?;
            for m in &r.members {
                if m.bot.external {
                    port.membership(self, id, &m.id, None).await?
                }
            }
            sqlx::query("DELETE FROM app.native_groups WHERE wid=$1 AND id=$2")
                .bind(wid)
                .bind(id)
                .execute(self.connection())
                .await
                .map_err(db_error)?;
            port.audit(
                self,
                "group.delete",
                id,
                json!({"actor":a.who(),"operation":operation,"version":r.raw["version"]}),
            )
            .await?;
            return Ok(json!({"id":id}));
        }
        let existing = r.members.iter().map(|m| m.id.clone()).collect::<Vec<_>>();
        let members = if input.get("memberIds").is_some() {
            ids(input.get("memberIds"))?
        } else {
            existing.clone()
        };
        if let Some(bot) = a.bot
            && r.member(bot).is_none_or(|m| !m.manager)
            && (r.lead.as_deref() != Some(bot)
                || r.archived()
                || members.len() <= existing.len()
                || existing.iter().any(|b| !members.contains(b))
                || ["name", "managerIds", "rules", "archived", "leadId"]
                    .iter()
                    .any(|k| input.get(k).is_some()))
        {
            return Err(error(403, "仅管理员可修改群资料，负责助手可邀请新成员"));
        }
        let managers = if input.get("managerIds").is_some() {
            ids(input.get("managerIds"))?
        } else {
            r.members
                .iter()
                .filter(|m| m.manager && members.contains(&m.id))
                .map(|m| m.id.clone())
                .collect()
        };
        if a.bot.is_some()
            && managers
                .iter()
                .any(|b| r.member(b).is_none_or(|m| !m.manager))
        {
            return Err(error(403, "仅用户可授予群管理权"));
        }
        let archived = match input.get("archived") {
            None => r.archived(),
            Some(Value::Bool(b)) => *b,
            _ => return Err(invalid("归档值无效")),
        };
        let name = text(
            if input["name"].is_null() {
                &r.raw["name"]
            } else {
                &input["name"]
            },
            100,
        )?;
        let rule = match input.get("rules") {
            None => get(&r.raw, "rules")?.to_owned(),
            Some(Value::Null) => "{}".to_string(),
            v => rules(v, &r.rules)?.to_string(),
        };
        self.change_members(port, id, &members, &managers).await?;
        let mut current = self.room(port, id).await?;
        let lead = current.select_lead(input.get("leadId"))?;
        sqlx::query("UPDATE app.native_groups SET name=$3,rules=$4,archived=$5,lead_bot_id=$6,version=version+1,updated_at=$7 WHERE wid=$1 AND id=$2")
            .bind(wid).bind(id).bind(name).bind(rule).bind(i64::from(archived)).bind(&lead).bind(now).execute(self.connection()).await.map_err(db_error)?;
        current.lead = lead.clone();
        if !archived
            && lead != r.lead
            && let Some(new) = &lead
        {
            self.transfer_summaries(port, id, new).await?
        }
        if archived || r.lead.as_ref().is_some_and(|l| !members.contains(l)) {
            self.end_group_work(port, id, None).await?
        } else if lead != r.lead
            && let Some(next) = &lead
        {
            self.transfer_group_work(port, &current, next).await?;
        }
        if !archived && current.outsiders().is_empty() {
            self.resume_waiting(&current, true).await?
        }
        if archived {
            self.cancel_deliveries(port, id, None, None, None).await?;
            sqlx::query("UPDATE app.group_messages SET return_pending=0 WHERE wid=$1 AND group_id=$2 AND return_pending=1").bind(wid).bind(id).execute(self.connection()).await.map_err(db_error)?;
        } else {
            for removed in existing.iter().filter(|m| !members.contains(m)) {
                self.cancel_deliveries(port, id, None, Some(removed), None)
                    .await?;
            }
        }
        port.audit(
            self,
            "group.update",
            id,
            json!({"actor":a.who(),"operation":operation,"version":num(&r.raw,"version")?+1}),
        )
        .await?;
        Ok(json!({"id":id}))
    }
    pub(super) async fn transfer_summaries(
        &mut self,
        port: &Port,
        group: &str,
        lead: &str,
    ) -> Result<()> {
        let tasks:Vec<(String,Option<String>)>=sqlx::query_as("SELECT d.id,d.task_id FROM app.group_deliveries d JOIN app.group_messages m ON m.wid=d.wid AND m.id=d.message_id
            JOIN app.group_roots r ON r.wid=d.wid AND r.id=d.root_id WHERE d.wid=$1 AND d.group_id=$2 AND d.stage='summary' AND d.bot_id<>$3
            AND d.status IN ('running','queued','waiting','failed') AND m.route='discuss' AND m.deleted_at IS NULL AND r.stopped=0 FOR UPDATE OF d")
            .bind(self.context().wid()).bind(group).bind(lead).fetch_all(self.connection()).await.map_err(db_error)?;
        for (id, task) in tasks {
            if let Some(t) = task.filter(|t| !t.starts_with("ext:")) {
                port.task(self, &t, "cancel").await?
            }
            sqlx::query("UPDATE app.group_deliveries SET bot_id=$3,task_id=NULL,attempt=attempt+1,external_unread=0,status=CASE WHEN status='running' THEN 'queued' ELSE status END WHERE wid=$1 AND id=$2")
                .bind(self.context().wid()).bind(id).bind(lead).execute(self.connection()).await.map_err(db_error)?;
        }
        Ok(())
    }
    pub(super) async fn cancel_deliveries(
        &mut self,
        port: &Port,
        group: &str,
        root: Option<&str>,
        bot: Option<&str>,
        delivery: Option<&str>,
    ) -> Result<()> {
        let tasks:Vec<Option<String>>=sqlx::query_scalar("UPDATE app.group_deliveries SET status='stopped' WHERE wid=$1 AND group_id=$2
            AND ($3::text IS NULL OR root_id=$3) AND ($4::text IS NULL OR bot_id=$4) AND ($5::text IS NULL OR id=$5)
            AND status IN ('waiting','queued','running') RETURNING task_id")
            .bind(self.context().wid()).bind(group).bind(root).bind(bot).bind(delivery).fetch_all(self.connection()).await.map_err(db_error)?;
        for task in tasks
            .into_iter()
            .flatten()
            .filter(|s| !s.starts_with("ext:"))
        {
            port.task(self, &task, "cancel").await?
        }
        Ok(())
    }
    async fn resume_waiting(&mut self, r: &Room, allow: bool) -> Result<()> {
        let rows:Vec<Value>=sqlx::query_scalar("SELECT to_jsonb(m) FROM app.group_dispatch_waits w JOIN app.group_messages m ON w.wid=m.wid AND w.message_id=m.id
            JOIN app.group_roots r ON w.wid=r.wid AND w.root_id=r.id WHERE w.wid=$1 AND w.group_id=$2 AND r.stopped=0 AND m.deleted_at IS NULL ORDER BY w.legacy_seq")
            .bind(self.context().wid()).bind(&r.group).fetch_all(self.connection()).await.map_err(db_error)?;
        if let Some(lead) = r
            .lead
            .as_deref()
            .filter(|l| r.member(l).is_some_and(|m| !m.bot.external))
        {
            for row in rows {
                self.enqueue_group(
                    &row,
                    lead,
                    &format!(
                        "consent:{}:{}",
                        if allow { "allow" } else { "deny" },
                        Uuid::new_v4()
                    ),
                    None,
                )
                .await?;
            }
        }
        sqlx::query("DELETE FROM app.group_dispatch_waits WHERE wid=$1 AND group_id=$2")
            .bind(self.context().wid())
            .bind(&r.group)
            .execute(self.connection())
            .await
            .map_err(db_error)?;
        Ok(())
    }
    pub(super) async fn end_group_work(
        &mut self,
        port: &Port,
        id: &str,
        root: Option<&str>,
    ) -> Result<()> {
        let wid = self.context().wid();
        sqlx::query("DELETE FROM app.group_dispatch_waits WHERE wid=$1 AND group_id=$2 AND ($3::text IS NULL OR root_id=$3)")
            .bind(wid).bind(id).bind(root).execute(self.connection()).await.map_err(db_error)?;
        let ids:Vec<String>=sqlx::query_scalar("SELECT id FROM app.group_deliveries WHERE wid=$1 AND group_id=$2 AND ($3::text IS NULL OR root_id=$3)
            AND status IN ('waiting','queued','running') AND (dispatch_id IS NOT NULL OR stage LIKE 'consent:%')")
            .bind(wid).bind(id).bind(root).fetch_all(self.connection()).await.map_err(db_error)?;
        for d in ids {
            self.cancel_deliveries(port, id, None, None, Some(&d))
                .await?
        }
        port.dispatch(self, id, "stop", json!({"rootId":root}))
            .await?;
        Ok(())
    }
    pub(super) async fn invalidate_group(
        &mut self,
        port: &Port,
        id: &str,
        deleted: bool,
    ) -> Result<()> {
        let wid = self.context().wid();
        let runtimes = port.erase(self, id, deleted).await?;
        for runtime in runtimes {
            sqlx::query(
                "INSERT INTO app.group_projection_cleanup VALUES($1,$2) ON CONFLICT DO NOTHING",
            )
            .bind(wid)
            .bind(runtime)
            .execute(self.connection())
            .await
            .map_err(db_error)?;
        }
        sqlx::query(
            "WITH discarded AS (DELETE FROM app.chat_group_restart WHERE wid=$1 AND group_id=$2)
             UPDATE app.group_conversations SET through_seq=0 WHERE wid=$1 AND group_id=$2",
        )
        .bind(wid)
        .bind(id)
        .execute(self.connection())
        .await
        .map_err(db_error)?;
        self.notify_on_commit(DRAIN);
        Ok(())
    }
}
