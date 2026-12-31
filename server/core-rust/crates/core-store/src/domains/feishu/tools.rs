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
        self.feishu_source(task, true).await
    }
    /// Replies may follow the background job that produced a report. Only
    /// authorization and approvals may follow delegation to the parent task.
    pub(super) async fn feishu_source(
        &mut self,
        task: &str,
        delegated: bool,
    ) -> Result<Option<Value>> {
        let ids = crate::domains::runtime::bridge::channel_tasks(self, task, delegated).await?;
        self.feishu_lineage_origin(&ids).await
    }
    pub(crate) async fn feishu_lineage_origin(&mut self, ids: &[String]) -> Result<Option<Value>> {
        let w = self.context().wid();
        Ok(opt!(
            self,
            "SELECT to_jsonb(m)-ARRAY['wid','payload']
          FROM unnest($2::text[]) WITH ORDINALITY AS c(task,priority)
          CROSS JOIN LATERAL (
            (SELECT p.* FROM app.personal_feishu_messages p
             WHERE p.wid=$1 AND p.task_id=c.task AND p.state='routed'
             ORDER BY p.created_at DESC,p.legacy_seq DESC LIMIT 1)
            UNION ALL
            (SELECT f.* FROM app.agent_topic_inputs t JOIN app.personal_feishu_messages f
               ON (t.wid,t.client_id)=(f.wid,f.client_id)
             WHERE t.wid=$1 AND t.task_id=c.task AND t.status='accepted' AND f.state='routed'
             ORDER BY f.created_at DESC,f.legacy_seq DESC LIMIT 1)
          ) m ORDER BY c.priority,m.created_at DESC,m.legacy_seq DESC LIMIT 1",
            w,
            ids
        ))
    }
    pub async fn feishu_authorize_tool(
        &mut self,
        task: &str,
        as_user: bool,
        other_group: bool,
        grant: Option<(&str, &str)>,
    ) -> Result<Option<Value>> {
        let origin = self.feishu_origin(task).await?;
        self.check_feishu_origin(origin, as_user, other_group, grant)
            .await
    }
    pub(crate) async fn check_feishu_origin(
        &mut self,
        origin: Option<Value>,
        as_user: bool,
        other_group: bool,
        grant: Option<(&str, &str)>,
    ) -> Result<Option<Value>> {
        let w = self.context().wid();
        let group = origin
            .as_ref()
            .filter(|m| m["chat_type"] == "group")
            .map(|m| (value(&m["app_id"]), value(&m["chat_id"])));
        authorize_resource(group, as_user, grant, other_group)?;
        if let Some(m) = &origin {
            if !m["binding"].is_null() || !m["shared_receiver_pin"].is_null() {
                return Err(CoreError::Forbidden);
            }
            self.require_private_feishu(value(&m["app_id"])).await?;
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
        _: &str,
        args: &Value,
    ) -> Result<Value> {
        if args["operation"] != "list" {
            return Err(CoreError::Forbidden);
        }
        self.feishu_delivery_list(task, other_group).await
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
        let mut target = args["reply_to"]
            .as_str()
            .map(str::trim)
            .filter(|v| !v.is_empty());
        let receipt = if tool == "feishu_silence" {
            json!({"ok":true,"silent":true})
        } else {
            let (msg_type, body) = match tool {
                "feishu_send" => {
                    let body = self
                        .vault_redact(vault, text(&args["content"], 16000)?)
                        .await?;
                    let format = value(&args["format"]);
                    let rich =
                        format == "post" || !matches!(format, "card" | "text") && formatted(&body);
                    let profiles: Value = val!(
                        self,
                        "SELECT member_profiles FROM app.feishu_destinations WHERE wid=$1 AND app_id=$2 AND chat_id=$3",
                        w,
                        app,
                        chat
                    );
                    let body = mention_markup(&body, rich, &args["mentions"], &profiles);
                    let body = self.vault_redact(vault, &body).await?;
                    if format == "card" {
                        ("interactive", card(&body, None))
                    } else if rich {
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
                    let selected;
                    let key = if value(&args["sticker_id"]).trim().is_empty() {
                        selected = self.feishu_stickers(None).await?;
                        let Some(hit) = match_sticker(&selected, value(&args["query"])) else {
                            let available:Vec<_>=selected.iter().take(25).map(|v|json!({"id":v["id"],"name":v["name"],"tags":v["tags"],"usageHint":v["usageHint"]})).collect();
                            return Ok(
                                json!({"ok":false,"error":"未匹配到表情包","available":available,"isError":true}),
                            );
                        };
                        value(&hit["id"])
                    } else {
                        text(&args["sticker_id"], 100)?
                    };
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
            json!({"digest":digest,"receipt":receipt,"reason":if tool=="feishu_silence"{Some(clip(value(&args["reason"]).trim(),200))}else{None}}).to_string(),
            now()
        );
        Ok(receipt)
    }
}

pub struct Management<'a> {
    pub task: &'a str,
    pub other_group: bool,
    pub connector: &'a str,
    pub tool: &'a str,
    pub args: &'a Value,
    pub configured: bool,
}
impl<M: Send> PgTx<M> {
    /// Read-only tool variants do not enter the workflow or receipt path.
    pub async fn feishu_manage_read(&mut self, m: &Management<'_>) -> Result<Value> {
        self.feishu_authorize_tool(m.task, true, m.other_group, None)
            .await?;
        self.feishu_group_app(m.connector).await?;
        match (m.tool, value(&m.args["operation"])) {
            ("feishu_sticker_manage", "list") => {
                Ok(json!({"stickers":self.feishu_stickers(None).await?}))
            }
            ("feishu_group_config", "get") => Ok(
                json!({"defaults":self.feishu_defaults(m.configured).await?,"groups":self.feishu_groups(m.connector,None,m.configured).await?}),
            ),
            ("feishu_group_config", "decisions") => {
                self.feishu_decisions(&Query {
                    v: None,
                    id: m.connector.into(),
                    chat: value(&m.args["chat_id"]).into(),
                    limit: m.args.get("limit").map(|n| {
                        n.as_str()
                            .map(str::to_owned)
                            .unwrap_or_else(|| n.to_string())
                    }),
                })
                .await
            }
            _ => Err(CoreError::Invalid),
        }
    }
    pub async fn feishu_tool_result(&mut self, call: &str, digest: &str) -> Result<Option<Value>> {
        if call.is_empty() {
            return Err(CoreError::Invalid);
        }
        let w = self.context().wid();
        let prior: Option<(String, Value)> = row!(
            self,
            "SELECT r.digest,r.result FROM app.feishu_tool_results r
             JOIN app.tool_calls c ON (c.wid,c.id)=(r.wid,r.call_id)
             JOIN app.tasks t ON (t.wid,t.id,t.bot_id)=(c.wid,c.task_id,c.bot_id)
             JOIN app.bots b ON (b.wid,b.id)=(c.wid,c.bot_id)
             WHERE r.wid=$1 AND r.call_id=$2 AND c.retention_stage<2 AND b.status='active'
               AND c.status NOT IN ('cancelled','rejected') AND t.status NOT IN ('cancelling','cancelled')
               AND NOT (c.arguments_json='{}' AND c.canonical_envelope='{}'
                        AND (c.result_json IS NULL OR c.result_json='null'))
               AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks f
                              WHERE (f.wid,f.task_id)=(c.wid,c.task_id))",
            w,
            call
        );
        match prior {
            Some((old, _)) if old != digest => Err(CoreError::InputMismatch),
            Some((_, v)) => Ok(Some(v)),
            None => Ok(None),
        }
    }
}
impl PgWrite {
    pub async fn feishu_save_result(
        &mut self,
        call: &str,
        digest: &str,
        result: &Value,
    ) -> Result<()> {
        // Passive late receipts are harmless. An exact replay is allowed,
        // but an existing call cannot be rebound to a different request.
        self.record_feishu_result(None, call, digest, result).await
    }

    pub(super) async fn record_feishu_result(
        &mut self,
        task: Option<&str>,
        call: &str,
        digest: &str,
        result: &Value,
    ) -> Result<()> {
        let w = self.context().wid();
        let inserted = exec!(
            self,
            "INSERT INTO app.feishu_tool_results(wid,call_id,digest,result)
             SELECT $1,$2,$3,$4 WHERE $5::text IS NULL OR EXISTS(
                 SELECT FROM app.tool_calls WHERE wid=$1 AND id=$2 AND task_id=$5 AND status='executing')
             ON CONFLICT(wid,call_id) DO NOTHING",
            w,
            call,
            digest,
            result,
            task
        );
        if inserted == 0 {
            let prior = self.feishu_tool_result(call, digest).await?;
            // The caller's mutation and its receipt must commit together.
            // A lost claim must roll back even when the winner used the
            // same arguments, e.g. a duplicate image download.
            if task.is_some() {
                return Err(if prior.is_some() {
                    CoreError::Conflict
                } else {
                    CoreError::Forbidden
                });
            }
            if prior.as_ref().is_some_and(|saved| saved != result) {
                return Err(CoreError::InputMismatch);
            }
        }
        Ok(())
    }
    pub async fn feishu_manage_write(&mut self, call: &str, m: &Management<'_>) -> Result<Value> {
        self.feishu_authorize_tool(m.task, true, m.other_group, None)
            .await?;
        self.feishu_group_app(m.connector).await?;
        let params = m.args;
        let digest = hash(&canonical(&json!([m.task, m.connector, m.tool, params])));
        if let Some(prior) = self.feishu_tool_result(call, &digest).await? {
            return Ok(prior);
        }
        let result = match (m.tool, value(&params["operation"])) {
            ("feishu_sticker_manage", op @ ("update" | "delete")) => {
                let mut input = json!({"id":params["sticker_id"]});
                for (src, dst) in [
                    ("name", "name"),
                    ("tags", "tags"),
                    ("usage_hint", "usageHint"),
                ] {
                    if let Some(v) = params.get(src) {
                        input[dst] = v.clone()
                    }
                }
                let mut saved = self.feishu_sticker(op, &input).await?;
                saved["ok"] = true.into();
                saved
            }
            ("feishu_group_config", "update_defaults") => {
                let config = params.get("jev_config").unwrap_or(params);
                let defaults = self
                    .save_feishu_defaults(&json!({"config":config}), m.configured)
                    .await?;
                json!({"ok":true,"defaults":defaults})
            }
            ("feishu_group_config", "update_group") => {
                let chat = text(&params["chat_id"], 100)?;
                let current = self
                    .feishu_groups(m.connector, Some(chat), m.configured)
                    .await?
                    .pop()
                    .ok_or(CoreError::NotFound)?;
                let mut settings = json!({"id":m.connector,"chatId":chat,"version":current["version"],"trigger":current["trigger"],"context":current["context"].as_str().unwrap_or(""),"replyInThread":current["replyInThread"]});
                for (src, dst) in [
                    ("trigger", "trigger"),
                    ("context", "context"),
                    ("reply_in_thread", "replyInThread"),
                    ("jev_config", "jevConfig"),
                ] {
                    if let Some(v) = params.get(src) {
                        settings[dst] = v.clone()
                    }
                }
                let group = self.save_feishu_group(&settings, m.configured).await?;
                json!({"ok":true,"group":group})
            }
            _ => return Err(CoreError::Invalid),
        };
        self.record_feishu_result(Some(m.task), call, &digest, &result)
            .await?;
        Ok(result)
    }
}
