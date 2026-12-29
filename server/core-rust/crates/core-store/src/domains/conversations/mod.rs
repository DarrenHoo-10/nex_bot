//! D07. Task transitions take the workspace workflow lock first, then
//! inboxes in bot-id order, conversation, task and inputs. Callers composing
//! multiple operations must take lock_workflow before locking any app row.
//! Reads use PgRead's repeatable snapshot, including the sync cursor.
use crate::{
    ReadTx, WriteTx,
    events::{InputKey, InputReceipt, InputScope, ReceiptState},
    postgres::{PgRead, PgTx, PgWrite, db_error},
};
use core_domain::{
    CoreError, Result,
    access::{Principal, RequestHash},
    domains::conversations::*,
    legacy_digest::{canonical, hash},
};
use core_wire::domains::conversations::{History, Selection, Sent, Topic};
use serde_json::{Value, json};
use uuid::Uuid;

pub type Services = dyn Hooks<PgRead, PgWrite>;
pub const DUE: &str = "conversations.due";
pub const RUN: &str = "runtime.dispatch";

fn id() -> String {
    Uuid::new_v4().to_string()
}

macro_rules! exec {
 ($tx:expr,$sql:expr $(,$v:expr)* $(,)?)=>{sqlx::query($sql)$(.bind($v))*.execute($tx.connection()).await.map_err(db_error)?.rows_affected()};
}
macro_rules! get {
 ($tx:expr,$sql:expr $(,$v:expr)* $(,)?)=>{sqlx::query_as($sql)$(.bind($v))*.fetch_optional($tx.connection()).await.map_err(db_error)?};
}
macro_rules! rows {
 ($tx:expr,$sql:expr $(,$v:expr)* $(,)?)=>{sqlx::query_as($sql)$(.bind($v))*.fetch_all($tx.connection()).await.map_err(db_error)?};
}
macro_rules! val {
 ($tx:expr,$sql:expr $(,$v:expr)* $(,)?)=>{sqlx::query_scalar($sql)$(.bind($v))*.fetch_one($tx.connection()).await.map_err(db_error)?};
}

mod actions;
mod evidence;
mod fork;
mod forward;
pub(crate) use forward::ForwardFiles;
pub use forward::ForwardSnapshot;
mod history;
mod input;
mod privacy;
mod state;
pub use fork::CliFork;
pub use input::{Publication, Submission};
#[cfg(all(test, feature = "test-support"))]
mod tests;

// Kept private to the store. D22 may deliver into a peer's inbox
// without receiving any of the owner's read or control permissions.
pub(super) struct LockedInbox {
    bot: String,
    owner: String,
}

impl PgWrite {
    pub async fn lock_inbox(&mut self, bot: &str) -> Result<String> {
        self.lock_for_delivery(bot, false)
            .await
            .map(|locked| locked.owner)
    }
    pub(super) async fn lock_for_delivery(
        &mut self,
        bot: &str,
        external: bool,
    ) -> Result<LockedInbox> {
        self.lock_workflow().await?;
        let found: Option<(String,)> = get!(
            self,
            "SELECT owner_user_id FROM app.bots WHERE id=$1 AND status<>'deleted' FOR SHARE",
            bot
        );
        let (owner,) = found.ok_or_else(|| error(404, "助手不存在"))?;
        match self.context().principal().clone() {
            Principal::Job(_) => (),
            Principal::Callback(name) if name.starts_with("github.hook:") => {
                let mid = name.strip_prefix("github.hook:").unwrap_or_default();
                let allowed: bool = val!(
                    self,
                    "SELECT EXISTS(SELECT FROM app.personal_connector_monitors WHERE wid=app.current_wid() AND id=$1 AND bot_id=$2 AND enabled=1 AND secret_enc IS NOT NULL)",
                    mid,
                    bot
                );
                if !allowed {
                    return Err(CoreError::Forbidden);
                }
            }
            Principal::ExternalBot(actor) if external => {
                let allowed: bool = val!(
                    self,
                    "SELECT EXISTS(SELECT FROM app.bots WHERE id=$1 AND owner_user_id=$2 AND status='active')",
                    actor,
                    &owner
                );
                if !allowed {
                    return Err(CoreError::Forbidden);
                }
            }
            _ if user(self.context())? == owner => (),
            _ => return Err(CoreError::Forbidden),
        }
        exec!(
            self,
            "INSERT INTO app.inbox(wid,bot_id,owner_id,workspace_id)
           VALUES(app.current_wid(),$1,$2,'personal') ON CONFLICT DO NOTHING",
            bot,
            &owner
        );
        let locked: String = val!(
            self,
            "SELECT owner_id FROM app.inbox WHERE bot_id=$1 FOR UPDATE",
            bot
        );
        if locked != owner {
            return Err(CoreError::Forbidden);
        }
        Ok(LockedInbox {
            owner,
            bot: bot.to_owned(),
        })
    }

    pub async fn open_conversation(&mut self, bot: &str, title: &str) -> Result<String> {
        let lock = self.lock_for_delivery(bot, false).await?;
        self.open_locked(&lock, title).await
    }
    pub(super) async fn open_locked(&mut self, lock: &LockedInbox, title: &str) -> Result<String> {
        let conversation = id();
        self.open_locked_with_id(lock, &conversation, title).await?;
        Ok(conversation)
    }
    pub(super) async fn open_locked_with_id(
        &mut self,
        lock: &LockedInbox,
        conversation: &str,
        title: &str,
    ) -> Result<String> {
        let bot = &lock.bot;
        let owner = &lock.owner;
        if exec!(self,"INSERT INTO app.conversations(wid,id,workspace_id,owner_user_id,bot_id,title,status,created_at)
         SELECT wid,$1,'personal',$2,id,$3,'open',$4 FROM app.bots WHERE id=$5 AND status='active'",
            conversation,owner,text(title,160)?,now(),bot)!=1{return Err(invalid("助手不存在"))}
        let runtime = id();
        exec!(self,"INSERT INTO app.runtime_sessions(wid,id,workspace_id,owner_user_id,conversation_id,bot_id,storage_key,sdk_version,format_version,status,created_at)
           VALUES(app.current_wid(),$1,'personal',$2,$3,$4,$1,'runner/v1','session/v1','active',$5)",runtime,owner,conversation,bot,now());
        let root = id();
        exec!(self,"INSERT INTO app.session_event(wid,conversation_id,seq,event_id,schema_version,kind,payload,created_ms)
            VALUES(app.current_wid(),$1,0,$2,1,'session_start','{\"model\":\"\"}',$3)",conversation,&root,now());
        exec!(
            self,
            "INSERT INTO app.session_branch VALUES(app.current_wid(),$1,'main',$2,$2)",
            conversation,
            &root
        );
        exec!(self,"INSERT INTO app.session_checkpoint(wid,conversation_id,through,branch_head,model,pending_input_ids)
           VALUES(app.current_wid(),$1,0,$2,'','{}')",conversation,&root);
        Ok(root)
    }

    pub async fn main_conversation(&mut self, bot: &str) -> Result<String> {
        let lock = self.lock_for_delivery(bot, false).await?;
        self.main_locked(&lock).await
    }
    pub(super) async fn main_locked(&mut self, lock: &LockedInbox) -> Result<String> {
        let bot = &lock.bot;
        let current:Option<(String,)>=get!(self,"SELECT t.conversation_id FROM app.tasks t JOIN app.agent_task_links l ON l.task_id=t.id
           WHERE l.bot_id=$1 AND l.origin='owner' AND t.ended_at IS NULL AND NOT EXISTS(SELECT FROM app.agent_topics p WHERE p.conversation_id=t.conversation_id)
           ORDER BY t.created_at,t.legacy_seq LIMIT 1",bot);
        if let Some((conv,)) = current {
            return Ok(conv);
        }
        let bound:Option<(String,)>=get!(self,"SELECT a.conversation_id FROM app.assistant_conversations a JOIN app.conversations c ON c.id=a.conversation_id
         WHERE a.bot_id=$1 AND c.status='open'",bot);
        if let Some((conv,)) = bound {
            return Ok(conv);
        }
        let conv = self.open_locked(lock, "连续对话").await?;
        exec!(self,"INSERT INTO app.assistant_conversations(wid,bot_id,conversation_id) VALUES(app.current_wid(),$1,$2)
           ON CONFLICT(wid,bot_id) DO UPDATE SET conversation_id=EXCLUDED.conversation_id",bot,&conv);
        Ok(conv)
    }

    pub async fn topic_scope(&mut self, bot: &str, conv: &str) -> Result<(String, String, String)> {
        self.lock_inbox(bot).await?;
        let topic: Option<(String, String, String)> = get!(
            self,
            "SELECT p.audience,p.source_context,c.status FROM app.agent_topics p
           JOIN app.conversations c ON c.id=p.conversation_id AND c.bot_id=p.bot_id
           WHERE p.bot_id=$1 AND p.conversation_id=$2 AND c.status<>'deleted' FOR UPDATE",
            bot,
            conv
        );
        topic.ok_or_else(|| invalid("话题不存在"))
    }
}
#[cfg(feature = "test-support")]
pub mod fixture;
