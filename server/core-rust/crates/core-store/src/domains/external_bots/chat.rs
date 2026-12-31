use super::*;

const UNREAD:&str="WITH unseen AS (
 SELECT g.id,g.name,m.seq FROM app.group_members gm JOIN app.native_groups g ON (g.wid,g.id)=(gm.wid,gm.group_id)
 LEFT JOIN app.external_bot_group_cursors c ON (c.wid,c.group_id,c.bot_id)=(gm.wid,gm.group_id,gm.bot_id)
 JOIN app.group_messages m ON (m.wid,m.group_id)=(g.wid,g.id)
 WHERE gm.wid=$1 AND gm.bot_id=$2 AND g.archived=0 AND m.deleted_at IS NULL
 AND m.seq>greatest(coalesce(c.read_seq,0),coalesce(c.joined_seq,0)) AND m.sender_id IS DISTINCT FROM gm.bot_id
 UNION ALL
 SELECT g.id,g.name,m.seq FROM app.group_deliveries d JOIN app.group_messages m ON (d.wid,d.message_id,d.group_id)=(m.wid,m.id,m.group_id)
 JOIN app.native_groups g ON (g.wid,g.id)=(m.wid,m.group_id)
 JOIN app.group_members gm ON (gm.wid,gm.group_id,gm.bot_id)=(g.wid,g.id,d.bot_id)
 LEFT JOIN app.external_bot_group_cursors c ON (c.wid,c.group_id,c.bot_id)=(gm.wid,gm.group_id,gm.bot_id)
 WHERE d.wid=$1 AND d.bot_id=$2 AND d.status='running' AND d.external_unread=1 AND g.archived=0
 AND m.deleted_at IS NULL AND m.seq>coalesce(c.joined_seq,0) AND (d.stage='board' OR m.seq<=coalesce(c.read_seq,0) OR m.sender_id=d.bot_id)
 ) SELECT id,name,count(*),max(seq) FROM unseen GROUP BY id,name ORDER BY id";
impl<M: Send> PgTx<M> {
    /// D13 uses this boundary even when its local marker predates the imported membership.
    pub async fn external_joined(&mut self, group: &str, bot: &str) -> Result<i64> {
        sqlx::query_scalar("SELECT coalesce(c.joined_seq,0) FROM app.group_members m LEFT JOIN app.external_bot_group_cursors c USING(wid,group_id,bot_id) WHERE m.wid=$1 AND m.group_id=$2 AND m.bot_id=$3")
 .bind(self.context().wid()).bind(group).bind(bot).fetch_optional(self.connection()).await.map_err(db_error)?.ok_or(CoreError::Forbidden)
    }
}
impl PgWrite {
    pub async fn external_membership(
        &mut self,
        group: &str,
        bot: &str,
        joined: Option<i64>,
    ) -> Result<()> {
        self.lock_workflow().await?;
        if joined.is_none() {
            sqlx::query("DELETE FROM app.external_bot_group_cursors WHERE wid=$1 AND group_id=$2 AND bot_id=$3")
                .bind(self.context().wid()).bind(group).bind(bot).execute(self.connection()).await.map_err(db_error)?;
            return Ok(());
        }
        let cursor:Option<i64>=sqlx::query_scalar("SELECT joined_seq FROM app.external_bot_group_cursors WHERE wid=$1 AND group_id=$2 AND bot_id=$3")
 .bind(self.context().wid()).bind(group).bind(bot).fetch_optional(self.connection()).await.map_err(db_error)?;
        if cursor != joined {
            return Err(CoreError::Conflict);
        }
        Ok(())
    }
    pub async fn external_signal(
        &mut self,
        svc: &Services<'_>,
        hash: &str,
        again: bool,
    ) -> Result<Value> {
        let row = self.credentials(hash, true, again).await?;
        self.external_inbox(svc, &row, true).await
    }
    pub(super) async fn external_inbox(
        &mut self,
        svc: &Services<'_>,
        row: &Value,
        signal: bool,
    ) -> Result<Value> {
        self.inbox_view(svc.port, row, signal).await
    }
}
impl PgRead {
    pub async fn external_signal_read(
        &mut self,
        port: &dyn MailReader<Self>,
        hash: &str,
    ) -> Result<Value> {
        let Principal::ExternalBot(id) = self.context().principal() else {
            return Err(CoreError::Forbidden);
        };
        let row:Value=sqlx::query_scalar("SELECT jsonb_build_object('bot_id',e.bot_id,'inbox_read_seq',e.inbox_read_seq)
            FROM app.external_bots e JOIN app.bots b ON (e.wid,e.bot_id)=(b.wid,b.id)
            WHERE e.wid=$1 AND e.bot_id=$2 AND e.signal_key_hash=$3 AND b.status='active' AND b.owner_user_id='local-owner'")
            .bind(self.context().wid()).bind(id.clone()).bind(hash).fetch_optional(self.connection()).await.map_err(db_error)?.ok_or_else(||error(401,"信号密钥已失效"))?;
        self.inbox_view(port, &row, true).await
    }
}
impl<M: Send> PgTx<M> {
    pub(super) async fn inbox_view(
        &mut self,
        port: &dyn MailReader<Self>,
        row: &Value,
        signal: bool,
    ) -> Result<Value> {
        let bot = get(row, "bot_id")?;
        let dm = port.unread(self, bot, num(row, "inbox_read_seq")?).await?;
        let mut total = dm.count;
        let dm_seq = dm.seq;
        let mut group_seq = 0;
        let mut chats = vec![];
        if total > 0 {
            chats.push(json!({"chatId":"dm","kind":"dm","name":"主人私聊","unread":total}))
        }
        let groups: Vec<(String, String, i64, i64)> = sqlx::query_as(UNREAD)
            .bind(self.context().wid())
            .bind(bot)
            .fetch_all(self.connection())
            .await
            .map_err(db_error)?;
        for (id, name, count, last) in groups {
            total += count;
            group_seq = group_seq.max(last);
            chats.push(
                json!({"chatId":format!("group:{id}"),"kind":"group","name":name,"unread":count}),
            )
        }
        let mut task = String::new();
        if let Some(t) = self.organizer_unread(bot).await? {
            task = format!(":{t}");
            chats.push(json!({"chatId":format!("task:{t}"),"kind":"task","name":"后台整理任务","unread":1}))
        }
        if signal {
            let wake = !chats.is_empty();
            return Ok(
                json!({"wake":wake,"seq":dm_seq.max(group_seq),"token":if wake{format!("{dm_seq}:{group_seq}:{total}{task}")}else{String::new()}}),
            );
        }
        Ok(json!({"botId":bot,"you":row["bot_name"],"idle":chats.is_empty(),"chats":chats}))
    }
}
impl PgWrite {
    async fn external_boundary(&mut self, bot: &str, group: &str) -> Result<(i64, i64)> {
        sqlx::query_as("SELECT coalesce(c.read_seq,0),coalesce(c.joined_seq,0) FROM app.group_members m
            JOIN app.native_groups g ON (g.wid,g.id)=(m.wid,m.group_id) LEFT JOIN app.external_bot_group_cursors c ON (c.wid,c.group_id,c.bot_id)=(m.wid,m.group_id,m.bot_id)
            WHERE m.wid=$1 AND m.bot_id=$2 AND m.group_id=$3 AND g.archived=0 FOR SHARE OF g,m")
 .bind(self.context().wid()).bind(bot).bind(group).fetch_optional(self.connection()).await.map_err(db_error)?.ok_or_else(||error(403,"无权访问此群聊"))
    }
    pub(super) async fn external_read(
        &mut self,
        svc: &Services<'_>,
        row: &Value,
        chat: &str,
        limit: i64,
    ) -> Result<Value> {
        let bot = get(row, "bot_id")?;
        let wid = self.context().wid();
        let limit = limit.clamp(1, 100);
        if let Some(id) = chat.strip_prefix("task:") {
            return self
                .read_organizer(desk::Owners::new(svc.port), bot, id, limit as usize)
                .await;
        }
        let mut messages = vec![];
        let mut view = json!({"chatId":chat,"kind":"dm"});
        if chat == "dm" {
            let prev = num(row, "inbox_read_seq")?;
            let rows = svc.port.read(self, bot, prev, limit + 1).await?;
            view["hasMore"] = json!(rows.len() > limit as usize);
            let mut high = prev;
            for m in rows.iter().take(limit as usize) {
                let seq = m.seq;
                if m.bot_id != bot || m.topic.is_some() || seq <= high {
                    return Err(CoreError::Forbidden);
                }
                let author = match m.role {
                    DmRole::Assistant => {
                        json!({"role":"assistant","name":row["bot_name"],"you":true})
                    }
                    DmRole::System
                        if m.source_key.as_deref().is_some_and(|s| {
                            s.starts_with("secret-submit:") || s.starts_with("secret-dismiss:")
                        }) =>
                    {
                        json!({"role":"system","human":false})
                    }
                    DmRole::User if m.sender_bot_id.is_some() => {
                        json!({"role":"assistant","id":m.sender_bot_id,"human":false})
                    }
                    DmRole::User => json!({"role":"owner","human":true,"yourOwner":true}),
                    _ => return Err(CoreError::Forbidden),
                };
                let mut v = json!({"messageId":m.id,"seq":seq,"text":m.content,"createdAt":m.created_at,"new":!matches!(m.role,DmRole::Assistant),"author":author});
                attach(&mut v, &json!(m.files), None)?;
                messages.push(v);
                high = seq
            }
            if high > prev {
                sqlx::query("UPDATE app.external_bots SET inbox_read_seq=greatest(inbox_read_seq,$3) WHERE wid=$1 AND bot_id=$2").bind(wid).bind(bot).bind(high).execute(self.connection()).await.map_err(db_error)?;
            }
        } else {
            let group = chat
                .strip_prefix("group:")
                .ok_or_else(|| error(404, "会话不存在"))?;
            let (prev, joined) = self.external_boundary(bot, group).await?;
            // A notice and the original owner post have different read state.
            // Include both, even when a page ends between the two.
            let rows:Vec<Value>=sqlx::query_scalar("WITH live AS (
                SELECT id,stage,legacy_seq,message_id,root_id FROM app.group_deliveries
                WHERE wid=$1 AND group_id=$2 AND bot_id=$3 AND status='running' AND external_unread=1
            )
            SELECT to_jsonb(m)||jsonb_build_object('delivery',d.id,'stage',d.stage,'files',
 (SELECT jsonb_agg(jsonb_build_object('id',f.id,'name',f.name,'mime',f.mime,'size',f.size) ORDER BY legacy_seq) FROM app.group_files f WHERE (f.wid,f.group_id,f.message_id)=(m.wid,m.group_id,m.id))) FROM app.group_messages m
 CROSS JOIN LATERAL (
   SELECT id,stage,legacy_seq FROM live WHERE message_id=m.id AND root_id=m.root_id
   UNION ALL SELECT NULL,NULL,NULL WHERE m.seq>$5 AND NOT EXISTS(
       SELECT FROM live WHERE message_id=m.id AND root_id=m.root_id AND stage<>'board')
 ) d
 WHERE m.wid=$1 AND m.group_id=$2 AND m.deleted_at IS NULL AND m.seq>$4
   AND (m.seq>$5 OR m.id IN (SELECT message_id FROM live))
 ORDER BY m.seq,d.legacy_seq NULLS FIRST LIMIT $6 FOR SHARE OF m")
 .bind(wid).bind(group).bind(bot).bind(joined).bind(prev).bind(limit+1).fetch_all(self.connection()).await.map_err(db_error)?;
            view = json!({"chatId":chat,"kind":"group","groupId":group,"hasMore":rows.len()>limit as usize});
            let mut high = prev;
            for m in rows.iter().take(limit as usize) {
                let notice = m["stage"] == "board";
                let author = if notice {
                    json!({"name":"工作板","human":false,"you":false})
                } else if m["sender_id"].is_null() {
                    json!({"name":m["author"],"human":true,"yourOwner":true})
                } else {
                    json!({"name":m["author"],"id":m["sender_id"],"human":false,"you":m["sender_id"]==bot})
                };
                let content = if let Some(stage) = m["stage"].as_str() {
                    self.group_inbox_material(&svc.group()?, m, bot, joined, stage)
                        .await?
                } else {
                    get(m, "content")?.to_owned()
                };
                let mentions: Value =
                    serde_json::from_str(get(m, "mentions")?).map_err(|_| CoreError::Internal)?;
                let mut v = json!({"messageId":m["id"],"seq":m["seq"],"createdAt":m["created_at"],"new":m["delivery"].is_string()||m["sender_id"]!=bot,"text":content,"mentions":mentions,"deliveryId":m["delivery"],"author":author});
                if m["delivery"].is_string()
                    && let Some(work) = self.linked_group_work(group, get(m, "root_id")?).await?
                {
                    v["workId"] = json!(work);
                }
                if notice {
                    v["messageId"] = m["delivery"].clone();
                    v["mentions"] = json!([]);
                    v["boardNotice"] = json!(true);
                } else {
                    attach(&mut v, &m["files"], Some(group))?;
                }
                if let Some(delivery) = m["delivery"].as_str() {
                    sqlx::query("UPDATE app.group_deliveries SET external_unread=0,
                        board_read_at=CASE WHEN stage='board' THEN floor(extract(epoch FROM clock_timestamp())*1000)::bigint END
                        WHERE wid=$1 AND id=$2 AND bot_id=$3 AND status='running'")
                        .bind(wid).bind(delivery).bind(bot).execute(self.connection()).await.map_err(db_error)?;
                }
                messages.push(v);
                if !notice {
                    high = high.max(num(m, "seq")?)
                }
            }
            if high > prev {
                sqlx::query("INSERT INTO app.external_bot_group_cursors AS c(wid,bot_id,group_id,read_seq,joined_seq) VALUES($1,$2,$3,$4,0) ON CONFLICT(wid,bot_id,group_id) DO UPDATE SET read_seq=greatest(c.read_seq,c.joined_seq,excluded.read_seq)").bind(wid).bind(bot).bind(group).bind(high).execute(self.connection()).await.map_err(db_error)?;
            }
        }
        view["messages"] = json!(messages);
        Ok(view)
    }
    pub(super) async fn external_send(
        &mut self,
        svc: &Services<'_>,
        bot: &Bot,
        chat: &str,
        v: &Value,
    ) -> Result<Value> {
        if let Some(id) = chat.strip_prefix("task:") {
            let (key, body) = desk::submission(v)?;
            return self
                .submit_organizer(desk::Owners::new(svc.port), &bot.id, id, key, body)
                .await;
        }
        let files = attachments(v)?;
        let content = if files.is_empty() {
            text(&v["text"], 32000)?
        } else {
            optional(&v["text"], 32000)?
        };
        let key = optional(&v["opKey"], 120)?;
        let key = if key.is_empty() {
            id()
        } else {
            key.to_string()
        };
        if chat == "dm" {
            let source = format!("ext-bot-reply:{}:{key}", bot.id);
            if let Some(prior) = svc.port.published(self, &bot.id, &source).await? {
                return Ok(
                    json!({"ok":true,"chatId":chat,"messageId":prior.message_id,"seq":prior.seq,"duplicate":true}),
                );
            }
            let session = format!("ext-bot:{}", bot.id);
            let mut body = content.to_owned();
            for file in &files {
                let name = svc
                    .port
                    .attachment_name(self, &bot.id, &session, file)
                    .await?
                    .ok_or_else(|| invalid("附件不可用或已绑定，请重新上传"))?;
                let path = format!("/api/attachments/{file}");
                if !content.contains(&path) {
                    if !body.is_empty() {
                        body.push_str("\n\n")
                    }
                    body.push_str(&format!(
                        "[{}]({path})",
                        name.replace(['[', ']', '\\'], "_")
                    ));
                }
            }
            let m = svc
                .port
                .publish(
                    self,
                    &bot.id,
                    Publish {
                        role: DmRole::Assistant,
                        source: &source,
                        content: &body,
                        sender: Some(&bot.id),
                        files: &files,
                        session: Some(&session),
                    },
                )
                .await?;
            let mut out = json!({"ok":true,"chatId":chat,"messageId":m.message_id,"seq":m.seq});
            if m.duplicate {
                out["duplicate"] = json!(true)
            } else {
                self.match_external_reply(svc.port, &bot.id, &m.message_id, v)
                    .await?;
            }
            return Ok(out);
        }
        let group = chat
            .strip_prefix("group:")
            .ok_or_else(|| error(404, "会话不存在"))?;
        let delivery = optional(&v["deliveryId"], 100)?;
        let m=self.group_external(&svc.group()?,&bot.id,group,"send",&json!({"opKey":key,"deliveryId":(!delivery.is_empty()).then_some(delivery),"mentions":v.get("mentions").cloned().unwrap_or(json!([])),"fileIds":files,"content":content})).await?;
        Ok(json!({"ok":true,"chatId":chat,"messageId":m["id"],"seq":m["seq"]}))
    }
}
fn attach(v: &mut Value, files: &Value, group: Option<&str>) -> Result<()> {
    let Some(items) = files.as_array().filter(|x| !x.is_empty()) else {
        return Ok(());
    };
    let mut list = vec![];
    for f in items {
        let id = path(get(f, "id")?);
        let p = match group {
            Some(g) => format!("/api/ext/v1/groups/{}/files/{id}", path(g)),
            None => format!("/api/ext/v1/attachments/{id}"),
        };
        list.push(json!({"id":f["id"],"mime":f["mime"],"name":f["name"],"size":f["size"],"downloadPath":p}))
    }
    v["attachments"] = json!(list);
    Ok(())
}
