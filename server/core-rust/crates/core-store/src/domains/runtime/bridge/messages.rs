use super::*;
use contracts::{attachments, external_bots as external, todos};
/// D10 starts through D12's job service, which owns the one-job-per-todo
/// constraint. The job service calls jobs::Runtime above in the same tx.
pub trait TodoServices: Send + Sync {
    fn start_todo_job<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        run: todos::Run<'a>,
    ) -> Pending<'a, String>;
    fn stop_todo_job<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        task: &'a str,
        reason: &'static str,
    ) -> Pending<'a, bool>;
    fn channel<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        todo: &'a str,
    ) -> Pending<'a, Option<(Value, String)>>;
    fn propagate<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        todo: &'a str,
        tool: Option<&'a todos::Tool<'a>>,
        files: &'a [String],
    ) -> Pending<'a, ()>;
    fn feishu<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        tool: &'a todos::Tool<'a>,
    ) -> Pending<'a, (Vec<String>, Vec<String>)>;
}
impl<A: TodoServices> todos::Hooks<PgWrite> for Bridge<A> {
    fn start<'a>(&'a self, tx: &'a mut PgWrite, run: todos::Run<'a>) -> Pending<'a, String> {
        Box::pin(async move {
            tx.lock_workflow().await?;
            self.adjacent.start_todo_job(tx, run).await
        })
    }
    fn stop<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        task: &'a str,
        reason: &'static str,
    ) -> Pending<'a, ()> {
        Box::pin(async move {
            tx.lock_workflow().await?;
            if !self.adjacent.stop_todo_job(tx, task, reason).await? {
                cancel(tx, &*self.chat, task, reason).await?
            }
            Ok(())
        })
    }
    fn authorize<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        id: &'a str,
        bot: Option<&'a str>,
    ) -> Pending<'a, ()> {
        Box::pin(async move {
            let op = tx.operation(id).await?;
            let valid:bool=val!(tx,"SELECT EXISTS(SELECT FROM app.tool_calls c JOIN app.tasks t ON t.id=c.task_id JOIN app.run_lease l ON l.task_id=t.id
 WHERE c.id=$1 AND ($2::text IS NULL OR c.bot_id=$2) AND c.delivery_run=l.run_id AND l.generation=t.run_generation
 AND c.status='executing' AND t.status='running' AND l.owner_epoch=$3 AND l.deadline_ms>$4)",id,bot,number(tx.fence().epoch())?,now());
            if !valid {
                return Err(CoreError::StaleFence);
            }
            self.ports.recheck(tx, &op).await
        })
    }
    fn sources<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        tool: &'a todos::Tool<'a>,
    ) -> Pending<'a, todos::Sources> {
        Box::pin(async move {
            let op = tx.operation(tool.id).await?;
            if op.hash != tool.hash || op.action != tool.name || Some(op.task.as_str()) != tool.task
            {
                return Err(CoreError::Forbidden);
            }
            let users = rows!(
                tx,
                "SELECT m.content FROM app.chat_visible m WHERE task_id=$1 AND role='user' AND bot_id=$2 ORDER BY seq DESC LIMIT 20",
                &op.task,
                tool.bot
            );
            let transcript = rows!(
                tx,
                "SELECT content FROM app.chat_visible_transcript t WHERE task_id=$1 AND conversation_id=$2 AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks f WHERE f.task_id=t.task_id) ORDER BY created_at DESC,legacy_seq DESC LIMIT 20",
                &op.task,
                tool.conversation
            );
            let (quoted_feishu, recent_feishu) = self.adjacent.feishu(tx, tool).await?;
            Ok(todos::Sources {
                users: users.into_iter().map(|(s,)| s).collect(),
                transcript: transcript.into_iter().map(|(s,)| s).collect(),
                quoted_feishu,
                recent_feishu,
            })
        })
    }
    fn channel<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        todo: &'a str,
    ) -> Pending<'a, Option<(Value, String)>> {
        self.adjacent.channel(tx, todo)
    }
    fn propagate<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        todo: &'a str,
        tool: Option<&'a todos::Tool<'a>>,
        files: &'a [String],
    ) -> Pending<'a, ()> {
        self.adjacent.propagate(tx, todo, tool, files)
    }
    fn audit<'a>(&'a self, tx: &'a mut PgWrite, todo: &'a str, action: &'a str) -> Pending<'a, ()> {
        Box::pin(tx.audit_run(action, "todo", todo, json!({})))
    }
}

pub trait FileServices: Send + Sync {
    fn assigned<'a>(
        &'a self,
        tx: &'a mut PgRead,
        record: &'a attachments::Record,
        bot: Option<&'a str>,
    ) -> Pending<'a, bool>;
    fn retained<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        record: &'a attachments::Record,
    ) -> Pending<'a, bool>;
    fn cli_bytes<'a>(&'a self, tx: &'a mut PgWrite) -> Pending<'a, i64>;
    fn cli_object<'a>(&'a self, tx: &'a mut PgWrite, key: &'a str) -> Pending<'a, bool>;
    fn snapshot<'a>(
        &'a self,
        tx: &'a mut PgRead,
        bot: Option<&'a str>,
        path: &'a str,
    ) -> Pending<'a, Option<attachments::Snapshot>>;
}
impl<A: FileServices> attachments::References<PgRead, PgWrite> for Bridge<A> {
    fn visible<'a>(
        &'a self,
        tx: &'a mut PgRead,
        record: &'a attachments::Record,
        bot: Option<&'a str>,
    ) -> Pending<'a, bool> {
        Box::pin(async move {
            if bot.is_none_or(|b| b == record.file.bot_id)
                && let Some(msg) = &record.message
            {
                let known: bool = val!(
                    tx,
                    "SELECT EXISTS(SELECT FROM app.chat_visible WHERE id=$1 AND bot_id=$2 AND content NOT IN ('[已遗忘]','[已替换]'))",
                    msg,
                    &record.file.bot_id
                );
                if known {
                    return Ok(true);
                }
            }
            self.adjacent.assigned(tx, record, bot).await
        })
    }
    fn retained<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        record: &'a attachments::Record,
    ) -> Pending<'a, bool> {
        Box::pin(async move {
            if let Some(msg) = &record.message {
                let known: bool = val!(
                    tx,
                    "SELECT EXISTS(SELECT FROM app.chat_visible WHERE id=$1 AND bot_id=$2 AND content NOT IN ('[已遗忘]','[已替换]'))",
                    msg,
                    &record.file.bot_id
                );
                if known {
                    return Ok(true);
                }
            }
            self.adjacent.retained(tx, record).await
        })
    }
    fn cli_bytes<'a>(&'a self, tx: &'a mut PgWrite) -> Pending<'a, i64> {
        self.adjacent.cli_bytes(tx)
    }
    fn cli_object<'a>(&'a self, tx: &'a mut PgWrite, key: &'a str) -> Pending<'a, bool> {
        self.adjacent.cli_object(tx, key)
    }
    fn tool<'a>(
        &'a self,
        tx: &'a mut PgRead,
        id: &'a str,
    ) -> Pending<'a, Option<attachments::Tool>> {
        Box::pin(async move {
            let row:Option<(String,String,String,i64,Option<String>)>=get!(tx,"SELECT c.tool_name,c.status,c.arguments_json,c.created_at,
             CASE WHEN c.status='failed' THEN '工具执行失败' ELSE c.result_json END FROM app.tool_calls c
             WHERE c.id=$1 AND c.retention_stage=0 AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks WHERE task_id=c.task_id)",id);
            Ok(row.map(
                |(title, status, arguments, created, result)| attachments::Tool {
                    title,
                    status,
                    arguments,
                    created,
                    result,
                },
            ))
        })
    }
    fn snapshot<'a>(
        &'a self,
        tx: &'a mut PgRead,
        bot: Option<&'a str>,
        path: &'a str,
    ) -> Pending<'a, Option<attachments::Snapshot>> {
        self.adjacent.snapshot(tx, bot, path)
    }
}
/// Pairing, device gateway, attachment ACLs and non-chat resource operations
/// remain with D02/D04/D06/D14/D22. No I/O is allowed during these calls.
pub trait MailServices: Send + Sync {
    fn directory<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        change: external::Directory<'a>,
    ) -> Pending<'a, ()>;
    fn lifecycle<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        change: external::Lifecycle<'a>,
    ) -> Pending<'a, Option<external::Created>>;
    fn machine<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        hashed: &'a str,
    ) -> Pending<'a, Option<(String, String)>>;
    fn device<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        id: &'a str,
    ) -> Pending<'a, Option<external::Device>>;
    fn files<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        bot: &'a str,
        ids: &'a [String],
    ) -> Pending<'a, HashMap<String, Value>>;
    fn bind<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        bot: &'a str,
        id: &'a str,
        files: &'a [String],
    ) -> Pending<'a, ()>;
    fn organize<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        bot: &'a str,
        chat: &'a str,
        limit: i64,
        answer: Option<&'a Value>,
    ) -> Pending<'a, Value>;
    fn resource<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        r: external::Resource<'a>,
    ) -> Pending<'a, external::Response>;
    fn result<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        actor: &'a external::Bot,
        receipt: &'a str,
    ) -> Pending<'a, external::Response>;
}
const DM: &str =
    " FROM app.chat_visible m WHERE bot_id=$1 AND seq>$2 AND (role IN ('user','assistant')
 OR (role='system' AND (source_key LIKE 'secret-submit:%' OR source_key LIKE 'secret-dismiss:%')))
 AND NOT EXISTS(SELECT FROM app.agent_topics WHERE conversation_id=m.conversation_id)";
impl<A: MailServices> external::Runtime<PgWrite> for Bridge<A> {
    fn directory<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        change: external::Directory<'a>,
    ) -> Pending<'a, ()> {
        self.adjacent.directory(tx, change)
    }
    fn lifecycle<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        change: external::Lifecycle<'a>,
    ) -> Pending<'a, Option<external::Created>> {
        self.adjacent.lifecycle(tx, change)
    }
    fn machine<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        hashed: &'a str,
    ) -> Pending<'a, Option<(String, String)>> {
        self.adjacent.machine(tx, hashed)
    }
    fn device<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        id: &'a str,
    ) -> Pending<'a, Option<external::Device>> {
        self.adjacent.device(tx, id)
    }
    fn mail<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        bot: &'a str,
        op: external::Mail<'a>,
    ) -> Pending<'a, Value> {
        Box::pin(async move {
            use external::Mail;
            let actor = match tx.context().principal() {
                Principal::ExternalBot(actor) => {
                    // Only the authenticated external actor can read its DM.
                    // A validated D22 peer send may append, never read or steer
                    // another assistant's owner session as the owner.
                    match &op {
                        Mail::Start { .. } if actor != bot => (),
                        Mail::Publish {
                            sender: Some(sender),
                            role,
                            files,
                            ..
                        } if *sender == actor
                            && ((actor == bot && *role == "assistant")
                                || (actor != bot && *role == "user" && files.is_empty())) => {}
                        Mail::Unread { .. }
                        | Mail::Read { .. }
                        | Mail::Visible(_)
                        | Mail::Intervening(_)
                        | Mail::Organize { .. }
                            if actor == bot => {}
                        _ => return Err(CoreError::Forbidden),
                    }
                    Some(actor.clone())
                }
                _ => None,
            };
            if matches!(
                op,
                Mail::Start { .. } | Mail::Return { .. } | Mail::Organize { .. }
            ) {
                tx.lock_workflow().await?;
            }
            let lock = tx.lock_for_delivery(bot, actor.is_some()).await?;
            match op {
                Mail::Unread { after } => {
                    let (count, seq): (i64, i64) = get!(
                        tx,
                        &format!(
                            "SELECT count(*),coalesce(max(seq),$2) {DM} AND role<>'assistant'"
                        ),
                        bot,
                        after
                    )
                    .ok_or(CoreError::Internal)?;
                    Ok(json!({"count":count,"seq":seq}))
                }
                Mail::Read { after, limit } => {
                    let mut rows: Vec<(String, Value)> = rows!(
                        tx,
                        &format!("SELECT id,to_jsonb(m) {DM} ORDER BY seq LIMIT $3"),
                        bot,
                        after,
                        limit
                    );
                    let ids: Vec<String> = rows.iter().map(|r| r.0.clone()).collect();
                    let mut files = self.adjacent.files(tx, bot, &ids).await?;
                    for (id, v) in &mut rows {
                        v["files"] = files.remove(id).unwrap_or_else(|| json!([]))
                    }
                    Ok(Value::Array(rows.into_iter().map(|(_, v)| v).collect()))
                }
                Mail::Visible(id) => {
                    let row: Option<(String,)> = get!(
                        tx,
                        &format!(
                            "SELECT content {DM} AND id=$3 AND content NOT IN ('[已遗忘]','[已替换]')"
                        ),
                        bot,
                        0i64,
                        id
                    );
                    Ok(json!(row.map(|r| r.0)))
                }
                Mail::Intervening(seq) => {
                    let intervened: bool = val!(
                        tx,
                        &format!("SELECT EXISTS(SELECT 1 {DM} AND role<>'assistant')"),
                        bot,
                        seq
                    );
                    Ok(json!(intervened))
                }
                Mail::Publish {
                    role,
                    source,
                    content,
                    sender,
                    files,
                } => {
                    let prior: Option<(String, String)> = get!(
                        tx,
                        "SELECT id,content FROM app.message WHERE bot_id=$1 AND source_key=$2",
                        bot,
                        source
                    );
                    let duplicate = prior.is_some();
                    if prior.is_some_and(|(_, body)| body != content) {
                        return Err(CoreError::InputMismatch);
                    }
                    let msg = tx
                        .publish_locked(
                            &lock,
                            Publication {
                                bot,
                                role,
                                kind: "message",
                                source,
                                content,
                                sender,
                                task: None,
                                conversation: None,
                            },
                        )
                        .await?;
                    if !files.is_empty() && !duplicate {
                        self.adjacent.bind(tx, bot, &msg, files).await?;
                    }
                    let seq: i64 = val!(tx, "SELECT seq FROM app.message WHERE id=$1", &msg);
                    Ok(json!({"messageId":msg,"seq":seq,"duplicate":duplicate}))
                }
                Mail::Start { client, content } => {
                    let sender = actor.as_deref().ok_or(CoreError::Forbidden)?;
                    let prior:Option<(String,String,String,String)>=get!(tx,"SELECT id,task_id,conversation_id,content FROM app.message
                      WHERE bot_id=$1 AND source_key=$2 AND sender_bot_id=$3 AND deleted_ms IS NULL",bot,client,sender);
                    if let Some((message, task, conv, old)) = prior {
                        if old != content {
                            return Err(CoreError::InputMismatch);
                        }
                        return Ok(
                            json!({"taskId":task,"conversationId":conv,"messageId":message,"duplicate":true}),
                        );
                    }
                    // Never append an external instruction to an owner turn.
                    // Keep the sender as a message fact and omit owner links.
                    let conv = tx.open_locked(&lock, "外部助手消息").await?;
                    let task = tx
                        .accept_locked(
                            &lock,
                            &conv,
                            content,
                            client,
                            ("external-bot", None),
                            &*self.chat,
                        )
                        .await?;
                    let message = tx
                        .publish_locked(
                            &lock,
                            Publication {
                                bot,
                                role: "user",
                                kind: "message",
                                source: client,
                                content,
                                sender: actor.as_deref(),
                                task: Some(&task),
                                conversation: Some(&conv),
                            },
                        )
                        .await?;
                    Ok(json!({"taskId":task,"conversationId":conv,"messageId":message}))
                }
                Mail::Return {
                    conversation,
                    session,
                    source,
                    content,
                    notice,
                } => {
                    let valid: bool = val!(
                        tx,
                        "SELECT EXISTS(SELECT FROM app.conversations WHERE id=$1 AND bot_id=$2 AND status='open')",
                        conversation,
                        bot
                    );
                    if !valid {
                        return Err(CoreError::Forbidden);
                    }
                    if notice {
                        tx.publish_locked(
                            &lock,
                            Publication {
                                bot,
                                role: "system",
                                kind: "activity",
                                source,
                                content,
                                sender: None,
                                task: None,
                                conversation: Some(conversation),
                            },
                        )
                        .await?;
                    } else {
                        let busy: bool = val!(
                            tx,
                            "SELECT EXISTS(SELECT FROM app.tasks WHERE conversation_id=$1 AND status IN ('cancelling','needs_reconciliation','awaiting_approval'))",
                            conversation
                        );
                        if busy {
                            return Ok(json!(false));
                        }
                        let model = self.chat.selection(tx, bot).await?;
                        tx.accept_chat(
                            conversation,
                            content,
                            source,
                            session,
                            Some(&model),
                            &*self.chat,
                        )
                        .await?;
                    }
                    Ok(json!(true))
                }
                Mail::Organize {
                    chat,
                    limit,
                    answer,
                } => self.adjacent.organize(tx, bot, chat, limit, answer).await,
            }
        })
    }
    fn resource<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        r: external::Resource<'a>,
    ) -> Pending<'a, external::Response> {
        self.adjacent.resource(tx, r)
    }
    fn result<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        actor: &'a external::Bot,
        receipt: &'a str,
    ) -> Pending<'a, external::Response> {
        self.adjacent.result(tx, actor, receipt)
    }
}
