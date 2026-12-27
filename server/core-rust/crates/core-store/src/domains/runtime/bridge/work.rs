use super::origin::Origin;
use super::*;
fn values(items: Vec<(Value,)>) -> Vec<Value> {
    items.into_iter().map(|(v,)| v).collect()
}
async fn transcript<M: Send>(
    tx: &mut PgTx<M>,
    conversation: &str,
    task: Option<&str>,
) -> Result<jobs::Transcript> {
    if val!(
        tx,
        "SELECT app.chat_group_execution($1)
             OR EXISTS(SELECT FROM app.conversations WHERE id=$1 AND status='deleted')",
        conversation
    ) {
        return Err(CoreError::NotFound);
    }
    let tasks=values(rows!(tx,"SELECT jsonb_build_object('id',id,'status',status,'objective',objective,'result_summary',result_summary,
        'created_at',created_at,'ended_at',ended_at,'version',version) FROM app.tasks t WHERE conversation_id=$1 AND ($2::text IS NULL OR t.id=$2)
        AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks f WHERE f.task_id=t.id) ORDER BY created_at,legacy_seq",conversation,task));
    let messages=values(rows!(tx,"SELECT to_jsonb(m)-'wid'-'legacy_seq' FROM app.chat_visible_transcript m WHERE conversation_id=$1 AND ($2::text IS NULL OR m.task_id=$2)
        AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks f WHERE f.task_id=m.task_id) ORDER BY created_at,legacy_seq",conversation,task));
    let steps=values(rows!(tx,"SELECT jsonb_build_object('id',id,'task_id',task_id,'tool_name',tool_name,'status',status,'created_at',created_at)
        FROM app.tool_calls c WHERE conversation_id=$1 AND ($2::text IS NULL OR c.task_id=$2) AND retention_stage=0
        AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks f WHERE f.task_id=c.task_id) ORDER BY created_at,legacy_seq",conversation,task));
    let stream: Option<(String,)> = get!(
        tx,
        "SELECT stream_text FROM app.chat_dispatch d JOIN app.tasks t ON t.id=d.task_id
      WHERE t.conversation_id=$1 AND t.status='running' AND ($2::text IS NULL OR t.id=$2)
      AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks f WHERE f.task_id=t.id)",
        conversation,
        task
    );
    Ok(jobs::Transcript {
        tasks,
        messages,
        steps,
        streaming: stream.map(|r| r.0).unwrap_or_default(),
    })
}
impl<A: Send + Sync, M: Send> routines::Reader<PgTx<M>> for Bridge<A> {
    fn detail<'a>(&'a self, tx: &'a mut PgTx<M>, task: &'a str) -> Pending<'a, routines::Detail> {
        Box::pin(async move {
            let row: Option<(String,)> = get!(
                tx,
                "SELECT conversation_id FROM app.tasks WHERE id=$1",
                task
            );
            let mut result = transcript(tx, &row.ok_or(CoreError::NotFound)?.0, Some(task)).await?;
            Ok(routines::Detail {
                task: result.tasks.pop().unwrap_or_default(),
                messages: result.messages,
                steps: result.steps,
                streaming: result.streaming,
            })
        })
    }
}
impl<A: Admission> routines::Runtime<PgWrite> for Bridge<A> {
    fn ensure<'a>(&'a self, tx: &'a mut PgWrite, bot: &'a str) -> Pending<'a, ()> {
        Box::pin(async move {
            // Keep the global lock order: workflow -> bot -> inbox (same as D06/D07).
            tx.lock_workflow().await?;
            let profile = self
                .adjacent
                .profile(tx, bot)
                .await?
                .ok_or(CoreError::NotFound)?;
            if profile.external || !profile.ready {
                return Err(CoreError::Forbidden);
            }
            tx.lock_inbox(bot).await?;
            self.chat.selection(tx, bot).await?;
            Ok(())
        })
    }
    fn start<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        work: routines::Work<'a>,
    ) -> Pending<'a, routines::Admission> {
        Box::pin(async move {
            if work.expires.is_some_and(|t| t < now()) {
                return Ok(routines::Admission::Failed);
            }
            let started = self
                .start(
                    tx,
                    Intake {
                        bot: work.bot,
                        title: work.name,
                        conversation: None,
                        source: work.source,
                        session: "routine",
                        prompt: work.prompt,
                        origin: Some("routine"),
                    },
                )
                .await?;
            Ok(match started {
                Some((_, task)) => routines::Admission::Started(task),
                None => routines::Admission::Busy,
            })
        })
    }
    fn evidence<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        task: &'a str,
    ) -> Pending<'a, routines::Evidence> {
        Box::pin(async move {
            let (has_run,delegated,tools):(bool,bool,Vec<String>)=get!(tx,"SELECT EXISTS(SELECT FROM app.task_runs WHERE task_id=$1),EXISTS(SELECT FROM app.a2a_messages WHERE parent_task_id=$1),
 ARRAY(SELECT DISTINCT tool_name FROM app.tool_calls WHERE task_id=$1 AND status NOT IN ('cancelled','rejected') ORDER BY tool_name)",task).ok_or(CoreError::NotFound)?;
            Ok(routines::Evidence {
                has_run,
                delegated,
                tools,
            })
        })
    }
    fn cancel<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        task: &'a str,
        reason: &'static str,
    ) -> Pending<'a, ()> {
        Box::pin(cancel(tx, &*self.chat, task, reason))
    }
    fn report<'a>(&'a self, tx: &'a mut PgWrite, task: &'a str) -> Pending<'a, ()> {
        Box::pin(async move {
            let row:Option<(String,String,String,String)>=get!(tx,"SELECT t.bot_id,t.conversation_id,t.status,t.result_summary FROM app.tasks t JOIN app.agent_task_links a ON t.id=a.task_id
 WHERE t.id=$1 AND a.origin='routine' AND t.ended_at IS NOT NULL AND t.result_summary IS NOT NULL AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks WHERE task_id=t.id)
 AND NOT EXISTS(SELECT FROM app.message WHERE source_key IN ('routine-report:'||t.id,'answer:'||t.id,'error:'||t.id)) FOR UPDATE OF t",task);
            if let Some((bot, conv, status, content)) = row {
                tx.publish_chat(Publication {
                    bot: &bot,
                    role: "assistant",
                    kind: if status == "failed" {
                        "error"
                    } else {
                        "result"
                    },
                    content: &content,
                    source: &format!("routine-report:{task}"),
                    task: Some(task),
                    conversation: Some(&conv),
                    sender: None,
                })
                .await?;
            }
            Ok(())
        })
    }
    fn audit<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        action: &'static str,
        id: &'a str,
        details: Value,
    ) -> Pending<'a, ()> {
        Box::pin(tx.audit_run(action, "routine", id, details))
    }
}
impl<A: JobFacts<PgTx<M>>, M: Send> jobs::Reader<PgTx<M>> for Bridge<A> {
    fn context<'a>(&'a self, tx: &'a mut PgTx<M>, task: &'a str) -> Pending<'a, jobs::ToolContext> {
        Box::pin(async move {
            let (conv, bot, session) = collaboration::origin(tx, task).await?;
            let (private,topic,job,external):(bool,Option<String>,bool,bool)=get!(tx,"SELECT EXISTS(SELECT FROM app.agent_task_links WHERE task_id=$1 AND origin='owner')
 AND NOT EXISTS(SELECT FROM app.agent_topics WHERE conversation_id=$2 AND audience='public'),coalesce((SELECT conversation_id FROM app.agent_topics WHERE conversation_id=$2),
 (SELECT root_conversation_id FROM app.agent_topic_children WHERE conversation_id=$2)),EXISTS(SELECT FROM app.agent_task_links WHERE task_id=$1 AND origin='job'),
 EXISTS(SELECT FROM app.external_bots WHERE bot_id=$3)",task,&conv,bot).ok_or(CoreError::NotFound)?;
            let from_external_bot = external_origin(tx, &conv, Some(task)).await? != Origin::Local;
            Ok(jobs::ToolContext {
                from_external_bot,
                private: private && !from_external_bot,
                topic,
                job,
                session,
                external,
            })
        })
    }
    fn worker_tasks<'a>(&'a self, tx: &'a mut PgTx<M>) -> Pending<'a, Vec<String>> {
        Box::pin(async move {
            sqlx::query_scalar("SELECT task_id FROM app.run_lease WHERE wid=app.current_wid() AND task_id IS NOT NULL ORDER BY task_id")
                .fetch_all(tx.connection()).await.map_err(db_error)
        })
    }
    fn facts<'a>(
        &'a self,
        tx: &'a mut PgTx<M>,
        conversation: &'a str,
        task: Option<&'a str>,
        waiting: Option<&'a str>,
    ) -> Pending<'a, jobs::Facts> {
        Box::pin(async move {
            let (leased, external_group, waits_for_device) = self
                .adjacent
                .job_state(tx, conversation, task, waiting)
                .await?;
            let (pending,worker,used_tool,topic,visual):(bool,bool,bool,Option<String>,Option<String>)=get!(tx,"SELECT
EXISTS(SELECT FROM app.runtime_input_deliveries WHERE conversation_id=$1 AND status IN ('pending','applied')),
EXISTS(SELECT FROM app.run_lease WHERE conversation_id=$1 AND task_id=$2),
EXISTS(SELECT FROM app.tool_calls WHERE conversation_id=$1 AND task_id=$2),
coalesce((SELECT conversation_id FROM app.agent_topics WHERE conversation_id=$1),(SELECT root_conversation_id FROM app.agent_topic_children WHERE conversation_id=$1)),
(SELECT id FROM app.chat_visible_transcript m WHERE conversation_id=$1 AND task_id=$2 AND source_key LIKE 'visual:%' AND NOT app.chat_group_execution(m.conversation_id) AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks WHERE task_id=m.task_id) ORDER BY created_at DESC,legacy_seq DESC LIMIT 1)",conversation,task).ok_or(CoreError::NotFound)?;
            Ok(jobs::Facts {
                from_external_bot: external_origin(tx, conversation, task).await?
                    == Origin::External,
                pending,
                worker,
                used_tool,
                topic,
                visual,
                leased,
                external_group,
                waits_for_device,
            })
        })
    }
    fn transcript<'a>(
        &'a self,
        tx: &'a mut PgTx<M>,
        conversation: &'a str,
    ) -> Pending<'a, jobs::Transcript> {
        Box::pin(transcript(tx, conversation, None))
    }
    fn visual<'a>(
        &'a self,
        tx: &'a mut PgTx<M>,
        entry: &'a str,
    ) -> Pending<'a, Option<(String, Value)>> {
        Box::pin(async move {
            let row:Option<(String,String)>=get!(tx,"SELECT conversation_id,content FROM app.chat_visible_transcript m WHERE id=$1 AND source_key LIKE 'visual:%'
AND NOT app.chat_group_execution(m.conversation_id)
AND NOT EXISTS(SELECT FROM app.conversations c WHERE c.id=m.conversation_id AND c.status='deleted')
AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks WHERE task_id=m.task_id)",entry);
            row.map(|(conv, body)| {
                Ok((
                    conv,
                    serde_json::from_str(&body).map_err(|_| CoreError::Invalid)?,
                ))
            })
            .transpose()
        })
    }
}
