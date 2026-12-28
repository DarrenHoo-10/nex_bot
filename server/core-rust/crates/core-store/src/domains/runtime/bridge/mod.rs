//! In-transaction entry points for G4/G5. The optional capabilities belong
//! to the named peer domains and are required at compile time by each impl.
use super::*;
use crate::{domains::conversations::Services, postgres::PgTx};
use core_domain::domains::{
    conversations::Pending,
    runtime::contracts::{approvals, devices, groups, jobs, routines, vault},
};
use std::sync::Arc;
mod agents;
mod calls;
mod chat_privacy;
mod group_privacy;
pub use calls::DeviceRecovery;
mod collaboration;
pub(crate) mod origin;
mod settlement;
mod source;
pub use source::Caller;
mod linux_result;
mod wake;
pub use wake::{DeviceCallAuth, LinuxIssuer};
mod work;
pub(crate) use origin::channel_tasks;
use origin::external_origin;
pub trait DevicePorts: Dependencies<PgWrite> + ToolRecheck<PgRead> {}
impl<T: Dependencies<PgWrite> + ToolRecheck<PgRead>> DevicePorts for T {}

pub struct Organizers {
    pub memory: Box<dyn core_domain::domains::external_bots::organizer::Sources<PgWrite>>,
    pub library: Box<dyn core_domain::domains::external_bots::organizer::Sources<PgWrite>>,
}
pub struct Bridge<A> {
    pub organizers: Option<Arc<Organizers>>,
    pub chat: Arc<Services>,
    pub ports: Arc<dyn DevicePorts>,
    pub adjacent: A,
}
/// D04 and D06 lock the live policy, installation and resource facts. D16
/// can resolve a scoped secret only after the tool passes reauthorization.
pub struct Policy {
    pub bot_version: i64,
    pub resource_version: i64,
    pub local_active: Option<i64>,
    pub local_snapshot: Option<i64>,
    pub remember_disabled: bool,
    pub mismatch: bool,
    pub phone_allowed: bool,
}
/// For PgRead verify secret access and version, returning None. Only the
/// locked PgWrite path may resolve the secret and record its use.
pub trait ToolPolicy<T = PgWrite>: Send + Sync {
    fn policy<'a>(
        &'a self,
        tx: &'a mut T,
        op: &'a Operation,
        remember: bool,
    ) -> Pending<'a, Policy>;
    fn secret<'a>(&'a self, tx: &'a mut T, op: &'a Operation) -> Pending<'a, Option<Value>>;
}
/// D06/D15 handle local readiness, capacity, identity and recruitment.
pub trait Admission: Send + Sync {
    fn profile<'a>(&'a self, tx: &'a mut PgWrite, bot: &'a str)
    -> Pending<'a, Option<groups::Bot>>;
    fn available<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        bot: &'a str,
        source: &'a str,
    ) -> Pending<'a, bool>;
}
pub trait Jobs: Admission {
    fn recruit<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        job: &'a Value,
        name: &'a str,
        appearance: &'a Value,
        summary: &'a str,
    ) -> Pending<'a, (String, String)>;
    fn release<'a>(&'a self, tx: &'a mut PgWrite, task: &'a str) -> Pending<'a, ()>;
    fn free<'a>(&'a self, tx: &'a mut PgWrite, resource: &'a str) -> Pending<'a, Option<String>>;
    fn split_card<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        split: &'a str,
        task: &'a str,
    ) -> Pending<'a, Option<String>>;
    fn device_hint<'a>(&'a self, tx: &'a mut PgWrite, device: &'a str) -> Pending<'a, String>;
}
/// D13/D14 own group dispatch state, roster, attachment processing and
/// deletion. D08 owns cancellation and generation fencing for their tasks.
pub trait GroupState: Admission {
    fn membership<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        group: &'a str,
        bot: &'a str,
        joined: Option<i64>,
    ) -> Pending<'a, ()>;
    fn dispatch<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        group: &'a str,
        op: &'static str,
        info: Value,
    ) -> Pending<'a, bool>;
    fn erase<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        group: &'a str,
        deleted: bool,
    ) -> Pending<'a, Vec<String>>;
    fn cleanup<'a>(&'a self, tx: &'a mut PgWrite, runtime: &'a str) -> Pending<'a, bool>;
    fn public_prose(&self, content: &str) -> String;
    fn mime(&self, bytes: &[u8]) -> Result<String>;
    fn read_file(&self, name: &str, mime: &str, base64: &str) -> Result<Value>;
}
pub trait ExternalWake: Send + Sync {
    fn external<'a>(&'a self, tx: &'a mut PgWrite, row: &'a Value) -> Pending<'a, vault::Delivery>;
}
struct Intake<'a> {
    bot: &'a str,
    title: &'a str,
    conversation: Option<&'a str>,
    source: &'a str,
    session: &'a str,
    prompt: &'a str,
    origin: Option<&'a str>,
}
impl<A: Admission> Bridge<A> {
    async fn start(&self, tx: &mut PgWrite, work: Intake<'_>) -> Result<Option<(String, String)>> {
        tx.lock_workflow().await?;
        tx.lock_inbox(work.bot).await?;
        let prior:Option<(String,String,String,String)>=get!(tx,"SELECT t.conversation_id,t.id,t.bot_id,i.request_hash FROM app.conversation_inputs i
            JOIN app.tasks t ON t.id=i.task_id WHERE i.client_message_id=$1 AND i.bot_id=$2 AND ($3::text IS NULL OR i.conversation_id=$3)
            ORDER BY i.created_at LIMIT 1",work.source,work.bot,work.conversation);
        if let Some((conv, task, bot, digest)) = prior {
            if bot != work.bot || digest != hash(work.prompt.trim()) {
                return Err(CoreError::InputMismatch);
            }
            return Ok(Some((conv, task)));
        }
        if !self.adjacent.available(tx, work.bot, work.source).await? {
            return Ok(None);
        }
        let conv = if let Some(c) = work.conversation {
            let row: Option<(String,)> = get!(
                tx,
                "SELECT id FROM app.conversations WHERE id=$1 AND bot_id=$2 AND status='open' FOR UPDATE",
                c,
                work.bot
            );
            if row.is_none() {
                return Err(CoreError::Forbidden);
            }
            let busy: bool = val!(
                tx,
                "SELECT EXISTS(SELECT FROM app.tasks WHERE conversation_id=$1 AND ended_at IS NULL)",
                c
            );
            if busy {
                return Ok(None);
            }
            c.to_owned()
        } else {
            tx.open_conversation(work.bot, work.title).await?
        };
        let task = tx
            .accept_chat(
                &conv,
                work.prompt,
                work.source,
                work.session,
                None,
                &*self.chat,
            )
            .await?;
        if let Some(origin) = work.origin {
            exec!(
                tx,
                "INSERT INTO app.agent_task_links(wid,task_id,bot_id,origin,source_key) VALUES(app.current_wid(),$1,$2,$3,$4)",
                &task,
                work.bot,
                origin,
                work.source
            );
        }
        exec!(
            tx,
            "UPDATE app.conversations SET title=$2 WHERE id=$1 AND next_input_seq=2",
            &conv,
            work.title
        );
        Ok(Some((conv, task)))
    }
}
async fn cancel(tx: &mut PgWrite, hooks: &Services, task: &str, reason: &str) -> Result<()> {
    tx.lock_workflow().await?;
    let bot: Option<(String,)> = get!(
        tx,
        "SELECT bot_id FROM app.tasks WHERE id=$1 AND ended_at IS NULL",
        task
    );
    if let Some((bot,)) = bot {
        tx.lock_inbox(&bot).await?;
        tx.stop_tasks(&[task.into()], reason, hooks).await?;
    }
    Ok(())
}

/// Lease, group and device-wait state must be read from their authorities.
pub trait JobFacts<T>: Send + Sync {
    fn job_state<'a>(
        &'a self,
        tx: &'a mut T,
        conversation: &'a str,
        task: Option<&'a str>,
        waiting: Option<&'a str>,
    ) -> Pending<'a, (bool, bool, bool)>;
}
mod mail;
mod messages;
mod review;
pub use messages::{FileServices, MailQueries, MailServices, TodoServices};
mod workspace;
pub use workspace::Workspace;
mod execution;
mod tools;
pub(in crate::domains::runtime) use tools::client_input;
pub use tools::{ToolBindings, ToolContext, ToolGate, ToolRule, ToolScope};
mod external_ports;
mod work_ports;
pub use external_ports::LiveDevices;
mod channels;
mod tool_secrets;
