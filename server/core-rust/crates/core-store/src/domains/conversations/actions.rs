use super::*;

impl PgWrite {
    pub async fn mark_read(&mut self, bot: &str, conv: Option<&str>, seq: i64) -> Result<()> {
        if !(0..=MAX_SEQ).contains(&seq) {
            return Err(invalid("读取位置无效"));
        }
        self.lock_workflow().await?;
        if let Some(c) = conv {
            self.topic_scope(bot, c).await?;
            exec!(
                self,
                "UPDATE app.agent_topics SET read_seq=greatest(read_seq,least($1,coalesce((SELECT max(seq) FROM app.message WHERE conversation_id=$2),0))) WHERE conversation_id=$2",
                seq,
                c
            );
        } else {
            self.lock_inbox(bot).await?;
            exec!(
                self,
                "UPDATE app.inbox SET read_seq=greatest(read_seq,least($1,next_seq-1)) WHERE bot_id=$2",
                seq,
                bot
            );
        }
        Ok(())
    }

    pub async fn new_episode(&mut self, bot: &str, hooks: &Services) -> Result<bool> {
        self.lock_workflow().await?;
        self.lock_inbox(bot).await?;
        let current:Option<(String,bool)>=get!(self,"SELECT c.id,EXISTS(SELECT FROM app.tasks WHERE conversation_id=c.id AND ended_at IS NULL)
            FROM app.assistant_conversations a JOIN app.conversations c ON a.conversation_id=c.id WHERE a.bot_id=$1 AND c.status='open' FOR UPDATE OF c",bot);
        match current {
            Some((_, true)) => Err(invalid("请等待当前任务结束后再开启新话题")),
            Some((conv, false)) => hooks.mark_topic(self, &conv).await,
            None => Ok(false),
        }
    }

    pub async fn edit_queued(
        &mut self,
        conv: &str,
        message: &str,
        mut s: Submission<'_>,
        hooks: &Services,
    ) -> Result<Sent> {
        self.lock_workflow().await?;
        self.topic_scope(s.bot, conv).await?;
        let digest = hash(&canonical(
            &json!({"conversationId":conv,"messageId":message,"content":s.content}),
        ));
        let prior: Option<(String,)> = get!(
            self,
            "SELECT request_hash FROM app.agent_topic_edits WHERE bot_id=$1 AND client_id=$2",
            s.bot,
            s.client
        );
        let selection: Option<String> = if let Some((old,)) = prior {
            if old != digest {
                return Err(invalid("编辑请求标识已用于不同内容"));
            }
            val!(
                self,
                "SELECT model_selection_json FROM app.agent_topic_inputs WHERE bot_id=$1 AND client_id=$2",
                s.bot,
                s.client
            )
        } else {
            let pending:Option<(Option<String>,)>=get!(self,"UPDATE app.agent_topic_inputs SET status='cancelled',content='[已替换]'
              WHERE bot_id=$1 AND conversation_id=$2 AND message_id=$3 AND status='pending' AND task_id IS NULL RETURNING model_selection_json",s.bot,conv,message);
            let (selection,) = pending
                .ok_or_else(|| invalid("只能编辑尚未开始的排队消息，执行后的操作须先核对"))?;
            exec!(
                self,
                "UPDATE app.message SET content='[已替换]' WHERE id=$1",
                message
            );
            hooks
                .change(
                    self,
                    Change::RevokeMessages {
                        bot: s.bot,
                        ids: &[message.into()],
                        tasks: &[],
                    },
                )
                .await?;
            exec!(
                self,
                "INSERT INTO app.agent_topic_edits(wid,bot_id,client_id,request_hash) VALUES(app.current_wid(),$1,$2,$3)",
                s.bot,
                s.client,
                digest
            );
            selection
        };
        if let Some(json) = selection {
            let saved: Value = serde_json::from_str(&json).map_err(|_| CoreError::Invalid)?;
            if saved["botDefault"] == true {
                s.queued_model = Some(saved)
            } else {
                s.options.model_selection = Some(saved)
            }
        }
        s.options.conversation_id = Some(conv.to_owned());
        self.send_chat(s, hooks).await
    }

    pub async fn retry_topic(
        &mut self,
        bot: &str,
        conv: &str,
        task: &str,
        client: &str,
        session: &str,
        hooks: &Services,
    ) -> Result<Sent> {
        self.lock_workflow().await?;
        self.topic_scope(bot, conv).await?;
        let prior:Option<(String,Option<Value>)>=get!(self,"SELECT t.objective,coalesce(nullif(d.selection,'{}'::jsonb),m.selection_json::jsonb)
            FROM app.tasks t LEFT JOIN app.chat_dispatch d ON d.task_id=t.id
            LEFT JOIN app.task_model_selections m ON m.task_id=t.id AND m.wid=t.wid
            WHERE t.id=$1 AND t.conversation_id=$2 AND t.ended_at IS NOT NULL AND t.status IN ('failed','cancelled')
            AND NOT EXISTS (SELECT FROM app.memory_forgotten_tasks f WHERE f.task_id=t.id) FOR UPDATE OF t",task,conv);
        let (content, model) = prior.ok_or_else(|| invalid("本任务不可重试"))?;
        let tree:Vec<(String,bool,bool)>=rows!(self,"WITH RECURSIVE work(id) AS (SELECT $1::text UNION SELECT a.child_task_id FROM app.a2a_messages a JOIN work w ON a.parent_task_id=w.id)
         SELECT t.id,t.ended_at IS NULL,EXISTS(SELECT FROM app.tool_calls c WHERE c.task_id=t.id AND c.status IN ('succeeded','executing','unknown')
          AND c.retention_stage<2 AND NOT c.tool_name=ANY($2)) FROM work JOIN app.tasks t ON work.id=t.id",task,READ_ONLY);
        if tree.iter().any(|(_, open, _)| *open) {
            return Err(invalid("子任务仍在进行，请先核对并停止"));
        }
        let keys: Vec<_> = tree
            .iter()
            .map(|(id, _, _)| hash(&json!(["effect", id]).to_string()))
            .collect();
        let retired: bool = val!(
            self,
            "SELECT EXISTS(SELECT FROM app.retired_call_keys WHERE digest=ANY($1))",
            keys
        );
        if retired || tree.iter().any(|(_, _, unsafe_call)| *unsafe_call) {
            return Err(invalid(
                "本任务含已执行或结果未知的操作，请核对效果后发送新的要求",
            ));
        }
        let options = Topic {
            conversation_id: Some(conv.to_string()),
            model_selection: model.filter(|m| m["botDefault"] != true),
            ..Default::default()
        };
        self.send_chat(
            Submission {
                bot,
                client,
                session,
                options,
                content: &content,
                queued_model: None,
            },
            hooks,
        )
        .await
    }

    pub async fn stop_chat(
        &mut self,
        bot: &str,
        conv: Option<&str>,
        message: Option<&str>,
        hooks: &Services,
    ) -> Result<Value> {
        self.lock_workflow().await?;
        self.lock_inbox(bot).await?;
        if let Some(c) = conv {
            self.topic_scope(bot, c).await?;
        }
        let (targets, why) = if let Some(id) = message {
            let found: Option<(Option<String>,)> = get!(
                self,
                "SELECT task_id FROM app.agent_topic_inputs WHERE bot_id=$1 AND conversation_id=$2 AND message_id=$3 FOR UPDATE",
                bot,
                conv,
                id
            );
            let (task,) = found.ok_or_else(|| invalid("话题输入不存在"))?;
            exec!(
                self,
                "UPDATE app.agent_topic_inputs SET status='cancelled' WHERE message_id=$1 AND status='pending'",
                id
            );
            (
                task.into_iter().collect::<Vec<_>>(),
                "用户停止了这条消息的任务",
            )
        } else {
            exec!(
                self,
                "UPDATE app.agent_topic_inputs SET status='cancelled' WHERE bot_id=$1 AND ($2::text IS NULL OR conversation_id=$2) AND status='pending'",
                bot,
                conv
            );
            let ids:Vec<(String,)>=rows!(self,"SELECT id FROM app.tasks WHERE bot_id=$1 AND ended_at IS NULL AND ($2::text IS NULL OR conversation_id=$2
                 OR conversation_id IN (SELECT conversation_id FROM app.agent_topic_children WHERE root_conversation_id=$2)) ORDER BY created_at,legacy_seq",bot,conv);
            let (change, reason) = match conv {
                Some(id) => (Change::StopTopic(id), "用户停止了本话题"),
                None => (Change::StopBot(bot), "用户停止了全部工作"),
            };
            hooks.change(self, change).await?;
            (ids.into_iter().map(|r| r.0).collect(), reason)
        };
        self.stop_tasks(&targets, why, hooks).await?;
        Ok(if let Some(id) = message {
            json!({"stopped":true,"messageId":id})
        } else {
            json!({"stopped":true})
        })
    }

    pub async fn stop_tasks(
        &mut self,
        targets: &[String],
        why: &str,
        hooks: &Services,
    ) -> Result<()> {
        self.lock_workflow().await?;
        if targets.is_empty() {
            return Ok(());
        }
        let active:Vec<(String,)>=rows!(self,"WITH RECURSIVE tree(id) AS (SELECT unnest($1::text[]) UNION SELECT a.child_task_id FROM app.a2a_messages a JOIN tree ON a.parent_task_id=tree.id)
            UPDATE app.tasks SET status='cancelling',result_summary=$2,run_generation=run_generation+1,version=version+1
            WHERE id IN (SELECT id FROM tree) AND ended_at IS NULL AND status<>'cancelling' RETURNING id",targets,why);
        let ids: Vec<_> = active.into_iter().map(|e| e.0).collect();
        if ids.is_empty() {
            return Ok(());
        }
        hooks.change(self, Change::StopTasks(&ids)).await?;
        exec!(self,"UPDATE app.tool_calls SET status=CASE WHEN status='executing' AND NOT tool_name=ANY($2) THEN 'unknown' ELSE 'cancelled' END
          WHERE task_id=ANY($1) AND status IN ('ready','proposed','awaiting_approval','executing')",&ids,READ_ONLY);
        exec!(self,"UPDATE app.runtime_input_deliveries SET status='discarded' WHERE input_id IN (SELECT id FROM app.conversation_inputs WHERE task_id=ANY($1))
            AND status IN ('pending','applied')",&ids);
        exec!(
            self,
            "UPDATE app.model_invocations SET status='cancelled',finished_at=$2 WHERE run_id IN (SELECT id FROM app.task_runs WHERE task_id=ANY($1)) AND status='in_flight'",
            &ids,
            now()
        );
        exec!(
            self,
            "UPDATE app.a2a_messages SET status='cancelled',finished_at=$2 WHERE parent_task_id=ANY($1) AND status IN ('queued','running')",
            &ids,
            now()
        );
        exec!(
            self,
            "UPDATE app.chat_dispatch SET stream_text='',due_ms=$2 WHERE task_id=ANY($1)",
            &ids,
            now()
        );
        self.notify_on_commit(RUN);
        Ok(())
    }

    pub async fn message_action(
        &mut self,
        action: &str,
        mut s: Selection,
        hooks: &Services,
    ) -> Result<Value> {
        if !matches!(action, "delete" | "forward") {
            return Err(CoreError::Invalid);
        }
        self.lock_workflow().await?;
        selected(&mut s)?;
        if s.group_id.is_some() || s.target_group_id.is_some() {
            if s.group_id.is_some() && s.bot_id.is_some() {
                return Err(invalid("群聊不存在"));
            }
            return hooks.groups(self, action, &s).await;
        }
        let bot = text(s.bot_id.as_deref().unwrap_or_default(), 100)?;
        let target = if action == "forward" {
            text(s.target_bot_id.as_deref().unwrap_or_default(), 100)?
        } else {
            bot
        };
        self.lock_inbox(bot.min(target)).await?;
        if target != bot {
            self.lock_inbox(bot.max(target)).await?;
        }
        s.client_id = s.client_id.trim().to_string();
        let digest = forward_hash(&s);
        if action == "forward" {
            let client = text(&s.client_id, 160)?;
            let prior: Option<(String,)> = get!(
                self,
                "SELECT request_hash FROM app.message_forward_receipts WHERE id=$1",
                client
            );
            if let Some((old,)) = prior {
                return if old == digest {
                    Ok(json!({"ok":true}))
                } else {
                    Err(invalid("转发请求已变化"))
                };
            }
            if !matches!(s.mode.as_str(), "individual" | "merged") {
                return Err(invalid("转发方式无效"));
            }
        }
        let found = self.selection_rows(bot, &s, true).await?;
        if action == "delete" {
            return self.revoke_chat(bot, &s.message_ids, true, hooks).await;
        }
        let entries = render_selection(found, false)?;
        let active: bool = val!(
            self,
            "SELECT EXISTS(SELECT FROM app.bots WHERE id=$1 AND status='active')",
            target
        );
        if !active {
            return Err(invalid("目标助手不可用"));
        }
        let topic = s
            .target_conversation_id
            .as_deref()
            .map(|v| text(v, 100))
            .transpose()?;
        if let Some(conv) = topic
            && self.topic_scope(target, conv).await?.2 != "open"
        {
            return Err(invalid("目标话题已关闭"));
        }
        let stride = if s.mode == "merged" { entries.len() } else { 1 };
        for (index, part) in entries.chunks(stride).enumerate() {
            let mut texts = Vec::new();
            for (message, entry) in part {
                texts.push(hooks.copy_files(self, message, target, entry).await?);
            }
            let body = texts.join("\n\n");
            if body.encode_utf16().count() > 1_000_000 {
                return Err(invalid("转发内容过长，请分批转发"));
            }
            let copy = self
                .publish_chat(Publication {
                    bot: target,
                    role: "user",
                    kind: "message",
                    content: &format!("[转发聊天记录]\n{body}"),
                    source: &format!("forward:{}:{index}", s.client_id),
                    conversation: topic,
                    task: None,
                    sender: None,
                })
                .await?;
            let originals: Vec<_> = part.iter().map(|r| r.0.as_str()).collect();
            exec!(
                self,
                "INSERT INTO app.chat_copies SELECT app.current_wid(),unnest($1::text[]),$2",
                originals,
                copy
            );
        }
        exec!(
            self,
            "INSERT INTO app.message_forward_receipts(wid,id,request_hash) VALUES(app.current_wid(),$1,$2)",
            text(&s.client_id, 160)?,
            digest
        );
        Ok(json!({"ok":true}))
    }
}

impl PgWrite {
    pub async fn answer_ask(
        &mut self,
        bot: &str,
        ask: &str,
        action: &str,
        client: &str,
        session: &str,
        hooks: &Services,
    ) -> Result<Value> {
        self.lock_workflow().await?;
        self.lock_inbox(bot).await?;
        if hooks.external(self, bot).await? {
            return Err(invalid("外部 Bot 不支持此操作"));
        }
        let question:Option<(i64,)>=get!(self,"SELECT m.seq FROM app.chat_visible m JOIN app.tool_calls c ON c.task_id=m.task_id AND c.bot_id=m.bot_id
           WHERE c.id=$1 AND c.tool_name='ask.choice' AND c.status='succeeded' AND c.retention_stage<2
           AND m.bot_id=$2 AND m.role='assistant' AND m.kind='message' AND m.source_key NOT LIKE 'image:%' AND m.content<>'[已遗忘]'
           AND NOT EXISTS(SELECT FROM app.agent_topics p WHERE p.conversation_id=m.conversation_id) ORDER BY m.seq DESC LIMIT 1",ask,bot);
        let (seq,) = question.ok_or_else(|| invalid("提问已失效"))?;
        let reply:Option<(String,)>=get!(self,"SELECT source_key FROM app.chat_inbox m WHERE bot_id=$1 AND role='user' AND seq>$2
            AND NOT EXISTS(SELECT FROM app.agent_topics p WHERE p.conversation_id=m.conversation_id) ORDER BY seq LIMIT 1",bot,seq);
        if reply
            .as_ref()
            .is_some_and(|r| r.0 != format!("agent-input:{bot}:{client}"))
        {
            return Err(invalid("已回复该提问"));
        }
        let content = match action {
            "discuss" => "用户想先讨论，暂不执行，请等待用户的下一条消息。",
            "skip" => "用户跳过了本次提问，请按你的最佳判断继续。",
            _ => return Err(invalid("提问选项无效")),
        };
        let sent = self
            .send_chat(
                Submission {
                    bot,
                    content,
                    client,
                    session,
                    options: Topic::default(),
                    queued_model: None,
                },
                hooks,
            )
            .await?;
        if reply.is_none() {
            hooks
                .change(
                    self,
                    Change::AskAnswered {
                        id: ask,
                        action,
                        message: &sent.message_id,
                    },
                )
                .await?;
        }
        Ok(json!(sent))
    }
}

type SelectionRow = (String, String, String, i64, Option<i64>, String);

impl<M> crate::postgres::PgTx<M> {
    async fn selection_rows(
        &mut self,
        bot: &str,
        s: &Selection,
        lock: bool,
    ) -> Result<Vec<SelectionRow>> {
        let mut sql=String::from("SELECT m.id,CASE WHEN EXISTS(SELECT FROM app.memory_forgotten_tasks f WHERE f.task_id=m.task_id)
          THEN '[已遗忘]' ELSE m.content END,m.role,m.created_ms,m.deleted_ms,coalesce(to_jsonb(b)->>'name','Agent')
          FROM app.message m JOIN app.bots b ON b.id=coalesce(m.sender_bot_id,m.bot_id)
          WHERE m.bot_id=$1 AND m.id=ANY($2) AND NOT EXISTS(SELECT FROM app.conversations WHERE id=m.conversation_id AND status='deleted')
          ORDER BY m.seq");
        if lock {
            sql.push_str(" FOR UPDATE OF m");
        }
        let found: Vec<SelectionRow> = rows!(self, &sql, bot, &s.message_ids);
        if found.len() != s.message_ids.len() {
            return Err(invalid("选中的消息已变化"));
        }
        Ok(found)
    }
}

fn render_selection(found: Vec<SelectionRow>, export: bool) -> Result<Vec<(String, String)>> {
    if found
        .iter()
        .any(|row| row.4.is_some() || row.1 == "[已遗忘]")
    {
        return Err(invalid("选中的消息已删除"));
    }
    let mut entries = Vec::new();
    for (message, content, role, ms, _, name) in found {
        let author = match role.as_str() {
            "user" => "我",
            "system" => "系统",
            _ => &name,
        };
        entries.push((message, format_entry(author, ms, &content, export)?));
    }

    Ok(entries)
}

impl PgRead {
    pub async fn export_messages(&mut self, mut s: Selection, hooks: &Services) -> Result<Value> {
        selected(&mut s)?;
        if s.group_id.is_some() || s.target_group_id.is_some() {
            if s.group_id.is_some() && s.bot_id.is_some() {
                return Err(invalid("群聊不存在"));
            }
            return hooks.export_group(self, &s).await;
        }
        let bot = text(s.bot_id.as_deref().unwrap_or_default(), 100)?;
        // Same owner and non-deleted bot as lock_inbox. A missing inbox
        // cannot contain a selectable message. Never create it on export.
        self.visible_bot(bot, None).await?;
        let owner = user(self.context())?.to_owned();
        let allowed: bool = val!(
            self,
            "SELECT EXISTS(SELECT FROM app.inbox WHERE bot_id=$1 AND owner_id=$2)",
            bot,
            owner
        );
        if !allowed {
            return Err(CoreError::Forbidden);
        }
        let rows = self.selection_rows(bot, &s, false).await?;
        let entries = render_selection(rows, true)?;
        Ok(
            json!({"text":entries.iter().map(|(_,body)|body.as_str()).collect::<Vec<_>>().join("\n\n")}),
        )
    }
}
