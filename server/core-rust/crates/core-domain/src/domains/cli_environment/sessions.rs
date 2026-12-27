//! D25 owns the queue, segments and native processes. Plan against the locked
//! workbench, then let D25 apply only the version for which the plan was made.
use super::*;
use crate::{access::WorkspaceContext, ports::Call};
use uuid::Uuid;

pub struct Link {
    pub socket: Uuid,
    pub features: Vec<String>,
    pub syncing: bool,
}
impl Link {
    pub fn has(&self, k: &str) -> bool {
        self.features.iter().any(|f| f == k)
    }
    pub fn ready(&self) -> Result<()> {
        if self.syncing {
            Err(cli(Code::Busy, "设备正在同步状态，请稍后重试"))
        } else {
            Ok(())
        }
    }
}
/// D25 SessionPort::perform Op and Receipt, scoped to one authenticated
/// connection for dispatch. A missing receipt is never permission to retry.
pub enum ReceiptStatus {
    /// Matched by the executor against this device and the original source.
    Completed(Value),
    Failed(Code),
    /// A synchronized device explicitly attests the operation did not run.
    /// Missing cache entries and transport errors are insufficient evidence.
    NotExecuted,
    Unavailable,
}

pub trait Executor: Send + Sync {
    fn link(&self, wid: Uuid, device: &str) -> Option<Link>;
    fn op<'a>(
        &'a self,
        ctx: &'a WorkspaceContext,
        source: Uuid,
        socket: Uuid,
        op: Operation<'a>,
        call: &'a Call,
    ) -> Pending<'a, Value>;
    fn receipt<'a>(
        &'a self,
        ctx: &'a WorkspaceContext,
        device: &'a str,
        socket: Uuid,
        source: Uuid,
        call: &'a Call,
    ) -> Pending<'a, ReceiptStatus>;
    fn publish(&self, wid: Uuid, device: &str, event: Value);
    fn capability(&self, wid: Uuid, device: &str, socket: Uuid, capability: Value);
}

pub struct Parent {
    pub id: String,
    pub device: String,
    pub depth: u32,
}
pub struct Branch<'a> {
    pub parent: &'a str,
    pub request: &'a str,
    pub title: String,
    pub side: bool,
}
impl Branch<'_> {
    pub fn fingerprint(&self, parent: &Parent) -> Result<String> {
        use crate::legacy_digest::{JsValue, json_stringify};
        if !self.side && parent.depth >= 2 {
            return Err(cli(Code::Invalid, "已达到分支层级上限"));
        }
        if let Ok((device, _, _)) = parse_key(self.parent)
            && device != parent.device
        {
            return Err(CoreError::Forbidden);
        }
        let shape = JsValue::Object(
            [
                ("key".into(), JsValue::String(parent.id.clone())),
                (
                    "delivery".into(),
                    JsValue::String(
                        if self.side {
                            "branch:side"
                        } else {
                            "branch:fork"
                        }
                        .into(),
                    ),
                ),
                ("text".into(), JsValue::String(self.title.clone())),
            ]
            .into(),
        );
        json_stringify(&shape).ok_or(CoreError::Internal)
    }
}
pub fn branch(v: &Value) -> Result<Branch<'_>> {
    let request = text(&v["requestId"], 128)?;
    let parent = if let Some(k) = v["parentKey"].as_str().filter(|s| parse_key(s).is_ok()) {
        k
    } else {
        text(
            ["id", "workbenchId", "parentId"]
                .iter()
                .map(|k| &v[*k])
                .find(|x| !x.is_null())
                .ok_or_else(invalid)?,
            128,
        )?
    };
    let title = v["title"]
        .as_str()
        .unwrap_or("")
        .trim()
        .encode_utf16()
        .take(200)
        .collect::<Vec<_>>();
    Ok(Branch {
        parent,
        request,
        title: String::from_utf16_lossy(&title),
        side: v["kind"] == "side",
    })
}
pub fn launch(e: &str, v: &Value) -> Result<Value> {
    let mut a = json!({});
    let bad = || cli(Code::Invalid, "模型或推理强度不可用");
    if !v["model"].is_null() && v["model"] != "" {
        if !token(v["model"].as_str().ok_or_else(bad)?, "@:/[]", 200) {
            return Err(bad());
        }
        a["model"] = v["model"].clone()
    }
    if !v["effort"].is_null() && v["effort"] != "" {
        match v["effort"].as_str() {
            Some("low" | "medium" | "high" | "xhigh" | "max") => {}
            Some("minimal") if matches!(e, "pi" | "codex" | "zcode") => {}
            Some("ultra") if matches!(e, "codex" | "zcode") => {}
            _ => return Err(bad()),
        }
        a["effort"] = v["effort"].clone()
    }
    if !v["permissions"].is_null() {
        let p = match v["permissions"].as_str() {
            Some("auto") if e == "claude" => "ask",
            Some(p @ ("ask" | "full")) => p,
            Some("readonly") if matches!(e, "codex" | "pi") => "readonly",
            Some("edits") if e != "codex" => "edits",
            Some("plan") if matches!(e, "claude" | "zcode") => "plan",
            _ => return Err(bad()),
        };
        a["permissions"] = json!(p);
    }
    Ok(a)
}

#[derive(Default)]
pub struct Handoff {
    pub target: String,
    pub start_id: Option<String>,
    pub start_in_flight: bool,
    pub unknown_finished: bool,
    pub started_key: Option<String>,
    pub started_busy: bool,
    pub started_syncing: bool,
    pub first_claimed_or_uncertain: bool,
    pub first_op_bound: bool,
    pub waiting_entry: Option<String>,
    pub first_entry: Option<String>,
}
/// D25 resolves a missing provisional segment to its source before returning
/// these facts, preserving the original turn/account for statistics.
pub struct Snapshot {
    pub key: String,
    pub version: i64,
    pub external: bool,
    pub busy: bool,
    pub active_team: bool,
    pub account: Option<String>,
    pub explicit: Option<String>,
    pub handoff: Option<Handoff>,
}
#[derive(PartialEq, Eq, Debug)]
pub enum Change {
    Noop,
    Bind,
    Cancel,
    Native,
    Handoff,
}
pub struct Switch {
    pub socket: Uuid,
    pub current: String,
    pub version: i64,
    pub target: Value,
    pub previous: Option<Value>,
    pub change: Change,
    pub force: bool,
    pub abandon: Option<String>,
    pub provisional: Option<String>,
    pub bound_entries: Vec<String>,
}
pub struct QueueEntry<'a> {
    pub id: &'a str,
    pub seq: i64,
    pub status: &'a str,
    pub delivery: &'a str,
    pub has_op: bool,
}
impl Switch {
    /// Apply only to entries from the locked workbench. Compact rows and
    /// unrelated uncertain deliveries must survive abandoning a start.
    pub fn fail_entry(&self, entry: &QueueEntry<'_>) -> bool {
        self.abandon.is_some()
            && entry.seq != 0
            && match entry.status {
                "pending" => true,
                "claimed" => !entry.has_op && matches!(entry.delivery, "send" | "queue"),
                "uncertain" => !entry.has_op && self.bound_entries.iter().any(|id| id == entry.id),
                _ => false,
            }
    }
    pub fn mode(&self) -> &'static str {
        self.change.mode()
    }
    pub fn needs_barrier(&self) -> bool {
        !matches!(self.change, Change::Noop | Change::Bind)
    }
}
pub fn plan(socket: Uuid, key: &str, v: &Value, s: Snapshot, accounts: &[Value]) -> Result<Switch> {
    let (dev, e, _) = parse_key(key)?;
    let validate = |k: &str| parse_key(k).is_ok_and(|(d, eng, _)| d == dev && eng == e);
    if !validate(&s.key)
        || s.handoff
            .as_ref()
            .and_then(|p| p.started_key.as_deref())
            .is_some_and(|k| !validate(k))
    {
        return Err(CoreError::Forbidden);
    }
    let target_id = accounts::id(&v["accountId"])?;
    let force = v["forceStop"] == true;
    let expected = text(&v["expectedStartOpId"], 128).ok();
    let mut scoped = accounts
        .iter()
        .filter(|x| x["deviceId"] == dev && x["engine"] == e);
    let target = scoped
        .clone()
        .find(|x| x["id"] == target_id)
        .ok_or_else(|| cli(Code::NotFound, "账号不存在"))?;
    if !(target["status"] == "ok" || target["api"].is_object() && target["status"] == "unknown") {
        return Err(cli(Code::Conflict, "目标账号尚未登录或不可用"));
    }
    if s.external {
        return Err(cli(
            Code::Conflict,
            "该会话正在外部终端运行，请先在外部结束",
        ));
    }
    let base = match s.account.as_deref() {
        Some(id) => scoped.find(|a| a["id"] == id),
        None => scoped.find(|a| a["builtIn"] == true),
    };
    let mut plan = Switch {
        socket,
        current: s.key,
        version: s.version,
        previous: base.cloned(),
        target: target.clone(),
        change: Change::Noop,
        force,
        abandon: None,
        provisional: None,
        bound_entries: Vec::new(),
    };
    let pending = s.handoff.as_ref();
    let unknown = pending
        .filter(|h| h.started_key.is_none() && h.unknown_finished)
        .and_then(|h| h.start_id.as_deref());
    if expected.is_some() && unknown.is_none() {
        return Err(cli(Code::Conflict, "启动状态已变化，请刷新后重试"));
    }
    if let Some(h) = pending {
        if h.target == target_id && unknown.is_none() {
            return Ok(plan);
        }
        if h.first_claimed_or_uncertain && (unknown.is_none() || h.first_op_bound) {
            return Err(cli(Code::Busy, "首条交接消息正在等待确认，请稍后再切换"));
        }
        if h.started_syncing {
            return Err(cli(Code::Busy, "新会话正在同步列表，请稍候"));
        }
        if h.started_busy && !force {
            return Err(cli(Code::Busy, "session_busy"));
        }
        if h.start_in_flight {
            return Err(cli(
                Code::Busy,
                "上次切换的新会话仍在启动中，请等待结果返回后再切换",
            ));
        }
        if let Some(id) = unknown {
            if !force || expected != Some(id) {
                return Err(cli(Code::Busy, format!("handoff_start_unknown:{id}")));
            }
            plan.abandon = Some(id.to_owned());
            plan.bound_entries = [h.waiting_entry.clone(), h.first_entry.clone()]
                .into_iter()
                .flatten()
                .collect();
        }
        plan.provisional = h.started_key.clone();
        if s.account.as_deref() == Some(target_id) || base == Some(target) {
            plan.change = Change::Cancel;
            return Ok(plan);
        }
    } else if s.explicit.as_deref() == Some(target_id) {
        return Ok(plan);
    } else if s.explicit.is_none() && base == Some(target) {
        plan.change = Change::Bind;
        return Ok(plan);
    }
    if s.busy && !force {
        return Err(cli(Code::Busy, "session_busy"));
    }
    let same = base.is_some_and(|a| {
        a["continuationKey"]
            .as_str()
            .is_some_and(|k| !k.is_empty() && target["continuationKey"] == k)
    });
    if !same && s.active_team {
        return Err(cli(
            Code::Conflict,
            "活跃协作中的会话暂不支持跨目录切换账号",
        ));
    }
    plan.change = if same {
        Change::Native
    } else {
        Change::Handoff
    };
    Ok(plan)
}
/// A terminal cannot consume the first queued handoff message. D25 reads
/// this view from the same workbench and start receipt as the queue pump.
pub struct Terminal {
    pub current: String,
    pub permissions: Option<String>,
    pub pending: Option<PendingLaunch>,
}
pub struct PendingLaunch {
    pub generation: String,
    pub version: i64,
    pub saved: Value,
    pub dirty: bool,
    pub state: StartState,
}
pub enum StartState {
    New,
    Starting,
    Unknown,
    Missing {
        key: String,
        syncing: bool,
        first_in_flight: bool,
    },
    Ready {
        key: String,
        stopped: bool,
        managed: bool,
        permissions: Option<String>,
    },
}
#[derive(PartialEq, Eq, Debug)]
pub enum LaunchAction {
    Start,
    CheckAndReplace(String),
    Reuse(String),
    Continue(String),
    Restart(String),
}
pub struct TerminalPlan {
    pub generation: String,
    pub version: i64,
    pub action: LaunchAction,
    pub launch: Value,
    pub edited: bool,
    pub socket: Uuid,
}
pub fn terminal_plan(
    key: &str,
    pending: PendingLaunch,
    opts: Value,
    link: &Link,
) -> Result<TerminalPlan> {
    link.ready()?;
    let (dev, engine, _) = parse_key(key)?;
    let verify = |other: &str| -> Result<()> {
        let (d, e, _) = parse_key(other)?;
        if dev != d || engine != e {
            return Err(CoreError::Forbidden);
        }
        Ok(())
    };
    let mut launch = fields(&pending.saved, &["permissions", "model", "effort"]);
    let mut edited = false;
    for k in ["permissions", "model", "effort"] {
        if opts.get(k).is_some() && opts[k] != launch[k] {
            edited = true;
            launch[k] = opts[k].clone()
        }
    }
    let dirty = edited || pending.dirty;
    if !link.has("launchOptions") && (opts.get("model").is_some() || opts.get("effort").is_some()) {
        return Err(cli(Code::Invalid, "电脑端版本过旧，升级后可用"));
    }
    if !dirty && !link.has("launchOptions") {
        launch = fields(&launch, &["permissions"])
    }
    let action = match pending.state {
        StartState::Starting => return Err(cli(Code::Busy, "新会话正在启动中，请稍候")),
        StartState::Unknown => {
            return Err(cli(
                Code::Busy,
                "上次启动结果尚未确认，请稍后重试或重新切换账号",
            ));
        }
        StartState::Missing {
            key,
            syncing,
            first_in_flight,
        } => {
            verify(&key)?;
            if syncing {
                return Err(cli(Code::Busy, "新会话正在同步列表，请稍候"));
            }
            if first_in_flight {
                return Err(cli(Code::Busy, "首条交接消息正在等待确认，请稍后再试"));
            }
            LaunchAction::CheckAndReplace(key)
        }
        StartState::Ready {
            key,
            stopped,
            managed,
            permissions,
        } => {
            verify(&key)?;
            let mismatch = launch["permissions"]
                .as_str()
                .is_some_and(|p| Some(p) != permissions.as_deref());
            if stopped {
                LaunchAction::Continue(key)
            } else if !dirty && !mismatch {
                LaunchAction::Reuse(key)
            } else if managed {
                LaunchAction::Continue(key)
            } else {
                LaunchAction::Restart(key)
            }
        }
        StartState::New => LaunchAction::Start,
    };
    if launch["permissions"].is_null() {
        launch["permissions"] = json!("full")
    }
    if !matches!(action, LaunchAction::Reuse(_))
        && (!link.has("permissions")
            || !matches!(launch["permissions"].as_str(), Some("full" | "ask"))
                && !link.has("permissionModes"))
    {
        return Err(cli(Code::Invalid, "目标设备不支持所选权限模式"));
    }
    Ok(TerminalPlan {
        generation: pending.generation,
        version: pending.version,
        action,
        launch,
        edited,
        socket: link.socket,
    })
}
/// During apply D25 must compare version, set a switching barrier without
/// overriding existing pauses, capture context BEFORE stopping a live process,
/// and record the old segment plus a native or pending event at the last turn.
/// Abandon only the confirmed unknown start and its unsent messages. Release
/// only our own barrier. No network I/O while holding a PostgreSQL transaction.
pub trait Sessions<R, W>: Send + Sync {
    fn referenced<'a>(&'a self, tx: &'a mut W, device: &'a str, id: &'a str) -> Pending<'a, bool>;
    fn cwd<'a>(&'a self, tx: &'a mut R, key: &'a str) -> Pending<'a, Option<String>>;
    fn parent<'a>(&'a self, tx: &'a mut W, key: &'a str) -> Pending<'a, Parent>;
    /// Insert child and send receipt atomically or return the child for a
    /// matching legacy fingerprint. A different shape is a conflict.
    fn branch<'a>(
        &'a self,
        tx: &'a mut W,
        parent: Parent,
        request: Branch<'a>,
        fingerprint: String,
    ) -> Pending<'a, Value>;
    /// D25 owns the workbench lock. Read the session, queue, account rows and
    /// socket there, call request.plan, and atomically persist the transition
    /// and cli.switch_account audit. Keep the barrier through device work.
    fn apply<'a>(
        &'a self,
        ctx: &'a WorkspaceContext,
        request: SwitchRequest<'a>,
        call: &'a Call,
    ) -> Pending<'a, Switched>;
    /// Resolve the current key and pending launch under the same workbench
    /// lock as the queue pump. Bind the start id before any device operation.
    fn materialize<'a>(
        &'a self,
        ctx: &'a WorkspaceContext,
        request: TerminalRequest<'a>,
        call: &'a Call,
    ) -> Pending<'a, Value>;
}

pub struct SwitchRequest<'a> {
    pub key: &'a str,
    pub actor: &'a str,
    pub socket: Uuid,
    pub args: &'a Value,
}
impl SwitchRequest<'_> {
    pub fn plan(&self, link: &Link, state: Snapshot, accounts: &[Value]) -> Result<Switch> {
        if self.socket != link.socket {
            return Err(cli(Code::DeviceOffline, ""));
        }
        link.ready()?;
        if !link.has("accounts") {
            return Err(cli(Code::Invalid, "电脑端版本过旧，升级后可用"));
        }
        plan(self.socket, self.key, self.args, state, accounts)
    }
}
pub struct Switched {
    pub change: Change,
    pub session: Value,
}
impl Switched {
    pub fn response(self) -> Value {
        json!({"mode":self.change.mode(),"session":self.session})
    }
}

pub struct TerminalRequest<'a> {
    pub key: &'a str,
    pub actor: &'a str,
    pub socket: Option<Uuid>,
    pub options: Value,
}
pub enum Materialization {
    Current(Value),
    Launch(TerminalPlan),
}
impl TerminalRequest<'_> {
    pub fn plan(&self, view: Option<Terminal>, current: Option<&Link>) -> Result<Materialization> {
        let Some(view) = view else {
            return Ok(Materialization::Current(json!({"key":self.key})));
        };
        let (dev, e, _) = parse_key(self.key)?;
        if matches!(e, "pi" | "agy" | "zcode") {
            return Err(cli(Code::Conflict, "该引擎不支持远程终端"));
        }
        let (device, engine, _) = parse_key(&view.current)?;
        if dev != device || e != engine {
            return Err(CoreError::Forbidden);
        }
        let Some(pending) = view.pending else {
            let mut response = json!({"key":view.current});
            if let Some(p) = view.permissions {
                response["permissions"] = json!(p)
            }
            return Ok(Materialization::Current(response));
        };
        let link = current
            .filter(|l| Some(l.socket) == self.socket)
            .ok_or_else(|| cli(Code::DeviceOffline, ""))?;
        terminal_plan(self.key, pending, self.options.clone(), link).map(Materialization::Launch)
    }
}

impl Change {
    pub fn mode(&self) -> &'static str {
        match self {
            Self::Noop | Self::Cancel => "noop",
            Self::Bind | Self::Native => "native",
            Self::Handoff => "handoff",
        }
    }
}
