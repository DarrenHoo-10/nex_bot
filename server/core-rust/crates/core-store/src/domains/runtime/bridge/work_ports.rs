use super::*;
use contracts::todos;
use core_domain::domains::models;

impl Admission for Workspace {
    fn profile<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        bot: &'a str,
    ) -> Pending<'a, Option<groups::Bot>> {
        Box::pin(async move {
            let (name, connection, external) = match self.profile_row(tx, bot).await {
                Err(CoreError::NotFound) => return Ok(None),
                other => other?,
            };
            let book = tx.selection_book(Some(bot)).await?;
            let status = book.status(&models::Bot {
                id: bot,
                external,
                connection: connection.as_deref(),
            });
            Ok(Some(groups::Bot {
                name,
                external,
                ready: status["ready"] == true,
            }))
        })
    }
    fn available<'a>(&'a self, tx: &'a mut PgWrite, bot: &'a str, _: &'a str) -> Pending<'a, bool> {
        Box::pin(async move {
            Ok(self
                .profile(tx, bot)
                .await?
                .is_some_and(|p| p.ready && !p.external))
        })
    }
}

impl<M: Send> JobFacts<PgTx<M>> for Workspace {
    fn job_state<'a>(
        &'a self,
        tx: &'a mut PgTx<M>,
        conversation: &'a str,
        task: Option<&'a str>,
        waiting: Option<&'a str>,
    ) -> Pending<'a, (bool, bool, bool)> {
        Box::pin(async move {
            let (leased,group):(bool,bool)=get!(tx,"SELECT
                EXISTS(SELECT FROM app.device_resource_leases l JOIN app.tasks t ON (l.wid,l.task_id)=(t.wid,t.id) WHERE t.conversation_id=$1 AND t.id=$2),
                EXISTS(SELECT FROM app.group_conversations WHERE wid=app.current_wid() AND conversation_id=$1)
                OR EXISTS(SELECT FROM app.group_task_origins WHERE wid=app.current_wid() AND task_id=$2 AND execution=1)",conversation,task).ok_or(CoreError::NotFound)?;
            Ok((
                leased,
                group,
                waiting.is_some_and(|k| k.starts_with("resource:")),
            ))
        })
    }
}

impl Jobs for Workspace {
    fn recruit<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        job: &'a Value,
        name: &'a str,
        appearance: &'a Value,
        _: &'a str,
    ) -> Pending<'a, (String, String)> {
        Box::pin(async move {
            let creator = job["bot_id"].as_str().ok_or(CoreError::Invalid)?;
            let (who, _, _) = self.profile_row(tx, creator).await?;
            let mut data = json!({"name":name,"instructions":format!("你是「{who}」留下来的帮手，专做「{name}」这类事。")});
            if !appearance.is_null() {
                data["appearance"] = appearance.clone();
            }
            Ok((
                self.recruit_peer(tx, creator, &data).await?,
                name.to_string(),
            ))
        })
    }
    fn release<'a>(&'a self, tx: &'a mut PgWrite, task: &'a str) -> Pending<'a, ()> {
        Box::pin(async move {
            tx.lock_workflow().await?;
            exec!(tx,"DELETE FROM app.device_resource_leases WHERE wid=app.current_wid() AND task_id=$1
                AND EXISTS(SELECT FROM app.tasks t WHERE t.wid=app.current_wid() AND t.id=$1 AND t.ended_at IS NOT NULL)",task);
            Ok(())
        })
    }
    fn free<'a>(&'a self, tx: &'a mut PgWrite, resource: &'a str) -> Pending<'a, Option<String>> {
        Box::pin(async move {
            let device = resource
                .strip_prefix("resource:")
                .ok_or(CoreError::Invalid)?;
            sqlx::query_scalar("SELECT name FROM app.devices d WHERE wid=app.current_wid() AND id=$1 AND status='bound'
                AND connection IS NOT NULL AND NOT EXISTS(SELECT FROM app.device_resource_leases l WHERE (l.wid,l.device_id)=(d.wid,d.id))")
                .bind(device).fetch_optional(tx.connection()).await.map_err(db_error)
        })
    }
    fn split_card<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        split: &'a str,
        task: &'a str,
    ) -> Pending<'a, Option<String>> {
        Box::pin(async move {
            sqlx::query_scalar("SELECT m.id FROM app.job_splits s JOIN app.chat_visible m ON m.source_key='job-split:'||s.id AND m.bot_id=s.bot_id
             JOIN app.tasks t ON t.wid=s.wid AND t.id=$2 JOIN app.agent_jobs j ON (j.wid,j.conversation_id,j.split_id)=(t.wid,t.conversation_id,s.id)
             WHERE s.wid=app.current_wid() AND s.id=$1 AND s.merged_at IS NULL AND (s.stopped_at IS NULL OR s.stopped_at>=t.created_at)")
              .bind(split).bind(task).fetch_optional(tx.connection()).await.map_err(db_error)
        })
    }
    fn device_hint<'a>(&'a self, tx: &'a mut PgWrite, device: &'a str) -> Pending<'a, String> {
        Box::pin(async move {
            let (name,):(String,)=get!(tx,"SELECT name FROM app.devices WHERE wid=app.current_wid() AND id=$1 AND status='bound' AND owner_user_id='local-owner'",device).ok_or(CoreError::NotFound)?;
            Ok(name)
        })
    }
}
impl TodoServices for Workspace {
    fn start_todo_job<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        run: todos::Run<'a>,
    ) -> Pending<'a, String> {
        Box::pin(async move { tx.start_todo_job(&self.bridge(), run).await })
    }
    fn stop_todo_job<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        task: &'a str,
        reason: &'static str,
    ) -> Pending<'a, bool> {
        Box::pin(async move { tx.stop_todo_job(&self.bridge(), task, reason).await })
    }
    fn channel<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        todo: &'a str,
    ) -> Pending<'a, Option<(Value, String)>> {
        Box::pin(async move {
            // Derive provenance from committed receipts and visible attachments,
            // never from the todo description or a caller-supplied channel ID.
            let task:Option<(String,)>=get!(tx,"WITH sources AS (
                SELECT c.task_id,c.created_at,c.bot_id FROM app.todo_tool_receipts r JOIN app.tool_calls c
                ON (c.wid,c.id,c.argument_hash)=(r.wid,r.call_id,r.argument_hash)
                WHERE r.wid=app.current_wid() AND r.todo_id=$1 AND c.tool_name='todo.save'
                UNION ALL SELECT m.task_id,m.created_at,m.bot_id FROM app.todo_attachments a
                JOIN app.chat_attachments f ON (f.wid,f.id)=(a.wid,a.attachment_id)
                JOIN app.chat_visible m ON (m.id,m.bot_id)=(f.message_id,f.bot_id)
                WHERE a.wid=app.current_wid() AND a.todo_id=$1 AND m.role='user')
                SELECT s.task_id FROM sources s JOIN app.todos t ON t.wid=app.current_wid() AND t.id=$1
                AND t.owner_user_id='local-owner' AND t.workspace_id='personal' AND t.deleted_at IS NULL AND t.bot_id=s.bot_id
                WHERE s.task_id IS NOT NULL AND s.created_at>$2 AND NOT EXISTS
                (SELECT FROM app.memory_forgotten_tasks f WHERE f.task_id=s.task_id)
                ORDER BY s.created_at DESC,s.task_id LIMIT 1",todo,now()-86_400_000);
            let Some((task,)) = task else { return Ok(None) };
            let Some(v) = tx.feishu_origin(&task).await? else {
                return Ok(None);
            };
            let chat = v["chat_id"]
                .as_str()
                .filter(|s| {
                    !s.is_empty()
                        && s.bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
                })
                .ok_or(CoreError::Invalid)?;
            let name = if v["chat_type"] == "group" {
                "飞书群"
            } else {
                "飞书私聊"
            };
            Ok(Some((
                json!({"channel":"feishu","chatId":chat,"chatType":v["chat_type"],"messageId":v["message_id"]}),
                format!("来源通道：{name}（chat_id: {chat}）"),
            )))
        })
    }
    fn propagate<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        todo: &'a str,
        tool: Option<&'a todos::Tool<'a>>,
        files: &'a [String],
    ) -> Pending<'a, ()> {
        Box::pin(async move {
            // D10 writes both relations in this transaction. Validate their
            // source here; no independent cache may outlive rollback/deletion.
            let valid:bool=val!(tx,"SELECT EXISTS(SELECT FROM app.todos t WHERE t.id=$1 AND t.wid=app.current_wid()
                AND t.owner_user_id='local-owner' AND t.deleted_at IS NULL AND NOT EXISTS(
                SELECT FROM unnest($2::text[]) f(id) WHERE NOT EXISTS(
                  SELECT FROM app.todo_attachments a WHERE a.wid=t.wid AND a.todo_id=t.id AND a.attachment_id=f.id)))",todo,files);
            if !valid {
                return Err(CoreError::Forbidden);
            }
            if let Some(t) = tool {
                let op = tx.operation(t.id).await?;
                if Some(op.task.as_str()) != t.task || op.hash != t.hash || op.action != t.name {
                    return Err(CoreError::Forbidden);
                }
            }
            Ok(())
        })
    }
    fn feishu<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        tool: &'a todos::Tool<'a>,
    ) -> Pending<'a, (Vec<String>, Vec<String>)> {
        Box::pin(async move {
            let task = tool.task.ok_or(CoreError::Forbidden)?;
            let quoted=sqlx::query_scalar("SELECT m.content FROM app.personal_feishu_messages child
                JOIN app.personal_feishu_messages parent ON (parent.wid,parent.app_id,parent.chat_id,parent.message_id)=(child.wid,child.app_id,child.chat_id,child.parent_id)
                JOIN app.chat_visible m ON m.task_id=parent.task_id AND m.bot_id=$2 AND m.role='user'
                WHERE child.wid=app.current_wid() AND child.task_id=$1 AND child.state='routed' AND parent.state='routed'
                AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks f WHERE f.task_id=m.task_id)
                ORDER BY m.seq LIMIT 20").bind(task).bind(tool.bot).fetch_all(tx.connection()).await.map_err(db_error)?;
            let recent=sqlx::query_scalar("SELECT m.content FROM app.chat_visible m WHERE m.conversation_id=$1 AND m.bot_id=$2
                AND m.role='user' AND m.created_at>=$3 AND EXISTS(SELECT FROM app.personal_feishu_messages p
                    WHERE p.wid=app.current_wid() AND p.conversation_id=m.conversation_id AND p.state='routed' AND p.task_id=$4)
                AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks f WHERE f.task_id=m.task_id)
                ORDER BY seq DESC LIMIT 5").bind(tool.conversation).bind(tool.bot).bind(now()-300_000).bind(task).fetch_all(tx.connection()).await.map_err(db_error)?;
            Ok((quoted, recent))
        })
    }
}
