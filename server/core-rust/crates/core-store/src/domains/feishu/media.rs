use super::*;
use core_domain::domains::attachments::Upload;

#[derive(Default)]
pub struct Media {
    pub parent: Option<Value>,
    pub images: Vec<ChatImage>,
    pub sticker: Option<Value>,
    pub members: Option<Value>,
    pub cli_bytes: i64,
}
pub struct ChatImage {
    pub key: String,
    pub quoted: bool,
    pub upload: Upload,
    pub object: Option<String>,
}
impl<M: Send> PgTx<M> {
    pub async fn feishu_media_bot(&mut self, x: &Inbound) -> Result<String> {
        let w = self.context().wid();
        opt!(self,"SELECT bot_id FROM app.personal_feishu_apps WHERE wid=$1 AND app_id=$2 AND connection<>'disabled' AND ($3 OR owner_open_id=$4)",w,&x.app_id,x.chat_type=="group",&x.sender_open_id).ok_or(CoreError::Forbidden)
    }
    pub async fn feishu_local_quote(&mut self, x: &Inbound, parent: &str) -> Result<Option<Value>> {
        let w = self.context().wid();
        let raw: Option<String> = opt!(
            self,
            "SELECT payload FROM app.personal_feishu_messages WHERE wid=$1 AND app_id=$2 AND chat_id=$3 AND message_id=$4 AND binding IS NOT DISTINCT FROM $5 AND payload IS NOT NULL",
            w,
            &x.app_id,
            &x.chat_id,
            parent,
            x.binding.as_ref().map(|b| json!(b))
        );
        Ok(raw
            .map(|s| parse(&s)["message"].clone())
            .filter(Value::is_object))
    }
    pub async fn feishu_need_members(&mut self, app: &str, chat: &str) -> Result<bool> {
        let w = self.context().wid();
        Ok(!val!(
            self,
            "SELECT EXISTS(SELECT FROM app.feishu_destinations WHERE wid=$1 AND app_id=$2 AND chat_id=$3 AND enabled=1 AND member_sync_at BETWEEN $4-600000 AND $4)",
            w,
            app,
            chat,
            now()
        ))
    }
}
impl PgWrite {
    pub async fn feishu_members(&mut self, app: &str, chat: &str, members: &Value) -> Result<()> {
        let w = self.context().wid();
        if !members.is_object() {
            return Err(CoreError::Invalid);
        }
        exec!(
            self,
            "UPDATE app.feishu_destinations SET member_sync_at=$4,member_profiles=$5 WHERE wid=$1 AND app_id=$2 AND chat_id=$3 AND chat_type='group' AND enabled=1",
            w,
            app,
            chat,
            now(),
            members
        );
        exec!(self,"INSERT INTO app.feishu_users(wid,app_id,open_id,name,updated_at)
            SELECT $1,$2,key,value,$4 FROM jsonb_each_text($3) ORDER BY key
            ON CONFLICT(wid,app_id,open_id) DO UPDATE SET name=excluded.name,updated_at=excluded.updated_at WHERE app.feishu_users.name<>excluded.name",w,app,members,now());
        Ok(())
    }
    pub(super) async fn ingest_feishu(
        &mut self,
        x: &Inbound,
        m: &Value,
        body: &str,
        media: &Media,
    ) -> Result<bool> {
        let w = self.context().wid();
        let app = &x.app_id;
        let chat = &x.chat_id;
        let mid = &x.message_id;
        let ty = message_type(m);
        let started = ty == "text" && matches!(body, "存表情包" | "入库表情包" | "开始存表情包");
        let data = parse(value(&m["content"]));
        if started {
            exec!(
                self,
                "UPDATE app.feishu_destinations SET ingest_until=$4 WHERE wid=$1 AND app_id=$2 AND chat_id=$3 AND enabled=1",
                w,
                app,
                chat,
                now() + 300000
            );
        } else {
            let native = ty == "sticker";
            if !native
                && (ty != "image"
                    || !val!(
                        self,
                        "SELECT EXISTS(SELECT FROM app.feishu_destinations WHERE wid=$1 AND app_id=$2 AND chat_id=$3 AND enabled=1 AND ingest_until>$4 AND ingest_until<=$4+300000)",
                        w,
                        app,
                        chat,
                        now()
                    ))
            {
                return Ok(false);
            }
            let key = value(if native {
                &data["file_key"]
            } else {
                &data["image_key"]
            });
            if key.is_empty() {
                return Ok(true);
            }
            let suffix = key
                .char_indices()
                .rev()
                .nth(5)
                .map_or(key, |(i, _)| &key[i..]);
            let name = if native {
                format!("飞书表情-{suffix}")
            } else {
                format!("表情包-{suffix}")
            };
            let mut input = json!({"name":name,"appId":app});
            if native {
                input["stickerFileKey"] = key.into()
            } else {
                input["imageKey"] = key.into()
            }
            if let Some(img) = &media.sticker {
                input["data"] = img["base64"].clone()
            } else if !native {
                return Err(CoreError::Busy);
            }
            self.feishu_sticker("create", &input).await?;
        }
        let (msg_type, content) = if started {
            (
                "text",
                json!({"text":"好的，接下来 5 分钟发来的图片和表情包都会静默入库。"}),
            )
        } else {
            ("reaction", json!({"reaction_type":{"emoji_type":"OK"}}))
        };
        self.enqueue_feishu(&Intent {
            source: &format!("ingest:{}", client_id(app, chat, mid)),
            app,
            chat,
            conversation: "",
            actor: &x.sender_open_id,
            audience: "private",
            root: (!started).then_some(mid.as_str()),
            target: None,
            job: None,
            subscription: None,
            kind: None,
            scenario: "conversation",
            inline: true,
            part: 0,
            msg_type,
            content: content.to_string(),
        })
        .await?;
        Ok(true)
    }
    pub(super) async fn save_feishu_images(
        &mut self,
        media: &mut Media,
        bot: &str,
        session: &str,
        quote: bool,
    ) -> Result<(Refs, Refs, Vec<String>)> {
        let mut own = Refs::new();
        let mut parent = Refs::new();
        let mut ids = vec![];
        for image in media.images.drain(..).take(10) {
            if image.quoted && !quote {
                continue;
            }
            // Images and their message share one receipt. Retry the durable
            // inbound message rather than acknowledging a partial set of links.
            if self.batch_full() {
                return Err(CoreError::Busy);
            }
            let file = &image.upload.file;
            if file.bot_id != bot {
                return Err(CoreError::Conflict);
            }
            let id = file.id.clone();
            let link = format!("[{}](/api/attachments/{id})", file.name);
            self.begin_item().await?;
            let saved = self
                .save_attachment(
                    image.upload,
                    session,
                    media.cli_bytes,
                    image.object.as_deref(),
                )
                .await;
            match self.end_item(saved).await? {
                Ok(_) => {
                    ids.push(id);
                    if image.quoted {
                        parent.insert(image.key, link);
                    } else {
                        own.insert(image.key, link);
                    }
                }
                Err(CoreError::Legacy { status: 400, .. }) => continue,
                Err(e) => return Err(e),
            }
        }
        Ok((own, parent, ids))
    }
}

impl<M: Send> PgTx<M> {
    pub async fn feishu_task_chat(&mut self, task: &str) -> Result<(String, String, String)> {
        let w = self.context().wid();
        row!(
            self,
            "SELECT t.bot_id,t.conversation_id,t.authorized_session_id
             FROM app.tasks t
             WHERE t.wid=$1 AND t.id=$2 AND t.ended_at IS NULL AND t.status<>'cancelling'
               AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks f WHERE f.wid=$1 AND f.task_id=t.id)",
            w,
            task
        )
        .ok_or(CoreError::Forbidden)
    }
    /// A sticker.save must point to the owner's visible chat, not to a
    /// Feishu task or another attachment accessible to the same assistant.
    pub async fn feishu_sticker_source(
        &mut self,
        task: &str,
        file: &str,
    ) -> Result<core_domain::domains::attachments::Record> {
        let w = self.context().wid();
        if self.feishu_origin(task).await?.is_some() {
            return Err(CoreError::Forbidden);
        }
        let (bot, conv, _) = self.feishu_task_chat(task).await?;
        let record = self.attachment(file).await?.ok_or(CoreError::Forbidden)?;
        if record.file.bot_id != bot
            || record.file.size > 10 * 1024 * 1024
            || !matches!(
                record.file.mime.as_str(),
                "image/png"
                    | "image/jpeg"
                    | "image/webp"
                    | "image/gif"
                    | "application/octet-stream"
            )
        {
            return Err(CoreError::Forbidden);
        }
        let (request,mut body):(String,String)=row!(self,"SELECT r.id,r.content FROM app.chat_visible r JOIN app.agent_task_links l ON l.task_id=r.task_id AND l.bot_id=r.bot_id
        JOIN app.chat_visible source ON source.id=$5 AND source.bot_id=r.bot_id AND source.conversation_id=r.conversation_id
        WHERE l.wid=$1 AND r.task_id=$2 AND r.bot_id=$3 AND r.conversation_id=$4 AND l.origin='owner' AND r.role='user' AND r.kind='message' AND r.source_key LIKE 'agent-input:%'
        AND source.role='user' AND source.kind='message' AND source.seq<=r.seq
        AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks f WHERE f.wid=$1 AND f.task_id=r.task_id)
        AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks f WHERE f.wid=$1 AND f.task_id=source.task_id)
        ORDER BY r.seq DESC LIMIT 1",w,task,&bot,&conv,&record.message).ok_or(CoreError::Forbidden)?;
        let ids: Vec<String> = sqlx::query_scalar(
            "SELECT id FROM app.chat_attachments WHERE wid=$1 AND message_id=$2",
        )
        .bind(w)
        .bind(request)
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?;
        for id in ids {
            let link = format!("/api/attachments/{id}");
            while let Some(i) = body.find(&link) {
                let start = if body[..i].ends_with("](") {
                    body[..i].rfind('[').unwrap_or(i)
                } else {
                    i
                };
                let start = if body[..start].ends_with('!') {
                    start - 1
                } else {
                    start
                };
                let end = i + link.len();
                let end = end + usize::from(body[end..].starts_with(')'));
                body.replace_range(start..end, "");
            }
        }
        if body.trim().is_empty() {
            return Err(error("请在 NexBot 聊天中明确说明要把图片加入表情包库"));
        }
        Ok(record)
    }
}
impl PgWrite {
    pub async fn feishu_chat_sticker(
        &mut self,
        task: &str,
        call: &str,
        args: &Value,
        encoded: &str,
    ) -> Result<Value> {
        self.lock_workflow().await?;
        let key = text(&args["attachmentId"], 100)?;
        let record = self.feishu_sticker_source(task, key).await?;
        let digest = hash(&core_domain::legacy_digest::canonical(&json!([
            "sticker.save",
            task,
            args
        ])));
        if let Some(saved) = self.feishu_tool_result(call, &digest).await? {
            return Ok(saved);
        }
        let (data, _) = sticker_bytes(encoded)?;
        if encoded.starts_with("data:") || data.len() as i64 != record.file.size {
            return Err(CoreError::Invalid);
        }
        let stem = record
            .file
            .name
            .rsplit_once('.')
            .map_or(record.file.name.as_str(), |(n, _)| n)
            .trim();
        let name = match args.get("name") {
            Some(v) => text(v, 80)?,
            None if !stem.is_empty() => clip(stem, 80),
            _ => "表情包",
        };
        let saved=self.feishu_sticker("create",&json!({"name":name,"tags":args["tags"],"usageHint":args["usageHint"],"data":encoded})).await?;
        let result = json!({"ok":true,"stickerId":saved["sticker"]["id"],"name":saved["sticker"]["name"],"created":saved["created"]});
        self.feishu_save_result(call, &digest, &result).await?;
        Ok(result)
    }
    pub async fn feishu_tool_image(
        &mut self,
        task: &str,
        call: &str,
        digest: &str,
        image: ChatImage,
        cli: i64,
    ) -> Result<Value> {
        self.lock_workflow().await?;
        let (bot, conv, session) = self.feishu_task_chat(task).await?;
        let generation: i64 = opt!(
            self,
            "SELECT run_generation FROM app.tasks WHERE wid=$1 AND id=$2 AND ended_at IS NULL FOR UPDATE",
            self.context().wid(),
            task
        )
        .ok_or(CoreError::Forbidden)?;
        if let Some(saved) = self.feishu_tool_result(call, digest).await? {
            return Ok(saved);
        }
        let file = &image.upload.file;
        if file.bot_id != bot || !file.mime.starts_with("image/") {
            return Err(CoreError::Forbidden);
        }
        let link = format!("/api/attachments/{}", file.id);
        let label = format!("[{}]({link})", file.name);
        let result = json!({"attachmentId":file.id,"url":link,"name":file.name,"mime":file.mime,"size":file.size});
        let id = file.id.clone();
        self.save_attachment(image.upload, &session, cli, image.object.as_deref())
            .await?;
        let message = self
            .publish_chat_at(
                crate::domains::conversations::Publication {
                    bot: &bot,
                    role: "assistant",
                    kind: "message",
                    content: &label,
                    source: &format!("attachment:feishu:{call}"),
                    task: Some(task),
                    conversation: Some(&conv),
                    sender: None,
                },
                generation,
            )
            .await?;
        self.bind_attachments(&[id], &bot, &session, &message)
            .await?;
        self.feishu_save_result(call, digest, &result).await?;
        Ok(result)
    }
}
