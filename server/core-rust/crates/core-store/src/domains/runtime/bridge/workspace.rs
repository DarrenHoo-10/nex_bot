//! Cross-domain reads use the transaction that authorized the operation.
//! Do not open another pool or obtain credentials from an input payload.
use super::*;
use core_domain::{
    domains::{
        conversations::{BotModel, Change, Hooks},
        models, sync_push,
        vault::VaultKey,
    },
    legacy_crypto::WorkspaceCipher,
};
use core_wire::domains::conversations::{Selection, Sent};

#[derive(Clone)]
pub struct Workspace {
    pub bots: Arc<dyn core_domain::domains::bots::Links<PgWrite>>,
    pub tools: Arc<dyn ToolBindings>,
    pub origin: String,
    pub devices: Arc<std::sync::OnceLock<Arc<dyn super::LiveDevices>>>,
    pub public_core: String,
    pub workspace_core: String,
    pub cipher: Arc<WorkspaceCipher>,
    pub vault: Arc<VaultKey>,
    pub zone: String,
    pub allowed_private_model_hosts: Vec<String>,
}

pub(super) fn dependency(name: &'static str) -> CoreError {
    CoreError::Legacy {
        status: 503,
        message: format!("{name} 服务不可用").into(),
        code: Some("domain_unavailable"),
    }
}

impl Workspace {
    pub fn bridge(&self) -> Bridge<Self> {
        Bridge {
            organizers: None,
            chat: Arc::new(self.clone()),
            ports: Arc::new(self.clone()),
            adjacent: self.clone(),
        }
    }
    pub(super) async fn profile_row<M: Send>(
        &self,
        tx: &mut PgTx<M>,
        id: &str,
    ) -> Result<(String, Option<String>, bool)> {
        get!(tx,"SELECT b.name,b.model_connection_id,EXISTS(SELECT FROM app.external_bots e WHERE (e.wid,e.bot_id)=(b.wid,b.id))
                FROM app.bots b WHERE b.wid=app.current_wid() AND b.id=$1 AND b.workspace_id='personal'
                AND NOT EXISTS(SELECT FROM app.agent_roles r WHERE (r.wid,r.bot_id)=(b.wid,b.id) AND r.role='finance_assistant')
                AND b.status='active' AND b.owner_user_id='local-owner'",id).ok_or(CoreError::NotFound)
    }
    pub(super) async fn model_for<M: Send>(
        &self,
        tx: &mut PgTx<M>,
        id: &str,
        task: Option<&str>,
        input: Option<&Value>,
    ) -> Result<models::ModelConfig> {
        let (_, connection, external) = self.profile_row(tx, id).await?;
        if external {
            return Err(CoreError::Forbidden);
        }
        let bot = models::Bot {
            id,
            connection: connection.as_deref(),
            external,
        };
        tx.task_model(&self.cipher, &bot, task, input).await
    }
}

impl Hooks<PgRead, PgWrite> for Workspace {
    fn selection<'a>(&'a self, tx: &'a mut PgWrite, bot: &'a str) -> Pending<'a, Value> {
        Box::pin(async move {
            let config = self.model_for(tx, bot, None, None).await?;
            Ok(json!(config.selection))
        })
    }
    fn model<'a>(&'a self, tx: &'a mut PgRead, bot: &'a str) -> Pending<'a, Option<BotModel>> {
        Box::pin(async move {
            let (_, connection, external) = self.profile_row(tx, bot).await?;
            if external
                || tx.selection_book(Some(bot)).await?.status(&models::Bot {
                    id: bot,
                    connection: connection.as_deref(),
                    external,
                })["ready"]
                    != true
            {
                return Ok(None);
            }
            let c = self.model_for(tx, bot, None, None).await?;
            Ok(Some(BotModel {
                connection: c.selection.connection_id,
                model: c.selection.model,
                context_window: c.context_window,
            }))
        })
    }
    fn sync<'a>(&'a self, tx: &'a mut PgRead) -> Pending<'a, Value> {
        Box::pin(async move {
            Ok(json!(
                tx.sync_head(&self.public_core, &self.workspace_core, now())
                    .await?
                    .snapshot
            ))
        })
    }
    fn references<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        bot: &'a str,
        ids: &'a [String],
    ) -> Pending<'a, String> {
        Box::pin(async move {
            let session = sync_push::session(tx.context())?.to_owned();
            tx.attachment_links(ids, bot, &session).await
        })
    }
    fn change<'a>(&'a self, tx: &'a mut PgWrite, change: Change<'a>) -> Pending<'a, ()> {
        Box::pin(async move {
            tx.lock_workflow().await?;
            let tasks=match change{
                Change::BindFiles{bot,client,ids}=>{
                    let session=sync_push::session(tx.context())?.to_owned();
                    let source=format!("agent-input:{bot}:{client}");
                    let (message,):(String,)=get!(tx,"SELECT id FROM app.message WHERE wid=app.current_wid() AND bot_id=$1 AND source_key=$2",bot,source).ok_or(CoreError::NotFound)?;
                    return tx.bind_attachments(ids,bot,&session,&message).await
                }
                Change::InvalidateApprovals(task)=>vec![task.to_owned()],
                Change::StopTasks(tasks)=>tasks.to_vec(),
                Change::StopBot(bot)=>sqlx::query_scalar("SELECT id FROM app.tasks WHERE wid=app.current_wid() AND bot_id=$1 AND ended_at IS NULL").bind(bot).fetch_all(tx.connection()).await.map_err(db_error)?,
                Change::StopTopic(conv)=>sqlx::query_scalar("SELECT id FROM app.tasks WHERE wid=app.current_wid() AND conversation_id=$1 AND ended_at IS NULL").bind(conv).fetch_all(tx.connection()).await.map_err(db_error)?,
                Change::RevokeMessages{bot,ids,tasks}=>{
                    // D07 has already recorded the cause on the task fence.
                    // Copies can belong to another bot, or have no task at all.
                    if !tasks.is_empty() {
                        exec!(tx,"DELETE FROM app.task_recall WHERE wid=app.current_wid() AND task_id=ANY($1)",tasks);
                        // Avoid a round trip per task when forgetting a whole
                        // assistant. D23 revokes only actual tool / shot grants.
                        let grants:Vec<String>=sqlx::query_scalar("SELECT task_id FROM app.bot_cli_tool_records
                            WHERE wid=app.current_wid() AND task_id=ANY($1)
                            UNION SELECT s.id FROM app.bot_cli_dispatches d
                              CROSS JOIN LATERAL jsonb_array_elements_text(d.shots_tasks_json::jsonb) s(id)
                            WHERE d.wid=app.current_wid() AND d.shots_off=0 AND d.shots_tasks_json::jsonb ?| $1
                              AND s.id=ANY($1)").bind(tasks).fetch_all(tx.connection()).await.map_err(db_error)?;
                        for task in grants {
                            tx.team_forget_task(&task).await?;
                        }
                    }
                    if !ids.is_empty() {
                        tx.memory_revoke_messages(bot,ids).await?;
                        tx.withdraw_chat_files(bot,ids,None).await?;
                    }
                    return Ok(())
                }
                Change::AskAnswered{id,action,message}=>return tx.audit_run("ask.answer","tool_call",id,json!({"action":action,"messageId":message})).await,
            };
            let approvals=rows!(tx,"SELECT c.id FROM app.tool_calls c JOIN app.approvals a ON (a.wid,a.tool_call_id)=(c.wid,c.id)
                 WHERE c.wid=app.current_wid() AND c.task_id=ANY($1) AND a.status IN ('pending','approved')",&tasks);
            for (id,) in approvals {
                let id: String = id;
                tx.cancel_approval(&id).await?;
            }
            Ok(())
        })
    }
    fn destinations<'a>(&'a self, tx: &'a mut PgRead) -> Pending<'a, Vec<Value>> {
        Box::pin(async move {
            sqlx::query_scalar("SELECT jsonb_build_object('groupId',id,'name',name,'botId',null,'conversationId',null) FROM app.native_groups
          WHERE wid=app.current_wid() AND archived=0 ORDER BY id").fetch_all(tx.connection()).await.map_err(db_error)
        })
    }
    fn episode<'a>(
        &'a self,
        tx: &'a mut PgRead,
        bot: &'a str,
        id: &'a str,
    ) -> Pending<'a, Option<Value>> {
        Box::pin(tx.chat_episode(bot, id))
    }
    fn mark_topic<'a>(&'a self, tx: &'a mut PgWrite, conv: &'a str) -> Pending<'a, bool> {
        Box::pin(async move {
            Ok(exec!(tx,"INSERT INTO app.conversation_topic_marks(wid,conversation_id,input_seq,created_at)
                SELECT wid,id,next_input_seq,$2 FROM app.conversations
                WHERE wid=app.current_wid() AND id=$1 AND status='open' AND next_input_seq>1
                ON CONFLICT(wid,conversation_id) DO UPDATE SET input_seq=excluded.input_seq,created_at=excluded.created_at,opening_run=NULL",
                conv,now())>0)
        })
    }
    fn remove_topic<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        bot: &'a str,
        conv: &'a str,
    ) -> Pending<'a, Value> {
        Box::pin(tx.remove_closed_topic(bot, conv))
    }
    fn remove_image<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        bot: &'a str,
        message: &'a str,
        file: &'a str,
    ) -> Pending<'a, Value> {
        Box::pin(tx.delete_chat_image(bot, message, file))
    }
    fn group_execution<'a>(&'a self, tx: &'a mut PgRead, conv: &'a str) -> Pending<'a, bool> {
        Box::pin(async move { Ok(val!(tx, "SELECT app.chat_group_execution($1)", conv)) })
    }
    fn external<'a>(&'a self, tx: &'a mut PgWrite, bot: &'a str) -> Pending<'a, bool> {
        Box::pin(async move { Ok(self.profile_row(tx, bot).await?.2) })
    }
    fn external_input<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        bot: &'a str,
        content: &'a str,
        client: &'a str,
    ) -> Pending<'a, Sent> {
        Box::pin(async move {
            let port = self.bridge();
            let svc = crate::domains::external_bots::Services {
                port: &port,
                key: &self.vault,
                origin: &self.origin,
                groups: Some(&port),
            };
            let r = tx
                .external_owner_message(&svc, bot, content, client)
                .await?;
            Ok(Sent {
                task_id: None,
                conversation_id: r["conversationId"]
                    .as_str()
                    .ok_or(CoreError::Internal)?
                    .into(),
                message_id: r["messageId"].as_str().ok_or(CoreError::Internal)?.into(),
                queued: None,
            })
        })
    }
    fn export_group<'a>(&'a self, _: &'a mut PgRead, _: &'a Selection) -> Pending<'a, Value> {
        Box::pin(async { Err(dependency("D13 group export")) })
    }
    fn groups<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'a str,
        _: &'a Selection,
    ) -> Pending<'a, Value> {
        Box::pin(async { Err(dependency("D13 group forward")) })
    }
    fn copy_files<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'a str,
        _: &'a mut [(String, String)],
    ) -> Pending<'a, ()> {
        Box::pin(async { Err(dependency("D14 forward attachments")) })
    }
}

impl PgWrite {
    /// Same workflow transaction as the pending result or owner's response.
    pub async fn check_team_destination(&mut self, bot: &str, conv: &str) -> Result<()> {
        self.lock_inbox(bot).await?;
        let allowed:bool=val!(self,"SELECT EXISTS(SELECT FROM app.conversations c JOIN app.bots b ON (b.wid,b.id)=(c.wid,c.bot_id)
            WHERE c.wid=app.current_wid() AND c.id=$1 AND c.bot_id=$2 AND c.status='open' AND b.status='active' AND b.owner_user_id='local-owner'
              AND NOT EXISTS(SELECT FROM app.external_bots e WHERE (e.wid,e.bot_id)=(b.wid,b.id))
              AND NOT EXISTS(SELECT FROM app.group_conversations g WHERE (g.wid,g.conversation_id)=(c.wid,c.id))
              AND NOT EXISTS(SELECT FROM app.agent_topics t WHERE (t.wid,t.conversation_id)=(c.wid,c.id) AND t.audience='public'))",conv,bot);
        allowed.then_some(()).ok_or(CoreError::Forbidden)
    }
}
