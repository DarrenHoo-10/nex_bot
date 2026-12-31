//! D07. Order admissions on the conversation and allocate the shared bot
//! sequence only when publishing. A sequence must never outlive its transaction.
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
pub(super) struct AuthorizedInbox {
    bot: String,
    owner: String,
    exists: bool,
}

// Existing cross-domain callers that still require exclusive delivery.
pub(super) type LockedInbox = AuthorizedInbox;

impl PgWrite {
    /// Authorize and lazily initialize an inbox without reserving any sequence.
    pub async fn authorize_inbox(&mut self, bot: &str) -> Result<String> {
        let inbox = self.authorize_delivery(bot, false).await?;
        self.ensure_inbox(&inbox).await?;
        Ok(inbox.owner)
    }

    /// Write-once foreground client E2E first-visible-character latency sample (metadata only).
    /// Rejects out-of-range durations or unknown platforms; never fabricates samples when absent.
    pub async fn record_client_first_visible(
        &mut self,
        bot: &str,
        task_id: &str,
        first_visible_ms: i64,
        platform: &str,
    ) -> Result<bool> {
        let owner = user(self.context())?.to_owned();
        if !(0..=600_000).contains(&first_visible_ms)
            || !matches!(platform, "web" | "windows" | "android" | "macos" | "ios")
        {
            return Err(invalid("客户端耗时样本无效"));
        }
        let rows = exec!(
            self,
            "UPDATE app.task_runs r
             SET client_first_visible_ms = $4,
                 client_platform = $5
             WHERE r.wid = app.current_wid()
               AND r.id = (
                 SELECT tr.id FROM app.task_runs tr
                 JOIN app.tasks t ON (t.wid, t.id) = (tr.wid, tr.task_id)
                 WHERE tr.wid = app.current_wid()
                   AND tr.task_id = $1
                   AND tr.bot_id = $2
                   AND t.owner_user_id = $3
                 ORDER BY tr.run_no DESC
                 LIMIT 1
               )
               AND r.client_first_visible_ms IS NULL",
            task_id,
            bot,
            owner,
            first_visible_ms,
            platform
        );
        Ok(rows == 1)
    }

    pub async fn lock_inbox(&mut self, bot: &str) -> Result<String> {
        self.lock_for_delivery(bot, false)
            .await
            .map(|locked| locked.owner)
    }

    async fn authorize_delivery(&mut self, bot: &str, external: bool) -> Result<AuthorizedInbox> {
        let found: Option<(String, Option<String>)> = get!(
            self,
            "SELECT b.owner_user_id,i.owner_id FROM app.bots b
             LEFT JOIN app.inbox i ON (i.wid,i.bot_id)=(b.wid,b.id)
             WHERE b.id=$1 AND b.status<>'deleted'",
            bot
        );
        let (owner, existing) = found.ok_or_else(|| error(404, "助手不存在"))?;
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
        if existing.as_ref().is_some_and(|id| id != &owner) {
            return Err(CoreError::Forbidden);
        }
        Ok(AuthorizedInbox {
            owner,
            bot: bot.to_owned(),
            exists: existing.is_some(),
        })
    }

    async fn ensure_inbox(&mut self, inbox: &AuthorizedInbox) -> Result<()> {
        if !inbox.exists {
            let bot = &inbox.bot;
            let owner = &inbox.owner;
            // Both the bot and inbox FKs include the immutable owner.
            let inserted = exec!(
                self,
                "INSERT INTO app.inbox(wid,bot_id,owner_id,workspace_id)
                 SELECT wid,id,owner_user_id,'personal' FROM app.bots
                 WHERE id=$1 AND owner_user_id=$2 AND status='active'
                 ON CONFLICT (wid,bot_id) DO NOTHING",
                bot,
                owner
            );
            if inserted == 0 {
                let matching: bool = val!(
                    self,
                    "SELECT EXISTS(SELECT FROM app.inbox WHERE bot_id=$1 AND owner_id=$2)",
                    bot,
                    owner
                );
                if !matching {
                    return Err(error(404, "助手不存在"));
                }
            }
        }
        Ok(())
    }

    // Preserve the existing exclusive helper for legacy delivery users.
    // Conversation admission and publication use authorize_delivery directly.
    pub(super) async fn lock_for_delivery(
        &mut self,
        bot: &str,
        external: bool,
    ) -> Result<LockedInbox> {
        let inbox = self.authorize_delivery(bot, external).await?;
        self.ensure_inbox(&inbox).await?;
        let locked: String = val!(
            self,
            "SELECT owner_id FROM app.inbox WHERE bot_id=$1 FOR UPDATE",
            bot
        );
        if locked != inbox.owner {
            return Err(CoreError::Forbidden);
        }
        Ok(inbox)
    }

    pub async fn open_conversation(&mut self, bot: &str, title: &str) -> Result<String> {
        let lock = self.authorize_delivery(bot, false).await?;
        self.ensure_inbox(&lock).await?;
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
         SELECT wid,$1,'personal',$2,id,$3,'open',$4 FROM app.bots WHERE id=$5 AND owner_user_id=$2 AND status='active'",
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
        let lock = self.authorize_delivery(bot, false).await?;
        self.ensure_inbox(&lock).await?;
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
        let bound:Option<(String,bool)>=get!(self,"SELECT a.conversation_id,c.status='open' FROM app.assistant_conversations a JOIN app.conversations c ON c.id=a.conversation_id
         WHERE a.bot_id=$1",bot);
        if let Some((conv, true)) = &bound {
            return Ok(conv.clone());
        }
        // Concurrent first turns must converge on one binding. Roll back the
        // losing candidate and all its session rows before reading the winner.
        self.begin_item().await?;
        let candidate = async {
            let conv = self.open_locked(lock, "连续对话").await?;
            let changed = exec!(self,"INSERT INTO app.assistant_conversations AS a(wid,bot_id,conversation_id) VALUES(app.current_wid(),$1,$2)
                ON CONFLICT(wid,bot_id) DO UPDATE SET conversation_id=EXCLUDED.conversation_id
                WHERE a.conversation_id=$3",bot,&conv,bound.map(|v|v.0));
            (changed == 1).then_some(conv).ok_or(CoreError::Conflict)
        }.await;
        match self.end_item(candidate).await? {
            Err(CoreError::Conflict) => {
                let winner: Option<(String,)> = get!(self,"SELECT a.conversation_id FROM app.assistant_conversations a
                   JOIN app.conversations c ON c.id=a.conversation_id WHERE a.bot_id=$1 AND c.status='open'",bot);
                winner.map(|v| v.0).ok_or(CoreError::Conflict)
            }
            result => result,
        }
    }

    pub async fn topic_scope(&mut self, bot: &str, conv: &str) -> Result<(String, String, String)> {
        self.authorize_inbox(bot).await?;
        self.advance_topic(bot, conv).await
    }

    // A queue transition changes the conversation even before it produces
    // an accepted input. Read the queue in a fresh statement *after* this
    // conditional write so a just-committed stop or admission is visible.
    async fn advance_topic(&mut self, bot: &str, conv: &str) -> Result<(String, String, String)> {
        let topic: Option<(String, String, String)> = get!(
            self,
            "UPDATE app.conversations c SET version=c.version+1 FROM app.agent_topics p
             WHERE (p.wid,p.conversation_id,p.bot_id)=(c.wid,c.id,c.bot_id)
               AND c.bot_id=$1 AND c.id=$2 AND c.status<>'deleted'
             RETURNING p.audience,p.source_context,c.status",
            bot,
            conv
        );
        topic.ok_or_else(|| invalid("话题不存在"))
    }
}
#[cfg(feature = "test-support")]
pub mod fixture;
