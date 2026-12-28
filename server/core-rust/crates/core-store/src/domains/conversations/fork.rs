use super::*;
use core_domain::{
    domains::runtime::event_cost,
    session::v1::{Content, Event, NoticeRole},
};

pub struct CliFork<'a> {
    pub source_key: &'a str,
    pub request_hash: RequestHash,
    pub session_key: &'a str,
    pub bot: &'a str,
    pub actor: &'a str,
    pub title: &'a str,
    pub source_context: serde_json::Map<String, Value>,
    pub prompt: &'a str,
    pub branch_only: bool,
}

impl<M> PgTx<M> {
    /// Look up a previously committed CLI fork topic by its durable source key.
    /// Never creates a topic or mutates state.
    pub async fn cli_fork_receipt(&mut self, source_key: &str) -> Result<Option<(String, String)>> {
        if source_key.is_empty() {
            return Err(CoreError::Invalid);
        }
        let row: Option<(String, String)> = get!(
            self,
            "SELECT t.bot_id, t.conversation_id
             FROM app.inbound_receipt r
             JOIN app.agent_topics t
               ON t.wid = r.wid AND t.conversation_id = r.receipt_id
             WHERE r.wid = app.current_wid()
               AND r.source = 'cli.fork'
               AND r.event_key = $1",
            source_key
        );
        Ok(row)
    }
}

impl PgWrite {
    /// Atomically create a private D07 topic forked from a CLI session.
    ///
    /// - Whole-session fork (`branch_only == false`): creates the private topic
    ///   with `title` and `source_context`, then submits the initial prompt via
    ///   `send_chat` so D07/D08 starts the assistant task.
    /// - Message-anchored fork (`branch_only == true`): creates the private
    ///   topic, publishes the branch context message (`cli-fork-context:<id>`)
    ///   and appends a user `Event::Notice` to `session_event` without starting
    ///   a task.
    ///
    /// Deduplication is anchored on `app.inbound_receipt(source='cli.fork')` in
    /// the same transaction so retries never create duplicate topics.
    pub async fn create_cli_fork_topic(
        &mut self,
        req: CliFork<'_>,
        hooks: &Services,
    ) -> Result<(String, String)> {
        self.lock_workflow().await?;
        let bot = text(req.bot, 100)?;
        let title = text(req.title, 160)?;
        let prompt = text(req.prompt, 32_000)?;
        let source_key = text(req.source_key, 200)?;
        let source_json = canonical(&Value::Object(req.source_context.clone()));
        if source_json.encode_utf16().count() > 8000 {
            return Err(invalid("来源过长"));
        }
        if self.finance_bot().await?.as_deref() == Some(bot) {
            return Err(CoreError::Forbidden);
        }
        let lock = self.lock_for_delivery(bot, false).await?;
        if hooks.external(self, bot).await? {
            return Err(error(409, "外部 Bot 仅支持连续私聊"));
        }
        let conv_id = id();
        if let Some(existing) = self
            .accept_delivery("cli.fork", source_key, req.request_hash, &conv_id)
            .await?
        {
            let saved: Option<(String, String)> = get!(
                self,
                "SELECT bot_id, conversation_id FROM app.agent_topics
                 WHERE wid = app.current_wid() AND conversation_id = $1",
                &existing
            );
            return saved.ok_or(CoreError::NotFound);
        }
        let root = self.open_locked_with_id(&lock, &conv_id, title).await?;
        exec!(
            self,
            "INSERT INTO app.agent_topics(wid,conversation_id,bot_id,audience,source_context,created_at)
             VALUES(app.current_wid(),$1,$2,'private',$3,$4)",
            &conv_id,
            bot,
            &source_json,
            now()
        );
        if req.branch_only {
            let message_id = self
                .publish_locked(
                    &lock,
                    Publication {
                        bot,
                        role: "user",
                        kind: "message",
                        content: prompt,
                        source: &format!("cli-fork-context:{conv_id}"),
                        task: None,
                        conversation: Some(&conv_id),
                        sender: None,
                    },
                )
                .await?;
            let event = Event::Notice {
                role: NoticeRole::User,
                content: vec![Content::Text {
                    text: prompt.to_owned(),
                }],
            };
            let encoded = serde_json::to_value(&event).map_err(|_| CoreError::Invalid)?;
            let cost = event_cost(&event)?;
            let source_ref = format!("message:{message_id}");
            exec!(
                self,
                "INSERT INTO app.session_event(wid,conversation_id,seq,event_id,parent_id,schema_version,kind,payload,source_ref,created_ms,work_tokens)
                 VALUES(app.current_wid(),$1,1,$2,$3,1,'notice',$4,$5,$6,$7)",
                &conv_id,
                &message_id,
                &root,
                &encoded["payload"],
                &source_ref,
                now(),
                cost
            );
            exec!(
                self,
                "UPDATE app.session_branch SET head_id=$1
                 WHERE wid=app.current_wid() AND conversation_id=$2 AND branch_id='main'",
                &message_id,
                &conv_id
            );
            exec!(
                self,
                "INSERT INTO app.session_checkpoint(wid,conversation_id,through,branch_head,model,pending_input_ids)
                 VALUES(app.current_wid(),$1,1,$2,'','{}')",
                &conv_id,
                &message_id
            );
        } else {
            let client = format!("cli-fork:{}", hash(source_key));
            self.send_chat(
                Submission {
                    bot,
                    content: prompt,
                    client: &client,
                    session: req.actor,
                    options: Topic {
                        conversation_id: Some(conv_id.clone()),
                        audience: Some("private".into()),
                        source_context: Some(req.source_context),
                        new_conversation: false,
                        model_selection: None,
                    },
                    queued_model: None,
                },
                hooks,
            )
            .await?;
            // Preserve the explicit `Agent：<title>` topic title after the first input advances `next_input_seq`.
            exec!(
                self,
                "UPDATE app.conversations SET title=$1 WHERE wid=app.current_wid() AND id=$2",
                title,
                &conv_id
            );
        }
        self.audit_run(
            "cli.fork",
            "cli_session",
            req.session_key,
            json!({"sessionId": req.actor, "botId": bot, "conversationId": conv_id}),
        )
        .await?;
        Ok((bot.to_owned(), conv_id))
    }
}
