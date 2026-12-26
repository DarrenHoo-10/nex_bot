pub mod crypto;
mod registration;
use crate::{
    CoreError, Result,
    access::{Principal, WorkspaceContext},
    ports::Call,
};
use core_wire::domains::sync_push::{Binding, PushRef, Query, Snapshot};
pub use registration::*;
use serde_json::Value;
use std::{future::Future, pin::Pin};
use uuid::Uuid;
pub type Pending<'a, T> = Pin<Box<dyn Future<Output = Result<T>> + Send + 'a>>;

pub fn error(status: u16, message: &'static str) -> CoreError {
    CoreError::Legacy {
        status,
        message: message.into(),
        code: None,
    }
}
pub fn session(ctx: &WorkspaceContext) -> Result<&str> {
    if !matches!(ctx.principal(), Principal::User(_)) {
        return Err(CoreError::Forbidden);
    }
    ctx.session()
        .map(|s| s.id.as_str())
        .ok_or(CoreError::Unauthorized)
}
pub fn now_ms() -> i64 {
    (time::OffsetDateTime::now_utc().unix_timestamp_nanos() / 1_000_000) as i64
}
pub fn after(raw: &str) -> Option<i64> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Some(0);
    }
    let value = raw.parse::<f64>().ok()?;
    (value.fract() == 0. && value.abs() <= 9007199254740991.).then_some(value as i64)
}
#[derive(PartialEq, Eq, Debug)]
pub enum View {
    Summary,
    Workspace,
    Full,
}
pub struct Selection {
    pub view: View,
    pub bot: String,
    pub conversation: String,
    pub chat: bool,
    pub tasks: bool,
    pub approvals: bool,
    pub settings: bool,
    pub work: bool,
}
pub fn optional(value: &str, max: usize) -> Result<String> {
    if value.encode_utf16().count() > max {
        return Err(error(400, "请输入有效内容（长度超出限制或类型不正确）"));
    }
    Ok(value.trim().to_owned())
}
impl Selection {
    pub fn new(q: &Query) -> Result<Self> {
        let view = match q.view.as_str() {
            "summary" => View::Summary,
            "workspace" => View::Workspace,
            _ => View::Full,
        };
        let all = view != View::Workspace;
        let resources = optional(&q.resources, 40)?;
        let chat = all || matches!(q.page.as_str(), "chat" | "work" | "chat-settings");
        let tasks = chat || q.page == "tasks";
        Ok(Self {
            view,
            bot: optional(&q.bot, 100)?,
            conversation: optional(&q.conversation_id, 100)?,
            chat,
            tasks,
            approvals: tasks || q.page == "sessions",
            settings: all
                || matches!(q.page.as_str(), "settings" | "chat-settings")
                || resources.split(',').any(|v| v == "settings"),
            work: all || q.page == "work" || resources.split(',').any(|v| v == "work"),
        })
    }
}
pub struct Client {
    pub owner: bool,
    pub device_id: Option<String>,
    pub workspace_id: String,
    pub user_id: String,
}
/// D02 rechecks session version, revocation and cutover. D07 additionally resolves
/// conversation access for a nonempty incremental scope.
pub trait Access: Send + Sync {
    fn verify<'a>(
        &'a self,
        ctx: &'a WorkspaceContext,
        bot: &'a str,
        conversation: &'a str,
        call: &'a Call,
    ) -> Pending<'a, Client>;
}
/// Every read uses the same repeatable-read transaction as sync. Providers
/// return public fields only and must batch the selected bots/tasks.
pub trait Projection<R>: Send + Sync {
    fn deleted<'a>(&'a self, tx: &'a mut R, bot: &'a str, alias: &'a str) -> Pending<'a, bool>;
    fn read<'a>(
        &'a self,
        tx: &'a mut R,
        selection: &'a Selection,
        client: &'a Client,
        section: Section,
    ) -> Pending<'a, Value>;
}
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Section {
    Roster,
    Models,
    Overview,
    Conversations,
    Tasks,
    Approvals,
    Chat,
    Settings,
    Work,
    Journal,
    Owner,
    History,
}
impl Selection {
    pub fn sections(&self, owner: bool) -> Vec<Section> {
        use Section::*;
        let mut out = vec![Roster, Models, Overview];
        for (needed, section) in [
            (self.view != View::Workspace, Conversations),
            (self.tasks, Tasks),
            (self.approvals, Approvals),
            (self.chat, Chat),
            (self.settings, Settings),
            (self.work, Work),
            (self.view == View::Full, Journal),
            (owner, Owner),
            (
                self.view == View::Workspace && self.chat && !self.bot.is_empty(),
                History,
            ),
        ] {
            if needed {
                out.push(section)
            }
        }
        out
    }
}
pub struct Head {
    pub snapshot: Snapshot,
    pub minimum: i64,
    pub unsafe_before: i64,
}
impl Head {
    pub fn reconnect(mut self, cursor: Option<i64>) -> Snapshot {
        self.snapshot.reset = Some(cursor.is_none_or(|n| {
            n < self.minimum - 1 || n > self.snapshot.cursor || n < self.unsafe_before
        }));
        self.snapshot
    }
}
/// The signed G adapter owns bindings even for legacy workspaces.
pub trait Directory: Send + Sync {
    fn bind<'a>(&'a self, binding: &'a Binding, call: &'a Call) -> Pending<'a, ()>;
    fn current<'a>(&'a self, binding: &'a Binding, call: &'a Call) -> Pending<'a, bool>;
}
/// A sender resolves the reference immediately before delivery, including
/// revalidating the session, unread/reminder status and masking vault values.
pub trait Notifications: Send + Sync {
    fn prepare<'a>(
        &'a self,
        wid: Uuid,
        reference: &'a PushRef,
        session: Option<&'a str>,
        call: &'a Call,
    ) -> Pending<'a, Option<Payload>>;
    fn deliver<'a>(&'a self, request: Delivery, call: &'a Call) -> Pending<'a, ProviderResult>;
}
pub struct Payload {
    pub collapse_id: String,
    pub body: String,
}
pub struct Delivery {
    pub reference: PushRef,
    pub payload: Payload,
    pub token: Option<zeroize::Zeroizing<String>>,
    pub sandbox: bool,
}
pub enum ProviderResult {
    Accepted,
    Gone,
    Rejected(u16),
    NotExecuted,
    Unknown,
}

impl Selection {
    /// Providers may share the same batched query between full and scoped views.
    /// Filter before serialization as a second guard for the workspace contract.
    pub fn filter(&self, body: &mut Value) {
        if self.view != View::Workspace {
            return;
        }
        if let Some(rows) = body.get_mut("tasks").and_then(Value::as_array_mut) {
            let mut completed = Vec::new();
            rows.truncate(200);
            rows.retain(|row| {
                if row["ended_at"].is_null() {
                    return true;
                }
                if row["bot_id"] == self.bot && row["origin"] == "owner" && completed.len() < 12 {
                    completed.push(row.clone())
                }
                false
            });
            rows.extend(completed)
        }
        for key in ["routines", "occurrences"] {
            if !self.bot.is_empty()
                && let Some(rows) = body.get_mut(key).and_then(Value::as_array_mut)
            {
                rows.retain(|row| row["bot_id"] == self.bot)
            }
        }
        if let Some(rows) = body.get_mut("jobs").and_then(Value::as_array_mut) {
            rows.retain(|row| row["endedAt"].is_null() || row["botId"] == self.bot)
        }
    }
}
