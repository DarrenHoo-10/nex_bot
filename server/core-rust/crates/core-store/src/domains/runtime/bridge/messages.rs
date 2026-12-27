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
pub trait MailQueries<T>: Send + Sync {
    fn organization_task<'a>(&'a self, tx: &'a mut T, bot: &'a str) -> Pending<'a, Option<String>>;
    fn device<'a>(&'a self, tx: &'a mut T, id: &'a str) -> Pending<'a, Option<external::Device>>;
    fn resource<'a>(
        &'a self,
        tx: &'a mut T,
        r: external::Resource<'a>,
    ) -> Pending<'a, external::Response>;
    fn result<'a>(
        &'a self,
        tx: &'a mut T,
        actor: &'a external::Bot,
        receipt: &'a str,
    ) -> Pending<'a, external::Response>;
}
pub trait MailServices: MailQueries<PgWrite> {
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
    fn organize<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        bot: &'a str,
        chat: &'a str,
        limit: i64,
        answer: Option<&'a Value>,
    ) -> Pending<'a, Value>;
}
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
    fn organize<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        bot: &'a str,
        chat: &'a str,
        limit: i64,
        answer: Option<&'a Value>,
    ) -> Pending<'a, Value> {
        Box::pin(async move {
            super::mail::own_inbox(tx, bot).await?;
            self.adjacent.organize(tx, bot, chat, limit, answer).await
        })
    }
}
