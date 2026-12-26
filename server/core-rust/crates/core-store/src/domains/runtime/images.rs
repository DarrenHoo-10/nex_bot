//! D08 owns the delivery generation. D15 owns the attempt and its receipt.
//! Nothing in this adapter dispatches a provider request or commits the writer.
use super::*;
use crate::domains::identity::ModelEvents;
use core_domain::{
    domains::{attachments, conversations::Pending, models::Change},
    legacy_crypto::WorkspaceCipher,
};
use std::sync::Arc;

pub struct RuntimeImages<E> {
    downstream: E,
    policy: Arc<dyn ToolRecheck<PgWrite>>,
    cipher: Arc<WorkspaceCipher>,
}

struct Destination {
    task: String,
    bot: String,
    conversation: String,
    session: String,
}

impl<E> RuntimeImages<E> {
    pub fn new(
        downstream: E,
        policy: Arc<dyn ToolRecheck<PgWrite>>,
        cipher: Arc<WorkspaceCipher>,
    ) -> Self {
        Self {
            downstream,
            policy,
            cipher,
        }
    }
    async fn destination(&self, tx: &mut PgWrite, operation: &str) -> Result<Destination> {
        tx.lock_workflow().await?;
        let ctx = tx.context();
        let Principal::User(owner) = ctx.principal() else {
            return Err(CoreError::Forbidden);
        };
        let owner = owner.clone();
        let session = ctx.session().ok_or(CoreError::Forbidden)?.id.clone();
        // A call may have been proposed in an earlier run and dispatched
        // after approval. Use delivery_run, never the proposal's run_id.
        // Do not require a live worker lease while this turn is parked.
        let row:Option<(String,String,String)>=get!(tx,
            "SELECT t.id,t.bot_id,t.conversation_id FROM app.tool_calls c
             JOIN app.tasks t ON (t.wid,t.id,t.bot_id,t.conversation_id,t.workspace_id,t.owner_user_id)=
                 (c.wid,c.task_id,c.bot_id,c.conversation_id,c.workspace_id,c.owner_user_id)
             JOIN app.task_runs r ON (r.wid,r.task_id,r.bot_id,r.conversation_id,r.workspace_id,r.owner_user_id)=
                 (t.wid,t.id,t.bot_id,t.conversation_id,t.workspace_id,t.owner_user_id)
             WHERE c.wid=app.current_wid() AND c.id=$1 AND c.tool_name='image.generate'
               AND c.status='executing' AND NOT c.interrupted AND c.retention_stage=0
               AND c.delivery_run=r.id AND r.run_no=t.run_generation
               AND r.status IN ('active','waiting') AND r.ended_at IS NULL
               AND t.ended_at IS NULL AND t.status IN ('running','awaiting_approval','queued')
               AND t.owner_user_id=$2 AND t.authorized_session_id=$3 AND t.workspace_id='personal'
             FOR UPDATE OF c,t FOR SHARE OF r",operation,owner,&session);
        let (task, bot, conversation) = row.ok_or(CoreError::Forbidden)?;
        // operation() also checks the D27 forgetting journal. Apply the same
        // live tool policy that authorized the dispatch, including on retry.
        let op = tx.operation(operation).await?;
        self.policy.recheck(tx, &op).await?;
        Ok(Destination {
            task,
            bot,
            conversation,
            session,
        })
    }
}

impl<E: ModelEvents> ModelEvents for RuntimeImages<E> {
    fn running<'a>(&'a self, tx: &'a mut PgWrite, id: &'a str) -> Pending<'a, bool> {
        self.downstream.running(tx, id)
    }
    fn changed<'a>(&'a self, tx: &'a mut PgWrite, change: Change<'a>) -> Pending<'a, ()> {
        self.downstream.changed(tx, change)
    }
    fn image_task<'a>(&'a self, tx: &'a mut PgWrite, operation: &'a str) -> Pending<'a, String> {
        Box::pin(async move { Ok(self.destination(tx, operation).await?.task) })
    }
    fn save_image<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        operation: &'a str,
        _model_id: &'a str,
        mime: &'a str,
        bytes: &'a [u8],
    ) -> Pending<'a, String> {
        Box::pin(async move {
            let Destination {
                task,
                bot,
                conversation,
                session,
            } = self.destination(tx, operation).await?;
            tx.image_target(task.clone()).await?;
            let source = format!("image:{operation}");
            // D15 replays a recorded receipt before entering this method.
            // An existing publication without that receipt is a conflict.
            if val!(
                tx,
                "SELECT EXISTS(SELECT FROM app.transcript WHERE source_key=$1)
                   OR EXISTS(SELECT FROM app.message WHERE bot_id=$2 AND source_key=$1)",
                &source,
                &bot
            ) {
                return Err(CoreError::Conflict);
            }
            let upload = attachments::generated_image(&bot, mime, bytes, &self.cipher)?;
            let attachment = upload.file.id.clone();
            let cli = tx.cli_bytes().await?;
            tx.save_attachment(upload, &session, cli, None).await?;
            let url = format!("/api/attachments/{attachment}");
            let content = format!("![生成图片]({url})\n\n[下载图片]({url})");
            exec!(tx,"INSERT INTO app.transcript(wid,id,conversation_id,task_id,role,content,source_key,created_at)
                VALUES(app.current_wid(),$1,$2,$3,'assistant',$4,$5,$6)",id(),&conversation,&task,&content,&source,now());
            // A routine or job publishes only its final report. Keep its
            // image in the transcript for that report to bind.
            if tx.publishes_directly(&task).await? {
                let message = tx
                    .publish_chat(Publication {
                        bot: &bot,
                        role: "assistant",
                        kind: "message",
                        content: &content,
                        source: &source,
                        task: Some(&task),
                        conversation: Some(&conversation),
                        sender: None,
                    })
                    .await?;
                tx.bind_attachments(std::slice::from_ref(&attachment), &bot, &session, &message)
                    .await?;
            }
            Ok(attachment)
        })
    }
}

#[cfg(test)]
mod tests;
