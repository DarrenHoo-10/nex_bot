use super::*;
impl PgWrite {
    /// D07 calls after app.message insert in the same transaction. Missed
    /// notices are harmless because publication and the cursor are durable.
    pub fn feishu_published(&mut self) {
        self.notify_on_commit(PUBLISH)
    }
    pub async fn feishu_publish_batch(&mut self, vault: &VaultKey) -> Result<bool> {
        let w = self.context().wid();
        // Writers in D07 serialize next_seq and message insertion on app.inbox.
        // Take a consistent upper bound; a later insert belongs to the next batch.
        // Match retirement's lock order. A retired bot may still have inbox
        // history, but creating a cursor for it would abort the whole batch.
        let inbox: Option<(String, i64, i64)> = row!(
            self,
            "WITH ready AS MATERIALIZED (
                SELECT b.wid,b.id,COALESCE(c.seq,0) AS seq FROM app.bots b
                JOIN app.inbox i ON (i.wid,i.bot_id)=(b.wid,b.id)
                LEFT JOIN app.feishu_reply_cursors c ON (c.wid,c.bot_id)=(b.wid,b.id)
                WHERE b.wid=$1 AND b.status='active' AND i.next_seq-1>COALESCE(c.seq,0)
                ORDER BY COALESCE(c.seq,0),b.id LIMIT 1 FOR UPDATE OF b SKIP LOCKED)
             SELECT r.id,r.seq,i.next_seq-1 FROM ready r
             JOIN app.inbox i ON (i.wid,i.bot_id)=(r.wid,r.id)
             FOR UPDATE OF i SKIP LOCKED",
            w
        );
        let Some((bot, seq, end)) = inbox else {
            return Ok(false);
        };
        let rows = list!(
            self,
            "SELECT to_jsonb(m) FROM app.chat_visible m WHERE bot_id=$1 AND seq>$2 AND seq<=$3 AND role IN ('assistant','system') AND (kind IN ('message','error') OR source_key LIKE 'job-report:%') ORDER BY seq LIMIT 32",
            &bot,
            seq,
            end
        );
        let mut reached = seq;
        let mut complete = rows.len() < 32;
        for row in &rows {
            if self.batch_full() {
                complete = false;
                break;
            }
            self.begin_item().await?;
            let result = self.queue_reply(row, vault).await;
            let at = now();
            let retry = match self.end_item(result).await? {
                Ok(None) => None,
                Ok(Some(part)) => Some(("placeholder", Some(part), i64::MAX)),
                Err(_) => Some(("error", None, at + 5000)),
            };
            if let Some((reason, part, next)) = retry {
                exec!(
                    self,
                    "INSERT INTO app.feishu_reply_waiting(wid,message_id,created_at,reason,waiting_for,next_at) VALUES($1,$2,$3,$4,$5,$6) ON CONFLICT DO NOTHING",
                    w,
                    value(&row["id"]),
                    at,
                    reason,
                    part,
                    next
                );
            }
            // A failed reply now has its own durable retry. Advance past it,
            // leaving unvisited messages for the next scan.
            reached = number(&row["seq"]).ok_or(CoreError::Internal)?;
        }
        if complete {
            // The remaining interval contains no visible replies.
            reached = end;
        } else if reached == seq {
            return Ok(true);
        }
        exec!(
            self,
            "INSERT INTO app.feishu_reply_cursors AS c(wid,bot_id,seq) VALUES($1,$2,$3) ON CONFLICT(wid,bot_id) DO UPDATE SET seq=GREATEST(excluded.seq,c.seq)",
            w,
            bot,
            reached
        );
        Ok(true)
    }
    pub async fn resume_feishu_waiting(&mut self) -> Result<()> {
        let w = self.context().wid();
        exec!(
            self,
            "UPDATE app.feishu_reply_waiting SET next_at=0,failures=0 WHERE wid=$1 AND next_at=$2 AND waiting_for IS NULL AND reason='error'",
            w,
            i64::MAX
        );
        Ok(())
    }
    pub async fn feishu_waiting(&mut self, vault: &VaultKey) -> Result<bool> {
        let w = self.context().wid();
        let ids:Vec<String>=sqlx::query_scalar("SELECT message_id FROM app.feishu_reply_waiting WHERE wid=$1 AND next_at<=$2 ORDER BY next_at,created_at,message_id LIMIT 16 FOR UPDATE SKIP LOCKED").bind(w).bind(now()).fetch_all(self.connection()).await.map_err(db_error)?;
        for id in &ids {
            if self.batch_full() {
                // Untouched rows stay due, even on a short page.
                return Ok(true);
            }
            self.begin_item().await?;
            let result = self.retry_reply(id, vault).await;
            match self.end_item(result).await? {
                Ok(None) => {
                    exec!(
                        self,
                        "DELETE FROM app.feishu_reply_waiting WHERE wid=$1 AND message_id=$2",
                        w,
                        id
                    );
                }
                Ok(Some(part)) => {
                    exec!(
                        self,
                        "UPDATE app.feishu_reply_waiting SET next_at=$3,reason='placeholder',waiting_for=$4 WHERE wid=$1 AND message_id=$2",
                        w,
                        id,
                        i64::MAX,
                        part
                    );
                }
                Err(_) => {
                    exec!(
                        self,
                        "UPDATE app.feishu_reply_waiting SET failures=failures+1,next_at=CASE WHEN failures>=7 THEN $4 ELSE $3+(5000::bigint << failures) END,reason='error' WHERE wid=$1 AND message_id=$2",
                        w,
                        id,
                        now(),
                        i64::MAX
                    );
                }
            }
        }
        Ok(ids.len() == 16)
    }
    async fn retry_reply(&mut self, id: &str, vault: &VaultKey) -> Result<Option<String>> {
        let row: Option<Value> = opt!(
            self,
            "SELECT to_jsonb(m) FROM app.chat_visible m WHERE id=$1",
            id
        );
        match row {
            Some(row) => self.queue_reply(&row, vault).await,
            None => Ok(None),
        }
    }
    async fn queue_reply(&mut self, row: &Value, vault: &VaultKey) -> Result<Option<String>> {
        let w = self.context().wid();
        let key = value(&row["source_key"]);
        let Some(task) = row["task_id"].as_str() else {
            return Ok(None);
        };
        if key.starts_with("routine-report:")
            || key.starts_with("secret:")
            || !matches!(value(&row["role"]), "assistant" | "system")
        {
            return Ok(None);
        }
        // app.chat_visible keeps the placeholder of an erased or replaced
        // message for the inbox. It is not a reply and must not leave.
        if matches!(value(&row["content"]), "[已遗忘]" | "[已替换]")
            || val!(
                self,
                "SELECT EXISTS(SELECT FROM app.memory_forgotten_tasks WHERE wid=$1 AND task_id=$2)",
                w,
                task
            )
        {
            return Ok(None);
        }
        let report = key.starts_with("job-report:");
        let Some(m) = self.feishu_source(task, false).await? else {
            return Ok(None);
        };
        if val!(
            self,
            "SELECT EXISTS(SELECT FROM app.conversations WHERE wid=$1 AND id=$2 AND status='deleted')",
            w,
            m["conversation_id"].as_str()
        ) {
            return Ok(None);
        }
        let app = value(&m["app_id"]);
        let mut chat = value(&m["chat_id"]).to_owned();
        let system = row["role"] == "system";
        let group = m["chat_type"] == "group";
        let private_error = group && system;
        if !report
            && !private_error
            && val!(
                self,
                "SELECT EXISTS(SELECT FROM app.feishu_task_actions WHERE wid=$1 AND task_id=$2)",
                w,
                task
            )
        {
            return Ok(None);
        }
        let src = if private_error {
            format!("feishu-private-error:{key}")
        } else {
            format!("reply:{key}")
        };
        let mut actor = value(&m["sender_open_id"]).to_owned();
        if private_error {
            let dest: Option<(String, String)> = row!(
                self,
                "SELECT chat_id,actor_open_id FROM app.feishu_destinations WHERE wid=$1 AND app_id=$2 AND enabled=1 AND chat_type='p2p' ORDER BY version DESC,chat_id LIMIT 1",
                w,
                app
            );
            let Some(dest) = dest else { return Ok(None) };
            (chat, actor) = dest;
        }
        let live:Option<Value>=opt!(self,"SELECT binding FROM app.feishu_destinations WHERE wid=$1 AND app_id=$2 AND chat_id=$3 AND enabled=1",w,app,&chat).flatten();
        if !private_error && live.unwrap_or_default() != m["binding"] {
            return Ok(None);
        }
        let placeholder = format!("placeholder:{app}:{chat}:{}", value(&m["message_id"]));
        let pending: Option<(String, Option<String>, String)> = if report || private_error {
            None
        } else {
            row!(
                self,
                "SELECT state,message_id,id FROM app.feishu_delivery_parts WHERE wid=$1 AND source_key=$2 AND app_id=$3 AND chat_id=$4 AND part=0 FOR UPDATE",
                w,
                placeholder,
                app,
                &chat
            )
        };
        let patch = match pending {
            Some((state, mid, _)) if state == "sent" => mid,
            Some((state, _, id)) if !matches!(state.as_str(), "cancelled" | "failed") => {
                return Ok(Some(id));
            }
            _ => None,
        };
        if let Some(card_id) = &patch {
            self.supersede_progress(app, &chat, card_id).await?;
        }
        let mut body = self.vault_redact(vault, value(&row["content"])).await?;
        if system {
            body = format!("出错了：{body}")
        }
        let markdown = !system && !report && formatted(&body);
        let pieces = if report {
            vec![report_body(&body)]
        } else {
            chunks(&body, markdown)
        };
        for (part, chunk) in pieces.into_iter().enumerate() {
            let target = patch.as_deref().filter(|_| part == 0);
            let (msg_type, content) = if report || target.is_some() {
                ("interactive", card(&chunk, None))
            } else if markdown {
                ("post", post(&chunk))
            } else {
                ("text", json!({"text":chunk}).to_string())
            };
            self.enqueue_feishu(&Intent {
                source: &src,
                app,
                chat: &chat,
                actor: &actor,
                conversation: value(&m["conversation_id"]),
                audience: if group && !private_error {
                    "public"
                } else {
                    "private"
                },
                root: if private_error {
                    None
                } else {
                    m["root_id"].as_str().or(m["message_id"].as_str())
                },
                target,
                job: None,
                subscription: None,
                kind: None,
                scenario: "conversation",
                inline: m["inline"] == 1 && !report,
                part: part as i64,
                msg_type,
                content,
            })
            .await?;
        }
        Ok(None)
    }
    pub async fn feishu_report(
        &mut self,
        r: &Report,
        vault: &VaultKey,
        hooks: &Services,
    ) -> Result<Value> {
        self.lock_workflow().await?;
        let w = self.context().wid();
        let scenario = r.scenario.as_deref().unwrap_or("proactive");
        let source = format!(
            "report:{}",
            hash(&format!("{}:{}:{}", r.instance_id, r.report_id, r.version))
        );
        let rows = list!(
            self,
            "SELECT to_jsonb(s)||jsonb_build_object('actor',d.actor_open_id,'bot',coalesce(a.bot_id,sh.bot_id)) FROM app.feishu_subscriptions s JOIN app.feishu_destinations d USING(wid,app_id,chat_id) LEFT JOIN app.personal_feishu_apps a USING(wid,app_id)
            LEFT JOIN app.feishu_shared_apps sh USING(wid,app_id)
            WHERE ((d.binding IS NULL AND a.connection<>'disabled' AND a.owner_open_id=d.actor_open_id)
                OR (sh.bot_id IS NOT NULL AND d.binding->>'actorOpenId'=d.actor_open_id AND a.app_id IS NULL))
            AND (d.chat_type<>'group' OR s.audience='public')
            AND s.wid=$1 AND s.instance_id=$2 AND s.enabled=1 AND d.enabled=1 AND s.kinds_json::jsonb ? $3 AND s.scenarios_json::jsonb ?| ARRAY['all',$4] AND NOT EXISTS(SELECT FROM app.feishu_delivery_parts p WHERE p.wid=s.wid AND p.source_key=$5 AND p.app_id=s.app_id AND p.chat_id=s.chat_id) ORDER BY s.id LIMIT 65",
            w,
            &r.instance_id,
            &r.kind,
            scenario,
            &source
        );
        if rows.len() > 64 {
            return Err(CoreError::TooLarge);
        }
        let mut queued = 0;
        for sub in rows {
            let audience = value(&sub["audience"]);
            let Some(view) = r
                .views
                .iter()
                .find(|v| v.verified && v.audience == audience)
            else {
                continue;
            };
            let body = self.vault_redact(vault, &view.content).await?;
            let conversation = hooks
                .report_topic(self, r, value(&sub["bot"]), audience, &body)
                .await?;
            for (part, chunk) in chunks(&body, false).iter().enumerate() {
                self.enqueue_feishu(&Intent {
                    source: &source,
                    app: value(&sub["app_id"]),
                    chat: value(&sub["chat_id"]),
                    conversation: &conversation,
                    actor: value(&sub["actor"]),
                    audience,
                    root: None,
                    target: None,
                    job: None,
                    subscription: Some((
                        value(&sub["id"]),
                        number(&sub["version"]).ok_or(CoreError::Invalid)?,
                    )),
                    kind: Some(&r.kind),
                    scenario,
                    inline: false,
                    part: part as i64,
                    msg_type: "interactive",
                    content: card(chunk, None),
                })
                .await?;
            }
            queued += 1
        }
        Ok(json!({"durable":true,"queued":queued}))
    }
    pub async fn scan_feishu_approvals(
        &mut self,
        hooks: &Services,
        vault: &VaultKey,
    ) -> Result<usize> {
        self.lock_workflow().await?;
        let w = self.context().wid();
        let mut queued = 0;
        for a in hooks.pending(self, 16).await? {
            let Some(origin) = self.feishu_origin(&a.task).await? else {
                continue;
            };
            let app = value(&origin["app_id"]);
            let Some(conv) = origin["conversation_id"].as_str() else {
                continue;
            };
            let Some((chat,actor)):Option<(String,String)>=row!(self,
               "SELECT d.chat_id,d.actor_open_id FROM app.feishu_destinations d
                JOIN app.feishu_destinations src USING(wid,app_id,actor_open_id)
                LEFT JOIN app.personal_feishu_apps p USING(wid,app_id)
                WHERE d.wid=$1 AND d.app_id=$2 AND d.chat_type='p2p' AND d.enabled=1
                AND src.chat_id=$3 AND src.enabled=1 AND src.binding IS NOT DISTINCT FROM $4::jsonb
                AND (src.chat_type='group' OR src.actor_open_id=$5)
                AND ((d.binding IS NULL AND src.binding IS NULL AND p.connection<>'disabled' AND p.owner_open_id=d.actor_open_id)
                  OR (d.binding->>'actorOpenId'=d.actor_open_id AND d.binding->>'tenantKey'=src.binding->>'tenantKey'
                     AND d.binding->>'identityVersion'=src.binding->>'identityVersion'))
                ORDER BY d.version DESC,d.chat_id LIMIT 1",w,app,value(&origin["chat_id"]),(!origin["binding"].is_null()).then_some(&origin["binding"]),value(&origin["sender_open_id"])) else{continue};
            let label = self.vault_redact(vault, &a.label).await?;
            let body = if a.app_only || label != a.label {
                card(
                    "有一项涉及密钥的操作需要审批，请在 NexBot 应用内处理。",
                    None,
                )
            } else {
                card(&label, Some(&a))
            };
            if self
                .enqueue_feishu(&Intent {
                    source: &format!("approval:{}", a.id),
                    app,
                    chat: &chat,
                    conversation: conv,
                    actor: &actor,
                    audience: "private",
                    root: None,
                    target: None,
                    job: None,
                    subscription: None,
                    kind: None,
                    scenario: "conversation",
                    inline: false,
                    part: 0,
                    msg_type: "interactive",
                    content: body,
                })
                .await?
            {
                queued += 1
            }
        }
        Ok(queued)
    }
}

impl PgWrite {
    async fn supersede_progress(&mut self, app: &str, chat: &str, target: &str) -> Result<()> {
        let w = self.context().wid();
        exec!(
            self,
            "UPDATE app.feishu_delivery_parts SET state='cancelled',error='superseded' WHERE wid=$1 AND app_id=$2 AND chat_id=$3 AND target_id=$4 AND operation='patch' AND source_key LIKE 'progress:%' AND state='pending'",
            w,
            app,
            chat,
            target
        );
        Ok(())
    }
    /// Called on an owner task progress event. Serialize with queue_reply
    /// on the placeholder, and never write a progress patch after the final.
    pub async fn feishu_progress(
        &mut self,
        task: &str,
        raw: &str,
        vault: &VaultKey,
    ) -> Result<bool> {
        self.lock_workflow().await?;
        let w = self.context().wid();
        if raw.trim().is_empty() {
            return Ok(false);
        }
        let Some(m) = self.feishu_authorize_tool(task, false, false, None).await? else {
            return Ok(false);
        };
        if m["chat_type"] != "p2p" {
            return Ok(false);
        }
        let app = value(&m["app_id"]);
        let chat = value(&m["chat_id"]);
        let source = format!("placeholder:{app}:{chat}:{}", value(&m["message_id"]));
        let Some(target): Option<String> = opt!(
            self,
            "SELECT message_id FROM app.feishu_delivery_parts WHERE wid=$1 AND app_id=$2 AND chat_id=$3 AND source_key=$4 AND part=0 AND state='sent' AND message_id IS NOT NULL AND binding IS NOT DISTINCT FROM $5 FOR UPDATE",
            w,
            app,
            chat,
            source,
            (!m["binding"].is_null()).then_some(&m["binding"])
        ) else {
            return Ok(false);
        };
        let masked = self.vault_redact(vault, raw.trim()).await?;
        let short = clip(&masked, 3200);
        let interim = if short.len() == masked.len() {
            masked
        } else {
            format!("{}…", short.trim_end())
        };
        let content = card(&format!("{interim}\n\n*正在继续处理…*"), None);
        if val!(self,"SELECT EXISTS(SELECT FROM app.feishu_delivery_parts WHERE wid=$1 AND app_id=$2 AND chat_id=$3 AND target_id=$4 AND operation='patch'
          AND (source_key NOT LIKE 'progress:%' OR (state IN ('pending','sending','unknown','needs_reconciliation') AND content=$5)))",w,app,chat,&target,&content){return Ok(false)}
        self.supersede_progress(app, chat, &target).await?;
        self.enqueue_feishu(&Intent {
            source: &format!("progress:{}", id()),
            app,
            chat,
            actor: value(&m["sender_open_id"]),
            audience: "private",
            conversation: value(&m["conversation_id"]),
            root: m["root_id"].as_str(),
            target: Some(&target),
            inline: false,
            part: 0,
            job: None,
            subscription: None,
            kind: None,
            scenario: "conversation",
            msg_type: "interactive",
            content,
        })
        .await
    }
}
