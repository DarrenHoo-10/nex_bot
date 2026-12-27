use super::*;
use crate::domains::conversations::{Services as Chat, Submission};
use core_wire::domains::conversations::Topic;
use core_wire::internal::RouteEnvelope;

impl<M: Send> PgTx<M> {
    pub async fn feishu_next_inbound(&mut self) -> Result<Option<(Inbound, i64)>> {
        let w = self.context().wid();
        let row: Option<(Value, i64)> = row!(
            self,
            "SELECT to_jsonb(m),next_at FROM app.personal_feishu_messages m WHERE wid=$1 AND state IN ('pending','retry') AND payload IS NOT NULL ORDER BY next_at,created_at,legacy_seq LIMIT 1",
            w
        );
        row.map(|(v, t)| {
            serde_json::from_value(v)
                .map(|m| (m, t))
                .map_err(|_| CoreError::Invalid)
        })
        .transpose()
    }
    pub async fn feishu_judge_input(&mut self, x: &Inbound) -> Result<Option<Value>> {
        let w = self.context().wid();
        let Some((name, overrides, version)): Option<(Option<String>, String, i64)> = row!(
            self,
            "SELECT name,jev_config_json,version FROM app.feishu_group_settings WHERE wid=$1 AND app_id=$2 AND chat_id=$3 AND trigger='jev' AND in_group=1",
            w,
            &x.app_id,
            &x.chat_id
        ) else {
            return Ok(None);
        };
        let Some((sender,assistant,open,app_name)):Option<(String,String,String,Option<String>)>=row!(self,"SELECT
           coalesce(d.member_profiles->>$4::text,(SELECT name FROM app.feishu_users WHERE wid=$1 AND app_id=$2 AND open_id=$4),$4),
           coalesce(nullif(bot.name,''),nullif(a.bot_name,''),'助手'),coalesce(a.bot_open_id,b.bot_open_id,''),a.bot_name
           FROM app.feishu_destinations d LEFT JOIN app.personal_feishu_apps a USING(wid,app_id)
           LEFT JOIN app.feishu_shared_apps b USING(wid,app_id)
           LEFT JOIN app.bots bot ON bot.wid=d.wid AND bot.id=coalesce(a.bot_id,b.bot_id)
           WHERE d.wid=$1 AND d.app_id=$2 AND d.chat_id=$3 AND d.enabled=1 AND d.chat_type='group'
           AND d.binding IS NOT DISTINCT FROM $5 AND (d.binding IS NOT NULL OR (a.owner_open_id=d.actor_open_id AND a.connection<>'disabled'))",
           w,&x.app_id,&x.chat_id,&x.sender_open_id,x.binding.as_ref().map(|s|json!(s))) else{return Ok(None)};
        let defaults = self.feishu_defaults(true).await?;
        let cfg = jev::merge(defaults["config"].clone(), &parse(&overrides));
        let mut recent = list!(
            self,
            "SELECT jsonb_build_object('sender',sender_name,'is_assistant',is_bot=1,'text',text_content,'mentions',mentions_json::jsonb,'has_image',image_key IS NOT NULL) FROM app.feishu_chat_history WHERE wid=$1 AND app_id=$2 AND chat_id=$3 AND message_id<>$4 ORDER BY created_at DESC,legacy_seq DESC LIMIT $5",
            w,
            &x.app_id,
            &x.chat_id,
            &x.message_id,
            number(&cfg["jevContextCount"]).unwrap_or(5)
        );
        recent.reverse();
        let payload = parse(&x.payload);
        let m = &payload["message"];
        let raw = extract(m);
        let mentioned = m["mentions"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|entry| !open.is_empty() && entry["id"]["open_id"] == open);
        let names: Vec<_> = m["mentions"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|entry| {
                entry["name"]
                    .as_str()
                    .or_else(|| entry["id"]["open_id"].as_str())
            })
            .collect();
        let reply: bool = val!(
            self,
            "SELECT EXISTS(SELECT FROM app.feishu_delivery_parts WHERE wid=$1 AND app_id=$2 AND chat_id=$3 AND message_id=$4 AND state='sent')",
            w,
            &x.app_id,
            &x.chat_id,
            m["parent_id"].as_str()
        );
        let mut aliases = words(&cfg["aliases"], 20, 40);
        aliases.push(assistant.clone());
        aliases.extend(app_name);
        let aliases: Vec<_> = aliases
            .iter()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .collect();
        let has_image = !image_keys(m).is_empty() || message_type(m) == "sticker";
        let pre = jev::precheck(
            &mentions(m, raw.clone(), Some(&open)),
            &aliases,
            mentioned,
            !names.is_empty(),
            reply,
            has_image || recent.iter().any(|v| v["is_assistant"] == true),
            &cfg,
        );
        Ok(Some(
            json!({"groupName":name.unwrap_or_else(||x.chat_id.clone()),"assistantName":assistant,"aliases":aliases,"recentMessages":recent,
            "currentMessage":{"sender":sender,"text":mentions(m,raw,None),"mentions":names,"is_reply_to_assistant":reply,"addressed_explicitly":matches!(pre,Some((true,_))),"has_image":has_image},
            "skipJudge":matches!(pre,Some((false,_))),"version":version,"config":cfg}),
        ))
    }
}
impl PgWrite {
    /// Nonces identify signed attempts. The immutable receipt key survives
    /// re-signing and returns the original business id after an ACK loss.
    pub async fn accept_feishu(
        &mut self,
        env: Option<&RouteEnvelope>,
        d: &Delivery,
        hooks: &Services,
    ) -> Result<Receipt> {
        self.lock_workflow().await?;
        let w = self.context().wid();
        let scope = &d.scope;
        if d.destination.wid != w
            || d.destination.target != core_wire::internal::Target::Workspace
            || d.digest != digest(d)
            || d.source_key != source(scope, &d.kind, &d.message_id)
        {
            return Err(CoreError::Forbidden);
        }
        if let Some(e) = env
            && (e.wid != w
                || e.cut_epoch != self.context().cut_epoch()
                || e.deadline <= now()
                || exec!(
                    self,
                    "INSERT INTO app.feishu_nonce VALUES($1,$2,$3) ON CONFLICT DO NOTHING",
                    w,
                    &e.nonce,
                    e.deadline
                ) == 0)
        {
            return Err(CoreError::Unauthorized);
        }
        let prior: Option<(String, String, Option<Value>)> = row!(
            self,
            "SELECT digest,receipt_id,response FROM app.feishu_receipts WHERE wid=$1 AND source_key=$2",
            w,
            &d.source_key
        );
        if let Some((digest, receipt_id, response)) = prior {
            if digest != d.digest {
                return Err(CoreError::InputMismatch);
            }
            return Ok(Receipt {
                source_key: d.source_key.clone(),
                digest,
                receipt_id,
                response,
            });
        }
        let app = &scope.app_id;
        let chat = &scope.chat_id;
        let actor = &scope.actor_open_id;
        let binding = env.map(|_| json!(scope));
        if env.is_some()
            && val!(
                self,
                "SELECT EXISTS(SELECT FROM app.personal_feishu_apps WHERE wid=$1 AND app_id=$2)",
                w,
                app
            )
        {
            return Err(CoreError::Forbidden);
        }
        if env.is_none()
            && !val!(
                self,
                "SELECT EXISTS(SELECT FROM app.personal_feishu_apps WHERE wid=$1 AND app_id=$2 AND connection<>'disabled')",
                w,
                app
            )
        {
            return Err(CoreError::Forbidden);
        }
        if env.is_some() {
            if scope.binding_version <= 0 || scope.identity_version <= 0 {
                return Err(CoreError::Forbidden);
            }
            // G signs the full scope. A delayed packet cannot roll back the
            // local binding, reactivate a revoked generation, or change its owner.
            let local: Option<(Option<Value>, i64, String, String)> = row!(
                self,
                "SELECT binding,enabled,actor_open_id,chat_type FROM app.feishu_destinations WHERE wid=$1 AND app_id=$2 AND chat_id=$3 FOR UPDATE",
                w,
                app,
                chat
            );
            if let Some((stored, enabled, owner, kind)) = local {
                if (kind == "group") != scope.group
                    || (stored.is_none() && (enabled != 1 || owner != *actor))
                {
                    return Err(CoreError::Forbidden);
                }
                if let Some(v) = stored {
                    let prior: Scope =
                        serde_json::from_value(v).map_err(|_| CoreError::Forbidden)?;
                    if prior.tenant_key != scope.tenant_key
                        || prior.app_id != *app
                        || prior.chat_id != *chat
                        || prior.group != scope.group
                        || scope.identity_version < prior.identity_version
                        || scope.binding_version < prior.binding_version
                        || (scope.binding_version == prior.binding_version
                            && (enabled != 1 || owner != *actor || prior.actor_open_id != *actor))
                    {
                        return Err(CoreError::Forbidden);
                    }
                }
            }
        }
        let mut response = None;
        if d.kind == "claim" {
            if !scope.group || env.is_none() {
                return Err(CoreError::Forbidden);
            }
            self.bind_destination(app, chat, "group", actor, binding.as_ref())
                .await?;
        } else if d.kind == "card" {
            let mid = text(&d.event["context"]["open_message_id"], 512)?;
            let action = &d.event["action"]["value"];
            if scope.group || d.event["operator"]["open_id"] != *actor {
                return Err(CoreError::Forbidden);
            }
            let body: Option<String> = opt!(
                self,
                "SELECT p.content FROM app.feishu_delivery_parts p JOIN app.feishu_destinations d USING(wid,app_id,chat_id) WHERE p.wid=$1 AND p.app_id=$2 AND p.chat_id=$3 AND p.message_id=$4 AND p.state='sent' AND p.audience='private' AND p.actor_open_id=$5 AND d.enabled=1 AND d.actor_open_id=$5 AND d.binding IS NOT DISTINCT FROM $6 AND p.binding IS NOT DISTINCT FROM $6 AND p.source_key LIKE 'approval:%' LIMIT 1",
                w,
                app,
                chat,
                mid,
                actor,
                &binding
            );
            let original = parse(&body.ok_or(CoreError::Forbidden)?);
            let buttons = original["elements"]
                .as_array()
                .into_iter()
                .flatten()
                .flat_map(|e| e["actions"].as_array().into_iter().flatten())
                .collect::<Vec<_>>();
            if !buttons.iter().any(|b| b["value"] == *action) {
                return Err(CoreError::Forbidden);
            }
            let task = buttons
                .iter()
                .find_map(|b| b["value"]["taskId"].as_str())
                .ok_or(CoreError::Forbidden)?;
            hooks.session(self, app, chat).await?;
            response = Some(hooks.decide(self, task, action).await?);
        } else if d.kind == "message" {
            let incoming = Incoming::parse(app, &d.event, false)?;
            if incoming.tenant != scope.tenant_key
                || incoming.chat != *chat
                || incoming.id != d.message_id
                || incoming.group != scope.group
                || (!scope.group && incoming.actor != *actor)
            {
                return Err(CoreError::Forbidden);
            }
            let kind = if scope.group { "group" } else { "p2p" };
            if env.is_some() {
                self.bind_destination(app, chat, kind, actor, binding.as_ref())
                    .await?;
            }
            exec!(
                self,
                "INSERT INTO app.personal_feishu_messages(wid,message_id,app_id,chat_id,chat_type,sender_open_id,created_at,payload,binding,client_id) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10) ON CONFLICT DO NOTHING",
                w,
                &d.message_id,
                app,
                chat,
                kind,
                &incoming.actor,
                now(),
                d.event.to_string(),
                &binding,
                client_id(app, chat, &d.message_id)
            );
            // A later inbound event for this chat is a fresh liveness signal.
            exec!(
                self,
                "UPDATE app.personal_feishu_messages SET state='retry',attempts=0,next_at=0 WHERE wid=$1 AND app_id=$2 AND chat_id=$3 AND state='parked' AND binding IS NOT DISTINCT FROM $4::jsonb",
                w,
                app,
                chat,
                &binding
            );
            self.notify_on_commit(RECEIVE_JOB)
        } else {
            return Err(CoreError::Invalid);
        }
        let receipt_id = if d.kind == "message" {
            client_id(app, chat, &d.message_id)
        } else {
            id()
        };
        exec!(
            self,
            "INSERT INTO app.feishu_receipts VALUES($1,$2,$3,$4,$5)",
            w,
            &d.source_key,
            &d.digest,
            &receipt_id,
            &response
        );
        Ok(Receipt {
            source_key: d.source_key.clone(),
            digest: d.digest.clone(),
            receipt_id,
            response,
        })
    }
    async fn bind_destination(
        &mut self,
        app: &str,
        chat: &str,
        kind: &str,
        actor: &str,
        scope: Option<&Value>,
    ) -> Result<()> {
        let w = self.context().wid();
        exec!(self,"INSERT INTO app.feishu_destinations AS d(wid,app_id,chat_id,chat_type,actor_open_id,binding) VALUES($1,$2,$3,$4,$5,$6)
 ON CONFLICT(wid,app_id,chat_id) DO UPDATE SET enabled=1,version=d.version+1,ingest_until=NULL,member_sync_at=NULL,member_profiles='{}',binding=excluded.binding,actor_open_id=excluded.actor_open_id WHERE (d.enabled,d.binding,d.actor_open_id) IS DISTINCT FROM (1,excluded.binding,excluded.actor_open_id)",w,app,chat,kind,actor,scope);
        if kind == "group" {
            exec!(
                self,
                "INSERT INTO app.feishu_group_settings(wid,app_id,chat_id,updated_at) VALUES($1,$2,$3,$4) ON CONFLICT DO NOTHING",
                w,
                app,
                chat,
                now()
            );
        }
        Ok(())
    }
    pub(super) async fn probe_feishu_inbound(&mut self) -> Result<bool> {
        let w = self.context().wid();
        let n=exec!(self,"UPDATE app.personal_feishu_messages SET state='retry',next_at=0 WHERE wid=$1 AND ctid IN
           (SELECT m.ctid FROM app.personal_feishu_messages m WHERE m.wid=$1 AND m.state='parked' AND m.attempts<12 AND m.next_at<=$2
             AND EXISTS(SELECT FROM (
                 SELECT wid,app_id,bot_id FROM app.personal_feishu_apps
                 UNION ALL SELECT wid,app_id,bot_id FROM app.feishu_shared_apps
             ) a JOIN app.bots b ON (b.wid,b.id)=(a.wid,a.bot_id)
             WHERE a.wid=m.wid AND a.app_id=m.app_id AND b.status='active')
             ORDER BY m.next_at LIMIT 32 FOR UPDATE OF m SKIP LOCKED)",w,now());
        if n > 0 {
            self.notify_on_commit(RECEIVE_JOB);
        }
        Ok(n == 32)
    }
    pub async fn resume_feishu_inbound(&mut self) -> Result<()> {
        let w = self.context().wid();
        exec!(
            self,
            "UPDATE app.personal_feishu_messages SET state='retry',attempts=0,next_at=0 WHERE wid=$1 AND state='parked'",
            w
        );
        Ok(())
    }
    pub async fn feishu_inbound_failure(&mut self, x: &Inbound, permanent: bool) -> Result<()> {
        let w = self.context().wid();
        exec!(
            self,
            "UPDATE app.personal_feishu_messages SET state=$5,attempts=attempts+1,next_at=$6,error=$7 WHERE wid=$1 AND app_id=$2 AND chat_id=$3 AND message_id=$4 AND state IN ('pending','retry')",
            w,
            &x.app_id,
            &x.chat_id,
            &x.message_id,
            if permanent {
                "ignored"
            } else if x.attempts >= 9 {
                "parked"
            } else {
                "retry"
            },
            match x.attempts {
                9 | 10 => now() + (1_200_000_i64 << (x.attempts - 9)),
                11.. => i64::MAX,
                _ => now() + (500_i64 << x.attempts.clamp(0, 7)).min(60000),
            },
            if permanent { "revoked" } else { "routing" }
        );
        Ok(())
    }
    pub async fn route_feishu(
        &mut self,
        x: &Inbound,
        shared_bot: Option<(&str, &str)>,
        assessment: Option<(&Value, Option<Value>)>,
        hooks: &Services,
        chat_hooks: &Chat,
    ) -> Result<()> {
        self.route_feishu_media(
            x,
            shared_bot,
            assessment,
            hooks,
            chat_hooks,
            Media::default(),
        )
        .await
    }
    pub async fn route_feishu_media(
        &mut self,
        x: &Inbound,
        shared_bot: Option<(&str, &str)>,
        assessment: Option<(&Value, Option<Value>)>,
        hooks: &Services,
        chat_hooks: &Chat,
        mut media: Media,
    ) -> Result<()> {
        self.lock_workflow().await?;
        let w = self.context().wid();
        let app = &x.app_id;
        let chat = &x.chat_id;
        let mid = &x.message_id;
        let actor = &x.sender_open_id;
        let Some(locked): Option<String> = opt!(
            self,
            "SELECT payload FROM app.personal_feishu_messages WHERE wid=$1 AND app_id=$2 AND chat_id=$3 AND message_id=$4 AND state IN ('pending','retry') AND payload IS NOT NULL FOR UPDATE",
            w,
            app,
            chat,
            mid
        ) else {
            return Ok(());
        };
        if locked != x.payload {
            return Err(CoreError::Conflict);
        }
        let payload = parse(&locked);
        let m = &payload["message"];
        let mut body = extract(m);
        let group = x.chat_type == "group";
        let (bot, bot_open, owner) = if let Some(scope) = &x.binding {
            let (bot, open) = shared_bot.ok_or(CoreError::Forbidden)?;
            if self.feishu_binding(app, chat).await?.as_ref() != Some(scope) {
                return Err(CoreError::Forbidden);
            }
            (
                bot.to_owned(),
                open.to_owned(),
                Some(scope.actor_open_id.clone()),
            )
        } else {
            let (bot,open,owner):(String,Option<String>,Option<String>)=row!(self,"SELECT bot_id,bot_open_id,owner_open_id FROM app.personal_feishu_apps WHERE wid=$1 AND app_id=$2 AND connection<>'disabled' FOR SHARE",w,app).ok_or(CoreError::Forbidden)?;
            (bot, open.unwrap_or_default(), owner)
        };
        let parent = m["parent_id"].as_str();
        let root = m["root_id"].as_str();
        let thread = m["thread_id"].as_str();
        let mentions = m["mentions"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default();
        let mut mention = false;
        for item in mentions {
            let Some(open) = item["id"]["open_id"].as_str() else {
                continue;
            };
            if let Some(name) = item["name"].as_str() {
                exec!(
                    self,
                    "INSERT INTO app.feishu_users VALUES($1,$2,$3,$4,$5) ON CONFLICT(wid,app_id,open_id) DO UPDATE SET name=excluded.name,updated_at=excluded.updated_at",
                    w,
                    app,
                    open,
                    clip(name, 80),
                    now()
                );
            }
            if !bot_open.is_empty() && open == bot_open {
                mention = true
            }
            if let Some(k) = item["key"].as_str().filter(|s| !s.is_empty()) {
                body = body.replace(
                    k,
                    &if open == bot_open {
                        String::new()
                    } else {
                        format!("@{}", value(&item["name"]))
                    },
                )
            }
        }
        let msg_type = message_type(m);
        let raw = parse(value(&m["content"]));
        let mut inline = false;
        let refs: Vec<&str> = [parent, root, thread, Some(mid)]
            .into_iter()
            .flatten()
            .collect();
        let aliases:Vec<(String,String)>=sqlx::query_as("SELECT t.conversation_id,t.root_id FROM app.feishu_topic_aliases t JOIN app.conversations c ON c.wid=t.wid AND c.id=t.conversation_id AND c.status<>'deleted' WHERE t.wid=$1 AND t.app_id=$2 AND t.chat_id=$3 AND t.alias=ANY($4) ORDER BY array_position($4,alias) LIMIT 4").bind(w).bind(app).bind(chat).bind(&refs).fetch_all(self.connection()).await.map_err(db_error)?;
        let mut conv = aliases.first().map(|v| v.0.clone());
        let mut reason = "p2p".to_owned();
        let mut allow = !body.trim().is_empty();
        if !group {
            if owner.as_ref() != Some(actor) {
                if owner.is_none() && !body.is_empty() {
                    let changed = exec!(
                        self,
                        "UPDATE app.personal_feishu_apps SET owner_open_id=$3,bind_code=NULL,bind_expires_at=NULL WHERE wid=$1 AND app_id=$2 AND owner_open_id IS NULL AND bind_code=$4 AND bind_expires_at>$5",
                        w,
                        app,
                        actor,
                        hash(&body),
                        now()
                    );
                    if changed == 1 {
                        self.bind_destination(app, chat, "p2p", actor, None).await?;
                    }
                }
                allow = false;
            } else {
                if x.binding.is_none() {
                    self.bind_destination(app, chat, "p2p", actor, None).await?;
                }
                if self.ingest_feishu(x, m, &body, &media).await? {
                    allow = false
                }
            }
        } else {
            let owner = owner.as_ref().ok_or(CoreError::Forbidden)?;
            let claimed: bool = val!(
                self,
                "SELECT EXISTS(SELECT FROM app.feishu_destinations WHERE wid=$1 AND app_id=$2 AND chat_id=$3 AND actor_open_id=$4 AND enabled=1 AND chat_type='group')",
                w,
                app,
                chat,
                owner
            );
            if !claimed {
                if actor != owner || x.binding.is_some() {
                    return Err(CoreError::Forbidden);
                }
                self.bind_destination(app, chat, "group", actor, None)
                    .await?;
            }
            if let Some(members) = &media.members {
                self.feishu_members(app, chat, members).await?;
            }
            let group:Value=opt!(self,"SELECT to_jsonb(s) FROM app.feishu_group_settings s WHERE wid=$1 AND app_id=$2 AND chat_id=$3 AND in_group=1 FOR UPDATE",w,app,chat).ok_or(CoreError::Forbidden)?;
            inline = group["kind"] != "topic" && thread.is_none() && group["reply_in_thread"] != 1;
            if inline {
                conv = opt!(
                    self,
                    "SELECT id FROM app.conversations WHERE wid=$1 AND id=$2 AND status<>'deleted'",
                    w,
                    group["conversation_id"].as_str()
                )
            }
            let trigger = value(&group["trigger"]);
            if trigger == "jev" {
                let (input, scores) = assessment.ok_or(CoreError::Busy)?;
                let defaults = self.feishu_defaults(true).await?;
                let current = jev::merge(
                    defaults["config"].clone(),
                    &parse(value(&group["jev_config_json"])),
                );
                if input["version"] != group["version"] || current != input["config"] {
                    return Err(CoreError::Conflict);
                }
                let config = &input["config"];
                let reply_to_bot = parent.is_some()
                    && val!(
                        self,
                        "SELECT EXISTS(SELECT FROM app.feishu_delivery_parts WHERE wid=$1 AND app_id=$2 AND chat_id=$3 AND message_id=$4 AND state='sent')",
                        w,
                        app,
                        chat,
                        parent
                    );
                let names = words(&input["aliases"], 22, 200);
                let recent = input["recentMessages"]
                    .as_array()
                    .is_some_and(|rows| rows.iter().any(|v| v["is_assistant"] == true));
                let pre = jev::precheck(
                    &body,
                    &names,
                    mention,
                    !mentions.is_empty(),
                    reply_to_bot,
                    recent || msg_type == "sticker" || !image_keys(m).is_empty(),
                    config,
                );
                let (wake, why) = match (pre, &scores) {
                    (None, _) if input["imageDownloadFailed"] == true => {
                        (false, "image_download_failed")
                    }
                    (Some((false, reason)), _) => (false, reason),
                    (explicit, Some(scores)) => jev::wake(scores, config, explicit.map(|v| v.1)),
                    (pre, None) => pre.unwrap_or((false, "jev_error")),
                };
                allow = wake;
                reason = why.into();
                let out = if why == "jev_error" {
                    "error"
                } else if allow {
                    "allowed"
                } else {
                    "ignored"
                };
                exec!(
                    self,
                    "INSERT INTO app.feishu_jev_decisions(wid,id,app_id,chat_id,message_id,sender_name,preview,outcome,reason,created_at,interaction_json) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11)",
                    w,
                    id(),
                    app,
                    chat,
                    mid,
                    clip(actor, 80),
                    clip(&body, 160),
                    out,
                    why,
                    now(),
                    scores.map(
                        |s| json!({"decision":{"wake":wake,"reason":why},"scores":s}).to_string()
                    )
                );
                exec!(
                    self,
                    "DELETE FROM app.feishu_jev_decisions WHERE wid=$1 AND id IN (SELECT id FROM app.feishu_jev_decisions WHERE wid=$1 AND app_id=$2 AND chat_id=$3 ORDER BY created_at DESC,legacy_seq DESC OFFSET 200 LIMIT 64)",
                    w,
                    app,
                    chat
                );
            } else {
                allow = jev::responds(trigger, mention, !aliases.is_empty(), mentions.len())
                    && (mention || allow);
                reason = if mention {
                    "mention".into()
                } else {
                    trigger.into()
                };
            }
        }
        // Record authorized group context even when the trigger stays quiet.
        // Stranger DMs and binding codes must never enter chat history.
        if group || owner.as_ref() == Some(actor) {
            exec!(self,"INSERT INTO app.feishu_chat_history(wid,app_id,chat_id,message_id,sender_open_id,sender_name,msg_type,text_content,parent_id,root_id,thread_id,mentions_json,image_key,file_key,created_at)
 VALUES($1,$2,$3,$4,$5,COALESCE((SELECT name FROM app.feishu_users WHERE wid=$1 AND app_id=$2 AND open_id=$5),$5),$6,$7,$8,$9,$10,$11,$12,$13,$14)
 ON CONFLICT(wid,app_id,chat_id,message_id) DO UPDATE SET text_content=excluded.text_content,legacy_seq=NULL,created_at=excluded.created_at",w,app,chat,mid,actor,msg_type,clip(&body,1200),parent,root,thread,json!(mentions).to_string(),image_keys(m).first(),raw["file_key"].as_str(),now());
            self.trim_feishu_history(app, chat).await?;
        }
        if !allow {
            exec!(
                self,
                "UPDATE app.personal_feishu_messages SET state='ignored',payload=NULL WHERE wid=$1 AND app_id=$2 AND chat_id=$3 AND message_id=$4",
                w,
                app,
                chat,
                mid
            );
            return Ok(());
        }
        if !inline && aliases.iter().any(|a| Some(&a.0) != conv.as_ref()) {
            return Err(CoreError::Conflict);
        }
        let session = hooks.session(self, app, chat).await?;
        let include_parent=parent.is_some() && media.parent.is_some() && !val!(self,
            "SELECT EXISTS(SELECT FROM app.personal_feishu_messages WHERE wid=$1 AND app_id=$2 AND chat_id=$3 AND message_id=$4 AND conversation_id=$5 AND state='routed')
             OR EXISTS(SELECT FROM app.feishu_delivery_parts WHERE wid=$1 AND app_id=$2 AND chat_id=$3 AND message_id=$4 AND conversation_id=$5)
             OR EXISTS(SELECT FROM app.feishu_topic_aliases WHERE wid=$1 AND app_id=$2 AND chat_id=$3 AND alias=$4 AND job_id IS NOT NULL)",w,app,chat,parent,&conv);
        let (own, quoted, ids) = self
            .save_feishu_images(&mut media, &bot, &session, include_parent)
            .await?;
        if !own.is_empty() {
            body = core_domain::domains::feishu::mentions(
                m,
                render(m, &own),
                group.then_some(bot_open.as_str()),
            )
        }
        if include_parent && let Some(parent) = &media.parent {
            body = with_quote(body.trim(), &quoted_text(parent, &quoted));
        }
        let client = client_id(app, chat, mid);
        let context = json!({"channel":"feishu","appId":app,"chatId":chat,"chatType":x.chat_type,"actorOpenId":actor,"tenantKey":payload["sender"]["tenant_key"],"inline":inline});
        let options = Topic {
            new_conversation: conv.is_none(),
            source_context: if conv.is_none() {
                context.as_object().cloned()
            } else {
                None
            },
            conversation_id: conv,
            audience: Some(if group {
                "public".into()
            } else {
                "private".into()
            }),
            model_selection: None,
        };
        let accepted = self
            .send_chat(
                Submission {
                    bot: &bot,
                    client: &client,
                    session: &session,
                    content: if body.trim().is_empty() {
                        "（在群里 @ 了你）"
                    } else {
                        body.trim()
                    },
                    queued_model: None,
                    options,
                },
                chat_hooks,
            )
            .await?;
        if !ids.is_empty() {
            self.bind_attachments(&ids, &bot, &session, &accepted.message_id)
                .await?;
        }
        let cid = &accepted.conversation_id;
        if inline {
            exec!(
                self,
                "UPDATE app.feishu_group_settings SET conversation_id=$4 WHERE wid=$1 AND app_id=$2 AND chat_id=$3",
                w,
                app,
                chat,
                cid
            );
        }
        let root_id = if inline {
            mid.as_str()
        } else {
            root.or_else(|| aliases.first().map(|p| p.1.as_str()))
                .unwrap_or(mid)
        };
        for alias in refs
            .into_iter()
            .filter(|a| !group || thread.is_some() || *a == mid || *a == root_id)
        {
            exec!(
                self,
                "INSERT INTO app.feishu_topic_aliases AS t(wid,app_id,chat_id,alias,conversation_id,root_id) VALUES($1,$2,$3,$4,$5,$6)
                 ON CONFLICT(wid,app_id,chat_id,alias) DO UPDATE SET conversation_id=excluded.conversation_id,root_id=excluded.root_id,job_id=NULL
                 WHERE NOT EXISTS(SELECT FROM app.conversations c WHERE c.wid=t.wid AND c.id=t.conversation_id AND c.status<>'deleted')",
                w,
                app,
                chat,
                alias,
                cid,
                root_id
            );
        }
        exec!(
            self,
            "UPDATE app.personal_feishu_messages SET task_id=$5,conversation_id=$6,root_id=$7,parent_id=$8,thread_id=$9,inline=$10,trigger_reason=$11,state='routed',client_id=$12,error=NULL,payload=NULL WHERE wid=$1 AND app_id=$2 AND chat_id=$3 AND message_id=$4",
            w,
            app,
            chat,
            mid,
            accepted.task_id,
            cid,
            root_id,
            parent,
            thread,
            i64::from(inline),
            reason,
            client
        );
        Ok(())
    }
    pub(super) async fn trim_feishu_history(&mut self, app: &str, chat: &str) -> Result<()> {
        let w = self.context().wid();
        exec!(
            self,
            "DELETE FROM app.feishu_chat_history WHERE wid=$1 AND app_id=$2 AND chat_id=$3 AND message_id IN (SELECT message_id FROM app.feishu_chat_history WHERE wid=$1 AND app_id=$2 AND chat_id=$3 ORDER BY created_at DESC,legacy_seq DESC OFFSET 100 LIMIT 64)",
            w,
            app,
            chat
        );
        Ok(())
    }
}
