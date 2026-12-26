//! D17 calls these operations only after checking connector access, the
//! authenticated task, and the current connector version in this transaction.
use super::*;
use core_domain::legacy_digest::canonical;
impl<M: Send> PgTx<M> {
    pub async fn feishu_delivery_list(&mut self, task: &str, other_group: bool) -> Result<Value> {
        self.feishu_authorize_tool(task, true, other_group, None)
            .await?;
        self.feishu_subscriptions().await
    }
    /// Resolve delegated tasks and queued inputs as well as directly accepted
    /// messages. No fallback from an unrecognized public topic to a private grant.
    pub async fn feishu_origin(&mut self, task: &str) -> Result<Option<Value>> {
        let w = self.context().wid();
        Ok(opt!(self,"WITH RECURSIVE chain(task,depth) AS (SELECT $2::text,0 UNION ALL
 SELECT a.parent_task_id,c.depth+1 FROM app.a2a_messages a JOIN chain c ON a.child_task_id=c.task WHERE a.wid=$1 AND c.depth<4)
 SELECT to_jsonb(m)-ARRAY['wid','payload'] FROM chain c CROSS JOIN LATERAL(
 SELECT p.* FROM app.personal_feishu_messages p WHERE p.wid=$1 AND p.task_id=c.task AND p.state='routed'
 UNION ALL SELECT f.* FROM app.agent_topic_inputs t JOIN app.personal_feishu_messages f ON t.wid=f.wid AND t.client_id=f.client_id
 WHERE t.wid=$1 AND t.task_id=c.task AND t.status='accepted' AND f.state='routed'
 ) m ORDER BY c.depth,m.created_at DESC,m.legacy_seq DESC LIMIT 1",w,task))
    }
    pub async fn feishu_authorize_tool(
        &mut self,
        task: &str,
        as_user: bool,
        other_group: bool,
        grant: Option<(&str, &str)>,
    ) -> Result<Option<Value>> {
        let w = self.context().wid();
        let origin = self.feishu_origin(task).await?;
        let group = origin
            .as_ref()
            .filter(|m| m["chat_type"] == "group")
            .map(|m| (value(&m["app_id"]), value(&m["chat_id"])));
        authorize_resource(group, as_user, grant, other_group)?;
        if let Some(m) = &origin {
            let live: bool = val!(
                self,
                "SELECT EXISTS(SELECT FROM app.feishu_destinations d LEFT JOIN app.personal_feishu_apps a USING(wid,app_id) WHERE d.wid=$1 AND d.app_id=$2 AND d.chat_id=$3 AND d.enabled=1 AND d.binding IS NOT DISTINCT FROM $4::jsonb AND (d.binding IS NOT NULL OR (a.connection<>'disabled' AND a.owner_open_id=d.actor_open_id)) AND (d.chat_type='group' OR d.actor_open_id=$5))",
                w,
                value(&m["app_id"]),
                value(&m["chat_id"]),
                (!m["binding"].is_null()).then_some(&m["binding"]),
                value(&m["sender_open_id"])
            );
            if !live {
                return Err(CoreError::Forbidden);
            }
        }
        Ok(origin)
    }
}
impl PgWrite {
    pub async fn feishu_delivery_tool(
        &mut self,
        task: &str,
        other_group: bool,
        call: &str,
        args: &Value,
    ) -> Result<Value> {
        let w = self.context().wid();
        self.feishu_authorize_tool(task, true, other_group, None)
            .await
            .map_err(|e| match e {
                CoreError::Forbidden => error("投递设置仅在本人私人话题操作"),
                other => other,
            })?;
        if args["operation"] == "list" {
            return self.feishu_subscriptions().await;
        }
        if args["operation"] != "upsert" {
            return Err(error("未知投递设置操作"));
        }
        let digest = hash(&canonical(args));
        let prior: Option<(String, String)> = row!(
            self,
            "SELECT request_hash,result_json FROM app.feishu_subscription_receipts WHERE wid=$1 AND call_id=$2",
            w,
            call
        );
        if let Some((old, result)) = prior {
            return if old != digest {
                Err(error("操作标识内容冲突"))
            } else {
                Ok(parse(&result))
            };
        }
        let result = self.feishu_subscribe(args).await?;
        exec!(
            self,
            "INSERT INTO app.feishu_subscription_receipts VALUES($1,$2,$3,$4)",
            w,
            call,
            digest,
            result.to_string()
        );
        Ok(result)
    }
    /// Tool effects use the same UUID ledger as published replies. Return the
    /// operation key to the runner for receipt lookup and suppress auto-reply.
    pub async fn feishu_action(
        &mut self,
        task: &str,
        call: &str,
        app: &str,
        tool: &str,
        args: &Value,
        vault: &VaultKey,
    ) -> Result<Value> {
        self.lock_workflow().await?;
        let w = self.context().wid();
        let m = self
            .feishu_authorize_tool(task, false, false, None)
            .await?
            .ok_or(CoreError::Forbidden)?;
        if m["app_id"] != app {
            return Err(CoreError::Forbidden);
        }
        let chat = value(&m["chat_id"]);
        let digest = hash(&canonical(&json!([task, app, chat, tool, args])));
        let prior: Option<String> = opt!(
            self,
            "SELECT detail_json FROM app.feishu_task_actions WHERE wid=$1 AND id=$2",
            w,
            call
        );
        if let Some(old) = prior {
            let saved = parse(&old);
            return if saved["digest"] == digest {
                Ok(saved["receipt"].clone())
            } else {
                Err(CoreError::InputMismatch)
            };
        }
        let source = format!("tool:{call}");
        let mut target = args["reply_to"].as_str().filter(|v| !v.is_empty());
        let receipt = if tool == "feishu_silence" {
            json!({"ok":true,"silent":true})
        } else {
            let (msg_type, body) = match tool {
                "feishu_send" => {
                    let body = self
                        .vault_redact(vault, text(&args["content"], 16000)?)
                        .await?;
                    let format = value(&args["format"]);
                    if format == "card" {
                        ("interactive", card(&body, None))
                    } else if format == "post" || format != "text" && formatted(&body) {
                        let content = post(&body);
                        if json!(&content).to_string().len() > 28000 {
                            return Err(error("飞书富文本过长，请按段落拆成多条消息发送。"));
                        }
                        ("post", content)
                    } else {
                        ("text", json!({"text":body}).to_string())
                    }
                }
                "feishu_sticker" => {
                    let key = text(&args["sticker_id"], 100)?;
                    let (file,image,mime,digest):(Option<String>,Option<String>,String,Option<String>)=row!(self,"SELECT k.sticker_file_key,k.image_key,s.mime,s.content_hash FROM app.feishu_stickers s LEFT JOIN app.feishu_sticker_keys k ON k.wid=s.wid AND k.sticker_id=s.id AND k.app_id=$3 WHERE s.wid=$1 AND s.id=$2",w,key,app).ok_or(error("表情包不存在"))?;
                    exec!(
                        self,
                        "UPDATE app.feishu_stickers SET use_count=use_count+1,last_used_at=$3 WHERE wid=$1 AND id=$2",
                        w,
                        key,
                        now()
                    );
                    if let Some(file) = file {
                        ("sticker", json!({"file_key":file}).to_string())
                    } else if let Some(image) = image {
                        ("image", json!({"image_key":image}).to_string())
                    } else {
                        ("upload_image",json!({"sticker":key,"digest":digest.ok_or(CoreError::NotFound)?,"mime":mime}).to_string())
                    }
                }
                "feishu_react" => {
                    target = args["message_id"]
                        .as_str()
                        .filter(|s| !s.is_empty())
                        .or(m["message_id"].as_str());
                    let emoji = text(&args["emoji_type"], 64)?;
                    (
                        "reaction",
                        json!({"reaction_type":{"emoji_type":emoji}}).to_string(),
                    )
                }
                _ => return Err(CoreError::Invalid),
            };
            if let Some(mid) = target
                && !val!(
                    self,
                    "SELECT EXISTS(SELECT FROM app.personal_feishu_messages WHERE wid=$1 AND app_id=$2 AND chat_id=$3 AND message_id=$4) OR EXISTS(SELECT FROM app.feishu_delivery_parts WHERE wid=$1 AND app_id=$2 AND chat_id=$3 AND message_id=$4 AND state='sent')",
                    w,
                    app,
                    chat,
                    mid
                )
            {
                return Err(CoreError::Forbidden);
            }
            let group = m["chat_type"] == "group";
            let inline = !args["reply_in_thread"]
                .as_bool()
                .unwrap_or(target.is_some() && m["inline"] != 1);
            let queued = self
                .enqueue_feishu(&Intent {
                    source: &source,
                    app,
                    chat,
                    conversation: value(&m["conversation_id"]),
                    actor: value(&m["sender_open_id"]),
                    audience: if group { "public" } else { "private" },
                    root: target,
                    target: None,
                    job: None,
                    subscription: None,
                    kind: None,
                    scenario: "conversation",
                    inline,
                    part: 0,
                    msg_type,
                    content: body,
                })
                .await?;
            if !queued {
                return Err(CoreError::Conflict);
            }
            json!({"sourceKey":source,"part":0})
        };
        exec!(
            self,
            "INSERT INTO app.feishu_task_actions(wid,id,task_id,app_id,chat_id,action,message_id,detail_json,created_at) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9)",
            w,
            call,
            task,
            app,
            chat,
            tool.trim_start_matches("feishu_"),
            target,
            json!({"digest":digest,"receipt":receipt}).to_string(),
            now()
        );
        Ok(receipt)
    }
}
