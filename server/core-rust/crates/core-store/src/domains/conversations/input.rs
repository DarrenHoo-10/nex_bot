use super::*;

pub struct Submission<'a> {
    pub bot: &'a str,
    pub content: &'a str,
    pub client: &'a str,
    pub session: &'a str,
    pub options: Topic,
    pub queued_model: Option<Value>,
}
pub struct Publication<'a> {
    pub bot: &'a str,
    pub role: &'a str,
    pub kind: &'a str,
    pub content: &'a str,
    pub source: &'a str,
    pub task: Option<&'a str>,
    pub conversation: Option<&'a str>,
    pub sender: Option<&'a str>,
}

enum TopicQueue {
    Active,
    Empty,
    Started,
}

impl PgWrite {
    /// Without an execution token only an unstarted task (generation 0)
    /// can be published. Delayed producers must pass the generation they read.
    pub async fn publish_chat(&mut self, m: Publication<'_>) -> Result<String> {
        self.publish_chat_at(m, 0).await
    }

    pub(in crate::domains) async fn publish_chat_at(
        &mut self,
        m: Publication<'_>,
        generation: i64,
    ) -> Result<String> {
        let inbox = self.authorize_delivery(m.bot, false).await?;
        self.publish_checked(&inbox, m, Some(generation)).await
    }

    /// Fresh input can steer a running task without an earlier execution to replay.
    pub(in crate::domains) async fn publish_input(&mut self, m: Publication<'_>) -> Result<String> {
        let inbox = self.authorize_delivery(m.bot, false).await?;
        self.publish_locked(&inbox, m).await
    }

    pub(in crate::domains) async fn publish_locked(
        &mut self,
        lock: &AuthorizedInbox,
        m: Publication<'_>,
    ) -> Result<String> {
        self.publish_checked(lock, m, None).await
    }

    async fn publish_checked(
        &mut self,
        lock: &AuthorizedInbox,
        m: Publication<'_>,
        generation: Option<i64>,
    ) -> Result<String> {
        if lock.bot != m.bot {
            return Err(CoreError::Forbidden);
        }
        let prior: Option<(String,)> = get!(
            self,
            "SELECT id FROM app.message WHERE source_key=$1 AND bot_id=$2",
            m.source,
            m.bot
        );
        if let Some((prior,)) = prior {
            return Ok(prior);
        }
        // Receipts survive withdrawal. A task publisher can already own the
        // task transition (for example, runtime interruption). Do not go back
        // to a conversation write in that case. Withdrawal advances those
        // tasks before collecting messages, including late task-only reports.
        if m.task.is_none()
            && let Some(conv) = m.conversation
            && exec!(
                self,
                "UPDATE app.conversations SET version=version+1
                 WHERE id=$1 AND bot_id=$2 AND owner_user_id=$3 AND status<>'deleted'",
                conv,
                m.bot,
                &lock.owner
            ) != 1
        {
            return Err(invalid("对话不存在"));
        }
        if let Some(task) = m.task {
            // New task output advances the same version consumed by finish
            // and steering. A cancelled generation cannot publish late.
            let changed = exec!(
                self,
                "UPDATE app.tasks AS t SET version=t.version+1
                 WHERE id=$1 AND bot_id=$2 AND owner_user_id=$3
                   AND ($4::bigint IS NULL OR run_generation=$4)
                   AND ($5::text IS NULL OR t.conversation_id=$5)
                   AND EXISTS(SELECT FROM app.conversations c WHERE c.id=t.conversation_id
                              AND c.bot_id=t.bot_id AND c.status<>'deleted')
                   AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks WHERE task_id=$1)",
                task,
                m.bot,
                &lock.owner,
                generation,
                m.conversation
            );
            // A withdrawal can have committed while the update waited.
            if changed != 1
                || val!(self, "SELECT EXISTS(SELECT FROM app.memory_forgotten_tasks WHERE task_id=$1)
                                      OR EXISTS(SELECT FROM app.memory_pending_targets WHERE kind='tasks' AND target_id=$1)",task) {
                return Err(CoreError::StaleFence);
            }
        }
        // A second publisher can pass the receipt lookup before the first
        // commits. Undo its allocation on a duplicate and return the winner.
        let at = now();
        self.begin_item().await?;
        let inserted = self.append_message(lock, &m, at, false).await;
        let message = match self.end_item(inserted).await? {
            Err(CoreError::Conflict) => {
                let prior: Option<(String,)> = get!(
                    self,
                    "SELECT id FROM app.message WHERE source_key=$1 AND bot_id=$2",
                    m.source,
                    m.bot
                );
                return prior.map(|r| r.0).ok_or(CoreError::Conflict);
            }
            result => result?,
        };
        if matches!(m.role, "assistant" | "system") {
            self.feishu_published();
            let job_report = m.source.starts_with("job-report:");
            if let Some(task) = m.task
                && (job_report
                    || (m.role == "assistant"
                        && m.kind == "message"
                        && m.source.starts_with("answer:"))
                    || (m.role == "system" && m.kind == "error"))
            {
                self.queue_wecom_answer(&message, task, job_report).await?;
            }
        }
        let report = m.source.starts_with("job-report:") || m.source.starts_with("routine-report:");
        let push_reply = (m.source.starts_with("answer:") && m.role == "assistant")
            || (report && (m.role == "assistant" || (m.role == "system" && m.kind == "error")))
            || ((m.source.starts_with("knowledge-reminder:")
                || m.source.starts_with("memory-health:"))
                && m.role == "system"
                && m.task.is_none()
                && m.conversation.is_none());
        if push_reply {
            self.queue_apple_if_enabled(
                &format!("reply:{message}"),
                crate::domains::sync_push::Audience::Reply(m.bot),
                at,
            )
            .await?;
            if report {
                self.notify_push_activity();
            }
        }
        Ok(message)
    }

    // Never prefetch seq. Feishu and clients advance by the committed high
    // water mark, so allocation and publication share one statement and tx.
    async fn append_message(
        &mut self,
        inbox: &AuthorizedInbox,
        m: &Publication<'_>,
        at: i64,
        main_input: bool,
    ) -> Result<String> {
        if m.bot != inbox.bot {
            return Err(CoreError::Forbidden);
        }
        // Even the first insert into a missing inbox can wait on another
        // sender. Delay that unique-key race until the message is ready.
        self.ensure_inbox(inbox).await?;
        let message = id();
        if exec!(self,"WITH allocated AS (
           UPDATE app.inbox i SET next_seq=i.next_seq+1,
                  active_task_id=CASE WHEN $12 THEN $8 ELSE i.active_task_id END
           WHERE i.bot_id=$2 AND i.owner_id=$3
             AND EXISTS(SELECT FROM app.bots b WHERE (b.wid,b.id,b.owner_user_id)=(i.wid,i.bot_id,i.owner_id) AND b.status='active')
           RETURNING wid,bot_id,owner_id,next_seq-1 AS seq
        ) INSERT INTO app.message(wid,id,workspace_id,bot_id,owner_id,seq,role,kind,content,source_key,task_id,sender_bot_id,created_ms,conversation_id)
           SELECT wid,$1,'personal',bot_id,owner_id,seq,$4,$5,$6,$7,$8,$9,$10,
             COALESCE((SELECT root_conversation_id FROM app.agent_topic_children WHERE conversation_id=$11),$11)
           FROM allocated",
           &message,&inbox.bot,&inbox.owner,m.role,m.kind,m.content,m.source,m.task,m.sender,at,m.conversation,main_input) != 1 {
            return Err(CoreError::Forbidden);
        }
        Ok(message)
    }

    async fn chat_receipt(
        &mut self,
        bot: &str,
        client: &str,
        topic: bool,
        digest: &str,
    ) -> Result<Option<Sent>> {
        // Check the original receipts too: imports predate app.input_receipt.
        let receipt:Option<(bool,String,Option<String>,String,String,bool)>=get!(self,
           "SELECT true,request_hash,task_id,conversation_id,message_id,status='pending' FROM app.agent_topic_inputs WHERE bot_id=$1 AND client_id=$2
            UNION ALL SELECT false,r.request_hash,r.task_id,r.conversation_id,coalesce(m.id,''),false
            FROM app.agent_input_receipts r LEFT JOIN app.message m ON m.bot_id=r.bot_id AND m.source_key='agent-input:'||r.bot_id||':'||r.client_message_id
            WHERE r.bot_id=$1 AND r.client_message_id=$2",bot,client);
        if let Some((was_topic, saved, task_id, conversation_id, message_id, pending)) = receipt {
            if topic != was_topic {
                return Err(invalid(if topic {
                    "消息 ID 已使用"
                } else {
                    "消息 ID 已用于话题"
                }));
            }
            if saved != digest {
                return Err(invalid(if topic {
                    "同一消息 ID 的请求不同"
                } else {
                    "同一消息 ID 的内容不同"
                }));
            }
            if pending {
                self.notify_on_commit(DUE)
            }
            return Ok(Some(Sent {
                task_id,
                conversation_id,
                message_id,
                queued: topic.then_some(pending),
            }));
        }
        Ok(None)
    }

    pub async fn send_chat(&mut self, s: Submission<'_>, hooks: &Services) -> Result<Sent> {
        let bot = text(s.bot, 100)?;
        let client = text(s.client, 200)?;
        let content = text(s.content, 32_000)?;
        if self.finance_bot().await?.as_deref() == Some(bot) {
            return Err(CoreError::Forbidden);
        }
        let inbox = self.authorize_delivery(bot, false).await?;
        let opts = s.options;
        let topic = opts.requested();
        if hooks.external(self, bot).await? {
            if topic
                || opts.source_context.is_some()
                || opts.audience.as_deref() == Some("public")
                || opts.model_selection.is_some()
            {
                return Err(error(409, "外部 Bot 仅支持连续私聊"));
            }
            return hooks.external_input(self, bot, content, client).await;
        }
        let digest = if topic {
            topic_hash(content, &opts)?
        } else {
            hash(content)
        };
        if let Some(sent) = self.chat_receipt(bot, client, topic, &digest).await? {
            return Ok(sent);
        }
        let key = InputKey {
            scope: InputScope::Bot(bot.into()),
            client_id: client.into(),
        };
        let preimage = if topic {
            canonical(&json!({"content":content,"options":opts}))
        } else {
            content.into()
        };
        if let ReceiptState::Replay(r) = self
            .reserve_input(key.clone(), RequestHash::of(preimage.as_bytes()))
            .await?
        {
            // A simultaneous admission may have committed since the first
            // lookup. A cancelled queue entry has no task but is not pending.
            if let Some(sent) = self.chat_receipt(bot, client, topic, &digest).await? {
                return Ok(sent);
            }
            let queued = topic.then_some(r.task_id.is_none());
            return Ok(Sent {
                task_id: r.task_id,
                conversation_id: r.conversation_id,
                message_id: r.message_id.unwrap_or_default(),
                queued,
            });
        }
        let conv = if topic {
            let source = canonical(&json!(
                opts.source_context.as_ref().cloned().unwrap_or_default()
            ));
            if let Some(conv) = opts.conversation_id.as_deref().filter(|id| !id.is_empty()) {
                let conv = text(conv, 100)?;
                let (audience, context, status) = self.advance_topic(bot, conv).await?;
                if status != "open"
                    || opts.audience.as_ref().is_some_and(|a| a != &audience)
                    || (opts.source_context.is_some() && source != context)
                {
                    return Err(invalid("话题受众或来源不可更改"));
                }
                conv.into()
            } else {
                let conv = self.open_locked(&inbox, &prefix(content, 60)).await?;
                exec!(self,"INSERT INTO app.agent_topics(wid,conversation_id,bot_id,audience,source_context,created_at)
                  VALUES(app.current_wid(),$1,$2,$3,$4,$5)",&conv,bot,opts.audience.as_deref().unwrap_or("private"),source,now());
                conv
            }
        } else {
            self.main_locked(&inbox).await?
        };
        let model = match s.queued_model.or(opts.model_selection) {
            Some(value) => value,
            None => hooks.selection(self, bot).await?,
        };
        // Start the oldest eligible input before touching the shared seq.
        // When the queue was empty this very submission can start directly.
        let queued = topic
            && opts
                .conversation_id
                .as_deref()
                .is_some_and(|id| !id.is_empty())
            && !matches!(
                self.drain_conversation(&inbox, &conv, hooks).await?,
                TopicQueue::Empty
            );
        let task = if queued {
            None
        } else {
            Some(
                self.accept_locked(
                    &inbox,
                    &conv,
                    content,
                    client,
                    (s.session, Some(&model)),
                    hooks,
                )
                .await?,
            )
        };
        let message = self
            .append_message(
                &inbox,
                &Publication {
                    bot,
                    content,
                    role: "user",
                    kind: "message",
                    source: &format!("agent-input:{bot}:{client}"),
                    task: task.as_deref(),
                    conversation: Some(&conv),
                    sender: None,
                },
                now(),
                !topic,
            )
            .await?;
        if topic {
            exec!(self,"INSERT INTO app.agent_topic_inputs(wid,bot_id,client_id,request_hash,conversation_id,message_id,content,session_id,status,model_selection_json,task_id)
              VALUES(app.current_wid(),$1,$2,$3,$4,$5,$6,$7,$8,$9,$10)",bot,client,&digest,&conv,&message,content,s.session,
              if queued {"pending"} else {"accepted"},model.to_string(),&task);
            self.notify_on_commit(DUE);
        } else {
            exec!(self,"INSERT INTO app.agent_input_receipts(wid,bot_id,client_message_id,request_hash,task_id,conversation_id)
            VALUES(app.current_wid(),$1,$2,$3,$4,$5)",bot,client,&digest,&task,&conv);
        }
        self.complete_input(
            &key,
            InputReceipt {
                task_id: task.clone(),
                conversation_id: conv.clone(),
                message_id: Some(message.clone()),
            },
        )
        .await?;
        Ok(Sent {
            queued: topic.then_some(queued),
            task_id: task,
            conversation_id: conv,
            message_id: message,
        })
    }

    pub async fn accept_chat(
        &mut self,
        conv: &str,
        content: &str,
        client: &str,
        session: &str,
        model: Option<&Value>,
        hooks: &Services,
    ) -> Result<String> {
        let found: Option<(String,)> = get!(
            self,
            "SELECT bot_id FROM app.conversations WHERE id=$1 AND status='open'",
            conv
        );
        let (bot,) = found.ok_or_else(|| invalid("对话不存在"))?;
        let lock = self.authorize_delivery(&bot, false).await?;
        self.accept_locked(&lock, conv, content, client, (session, model), hooks)
            .await
    }

    pub(in crate::domains) async fn accept_locked(
        &mut self,
        lock: &AuthorizedInbox,
        conv: &str,
        content: &str,
        client: &str,
        identity: (&str, Option<&Value>),
        hooks: &Services,
    ) -> Result<String> {
        let content = text(content, 32_000)?;
        let client = text(client, 200)?;
        let (session, model) = identity;
        if self.finance_bot().await?.as_ref() == Some(&lock.bot)
            || self.is_finance_session(session).await?
            || val!(
                self,
                "SELECT EXISTS(SELECT FROM app.stock_history_aliases WHERE wid=app.current_wid() AND conversation_id=$1)",
                conv
            )
        {
            return Err(CoreError::Forbidden);
        }
        let bot = lock.bot.clone();
        let owner = lock.owner.clone();
        if hooks.external(self, &bot).await? {
            return Err(invalid("外部 Bot 不支持此操作"));
        }
        let prior: Option<(String, String)> = get!(
            self,
            "SELECT request_hash,task_id FROM app.conversation_inputs WHERE conversation_id=$1 AND owner_user_id=$2 AND client_message_id=$3 AND bot_id=$4",
            conv,
            &owner,
            client,
            &bot
        );
        let digest = hash(content);
        if let Some((old, task)) = prior {
            if old != digest {
                return Err(invalid("消息标识已用于不同内容"));
            }
            return Ok(task);
        }
        let key = InputKey {
            scope: InputScope::Conversation(conv.into()),
            client_id: client.into(),
        };
        if let ReceiptState::Replay(receipt) = self
            .reserve_input(key.clone(), RequestHash::of(content.as_bytes()))
            .await?
        {
            return receipt.task_id.ok_or(CoreError::Conflict);
        }
        let head: Option<(i64, String, bool)> = get!(
            self,
            "UPDATE app.conversations c SET next_input_seq=c.next_input_seq+1,version=c.version+1,
                title=CASE WHEN c.next_input_seq=1 THEN $4 ELSE c.title END
             FROM app.runtime_sessions r
             WHERE (r.wid,r.conversation_id,r.bot_id)=(c.wid,c.id,c.bot_id) AND r.status='active'
               AND c.id=$1 AND c.bot_id=$2 AND c.owner_user_id=$3 AND c.status='open'
             RETURNING c.next_input_seq-1,r.id,
                EXISTS(SELECT FROM app.run_lease l WHERE l.conversation_id=c.id AND l.task_id IS NULL)",
            conv,
            &bot,
            &owner,
            prefix(content,60)
        );
        let (seq, runtime, maintenance) = head.ok_or_else(|| invalid("对话不存在"))?;
        let active: Option<(String, String, i64)> = get!(
            self,
            "SELECT id,status,version FROM app.tasks WHERE conversation_id=$1 AND ended_at IS NULL",
            conv
        );
        let time = now();
        let (task, kind) = if let Some((task, status, version)) = active {
            if matches!(status.as_str(), "needs_reconciliation" | "cancelling") {
                return Err(invalid("该任务须先处理不确定结果或取消"));
            }
            // Win against cancellation, settlement or an approval decision
            // before invalidating any calls. A lost race rolls back this input.
            if exec!(self,"UPDATE app.tasks AS t
                SET status=CASE WHEN status IN ('awaiting_approval','paused') THEN 'queued' ELSE status END,version=version+1
                WHERE id=$1 AND version=$2 AND status=$3 AND ended_at IS NULL
                  AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks f WHERE f.task_id=t.id)
                  AND NOT EXISTS(SELECT FROM app.memory_pending_targets p WHERE p.kind='tasks' AND p.target_id=t.id)",
                &task,version,&status) != 1 {
                return Err(CoreError::Conflict);
            }
            hooks
                .change(self, Change::InvalidateApprovals(&task))
                .await?;
            let reason = json!({"error":"新的用户输入使旧审批失效"}).to_string();
            exec!(
                self,
                "UPDATE app.tool_calls SET status='cancelled',result_json=$2,result_hash=$3 WHERE task_id=$1 AND status IN ('awaiting_approval','ready')",
                &task,
                &reason,
                hash(&reason)
            );
            exec!(
                self,
                "UPDATE app.chat_dispatch SET due_ms=$2 WHERE task_id=$1",
                &task,
                time
            );
            (
                task,
                if status == "awaiting_approval" {
                    "supplement"
                } else {
                    "steer"
                },
            )
        } else {
            let task = id();
            let selection = match model {
                Some(m) => m.clone(),
                None => hooks.selection(self, &bot).await?,
            };
            exec!(self,"INSERT INTO app.tasks(wid,id,workspace_id,owner_user_id,bot_id,conversation_id,initiated_by_session_id,authorized_session_id,objective,status,created_at,deadline_at)
             VALUES(app.current_wid(),$1,'personal',$2,$3,$4,$5,$5,$6,'queued',$7,$8)",&task,&owner,&bot,conv,session,content,time,time+1);
            exec!(
                self,
                "INSERT INTO app.chat_dispatch(wid,task_id,selection,due_ms) VALUES(app.current_wid(),$1,$2,$3)",
                &task,
                selection,
                time
            );
            if model.is_some() {
                exec!(
                    self,
                    "INSERT INTO app.agent_task_links(wid,task_id,bot_id,origin,source_key) VALUES(app.current_wid(),$1,$2,'owner','owner-task:'||$1)",
                    &task,
                    &bot
                );
            }
            (task, "start")
        };
        let input = id();
        exec!(self,"INSERT INTO app.conversation_inputs(wid,id,workspace_id,owner_user_id,bot_id,conversation_id,task_id,sender_session_id,client_message_id,input_seq,input_kind,content_json,request_hash,status,created_at)
         VALUES(app.current_wid(),$1,'personal',$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,'accepted',$12)",&input,&owner,&bot,conv,&task,session,client,seq,kind,json!({"text":content}).to_string(),digest,time);
        exec!(self,"INSERT INTO app.runtime_input_deliveries(wid,input_id,workspace_id,owner_user_id,bot_id,conversation_id,runtime_session_id,channel,status,created_at)
         VALUES(app.current_wid(),$1,'personal',$2,$3,$4,$5,$6,'pending',$7)",&input,owner,bot,conv,runtime,if kind=="start"{"prompt"}else{"steer"},time);
        exec!(self,"INSERT INTO app.transcript(wid,id,conversation_id,task_id,role,content,source_key,created_at)
           VALUES(app.current_wid(),$1,$2,$3,'user',$4,$5,$6)",id(),conv,&task,content,format!("input:{input}"),time);
        self.complete_input(
            &key,
            InputReceipt {
                task_id: Some(task.clone()),
                conversation_id: conv.into(),
                message_id: None,
            },
        )
        .await?;
        // A new prompt can also interrupt an active maintenance run through
        // stop_maintenance. Replays and queued-only submissions skip this.
        if kind != "start" || maintenance {
            self.invalidate_runtime();
        }
        self.notify_on_commit(RUN);
        Ok(task)
    }

    async fn drain_conversation(
        &mut self,
        inbox: &AuthorizedInbox,
        conv: &str,
        hooks: &Services,
    ) -> Result<TopicQueue> {
        let bot = &inbox.bot;
        if val!(
            self,
            "SELECT EXISTS(SELECT FROM app.tasks WHERE conversation_id=$1 AND ended_at IS NULL)",
            conv
        ) {
            return Ok(TopicQueue::Active);
        }
        let pending:Option<(String,String,String,String,Option<String>)>=get!(self,
          "SELECT p.message_id,p.content,p.client_id,p.session_id,p.model_selection_json FROM app.agent_topic_inputs p
           JOIN app.message m ON (m.wid,m.id,m.bot_id)=(p.wid,p.message_id,p.bot_id)
           WHERE p.bot_id=$1 AND p.conversation_id=$2 AND p.status='pending'
           AND m.deleted_ms IS NULL
           AND NOT EXISTS(SELECT FROM app.chat_hidden_messages h WHERE h.id=p.message_id)
           AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks h WHERE h.wid=p.wid AND h.task_id IN (p.task_id,m.task_id))
           AND NOT EXISTS(SELECT FROM app.memory_pending_targets h WHERE (h.kind='messages' AND h.target_id=p.message_id)
                            OR (h.kind='tasks' AND h.target_id IN (p.task_id,m.task_id)))
           ORDER BY p.legacy_seq LIMIT 1",bot,conv);
        let Some((msg, content, client, session, selection)) = pending else {
            return Ok(TopicQueue::Empty);
        };
        let model = match selection {
            Some(m) => serde_json::from_str(&m).map_err(|_| CoreError::Invalid)?,
            None => hooks.selection(self, bot).await?,
        };
        let task = self
            .accept_locked(
                inbox,
                conv,
                &content,
                &client,
                (&session, Some(&model)),
                hooks,
            )
            .await?;
        if exec!(
            self,
            "UPDATE app.agent_topic_inputs SET status='accepted',task_id=$1 WHERE message_id=$2 AND status='pending'",
            &task,
            &msg
        ) != 1
        {
            return Err(CoreError::Conflict);
        }
        if exec!(
            self,
            "UPDATE app.message SET task_id=$1 WHERE id=$2 AND deleted_ms IS NULL
              AND NOT EXISTS(SELECT FROM app.chat_hidden_messages WHERE id=$2)
              AND NOT EXISTS(SELECT FROM app.memory_pending_targets WHERE kind='messages' AND target_id=$2)",
            &task,
            &msg
        ) != 1 {
            return Err(CoreError::Conflict);
        }
        exec!(
            self,
            "UPDATE app.input_receipt SET task_id=$1 WHERE scope='bot' AND scope_id=$2 AND client_id=$3 AND task_id IS NULL",
            &task,
            bot,
            client
        );
        Ok(TopicQueue::Started)
    }

    /// The candidate is only a hint. A stale worker cannot promote a later
    /// input after an edit, deletion, stop or another worker's claim.
    pub async fn drain_chat(&mut self, hooks: &Services) -> Result<bool> {
        let candidate:Option<(String,String,i64)>=get!(self,"SELECT p.bot_id,p.conversation_id,c.version FROM app.agent_topic_inputs p
         JOIN app.conversations c ON c.id=p.conversation_id AND c.bot_id=p.bot_id AND c.status='open'
         JOIN app.bots b ON b.id=p.bot_id AND b.status='active'
         JOIN app.message m ON (m.wid,m.id,m.bot_id)=(p.wid,p.message_id,p.bot_id)
         WHERE p.status='pending'
         AND m.deleted_ms IS NULL
         AND NOT EXISTS(SELECT FROM app.chat_hidden_messages h WHERE h.id=p.message_id)
         AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks h WHERE h.wid=p.wid AND h.task_id IN (p.task_id,m.task_id))
         AND NOT EXISTS(SELECT FROM app.memory_pending_targets h WHERE (h.kind='messages' AND h.target_id=p.message_id)
                            OR (h.kind='tasks' AND h.target_id IN (p.task_id,m.task_id)))
         AND NOT EXISTS(SELECT FROM app.tasks t WHERE t.conversation_id=p.conversation_id AND t.ended_at IS NULL)
         ORDER BY p.legacy_seq LIMIT 1");
        let Some((bot, conv, version)) = candidate else {
            return Ok(false);
        };
        let inbox = self.authorize_delivery(&bot, false).await?;
        if exec!(
            self,
            "UPDATE app.conversations SET version=version+1
             WHERE id=$1 AND bot_id=$2 AND status='open' AND version=$3",
            &conv,
            &bot,
            version
        ) != 1
        {
            self.notify_on_commit(DUE);
            return Ok(false);
        }
        Ok(matches!(
            self.drain_conversation(&inbox, &conv, hooks).await?,
            TopicQueue::Started
        ))
    }
}
