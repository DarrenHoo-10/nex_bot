pub mod preview;
mod registration;
use crate::{
    CoreError, Result,
    access::{Principal, WorkspaceContext, WriteFence},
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
// Selection lives for exactly one repeatable-read snapshot. Reuse these
// projections across sections, never across requests or workspaces.
#[derive(Default)]
pub struct StateRows {
    pub models: tokio::sync::OnceCell<(Value, std::collections::HashMap<String, Value>)>,
    pub tasks: tokio::sync::OnceCell<Vec<Value>>,
    pub masks: tokio::sync::OnceCell<crate::domains::vault::Masks>,
}
pub struct Selection {
    pub rows: StateRows,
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
            rows: StateRows::default(),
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
    /// Map an allowed original Host to the configured public origin on an
    /// exact public-host match, otherwise http://host. Reject untrusted hosts.
    /// Use G's authenticated authority on proxied requests.
    fn origin_for(&self, host: &str) -> Option<String>;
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
// Contract for store.state() (store.ts) and stateBody() (index.ts).
// All fields below must be present, including explicit null for the two
// optional TS values. D03 owns omitted keys, empty arrays on unselected
// pages, view, address, sync, runtime, memoryEngine and all apns* keys.
impl Section {
    pub fn fields(self) -> &'static [&'static str] {
        match self {
            Self::Roster => &["bots"],
            Self::Models => &[
                "config",
                "connections",
                "modelStatus",
                "modelStatusDefault",
                "modelVisibility",
                "imageModelSelection",
                "usage",
            ],
            Self::Overview => &[
                "feishu",
                "wecom",
                "hostDeviceId",
                "approvalRules",
                "onlineDevices",
                "cliAgents",
                "workspaceAdmin",
                "node",
                "dataDir",
                "lanEnabled",
            ],
            Self::Conversations => &["conversations"],
            Self::Tasks => &["tasks"],
            Self::Approvals => &["approvals"],
            Self::Chat => &[
                "delegations",
                "memories",
                "plans",
                "jobHistoryBotIds",
                "jobs",
            ],
            Self::Settings => &[
                "devices",
                "connectors",
                "connectorCatalog",
                "connectorMonitors",
                "directory",
            ],
            Self::Work => &["routines", "occurrences"],
            Self::Journal => &["journal"],
            // G adds userProfile after verifying the owner session on the main workspace.
            Self::Owner => &["todoSummary", "userAvatar", "activityItems"],
            Self::History => &["historySeq"],
        }
    }
    pub fn merge(self, out: &mut serde_json::Map<String, Value>, fields: Value) -> Result<()> {
        let Value::Object(mut fields) = fields else {
            return Err(CoreError::MissingService);
        };
        for &name in self.fields() {
            let Some(value) = fields.remove(name) else {
                return Err(CoreError::MissingService);
            };
            if value.is_null() && matches!(name, "hostDeviceId" | "config") {
                continue;
            }
            let valid = match name {
                "hostDeviceId" | "dataDir" => value.is_string(),
                "workspaceAdmin" | "lanEnabled" => value.is_boolean(),
                "historySeq" => value.is_u64(),
                "config"
                | "modelStatus"
                | "modelStatusDefault"
                | "modelVisibility"
                | "imageModelSelection"
                | "feishu"
                | "wecom"
                | "cliAgents"
                | "node"
                | "todoSummary"
                | "userAvatar" => value.is_object(),
                _ => value.is_array(),
            };
            if !valid || out.insert(name.into(), value).is_some() {
                return Err(CoreError::MissingService);
            }
        }
        // Do not let another provider inject owner-only data or override sync.
        if !fields.is_empty() {
            return Err(CoreError::Internal);
        }
        Ok(())
    }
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
    fn refresh_activity<'a>(
        &'a self,
        wid: Uuid,
        fence: &'a WriteFence,
        topic: &'a str,
        call: &'a Call,
    ) -> Pending<'a, ()> {
        let _ = (wid, fence, topic, call);
        Box::pin(async { Ok(()) })
    }
    fn refresh_activity_with_foreground<'a>(
        &'a self,
        wid: Uuid,
        fence: &'a WriteFence,
        topic: &'a str,
        foreground_sessions: &'a std::collections::HashSet<String>,
        call: &'a Call,
    ) -> Pending<'a, ()> {
        let _ = foreground_sessions;
        self.refresh_activity(wid, fence, topic, call)
    }
}
pub const WITHDRAW_MAX_IDS: usize = 40;
pub const WITHDRAW_MAX_BYTES: usize = 4096;
pub const WITHDRAW_COALESCE_MS: i64 = 5_000;
pub const WITHDRAW_MIN_INTERVAL_MS: i64 = 60_000;
pub const PUSH_DELIVERY_RETENTION_MS: i64 = 7 * 86_400_000;
pub const LIVE_COALESCE_MS: i64 = 2_500;
pub const LIVE_MIN_INTERVAL_MS: i64 = 30_000;
pub const LIVE_KEEPALIVE_MS: i64 = 20 * 60 * 1_000;
pub const LIVE_START_COOLDOWN_MS: i64 = 10 * 60 * 1_000;
pub const LIVE_TOKEN_MAX_AGE_MS: i64 = 8 * 60 * 60 * 1_000;

/// Fits as many `(kind, target_id)` entries as possible into one APNs silent
/// background withdraw payload respecting both the 40-ID cap and the 4KB limit,
/// including the batch creation timestamp `at` (ms).
pub fn fit_withdraw_batch(items: &[(String, String)], at: i64) -> (Vec<usize>, String) {
    let mut selected = Vec::new();
    let mut requests: Vec<&str> = Vec::new();
    let mut sessions: Vec<&str> = Vec::new();
    let mut bots: Vec<&str> = Vec::new();
    let mut best_body = String::new();

    for (idx, (kind, id)) in items.iter().enumerate() {
        if selected.len() >= WITHDRAW_MAX_IDS {
            break;
        }
        if id.is_empty() {
            continue;
        }
        let target_vec = match kind.as_str() {
            "request" => &mut requests,
            "session" => &mut sessions,
            "bot" => &mut bots,
            _ => continue,
        };
        target_vec.push(id.as_str());
        let body = serde_json::json!({
            "aps": { "content-available": 1 },
            "withdraw": {
                "at": at,
                "requests": requests,
                "sessions": sessions,
                "bots": bots,
            }
        })
        .to_string();
        if body.len() > WITHDRAW_MAX_BYTES {
            match kind.as_str() {
                "request" => {
                    requests.pop();
                }
                "session" => {
                    sessions.pop();
                }
                "bot" => {
                    bots.pop();
                }
                _ => {}
            }
            break;
        }
        selected.push(idx);
        best_body = body;
    }

    (selected, best_body)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApnsPushType {
    Alert,
    Background,
    LiveActivity,
}

pub struct Payload {
    pub collapse_id: Option<String>,
    pub body: String,
    pub push_type: ApnsPushType,
    pub priority: u8,
}
pub struct Delivery {
    pub reference: PushRef,
    pub payload: Payload,
    pub token: Option<zeroize::Zeroizing<String>>,
    pub sandbox: bool,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderResult {
    Accepted,
    Gone,
    Rejected(u16),
    NotExecuted,
    Unknown,
}

#[cfg(test)]
mod withdraw_tests {
    use super::*;

    #[test]
    fn fit_withdraw_batch_enforces_40_id_and_4kb_limits() {
        let batch_at = 1_798_700_000_000_i64;
        let many: Vec<(String, String)> = (0..55)
            .map(|i| ("request".to_owned(), format!("req-{i}")))
            .collect();
        let (indices, body) = fit_withdraw_batch(&many, batch_at);
        assert_eq!(indices.len(), 40);
        assert!(body.len() <= WITHDRAW_MAX_BYTES);
        let parsed: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(parsed["aps"]["content-available"], 1);
        assert_eq!(parsed["withdraw"]["at"], batch_at);
        assert_eq!(parsed["withdraw"]["requests"].as_array().unwrap().len(), 40);

        // Very long session keys hit the 4KB cap before 40 IDs, accounting for `"at":<ms>`.
        let huge: Vec<(String, String)> = (0..30)
            .map(|i| ("session".to_owned(), format!("dev:{}:{}", i, "x".repeat(300))))
            .collect();
        let (indices2, body2) = fit_withdraw_batch(&huge, batch_at);
        assert!(!indices2.is_empty());
        assert!(indices2.len() < 30);
        assert!(body2.len() <= WITHDRAW_MAX_BYTES);
        let parsed2: Value = serde_json::from_str(&body2).unwrap();
        assert_eq!(parsed2["withdraw"]["at"], batch_at);

        // Exact boundary: a single entry that fits without `at` must be rejected once `at` pushes it over 4096 bytes.
        let overhead_with_at = serde_json::json!({
            "aps": { "content-available": 1 },
            "withdraw": { "at": batch_at, "requests": [""], "sessions": [], "bots": [] }
        })
        .to_string()
        .len();
        let exact_fit = vec![("request".to_owned(), "a".repeat(WITHDRAW_MAX_BYTES - overhead_with_at))];
        let (fit_idx, fit_body) = fit_withdraw_batch(&exact_fit, batch_at);
        assert_eq!(fit_idx, vec![0]);
        assert_eq!(fit_body.len(), WITHDRAW_MAX_BYTES);
        let one_byte_over = vec![("request".to_owned(), "a".repeat(WITHDRAW_MAX_BYTES - overhead_with_at + 1))];
        let (over_idx, over_body) = fit_withdraw_batch(&one_byte_over, batch_at);
        assert!(over_idx.is_empty(), "entry pushed over 4KB by `at` must not fit");
        assert!(over_body.is_empty());
    }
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
