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
        let lock = self.lock_for_delivery(m.bot, false).await?;
        self.publish_checked(&lock, m, Some(generation)).await
    }

    /// Fresh input can steer a running task. Its admission and publication
    /// share the workflow lock, without any earlier execution to replay.
    pub(in crate::domains) async fn publish_input(&mut self, m: Publication<'_>) -> Result<String> {
        let lock = self.lock_for_delivery(m.bot, false).await?;
        self.publish_locked(&lock, m).await
    }

    pub(in crate::domains) async fn publish_locked(
        &mut self,
        lock: &LockedInbox,
        m: Publication<'_>,
    ) -> Result<String> {
        self.publish_checked(lock, m, None).await
    }

    async fn publish_checked(
        &mut self,
        lock: &LockedInbox,
        m: Publication<'_>,
        generation: Option<i64>,
    ) -> Result<String> {
        if lock.bot != m.bot {
            return Err(CoreError::Forbidden);
        }
        let owner = &lock.owner;
        let prior: Option<(String,)> = get!(
            self,
            "SELECT id FROM app.message WHERE source_key=$1 AND bot_id=$2",
            m.source,
            m.bot
        );
        if let Some((prior,)) = prior {
            return Ok(prior);
        }
        // Receipt lookup above remains valid after withdrawal. Only new
        // writes need a live task fence, held through the message INSERT.
        if let Some(task) = m.task {
            let live: Option<(i64,)> = get!(self,
                "SELECT run_generation FROM app.tasks t WHERE t.id=$1 AND t.bot_id=$2
                 AND NOT EXISTS (SELECT FROM app.memory_forgotten_tasks f WHERE f.wid=t.wid AND f.task_id=t.id)
                 FOR UPDATE OF t", task, m.bot);
            let (current,) = live.ok_or(CoreError::StaleFence)?;
            if generation.is_some_and(|expected| expected != current) {
                return Err(CoreError::StaleFence);
            }
        }
        if let Some(conv) = m.conversation {
            let allowed: bool = val!(
                self,
                "SELECT EXISTS(SELECT FROM app.conversations WHERE id=$1 AND bot_id=$2 AND status<>'deleted')",
                conv,
                m.bot
            );
            if !allowed {
                return Err(invalid("对话不存在"));
            }
        }
        let message = id();
        let seq: i64 = val!(
            self,
            "UPDATE app.inbox SET next_seq=next_seq+1 WHERE bot_id=$1 RETURNING next_seq-1",
            m.bot
        );
        let at = now();
        exec!(self,"INSERT INTO app.message(wid,id,workspace_id,bot_id,owner_id,seq,role,kind,content,source_key,task_id,sender_bot_id,created_ms,conversation_id)
           VALUES(app.current_wid(),$1,'personal',$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,
             COALESCE((SELECT root_conversation_id FROM app.agent_topic_children WHERE conversation_id=$12),$12))",
             &message,m.bot,owner,seq,m.role,m.kind,m.content,m.source,m.task,m.sender,at,m.conversation);
        if matches!(m.role, "assistant" | "system") {
            self.feishu_published();
        }
        let report = m.source.starts_with("job-report:") || m.source.starts_with("routine-report:");
        let push_reply = (m.source.starts_with("answer:") && m.role == "assistant")
            || (report && (m.role == "assistant" || (m.role == "system" && m.kind == "error")))
            || (m.source.starts_with("knowledge-reminder:")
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

    pub async fn send_chat(&mut self, s: Submission<'_>, hooks: &Services) -> Result<Sent> {
        self.lock_workflow().await?;
        let bot = text(s.bot, 100)?;
        let client = text(s.client, 200)?;
        let content = text(s.content, 32_000)?;
        if self.finance_bot().await?.as_deref() == Some(bot) {
            return Err(CoreError::Forbidden);
        }
        self.lock_inbox(bot).await?;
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
        // Check the original receipts too: imports predate app.input_receipt.
        let receipt:Option<(bool,String,Option<String>,String,String,bool)>=get!(self,
           "SELECT true,request_hash,task_id,conversation_id,message_id,status='pending' FROM app.agent_topic_inputs WHERE bot_id=$1 AND client_id=$2
            UNION ALL SELECT false,r.request_hash,r.task_id,r.conversation_id,coalesce(m.id,''),false
            FROM app.agent_input_receipts r LEFT JOIN app.message m ON m.source_key='agent-input:'||r.bot_id||':'||r.client_message_id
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
            return Ok(Sent {
                task_id,
                conversation_id,
                message_id,
                queued: topic.then_some(pending),
            });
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
                let (audience, context, status) = self.topic_scope(bot, conv).await?;
                if status != "open"
                    || opts.audience.as_ref().is_some_and(|a| a != &audience)
                    || (opts.source_context.is_some() && source != context)
                {
                    return Err(invalid("话题受众或来源不可更改"));
                }
                conv.into()
            } else {
                let conv = self.open_conversation(bot, &prefix(content, 60)).await?;
                exec!(self,"INSERT INTO app.agent_topics(wid,conversation_id,bot_id,audience,source_context,created_at)
                  VALUES(app.current_wid(),$1,$2,$3,$4,$5)",&conv,bot,opts.audience.as_deref().unwrap_or("private"),source,now());
                conv
            }
        } else {
            self.main_conversation(bot).await?
        };
        let model = match s.queued_model.or(opts.model_selection) {
            Some(value) => value,
            None => hooks.selection(self, bot).await?,
        };
        let task = if topic {
            None
        } else {
            Some(
                self.accept_chat(&conv, content, client, s.session, Some(&model), hooks)
                    .await?,
            )
        };
        let message = self
            .publish_input(Publication {
                bot,
                content,
                role: "user",
                kind: "message",
                source: &format!("agent-input:{bot}:{client}"),
                task: task.as_deref(),
                conversation: Some(&conv),
                sender: None,
            })
            .await?;
        if topic {
            exec!(self,"INSERT INTO app.agent_topic_inputs(wid,bot_id,client_id,request_hash,conversation_id,message_id,content,session_id,status,model_selection_json)
              VALUES(app.current_wid(),$1,$2,$3,$4,$5,$6,$7,'pending',$8)",bot,client,&digest,&conv,&message,content,s.session,model.to_string());
        } else {
            exec!(self,"INSERT INTO app.agent_input_receipts(wid,bot_id,client_message_id,request_hash,task_id,conversation_id)
            VALUES(app.current_wid(),$1,$2,$3,$4,$5)",bot,client,&digest,&task,&conv);
            exec!(
                self,
                "UPDATE app.inbox SET active_task_id=$1 WHERE bot_id=$2",
                &task,
                bot
            );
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
        let task = if topic {
            self.notify_on_commit(DUE);
            self.drain_conversation(bot, &conv, hooks).await?;
            val!(
                self,
                "SELECT task_id FROM app.agent_topic_inputs WHERE message_id=$1",
                &message
            )
        } else {
            task
        };
        Ok(Sent {
            queued: topic.then_some(task.is_none()),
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
        self.lock_workflow().await?;
        let found: Option<(String,)> = get!(
            self,
            "SELECT bot_id FROM app.conversations WHERE id=$1 AND status='open'",
            conv
        );
        let (bot,) = found.ok_or_else(|| invalid("对话不存在"))?;
        let lock = self.lock_for_delivery(&bot, false).await?;
        self.accept_locked(&lock, conv, content, client, (session, model), hooks)
            .await
    }

    pub(in crate::domains) async fn accept_locked(
        &mut self,
        lock: &LockedInbox,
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
        let head: Option<(i64, String)> = get!(
            self,
            "SELECT c.next_input_seq,r.id FROM app.conversations c
         JOIN app.runtime_sessions r ON r.conversation_id=c.id AND r.status='active'
         WHERE c.id=$1 AND c.bot_id=$2 AND c.status='open' FOR UPDATE OF c",
            conv,
            &bot
        );
        let (seq, runtime) = head.ok_or_else(|| invalid("对话不存在"))?;
        let prior: Option<(String, String)> = get!(
            self,
            "SELECT request_hash,task_id FROM app.conversation_inputs WHERE conversation_id=$1 AND owner_user_id=$2 AND client_message_id=$3",
            conv,
            &owner,
            client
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
        let active: Option<(String, String)> = get!(
            self,
            "SELECT id,status FROM app.tasks WHERE conversation_id=$1 AND ended_at IS NULL FOR UPDATE",
            conv
        );
        let time = now();
        let (task, kind) = if let Some((task, status)) = active {
            if matches!(status.as_str(), "needs_reconciliation" | "cancelling") {
                return Err(invalid("该任务须先处理不确定结果或取消"));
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
                "UPDATE app.tasks SET status=CASE WHEN status IN ('awaiting_approval','paused') THEN 'queued' ELSE status END,version=version+1 WHERE id=$1",
                &task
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
        exec!(
            self,
            "UPDATE app.conversations SET next_input_seq=next_input_seq+1,version=version+1,title=CASE WHEN next_input_seq=1 THEN $2 ELSE title END WHERE id=$1",
            conv,
            prefix(content, 60)
        );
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
        self.notify_on_commit(RUN);
        Ok(task)
    }

    async fn drain_conversation(
        &mut self,
        bot: &str,
        conv: &str,
        hooks: &Services,
    ) -> Result<bool> {
        self.lock_inbox(bot).await?;
        let pending:Option<(String,String,String,String,Option<String>)>=get!(self,
          "SELECT p.message_id,p.content,p.client_id,p.session_id,p.model_selection_json FROM app.agent_topic_inputs p
           JOIN app.conversations c ON c.id=p.conversation_id AND c.status='open'
           WHERE p.bot_id=$1 AND p.conversation_id=$2 AND p.status='pending'
           AND NOT EXISTS(SELECT FROM app.chat_hidden_messages h WHERE h.id=p.message_id)
           AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks h WHERE h.wid=p.wid AND h.task_id=p.task_id)
           AND NOT EXISTS (SELECT FROM app.tasks WHERE conversation_id=$2 AND ended_at IS NULL)
           ORDER BY p.legacy_seq LIMIT 1 FOR UPDATE OF p",bot,conv);
        let Some((msg, content, client, session, selection)) = pending else {
            return Ok(false);
        };
        let model = match selection {
            Some(m) => serde_json::from_str(&m).map_err(|_| CoreError::Invalid)?,
            None => hooks.selection(self, bot).await?,
        };
        let task = self
            .accept_chat(conv, &content, &client, &session, Some(&model), hooks)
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
        exec!(
            self,
            "UPDATE app.message SET task_id=$1 WHERE id=$2 AND deleted_ms IS NULL",
            &task,
            &msg
        );
        exec!(
            self,
            "UPDATE app.input_receipt SET task_id=$1 WHERE scope='bot' AND scope_id=$2 AND client_id=$3 AND task_id IS NULL",
            &task,
            bot,
            client
        );
        Ok(true)
    }

    /// Claim one eligible topic. Re-scan after taking the inbox lock, never
    /// use a cached message body across cancellation or ownership changes.
    pub async fn drain_chat(&mut self, hooks: &Services) -> Result<bool> {
        self.lock_workflow().await?;
        let candidate:Option<(String,String)>=get!(self,"SELECT p.bot_id,p.conversation_id FROM app.agent_topic_inputs p
         JOIN app.conversations c ON c.id=p.conversation_id AND c.status='open'
         JOIN app.bots b ON b.id=p.bot_id AND b.status<>'deleted'
         WHERE p.status='pending'
         AND NOT EXISTS(SELECT FROM app.chat_hidden_messages h WHERE h.id=p.message_id)
         AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks h WHERE h.wid=p.wid AND h.task_id=p.task_id)
         AND NOT EXISTS(SELECT FROM app.tasks t WHERE t.conversation_id=p.conversation_id AND t.ended_at IS NULL)
         ORDER BY p.legacy_seq LIMIT 1");
        match candidate {
            None => Ok(false),
            Some((bot, conv)) => self.drain_conversation(&bot, &conv, hooks).await,
        }
    }
}
