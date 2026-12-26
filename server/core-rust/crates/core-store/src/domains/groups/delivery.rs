use super::*;
impl PgWrite {
    pub(super) async fn public_reply(
        &mut self,
        svc: &Services<'_>,
        r: &Room,
        content: &str,
    ) -> Result<String> {
        let content = self.vault_redact(svc.key, content).await?;
        if !r.outsiders().is_empty()
            && sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS(SELECT FROM app.group_cli_sessions WHERE wid=$1 AND group_id=$2)",
            )
            .bind(self.context().wid())
            .bind(&r.group)
            .fetch_one(self.connection())
            .await
            .map_err(db_error)?
        {
            let safe = svc.port.public_prose(&content);
            if safe.is_empty() {
                return Ok("请在协作卡查看进度".into());
            }
            return Ok(safe);
        }
        Ok(content)
    }
    pub async fn settle_group(&mut self, svc: &Services<'_>, task: &str) -> Result<bool> {
        trusted(self.context())?;
        let now = self.group_lock().await?;
        let wid = self.context().wid();
        let row:Option<Value>=sqlx::query_scalar("SELECT to_jsonb(d)||jsonb_build_object('result',t.status,'ended',t.ended_at,'summary',CASE WHEN f.task_id IS NULL THEN t.result_summary END,'forgotten',f.task_id IS NOT NULL,
            'stopped',r.stopped,'route',m.route,'removed',m.deleted_at) FROM app.group_deliveries d JOIN app.tasks t ON t.wid=d.wid AND t.id=d.task_id
            JOIN app.group_roots r ON r.wid=d.wid AND r.id=d.root_id JOIN app.group_messages m ON m.wid=d.wid AND m.id=d.message_id
            LEFT JOIN app.memory_forgotten_tasks f ON f.wid=t.wid AND f.task_id=t.id
            WHERE d.wid=$1 AND d.task_id=$2 FOR UPDATE OF d")
            .bind(wid).bind(task).fetch_optional(self.connection()).await.map_err(db_error)?;
        let Some(d) = row else {
            return sqlx::query_scalar("SELECT EXISTS(SELECT FROM app.group_task_origins WHERE wid=$1 AND task_id=$2 AND execution=1)").bind(wid).bind(task).fetch_one(self.connection()).await.map_err(db_error);
        };
        if d["ended"].is_null() || d["status"] != "running" {
            return Ok(true);
        }
        let r = self.room(svc.port, get(&d, "group_id")?).await?;
        let bot = get(&d, "bot_id")?;
        let result = d["summary"].as_str().unwrap_or("");
        let allowed =
            !r.archived() && d["stopped"] == 0 && d["removed"].is_null() && r.member(bot).is_some();
        let ok =
            d["result"] == "succeeded" && (d["route"] != "discuss" || !result.trim().is_empty());
        let status = if !allowed || d["forgotten"] == true || d["result"] == "cancelled" {
            "stopped"
        } else if ok {
            "done"
        } else {
            "failed"
        };
        sqlx::query("UPDATE app.group_deliveries SET status=$3,detail=$4 WHERE wid=$1 AND task_id=$2 AND status='running'")
            .bind(wid).bind(task).bind(status).bind(if status=="failed"{failure(result)}else{String::new()}).execute(self.connection()).await.map_err(db_error)?;
        if status == "done" && !result.is_empty() {
            let author = &r.member(bot).ok_or(CoreError::Forbidden)?.bot.name;
            let body = self.public_reply(svc, &r, result).await?;
            let changed=sqlx::query("INSERT INTO app.group_messages(wid,id,group_id,root_id,sender_id,author,content,mentions,quote_id,route,note,source_task,created_at,return_pending)
                SELECT $1,gen_random_uuid()::text,$2,$3,$4,$5,$6,'[]',$7,'quiet','',$8,$9,0 WHERE NOT EXISTS
                (SELECT FROM app.group_messages WHERE wid=$1 AND group_id=$2 AND source_task=$8)")
                .bind(wid).bind(&r.group).bind(get(&d,"root_id")?).bind(bot).bind(author).bind(body).bind(get(&d,"message_id")?).bind(task).bind(now).execute(self.connection()).await.map_err(db_error)?;
            if changed.rows_affected() == 1 {
                sqlx::query("UPDATE app.native_groups SET updated_at=$3 WHERE wid=$1 AND id=$2")
                    .bind(wid)
                    .bind(&r.group)
                    .bind(now)
                    .execute(self.connection())
                    .await
                    .map_err(db_error)?;
            }
        }
        self.notify_on_commit(DRAIN);
        Ok(true)
    }
    async fn group_returns(&mut self) -> Result<()> {
        let wid = self.context().wid();
        let rows:Vec<Value>=sqlx::query_scalar("SELECT to_jsonb(m)||jsonb_build_object('lead',g.lead_bot_id,'archived',g.archived,'stopped',r.stopped)
            FROM app.group_messages m JOIN app.native_groups g ON m.wid=g.wid AND m.group_id=g.id JOIN app.group_roots r ON m.wid=r.wid AND m.root_id=r.id
            WHERE m.wid=$1 AND m.return_pending=1 AND NOT EXISTS(SELECT FROM app.group_deliveries d WHERE d.wid=m.wid AND d.message_id=m.id
            AND d.stage='handoff' AND d.bot_id IS DISTINCT FROM g.lead_bot_id AND d.status NOT IN ('done','failed','stopped'))
            ORDER BY m.seq LIMIT 24 FOR UPDATE OF m")
            .bind(wid).fetch_all(self.connection()).await.map_err(db_error)?;
        for m in rows {
            let id = get(&m, "id")?;
            sqlx::query("UPDATE app.group_messages SET return_pending=0 WHERE wid=$1 AND id=$2")
                .bind(wid)
                .bind(id)
                .execute(self.connection())
                .await
                .map_err(db_error)?;
            if m["stopped"] == 1 || m["archived"] == 1 || !m["deleted_at"].is_null() {
                continue;
            }
            let Some(lead) = m["lead"].as_str() else {
                continue;
            };
            let needed:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM app.group_deliveries d WHERE d.wid=$1 AND d.message_id=$2 AND d.stage='handoff' AND d.bot_id<>$3
                AND NOT EXISTS(SELECT FROM app.group_messages r CROSS JOIN LATERAL jsonb_array_elements_text(r.mentions::jsonb) target
                    WHERE r.wid=d.wid AND r.source_task=d.task_id AND target.value<>d.bot_id))")
                .bind(wid).bind(id).bind(lead).fetch_one(self.connection()).await.map_err(db_error)?;
            if !needed {
                continue;
            }
            if self.reserve_handoff(get(&m, "root_id")?).await? {
                self.enqueue_group(&m, lead, "return", None).await?;
            } else {
                sqlx::query("UPDATE app.group_messages SET note='本轮接力已达 20 次上限，未交回负责助手' WHERE wid=$1 AND id=$2").bind(wid).bind(id).execute(self.connection()).await.map_err(db_error)?;
            }
        }
        Ok(())
    }
    async fn start_group_delivery(
        &mut self,
        svc: &Services<'_>,
        d: &Value,
        now: i64,
    ) -> Result<bool> {
        let wid = self.context().wid();
        let id = get(d, "id")?;
        let group = get(d, "group_id")?;
        let bot = get(d, "bot_id")?;
        let stage = get(d, "stage")?;
        let root = get(d, "root_id")?;
        let r = self.room(svc.port, group).await?;
        let msg = &d["message"];
        let dispatch = d["dispatch_id"].as_str();
        let restricted = dispatch.is_some() || stage.starts_with("consent:");
        let member = r.member(bot);
        let mut detail = "";
        let mut task = None;
        let mut external = false;
        let status = if r.archived()||d["stopped"]!=0||!msg["deleted_at"].is_null()||member.is_none()||
            (restricted&&(r.lead.as_deref()!=Some(bot)||member.is_none_or(|m|m.bot.external)))||
            (dispatch.is_some()&&!svc.port.dispatch(self,group,"review-active",json!({"id":dispatch,"botId":bot,"rootId":root,"sentAt":d["dispatch_sent_at"]})).await?){
                "stopped"
            }else{
                let member=member.ok_or(CoreError::Forbidden)?;
                let source=format!("{id}:{}",num(d,"attempt")?);
                if num(msg,"seq")?<=member.joined{detail="消息早于入群时间";"failed"}
                else if member.bot.external{
                    external=true;
                    task=Some(format!("ext:{now}:{id}"));
                    self.enqueue(Effect{wid,key:EffectKey::new("groups.external",&source,bot,0)?,kind:"groups.external".into(),payload_ref:id.into(),due_ms:now}).await?;
                    "running"
                }else{
                    let busy:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM app.group_deliveries WHERE wid=$1 AND group_id=$2 AND bot_id=$3 AND status='running')
                        OR EXISTS(SELECT FROM app.group_conversations c JOIN app.tasks t ON t.wid=c.wid AND t.conversation_id=c.conversation_id
                            WHERE c.wid=$1 AND c.group_id=$2 AND c.bot_id=$3 AND t.ended_at IS NULL)")
                        .bind(wid).bind(group).bind(bot).fetch_one(self.connection()).await.map_err(db_error)?;
                    if busy{return Ok(false)}
                    let current:Option<(String,i64)>=sqlx::query_as("SELECT conversation_id,through_seq FROM app.group_conversations WHERE wid=$1 AND group_id=$2 AND bot_id=$3")
                        .bind(wid).bind(group).bind(bot).fetch_optional(self.connection()).await.map_err(db_error)?;
                    let conversation=current.as_ref().map(|c|c.0.as_str());
                    let through=current.as_ref().map_or(0,|c|c.1);
                    let content=self.group_material(&r,msg,member,stage,through,conversation).await?;
                    if let Some(conv)=conversation&&svc.port.dispatch(self,group,"cleanup-pending",json!({"conversationId":conv})).await?{return Ok(false)}
                    let content=self.vault_redact(svc.key,&content).await?;
                    let work=Delivery{room:&r,bot,root,message:msg,stage,source,conversation,session:if restricted{"desktop-owner"}else{get(d,"session")?},content,dispatch};
                    match svc.port.start(self,work).await?{
                        Admission::Busy=>return Ok(false),
                        Admission::Failed=>{detail="投递失败";"failed"},
                        Admission::Started{conversation:conv,task:t}=>{
                            if conversation.is_some_and(|c|c!=conv){return Err(CoreError::Conflict)}
                            sqlx::query("INSERT INTO app.group_conversations VALUES($1,$2,$3,$4,$5) ON CONFLICT(wid,group_id,bot_id)
                                DO UPDATE SET through_seq=greatest(group_conversations.through_seq,$5)")
                                .bind(wid).bind(group).bind(bot).bind(conv).bind(num(msg,"seq")?).execute(self.connection()).await.map_err(db_error)?;
                            sqlx::query("INSERT INTO app.group_task_origins VALUES($1,$2,$3,$4,1)").bind(wid).bind(&t).bind(root).bind(group).execute(self.connection()).await.map_err(db_error)?;
                            task=Some(t);"running"
                        }
                    }
                }
            };
        let n=sqlx::query("UPDATE app.group_deliveries SET status=$3,detail=$4,task_id=$5,external_unread=$6 WHERE wid=$1 AND id=$2 AND status='queued' AND attempt=$7")
            .bind(wid).bind(id).bind(status).bind(detail).bind(task).bind(i64::from(external)).bind(num(d,"attempt")?).execute(self.connection()).await.map_err(db_error)?;
        if n.rows_affected() != 1 {
            return Err(CoreError::Conflict);
        }
        Ok(true)
    }
    /// Revalidate the lease-bound outbox ticket at delivery time: stale attempts or a
    /// leave/rejoin must not expose the original message through a late notification.
    pub async fn external_group_material(
        &mut self,
        svc: &Services<'_>,
        id: &str,
        key: &EffectKey,
    ) -> Result<String> {
        trusted(self.context())?;
        self.lock_workflow().await?;
        let row:Value=sqlx::query_scalar("SELECT to_jsonb(m)||jsonb_build_object('stage',d.stage,'bot',d.bot_id,'attempt',d.attempt) FROM app.group_deliveries d
            JOIN app.group_messages m ON d.wid=m.wid AND m.id=d.message_id JOIN app.group_roots r ON d.wid=r.wid AND d.root_id=r.id
            WHERE d.wid=$1 AND d.id=$2 AND d.status='running' AND d.task_id LIKE 'ext:%' AND r.stopped=0 AND m.deleted_at IS NULL")
            .bind(self.context().wid()).bind(id).fetch_optional(self.connection()).await.map_err(db_error)?.ok_or(CoreError::Forbidden)?;
        let r = self.room(svc.port, get(&row, "group_id")?).await?;
        let bot = r
            .member(get(&row, "bot")?)
            .filter(|m| m.bot.external && !r.archived())
            .ok_or(CoreError::Forbidden)?;
        if &EffectKey::new(
            "groups.external",
            &format!("{id}:{}", num(&row, "attempt")?),
            &bot.id,
            0,
        )? != key
        {
            return Err(CoreError::Forbidden);
        }
        let content = self
            .group_material(&r, &row, bot, get(&row, "stage")?, 0, None)
            .await?;
        self.vault_redact(svc.key, &content).await
    }
    pub async fn drain_groups(&mut self, svc: &Services<'_>, recover: bool) -> Result<bool> {
        trusted(self.context())?;
        let now = self.group_lock().await?;
        let wid = self.context().wid();
        let cleanup:Vec<String>=sqlx::query_scalar("SELECT runtime_id FROM app.group_projection_cleanup WHERE wid=$1 ORDER BY runtime_id LIMIT 24 FOR UPDATE")
            .bind(wid).fetch_all(self.connection()).await.map_err(db_error)?;
        for runtime in cleanup {
            if svc.port.cleanup(self, &runtime).await? {
                sqlx::query(
                    "DELETE FROM app.group_projection_cleanup WHERE wid=$1 AND runtime_id=$2",
                )
                .bind(wid)
                .bind(runtime)
                .execute(self.connection())
                .await
                .map_err(db_error)?;
            }
        }
        let tasks:Vec<(String,bool)>=sqlx::query_as("SELECT t.id,t.ended_at IS NOT NULL FROM app.group_deliveries d JOIN app.tasks t ON d.wid=t.wid AND d.task_id=t.id
            WHERE d.wid=$1 AND d.status='running' AND (t.ended_at IS NOT NULL OR ($2 AND t.status='queued'))")
            .bind(wid).bind(recover).fetch_all(self.connection()).await.map_err(db_error)?;
        for (task, ended) in tasks {
            if ended {
                self.settle_group(svc, &task).await?;
            } else {
                svc.port.task(self, &task, "recover").await?
            }
        }
        sqlx::query("UPDATE app.group_deliveries SET status='failed',detail='外部 Bot 未回复' WHERE wid=$1 AND status='running'
            AND task_id LIKE 'ext:%' AND substring(task_id from '^ext:([0-9]{1,16}):')::bigint<$2")
            .bind(wid).bind(now-86400000).execute(self.connection()).await.map_err(db_error)?;
        self.group_returns().await?;
        sqlx::query("UPDATE app.group_deliveries s SET status='queued' WHERE s.wid=$1 AND s.stage='summary' AND s.status='waiting'
            AND EXISTS(SELECT FROM app.group_deliveries d WHERE d.wid=s.wid AND d.message_id=s.message_id AND d.stage IN ('opinion','respond') AND d.status='done')
            AND NOT EXISTS(SELECT FROM app.group_deliveries d JOIN app.group_messages m ON d.wid=m.wid AND d.message_id=m.id
            WHERE d.wid=s.wid AND d.message_id=s.message_id AND d.stage IN ('opinion','respond') AND d.status<>'done' AND (m.route<>'discuss' OR d.status NOT IN ('failed','stopped')))")
            .bind(wid).execute(self.connection()).await.map_err(db_error)?;
        sqlx::query("UPDATE app.group_deliveries s SET status='stopped',detail=$2 WHERE s.wid=$1 AND s.stage='summary' AND s.status='waiting'
            AND EXISTS(SELECT FROM app.group_messages WHERE wid=$1 AND id=s.message_id AND route='discuss')
            AND NOT EXISTS(SELECT FROM app.group_deliveries d WHERE d.wid=s.wid AND d.message_id=s.message_id AND d.stage IN ('opinion','respond') AND d.status NOT IN ('failed','stopped'))")
            .bind(wid).bind(NO_OPINIONS).execute(self.connection()).await.map_err(db_error)?;
        let queue:Vec<Value>=sqlx::query_scalar("SELECT to_jsonb(d)||jsonb_build_object('session',r.session_id,'stopped',r.stopped,'message',to_jsonb(m)-'wid')
            FROM app.group_deliveries d JOIN app.group_roots r ON d.wid=r.wid AND d.root_id=r.id JOIN app.group_messages m ON d.wid=m.wid AND d.message_id=m.id
            WHERE d.wid=$1 AND d.status='queued' ORDER BY d.legacy_seq,d.id FOR UPDATE OF d")
            .bind(wid).fetch_all(self.connection()).await.map_err(db_error)?;
        let mut seen = std::collections::HashSet::new();
        let mut processed = 0;
        for d in queue {
            let group = get(&d, "group_id")?;
            let bot = get(&d, "bot_id")?;
            if !seen.insert((group.to_owned(), bot.to_owned()))
                && !svc.port.bot(self, bot).await?.external
            {
                continue;
            }
            if self.start_group_delivery(svc, &d, now).await? {
                processed += 1
            }
            if processed >= 24 {
                break;
            }
        }
        Ok(processed == 24)
    }
}
