use super::*;
fn required<'a>(row: &'a Value, key: &str) -> Result<&'a str> {
    row[key].as_str().ok_or(CoreError::Invalid)
}
async fn origin(tx: &mut PgWrite, task: &str) -> Result<(String, String, String)> {
    get!(
        tx,
        "SELECT t.conversation_id,t.bot_id,t.authorized_session_id FROM app.tasks t WHERE t.id=$1
      AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks f WHERE f.task_id=t.id)",
        task
    )
    .ok_or(CoreError::NotFound)
}
impl<A: Jobs + JobFacts<PgWrite>> jobs::Runtime<PgWrite> for Bridge<A> {
    fn start<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        work: jobs::Start<'a>,
    ) -> Pending<'a, (String, String)> {
        Box::pin(async move {
            tx.lock_workflow().await?;
            let parent = if let Some(task) = work.origin {
                Some(origin(tx, task).await?)
            } else {
                None
            };
            let session = work
                .session
                .or_else(|| parent.as_ref().map(|p| p.2.as_str()))
                .ok_or(CoreError::Forbidden)?;
            let (conv, task) = self
                .start(
                    tx,
                    Intake {
                        bot: work.bot,
                        title: work.title,
                        conversation: None,
                        source: work.client,
                        session,
                        prompt: work.prompt,
                        origin: Some("job"),
                    },
                )
                .await?
                .ok_or(CoreError::Conflict)?;
            if let Some((parent, ..)) = parent {
                exec!(tx,"INSERT INTO app.agent_topic_children(wid,conversation_id,root_conversation_id)
 SELECT app.current_wid(),$1,conversation_id FROM app.agent_topics WHERE conversation_id=$2
 UNION SELECT app.current_wid(),$1,root_conversation_id FROM app.agent_topic_children WHERE conversation_id=$2 ON CONFLICT DO NOTHING",&conv,parent);
            }
            Ok((conv, task))
        })
    }
    fn prior_input<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        input: &'a jobs::Input<'a>,
    ) -> Pending<'a, Option<String>> {
        Box::pin(async move {
            let saved: Option<(String, String)> = get!(
                tx,
                "SELECT task_id,request_hash FROM app.conversation_inputs WHERE conversation_id=$1 AND client_message_id=$2",
                input.conversation,
                input.client
            );
            saved
                .map(|(task, digest)| {
                    if digest == hash(input.content.trim()) {
                        Ok(task)
                    } else {
                        Err(CoreError::InputMismatch)
                    }
                })
                .transpose()
        })
    }
    fn accept<'a>(&'a self, tx: &'a mut PgWrite, input: jobs::Input<'a>) -> Pending<'a, String> {
        Box::pin(async move {
            tx.lock_workflow().await?;
            let prior: Option<(String, String)> = get!(
                tx,
                "SELECT bot_id,authorized_session_id FROM app.tasks WHERE conversation_id=$1 ORDER BY created_at DESC,legacy_seq DESC LIMIT 1",
                input.conversation
            );
            let (bot, last) = prior.ok_or(CoreError::NotFound)?;
            let session = input
                .session
                .or_else(|| input.system.then_some(last.as_str()))
                .ok_or(CoreError::Forbidden)?;
            tx.lock_inbox(&bot).await?;
            let task = tx
                .accept_chat(
                    input.conversation,
                    input.content,
                    input.client,
                    session,
                    None,
                    &*self.chat,
                )
                .await?;
            exec!(
                tx,
                "INSERT INTO app.agent_task_links(wid,task_id,bot_id,origin,source_key) VALUES(app.current_wid(),$1,$2,'job','job-task:'||$1) ON CONFLICT(wid,task_id) DO NOTHING",
                &task,
                bot
            );
            Ok(task)
        })
    }
    fn cancel<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        task: &'a str,
        reason: &'a str,
    ) -> Pending<'a, ()> {
        Box::pin(cancel(tx, &*self.chat, task, reason))
    }
    fn publish<'a>(&'a self, tx: &'a mut PgWrite, msg: jobs::Message<'a>) -> Pending<'a, String> {
        Box::pin(async move {
            tx.publish_chat(Publication {
                bot: msg.bot,
                role: msg.role,
                kind: msg.kind,
                source: msg.source,
                content: &msg.content,
                task: msg.task,
                conversation: None,
                sender: None,
            })
            .await
        })
    }
    fn split_card<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        split: &'a str,
        task: &'a str,
    ) -> Pending<'a, Option<String>> {
        self.adjacent.split_card(tx, split, task)
    }
    fn merge<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        conversation: &'a str,
        source: &'a str,
        prompt: &'a str,
        origin: Option<&'a str>,
    ) -> Pending<'a, bool> {
        Box::pin(async move {
            tx.lock_workflow().await?;
            let (parent, bot, session) =
                self::origin(tx, origin.ok_or(CoreError::Forbidden)?).await?;
            if parent != conversation {
                return Err(CoreError::Forbidden);
            }
            Ok(self
                .start(
                    tx,
                    Intake {
                        bot: &bot,
                        title: "合并报告",
                        conversation: Some(conversation),
                        source,
                        session: &session,
                        prompt,
                        origin: Some("owner"),
                    },
                )
                .await?
                .is_some())
        })
    }
    fn recruit<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        job: &'a Value,
        name: &'a str,
        appearance: &'a Value,
        summary: &'a str,
    ) -> Pending<'a, (String, String)> {
        self.adjacent.recruit(tx, job, name, appearance, summary)
    }
    fn active_name<'a>(&'a self, tx: &'a mut PgWrite, bot: &'a str) -> Pending<'a, Option<String>> {
        Box::pin(async move { Ok(self.adjacent.profile(tx, bot).await?.map(|b| b.name)) })
    }
    fn sources<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        task: &'a str,
        refs: &'a [String],
        exclude: Option<&'a str>,
        device: &'a str,
    ) -> Pending<'a, jobs::Sources> {
        Box::pin(async move {
            let (conversation, bot, _) = origin(tx, task).await?;
            let ids: Vec<_> = refs
                .iter()
                .map(|s| s.strip_prefix("message:").unwrap_or(s.as_str()))
                .collect();
            let data:Vec<(String,String,String,i64,bool,bool)>=rows!(tx,"SELECT id,content,to_char(to_timestamp(created_at/1000.0) AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS.MS\"Z\"'),seq,
 coalesce(task_id=$1,false),EXISTS(SELECT FROM app.chat_copies WHERE copy=m.id) FROM app.chat_visible m
 WHERE bot_id=$2 AND conversation_id=$3 AND (id=ANY($4) OR (task_id=$1 AND role='user')) AND m.content<>'[已遗忘]' AND id IS DISTINCT FROM $5
 AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks WHERE task_id=m.task_id) ORDER BY seq",task,bot,conversation,&ids,exclude);
            if ids
                .iter()
                .any(|id| Some(*id) != exclude && !data.iter().any(|r| r.0 == *id))
            {
                return Err(CoreError::Forbidden);
            }
            let messages = data
                .into_iter()
                .map(
                    |(id, content, time, seq, trigger, forwarded)| jobs::Source {
                        id,
                        content,
                        time,
                        seq,
                        trigger,
                        forwarded,
                    },
                )
                .collect();
            Ok(jobs::Sources {
                messages,
                hint: self.adjacent.device_hint(tx, device).await?,
            })
        })
    }
    fn context<'a>(&'a self, tx: &'a mut PgWrite, task: &'a str) -> Pending<'a, jobs::ToolContext> {
        Box::pin(async move {
            let (conv, bot, session) = origin(tx, task).await?;
            let (private,topic,job):(bool,Option<String>,bool)=get!(tx,"SELECT EXISTS(SELECT FROM app.agent_task_links WHERE task_id=$1 AND origin='owner')
 AND NOT EXISTS(SELECT FROM app.agent_topics WHERE conversation_id=$2 AND audience='public'),coalesce((SELECT conversation_id FROM app.agent_topics WHERE conversation_id=$2),
 (SELECT root_conversation_id FROM app.agent_topic_children WHERE conversation_id=$2)),EXISTS(SELECT FROM app.agent_task_links WHERE task_id=$1 AND origin='job')",task,conv).ok_or(CoreError::NotFound)?;
            Ok(jobs::ToolContext {
                private,
                topic,
                job,
                session,
                external: self.chat.external(tx, &bot).await?,
            })
        })
    }
    fn release_leases<'a>(&'a self, tx: &'a mut PgWrite, task: &'a str) -> Pending<'a, ()> {
        self.adjacent.release(tx, task)
    }
    fn free_resource<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        resource: &'a str,
    ) -> Pending<'a, Option<String>> {
        self.adjacent.free(tx, resource)
    }
    fn auto_detail<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        task: &'a str,
        failed: Option<&'a str>,
    ) -> Pending<'a, String> {
        Box::pin(async move {
            let _ = origin(tx, task).await?;
            let row: Option<(String,)> = get!(
                tx,
                "SELECT content FROM app.chat_visible_transcript WHERE task_id=$1 AND role='assistant' ORDER BY created_at DESC,legacy_seq DESC LIMIT 1",
                task
            );
            Ok(row
                .map(|r| r.0)
                .unwrap_or_else(|| failed.unwrap_or_default().into()))
        })
    }
}
impl<A: GroupState> groups::Runtime<PgWrite> for Bridge<A> {
    fn bot<'a>(&'a self, tx: &'a mut PgWrite, bot: &'a str) -> Pending<'a, groups::Bot> {
        Box::pin(async move {
            self.adjacent
                .profile(tx, bot)
                .await?
                .ok_or(CoreError::NotFound)
        })
    }
    fn joined<'a>(&'a self, tx: &'a mut PgWrite, group: &'a str, bot: &'a str) -> Pending<'a, i64> {
        self.adjacent.joined(tx, group, bot)
    }
    fn membership<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        group: &'a str,
        bot: &'a str,
        joined: Option<i64>,
    ) -> Pending<'a, ()> {
        self.adjacent.membership(tx, group, bot, joined)
    }
    fn ancestors<'a>(&'a self, tx: &'a mut PgWrite, task: &'a str) -> Pending<'a, Vec<String>> {
        Box::pin(async move {
            let rows:Vec<(String,)>=rows!(tx,"WITH RECURSIVE parents(id) AS (SELECT parent_task_id FROM app.a2a_messages WHERE child_task_id=$1 UNION
SELECT a.parent_task_id FROM app.a2a_messages a JOIN parents p ON p.id=a.child_task_id) SELECT id FROM parents",task);
            Ok(rows.into_iter().map(|r| r.0).collect())
        })
    }
    fn start<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        work: groups::Delivery<'a>,
    ) -> Pending<'a, groups::Admission> {
        Box::pin(async move {
            if !work
                .room
                .members
                .iter()
                .any(|m| m.id == work.bot && m.bot.ready && !m.bot.external)
            {
                return Ok(groups::Admission::Failed);
            }
            let started = self
                .start(
                    tx,
                    Intake {
                        bot: work.bot,
                        title: "群组",
                        conversation: work.conversation,
                        source: &work.source,
                        session: work.session,
                        prompt: &work.content,
                        origin: None,
                    },
                )
                .await?;
            Ok(match started {
                Some((conversation, task)) => groups::Admission::Started { conversation, task },
                None => groups::Admission::Busy,
            })
        })
    }
    fn task<'a>(&'a self, tx: &'a mut PgWrite, task: &'a str, op: &'static str) -> Pending<'a, ()> {
        Box::pin(async move {
            tx.lock_workflow().await?;
            match op {
                "cancel" => cancel(tx, &*self.chat, task, "群组任务已停止").await,
                "recover" | "resume" => {
                    exec!(tx,"UPDATE app.tasks t SET status='queued',run_generation=run_generation+1,version=version+1 WHERE id=$1 AND ended_at IS NULL
  AND status IN ('paused','running') AND NOT EXISTS(SELECT FROM app.run_lease WHERE task_id=$1)
  AND NOT EXISTS(SELECT FROM app.tool_calls WHERE task_id=$1 AND status IN ('executing','unknown','awaiting_approval'))",task);
                    tx.notify_on_commit(DISPATCH);
                    Ok(())
                }
                _ => Err(CoreError::Invalid),
            }
        })
    }
    fn dispatch<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        group: &'a str,
        op: &'static str,
        info: Value,
    ) -> Pending<'a, bool> {
        Box::pin(async move {
            if op == "cleanup-pending" {
                // D13 has already assembled this attempt using the old cursor.
                // Discard that material and wake a new pass after commit. The
                // marker and cursor change survive or roll back together.
                let conv = info["conversationId"].as_str().ok_or(CoreError::Invalid)?;
                tx.lock_workflow().await?;
                if exec!(
                    tx,
                    "WITH restart AS (
                        DELETE FROM app.chat_group_restart WHERE conversation_id=$1 AND group_id=$2
                        RETURNING conversation_id,group_id,through_seq)
                    UPDATE app.group_conversations g SET through_seq=r.through_seq FROM restart r
                     WHERE g.conversation_id=r.conversation_id AND g.group_id=r.group_id",
                    conv,
                    group
                ) != 0
                {
                    tx.notify_on_commit(groups::DRAIN);
                    return Ok(true);
                }
            }
            self.adjacent.dispatch(tx, group, op, info).await
        })
    }
    fn erase<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        group: &'a str,
        deleted: bool,
    ) -> Pending<'a, Vec<String>> {
        self.adjacent.erase(tx, group, deleted)
    }
    fn cleanup<'a>(&'a self, tx: &'a mut PgWrite, runtime: &'a str) -> Pending<'a, bool> {
        self.adjacent.cleanup(tx, runtime)
    }
    fn audit<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        op: &'static str,
        group: &'a str,
        details: Value,
    ) -> Pending<'a, ()> {
        Box::pin(tx.audit_run(op, "group", group, details))
    }
    fn public_prose(&self, content: &str) -> String {
        self.adjacent.public_prose(content)
    }
    fn mime(&self, bytes: &[u8]) -> Result<String> {
        self.adjacent.mime(bytes)
    }
    fn read_file(&self, name: &str, mime: &str, base64: &str) -> Result<Value> {
        self.adjacent.read_file(name, mime, base64)
    }
}

impl<A: ExternalWake> vault::Wake<PgWrite> for Bridge<A> {
    fn route<'a>(&'a self, tx: &'a mut PgWrite, row: &'a Value) -> Pending<'a, vault::Delivery> {
        Box::pin(async move {
            tx.lock_workflow().await?;
            if required(row, "target_kind")? != "bot" {
                return self.adjacent.external(tx, row).await;
            }
            let bot = required(row, "target_id")?;
            let source = required(row, "source_key")?;
            let session = required(row, "session_id")?;
            let content = required(row, "content")?;
            let live: bool = val!(
                tx,
                "SELECT EXISTS(SELECT FROM app.bots WHERE id=$1 AND status='active')",
                bot
            );
            if !live {
                return Ok(vault::Delivery::Dead);
            }
            tx.lock_inbox(bot).await?;
            if self.chat.external(tx, bot).await? {
                return self.adjacent.external(tx, row).await;
            }
            let conv = match row["conversation_id"].as_str() {
                Some(c) => c.into(),
                None => tx.main_conversation(bot).await?,
            };
            let open: bool = val!(
                tx,
                "SELECT EXISTS(SELECT FROM app.conversations WHERE bot_id=$1 AND id=$2 AND status='open')",
                bot,
                &conv
            );
            if !open {
                return Ok(vault::Delivery::Dead);
            }
            let busy: bool = val!(
                tx,
                "SELECT EXISTS(SELECT FROM app.tasks WHERE conversation_id=$1 AND ended_at IS NULL AND status IN ('cancelling','needs_reconciliation','awaiting_approval'))",
                &conv
            );
            if busy {
                return Ok(vault::Delivery::Busy);
            }
            let model = self.chat.selection(tx, bot).await?;
            tx.accept_chat(&conv, content, source, session, Some(&model), &*self.chat)
                .await?;
            Ok(vault::Delivery::Accepted)
        })
    }
}
