//! Decisions shared by DCP, HTTP and recovery.
use regex::Regex;
use serde_json::{Value, json};
use std::sync::LazyLock;
pub const ENGINES: [&str; 4] = ["claude", "codex", "agy", "pi"];
pub mod action;
pub mod reuse;
pub mod shots;
pub mod stop;
pub mod summary;
pub const TOPIC: &str = "cli.team";
pub const DEFAULT_MAIL_PER_HOUR: i64 = 1_000;
pub fn settings() -> Value {
    json!({"dispatchMode":"prompt","maxWorkers":5,"allowNexInAsk":true,"networkProxy":"system","enabledEngines":ENGINES,"installedEngines":ENGINES,
 "defaultPermissions":{"claude":"default","codex":"default","agy":"default","pi":"full"},"script":"","limits":{"mailPerHour":DEFAULT_MAIL_PER_HOUR,"idlePauseHours":24,"circuitBreakerFailures":3}})
}
pub fn clean_name(raw: &str) -> String {
    static INTERNAL: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"(?i)</?nexbot-memory-context\b|<!--\s*nexagent-team:|^\s*\[NexAgent(?: team)?\]",
        )
        .expect("literal")
    });
    if INTERNAL.is_match(raw) {
        return String::new();
    }
    raw.split(|ch: char| ch.is_whitespace() || ch.is_control())
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}
pub fn run_name<'a>(names: impl IntoIterator<Item = &'a str>) -> String {
    let name = names
        .into_iter()
        .map(clean_name)
        .find(|n| !n.is_empty())
        .unwrap_or_else(|| "协作".into());
    if name.chars().count() > 32 {
        format!("{}…", name.chars().take(31).collect::<String>().trim_end())
    } else {
        name
    }
}
pub fn limit_error(limit: i64, occupied: i64, review: bool) -> Option<String> {
    let max = limit.clamp(1, 20);
    let left = (max - occupied).max(0);
    if left >= if review { 2 } else { 1 } {
        return None;
    }
    Some(if review {
        format!("自动审查需要两个工人名额（实现者和审查者各一个），当前剩余 {left} 个")
    } else {
        format!("已达到单次协作工人上限（{max} 个）")
    })
}
pub fn acceptance(worker: &str, task: &str, gate: Option<&str>) -> String {
    if let Some(phase) = gate {
        return phase.into();
    }
    match (worker, task) {
        ("failed", _) => "failed",
        (_, "succeeded") => "accepted",
        ("stopped", _) | (_, "cancelled") => "cancelled",
        (_, "failed" | "blocked") => "failed",
        (_, "running") => "implementing",
        _ => "waiting",
    }
    .into()
}
pub fn valid_effort(engine: &str, effort: &str) -> bool {
    matches!(engine, "claude" | "codex" | "agy" | "pi" | "zcode")
        && matches!(effort, "low" | "medium" | "high" | "xhigh" | "max")
        || effort == "minimal" && matches!(engine, "codex" | "pi" | "zcode")
        || effort == "ultra" && matches!(engine, "codex" | "zcode")
}
pub fn valid_model(model: &str) -> bool {
    model.len() <= 200
        && model
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
        && model
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._@:/-[]".contains(&b))
}
/// `task` and `inbox` consume messages. Board access is serialized with
/// assignment changes, but only the board keeps its (ephemeral) replay data.
pub fn read_only(cmd: &str) -> bool {
    !mutating(cmd) && !matches!(cmd, "task" | "inbox" | "board")
}
/// Commands with a durable team call receipt.
pub fn mutating(command: &str) -> bool {
    matches!(
        command,
        "start"
            | "send"
            | "reply"
            | "approve"
            | "stop"
            | "park"
            | "pool"
            | "decide"
            | "done"
            | "ask"
            | "report"
            | "escalate"
            | "note"
            | "handoff"
            | "wake"
            | "pull-ack"
    )
}
pub fn deny(command: &str, worker: bool, native: bool) -> Option<String> {
    if matches!(command, "pull" | "pull-ack") && (!native || worker) {
        return Some("内部命令仅限原生主会话使用".into());
    }
    Some(
        match (worker, command) {
            (true, "start") => "工人不能派活，复杂的部分可以用你自己的子代理",
            (true, "status") => "工人请使用 `nex task` 查看当前任务，不能查看其他工人状态",
            (true, "send") => {
                "工人不能向其他工人发消息；需要主控处理请使用 `nex ask` 或 `nex escalate`"
            }
            (true, "decide") => "仅主会话可以裁决审查",
            (true, "done") => "工人不能结束协作；完成任务后请运行 `nex report`",
            (true, "reply" | "approve" | "read" | "stop" | "park" | "pool" | "wake" | "handoff") => {
                return Some(format!("仅主会话可以使用 `nex {command}`"));
            }
            (false, "task") => "当前会话不是协作工人，主会话请使用 `nex status` 或 `nex inbox`",
            (false, "ask" | "report" | "escalate" | "note") => {
                return Some(format!("仅协作工人可以使用 `nex {command}`"));
            }
            _ => return None,
        }
        .into(),
    )
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn names() {
        assert_eq!(
            run_name([" <nexbot-memory-context>abc", "  修复\t 前端  "]),
            "修复 前端"
        );
        assert_eq!(
            run_name(["[NexAgent team] secret", "<!-- nexagent-team:"]),
            "协作"
        );
        assert_eq!(
            run_name([&*"工".repeat(33)]),
            format!("{}…", "工".repeat(31))
        );
    }
    #[test]
    fn seats_and_dependency() {
        assert!(limit_error(25, 20, false).is_some());
        assert!(limit_error(5, 4, true).is_some());
        assert!(limit_error(5, 3, true).is_none());
        assert_eq!(acceptance("stopped", "succeeded", None), "accepted");
        assert_eq!(
            acceptance("active", "succeeded", Some("reviewing")),
            "reviewing"
        );
    }
    #[test]
    fn caller_roles() {
        for cmd in ["pool", "park"] {
            assert!(mutating(cmd));
            assert!(!read_only(cmd));
            for native in [false, true] {
                assert!(deny(cmd, true, native).is_some());
                assert!(deny(cmd, false, native).is_none());
            }
        }
        assert!(!read_only("board"));
        assert!(!mutating("board"));
        assert!(deny("board", true, false).is_none());
        assert!(deny("board", false, true).is_none());
        assert!(deny("start", true, false).is_some());
        assert!(deny("report", false, false).is_some());
        assert!(deny("pull", false, false).is_some());
        assert!(deny("pull", false, true).is_none());
        assert!(valid_effort("pi", "minimal"));
        assert!(valid_effort("zcode", "minimal"));
        assert!(valid_effort("zcode", "ultra"));
        assert!(!valid_effort("pi", "ultra"));
        assert!(!valid_effort("claude", "minimal"));
        assert!(mutating("handoff"));
        assert_eq!(deny("handoff", true, false), Some("仅主会话可以使用 `nex handoff`".into()));
    }
}

/// The D25 adapter resolves the caller against a single authenticated link
/// generation. Devices and accounts must be limited to this workspace.
#[derive(Clone, Default)]
pub struct Snapshot {
    /// A socket generation is supplied by D25, never by the caller.
    pub generation: Option<uuid::Uuid>,
    pub probes: std::collections::HashMap<String, Value>,
    pub device: String,
    pub key: String,
    pub cwd: String,
    pub current_link: bool,
    pub active: bool,
    pub synced: bool,
    pub managed: bool,
    pub detached_worker: bool,
    pub automation_paused: bool,
    pub devices: Vec<Value>,
    pub sessions: std::collections::HashMap<String, Value>,
}
pub type Reply<'a> = std::pin::Pin<Box<dyn Future<Output = crate::Result<Value>> + Send + 'a>>;
/// D25 owns session operations, the workbench queue, and request lookup.
/// Reconcile is read-only. An unknown result must never issue another command.
pub trait Sessions: Send + Sync {
    /// Enqueue local replacement snapshots without blocking or calling a network
    /// resource. Device recipients receive only the matching cli.team.config.
    fn publish(&self, ctx: &crate::access::WorkspaceContext, frames: &Value) -> crate::Result<()>;
    /// Read a fresh Git snapshot on the linked session. Never writes a branch.
    fn git<'a>(&'a self, ctx: &'a crate::access::WorkspaceContext, request: &'a Value)
    -> Reply<'a>;
    fn snapshot(&self, ctx: &crate::access::WorkspaceContext) -> crate::Result<Snapshot>;
    /// For normal mail, Busy, Paused and DeviceOffline mean the operation
    /// never entered the queue. After enqueue, return its receipt or
    /// UnknownEffect even when publishing the new queue snapshot fails.
    fn perform<'a>(
        &'a self,
        ctx: &'a crate::access::WorkspaceContext,
        fence: &'a crate::access::WriteFence,
        operation: &'a Value,
    ) -> Reply<'a>;
    /// Inline team calls must use the original DCP socket even if the
    /// directory changes while the operation waits for the database.
    fn perform_device<'a>(
        &'a self,
        ctx: &'a crate::access::WorkspaceContext,
        fence: &'a crate::access::WriteFence,
        socket: uuid::Uuid,
        operation: &'a Value,
    ) -> Reply<'a>;
    fn reconcile<'a>(
        &'a self,
        ctx: &'a crate::access::WorkspaceContext,
        operation: &'a Value,
    ) -> Reply<'a>;
}
/// D02/D21 resolve the signed session against live delegation state before
/// any D23 HTTP read or mutation. A missing decision must fail closed.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Login {
    Owner,
    Finance { connected: bool },
    Other,
}
pub trait LoginSource: Send + Sync {
    fn classify(&self, ctx: &crate::access::WorkspaceContext) -> crate::Result<Login>;
}
pub fn authorize(login: Login, path: &str) -> crate::Result<()> {
    let message = match login {
        Login::Owner => return Ok(()),
        Login::Finance { connected: false } => "此账号尚未连接金融助手",
        Login::Finance { connected: true } => "此委托只可访问本人的金融助手",
        Login::Other if path == "/api/bots/collaborations/decide" => "只有工作区主人能答复",
        Login::Other if path.starts_with("/api/bots/") => "此账号没有管理 Agent 关联的权限",
        Login::Other => "此账号没有使用 Agent 会话的权限",
    };
    Err(crate::CoreError::Legacy {
        status: 403,
        message: message.into(),
        code: None,
    })
}
#[cfg(test)]
mod login_tests {
    use super::*;
    #[test]
    fn delegation_excludes_the_team_surfaces() {
        for path in [
            "/api/bots/collaborations/decide",
            "/api/cli-agents/board",
            "/api/bots/dispatches/cancel",
        ] {
            assert!(authorize(Login::Owner, path).is_ok());
            for login in [
                Login::Finance { connected: true },
                Login::Finance { connected: false },
                Login::Other,
            ] {
                assert_eq!(authorize(login, path).unwrap_err().public().status, 403)
            }
        }
    }
}
/// Constructed by the D08 tool runner after verifying the caller's binding.
#[derive(Clone, Copy)]
pub struct BotScope<'a> {
    pub bot: &'a str,
    pub session: &'a str,
    pub conversation: &'a str,
    pub request: &'a str,
    pub turn: i64,
    pub base_turn: Option<i64>,
    pub base_ended_at: Option<i64>,
    pub git_base: Option<&'a str>,
}
/// D07/D08/D12/D13 validate the destination and append one input in the
/// supplied transaction. No external calls inside a transaction.
pub type InputRef<'a> = std::pin::Pin<Box<dyn Future<Output = crate::Result<String>> + Send + 'a>>;
pub trait BotInputs<T>: Send + Sync {
    fn groups(&self) -> &(dyn crate::domains::groups::Runtime<T> + 'static);
    fn approval<'a>(&'a self, tx: &'a mut T, request: &'a Value) -> InputRef<'a>;
    fn notice<'a>(&'a self, tx: &'a mut T, request: &'a Value) -> InputRef<'a>;
    fn group_card<'a>(&'a self, tx: &'a mut T, request: &'a Value) -> InputRef<'a>;
    fn save_shot<'a>(
        &'a self,
        tx: &'a mut T,
        session: &'a str,
        img: &'a shots::Image,
    ) -> InputRef<'a>;
    fn answer<'a>(&'a self, tx: &'a mut T, request: &'a Value) -> InputRef<'a>;
    fn result<'a>(&'a self, tx: &'a mut T, dispatch: &'a Value) -> InputRef<'a>;
}
