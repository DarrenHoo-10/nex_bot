//! Legacy nex find uses memory.recall or memory.show on the device.
use super::*;
use crate::{
    access::{RequestHash, WorkspaceContext},
    legacy_digest::{canonical, hash},
    ports::Call,
};
use std::sync::Arc;
use uuid::Uuid;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Family {
    Secret,
    Todo,
    Memory,
    Kb,
}
impl Family {
    pub fn parse(t: &str) -> Option<Self> {
        Some(match t {
            "cli.secret.call" => Self::Secret,
            "cli.todo.call" => Self::Todo,
            "cli.memory.call" => Self::Memory,
            "cli.kb.call" => Self::Kb,
            _ => return None,
        })
    }
    pub fn name(self) -> &'static str {
        match self {
            Self::Secret => "密钥",
            Self::Todo => "待办",
            Self::Memory => "记忆",
            Self::Kb => "知识库",
        }
    }
    fn result(self) -> &'static str {
        match self {
            Self::Secret => "cli.secret.result",
            Self::Todo => "cli.todo.result",
            Self::Memory => "cli.memory.result",
            Self::Kb => "cli.kb.result",
        }
    }
    pub fn accepts(self, name: &str) -> bool {
        Command::parse(self, name).is_some()
    }
}

// Only the device parses shell aliases. D16/D10/D27/D26 see exactly one
// typed operation per wire name, including the non-public ack and material.
macro_rules! commands {
    ($($family:ident { $($action:ident => $wire:literal),+ $(,)? }),+ $(,)?) => {
        #[derive(Debug,Clone,Copy,PartialEq,Eq)]
        pub enum Command { $( $family($family), )+ }
        $(
            #[derive(Debug,Clone,Copy,PartialEq,Eq)]
            pub enum $family { $( $action, )+ }
        )+
        impl Command {
            pub fn parse(family:Family,name:&str)->Option<Self>{
                match (family,name) {
                    // Legacy forwarding accepted get even though current clients normalize to show.
                    (Family::Todo,"get")=>Some(Self::Todo(Todo::Show)),
                    $($( (Family::$family,$wire)=>Some(Self::$family($family::$action)), )+)+
                    _=>None,
                }
            }
            pub fn wire_name(self)->&'static str{
                match self {
                    $($( Self::$family($family::$action)=>$wire, )+)+
                }
            }
            pub fn family(self)->Family{
                match self { $( Self::$family(_)=>Family::$family, )+ }
            }
        }
    };
}

commands! {
    Secret {
        List=>"list", Show=>"show", Request=>"request", Ack=>"ack",
        Reveal=>"reveal", Material=>"material", Put=>"put", Rename=>"rename", Delete=>"delete"
    },
    Todo {
        List=>"list", Show=>"show", Create=>"create", Update=>"update",
        Done=>"done", Delete=>"delete", LinuxCommand=>"linux.command"
    },
    Memory {
        Recall=>"recall", List=>"list", Show=>"show", Create=>"create", Update=>"update",
        Delete=>"delete", Forget=>"forget", Embed=>"embed", Status=>"status"
    },
    Kb {
        List=>"list", Toc=>"toc", Read=>"read", Search=>"search", CreateBook=>"create-book",
        Create=>"create", Update=>"update", Links=>"links", Delete=>"delete"
    }
}

fn plain(v: &Value, depth: u8) -> bool {
    match v {
        Value::Object(a) => {
            depth < 10
                && a.len() <= 100
                && !a.contains_key("__proto__")
                && a.values().all(|x| plain(x, depth + 1))
        }
        Value::Array(a) => depth < 10 && a.len() <= 1000 && a.iter().all(|x| plain(x, depth + 1)),
        _ => true,
    }
}

pub const RECEIPT_SOURCE: &str = "cli.environment";

impl Command {
    pub fn one_shot(self) -> bool {
        matches!(
            self,
            Self::Secret(Secret::Material) | Self::Todo(Todo::LinuxCommand)
        )
    }

    pub fn deletes_target(self) -> bool {
        matches!(
            self,
            Self::Secret(Secret::Delete)
                | Self::Todo(Todo::Delete)
                | Self::Memory(Memory::Delete | Memory::Forget)
                | Self::Kb(Kb::Delete)
        )
    }

    pub fn read_only(self) -> bool {
        matches!(
            self,
            Self::Secret(Secret::List | Secret::Show)
                | Self::Todo(Todo::List | Todo::Show)
                | Self::Memory(Memory::List | Memory::Show | Memory::Recall | Memory::Status)
                | Self::Kb(Kb::List | Kb::Toc | Kb::Read | Kb::Search | Kb::Links)
        )
    }
}

#[derive(Debug, Eq, PartialEq)]
pub enum ApprovalError {
    Preview(CoreError),
    Card(CoreError),
    Denied,
    Timeout,
    Cancelled,
    Version,
    Invalid(&'static str),
}
impl ApprovalError {
    pub fn message(&self) -> String {
        match self {
            Self::Preview(err) => {
                let text = err.public().message;
                if !text.is_empty() {
                    return text;
                }
                match err {
                    CoreError::Forbidden => "没有权限执行该命令",
                    CoreError::Conflict => "目标版本已变化，请刷新后重试",
                    CoreError::Busy => "服务繁忙，请稍后重试",
                    CoreError::Timeout => "命令预检超时，请重试",
                    _ => "命令预检失败，请稍后重试",
                }
            }
            Self::Card(_) => "无法发起确认卡片，请确认当前会话在线",
            Self::Denied => "用户拒绝，未执行操作",
            Self::Timeout => "审批超时，未执行操作",
            Self::Cancelled => "审批已取消，未执行操作",
            Self::Version => "目标版本已变化，请刷新后重试",
            Self::Invalid(message) => message,
        }
        .into()
    }
}

fn safe_int(n: f64) -> Option<i64> {
    (n.is_finite() && n.fract() == 0.0 && n.abs() <= 9007199254740991.0).then_some(n as i64)
}
fn js_integer(raw: &str) -> Option<i64> {
    let s = raw.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}');
    if s.is_empty() {
        return Some(0);
    }
    for (prefix, base) in [("0x", 16), ("0o", 8), ("0b", 2)] {
        if s.get(..2).is_some_and(|p| p.eq_ignore_ascii_case(prefix)) {
            let digits = &s[2..];
            if digits.starts_with(['+', '-']) {
                return None;
            }
            let n = i64::from_str_radix(digits, base).ok()?;
            return (n <= 9007199254740991).then_some(n);
        }
    }
    safe_int(s.parse().ok()?)
}
fn version(family: Family, args: &Value) -> std::result::Result<Option<i64>, ApprovalError> {
    let supplied = args.get("expectedVersion");
    if family == Family::Secret {
        return supplied
            .or_else(|| args.get("version"))
            .map(|v| {
                v.as_f64()
                    .and_then(safe_int)
                    .filter(|n| *n >= 1)
                    .ok_or(ApprovalError::Invalid("密钥版本号无效"))
            })
            .transpose();
    }
    let Some(value) = supplied
        .filter(|v| !v.is_null())
        .or_else(|| args.get("version"))
    else {
        return Ok(None);
    };
    if value.is_null() || value == "" {
        return Ok(None);
    }
    value
        .as_f64()
        .and_then(safe_int)
        .or_else(|| js_integer(value.as_str()?))
        .map(Some)
        .ok_or(ApprovalError::Invalid("参数 version 必须为整数"))
}

pub const SESSION_ENDED: CoreError = CoreError::Legacy {
    status: 409,
    message: std::borrow::Cow::Borrowed("会话已结束，没有执行"),
    code: None,
};

/// Bound by the authenticated router, never deserialized from a device frame.
pub type WriteCheck = Arc<dyn Fn() -> Result<()> + Send + Sync>;

pub struct Request<'a> {
    pub id: &'a str,
    pub request: &'a str,
    pub command: Command,
    pub key: String,
    pub args: &'a Value,
    approved: Option<Preview>,
    check: Option<WriteCheck>,
}
impl<'a> Request<'a> {
    pub fn parse(dev: &str, v: &'a Value) -> Result<Self> {
        let family = Family::parse(text(&v["type"], 64)?).ok_or_else(invalid)?;
        let id = text(&v["callId"], 64)?;
        let request = v["requestId"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty() && s.encode_utf16().count() <= 128 && !s.contains('\0'))
            .unwrap_or(id);
        let key = format!("{dev}:{}", text(&v["ref"], 208)?);
        parse_key(&key)?;
        let command = Command::parse(family, text(&v["command"], 64)?).ok_or_else(invalid)?;
        let args = &v["args"];
        check(args.is_object() && plain(args, 0))?;
        Ok(Self {
            id,
            request,
            command,
            key,
            args,
            approved: None,
            check: None,
        })
    }
    pub fn bind_write_check(&mut self, check: WriteCheck) {
        self.check = Some(check);
    }
    pub fn write_check(&self) -> Option<&WriteCheck> {
        self.check.as_ref()
    }
    pub fn allowed(&self) -> bool {
        // Never allow a CLI argument to replace the authenticated principal or link.
        if [
            "wid",
            "ownerUserId",
            "workspaceId",
            "deviceId",
            "sessionKey",
            "sessionId",
            "botId",
            "approved",
            "publicGroup",
            "actor",
            "requester",
        ]
        .iter()
        .any(|k| self.args.get(k).is_some())
        {
            return false;
        }
        if let Command::Memory(command) = self.command {
            let p = self.args["project"]
                .as_str()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            let scope = self.args["scope"].as_str().unwrap_or("").trim();
            if scope == "bot"
                || command == Memory::Create
                    && (p == "all"
                        || self.args["all"] == true
                        || scope == "project" && matches!(p.as_str(), "global" | "workspace")
                        || scope == "workspace"
                            && !matches!(p.as_str(), "" | "workspace" | "global" | "auto"))
            {
                return false;
            }
        }
        !(matches!(self.command, Command::Kb(Kb::Create | Kb::CreateBook))
            && self.args["scope"].as_str().map(str::trim) == Some("bot"))
    }
    /// Common actor recorded by Vault, Memory and Knowledge Base providers.
    pub fn actor(&self) -> String {
        format!("cli-session:{}", self.key)
    }

    /// The card must describe the effective target. Neither the version nor
    /// a purported approval is trusted when supplied by the device.
    pub fn confirmation_tool(&self) -> Option<&'static str> {
        match self.command {
            Command::Secret(Secret::Put)
                if !["itemId", "update"].iter().any(|key| {
                    self.args[*key]
                        .as_str()
                        .is_some_and(|s| !s.trim().is_empty())
                }) =>
            {
                None
            }
            Command::Secret(Secret::Put | Secret::Delete) => Some("nexbot:secret:confirm"),
            Command::Todo(Todo::Delete) => Some("nexbot:todo:confirm"),
            Command::Memory(Memory::Delete | Memory::Forget) => Some("nexbot:memory:confirm"),
            Command::Kb(Kb::Delete) => Some("nexbot:kb:confirm"),
            _ => None,
        }
    }
    pub fn approved(&self) -> Option<(&str, i64)> {
        self.approved.as_ref().map(|p| (p.id.as_str(), p.version))
    }
    pub fn approved_snapshot(&self) -> Option<&str> {
        self.approved.as_ref()?.snapshot.as_deref()
    }
    pub async fn confirm(
        &mut self,
        ctx: &WorkspaceContext,
        live: &Live,
        receipt: &str,
        commands: &dyn Commands,
        sessions: &dyn LiveSessions,
        call: &Call,
    ) -> std::result::Result<(), ApprovalError> {
        let Some(tool) = self.confirmation_tool() else {
            return Ok(());
        };
        let check = || {
            if call.cancel.is_cancelled() {
                Err(ApprovalError::Cancelled)
            } else if tokio::time::Instant::now() >= call.deadline {
                Err(ApprovalError::Timeout)
            } else {
                Ok(())
            }
        };
        check()?;
        let preview = commands
            .preview(ctx, live, self, call)
            .await
            .map_err(ApprovalError::Preview)?;
        check()?;
        if preview.id.trim().is_empty() || !(0..=9007199254740991).contains(&preview.version) {
            return Err(ApprovalError::Invalid("审批目标或版本无效"));
        }
        if version(self.command.family(), self.args)?.is_some_and(|n| n != preview.version) {
            return Err(ApprovalError::Version);
        }
        let card = Confirmation {
            tool,
            receipt,
            digest: self.receipt().1,
            command: self.command,
            preview: &preview,
        };
        let child = Call {
            deadline: call
                .deadline
                .min(tokio::time::Instant::now() + std::time::Duration::from_secs(540)),
            cancel: call.cancel.child_token(),
        };
        // D25 owns the timeout and closes the durable card before returning.
        // Dropping its future here would strand a pending approval.
        let decision = sessions.confirm(ctx, live, card, &child).await;
        if matches!(decision, Ok(false)) {
            return Err(ApprovalError::Denied);
        }
        if child.cancel.is_cancelled() {
            return Err(ApprovalError::Cancelled);
        }
        if tokio::time::Instant::now() >= child.deadline {
            return Err(ApprovalError::Timeout);
        }
        decision.map_err(|e| match e {
            CoreError::Timeout => ApprovalError::Timeout,
            CoreError::Busy => ApprovalError::Cancelled,
            other => ApprovalError::Card(other),
        })?;
        self.approved = Some(preview);
        Ok(())
    }

    /// Only D25/D13 can establish a private session or resolve its current
    /// project. An auto-scoped write must never fall back to workspace scope.
    pub fn scope_error(&self, live: &Live) -> Option<&'static str> {
        if matches!(self.command, Command::Memory(_) | Command::Kb(_))
            && matches!(live.group, GroupScope::External | GroupScope::Deleted)
        {
            return Some("含外部 Bot 的群协作不能访问私人记忆和知识库");
        }
        if self.command == Command::Memory(Memory::Create) {
            let requested = self.args["project"].as_str().unwrap_or("").trim();
            if (requested.is_empty() || requested.eq_ignore_ascii_case("auto"))
                && self.args["scope"].as_str().map(str::trim) != Some("workspace")
                && live.project.as_deref().is_none_or(|k| k.trim().is_empty())
            {
                return Some(
                    "无法从当前会话目录识别项目标识，请显式指定 --project <项目名> 或 --scope workspace",
                );
            }
        }
        None
    }

    pub fn receipt(&self) -> (String, RequestHash) {
        let key = hash(
            &json!([
                self.command.family().result(),
                self.key,
                self.command.wire_name(),
                self.request
            ])
            .to_string(),
        );
        (key, RequestHash::of(canonical(self.args).as_bytes()))
    }
    fn error_text(s: &str) -> String {
        let mut units = 0;
        s.chars()
            .take_while(|c| {
                units += c.len_utf16();
                units <= 1000
            })
            .collect()
    }
    pub fn fail(&self, error: impl Into<String>) -> Value {
        json!({"type":self.command.family().result(),"callId":self.id,"ok":false,"error":Self::error_text(&error.into())})
    }
    pub fn unavailable(&self) -> Value {
        let mut reply = self.fail("电脑刚连上 NexBot，会话列表还没同步，请稍后重试");
        reply["data"] = json!({"retryable":true});
        reply
    }
    pub fn response(&self, r: &Reply) -> Result<Value> {
        let mut out =
            json!({"type":self.command.family().result(),"callId":self.id,"ok":r.error.is_none()});
        if let Some(error) = &r.error {
            out["error"] = json!(Self::error_text(error))
        }
        if let Some(t) = &r.text {
            check(!t.contains('\0') && t.encode_utf16().count() <= 256 * 1024)?;
            out["text"] = json!(t)
        }
        if let Some(d) = &r.data {
            check(d.is_object() && plain(d, 0))?;
            out["data"] = d.clone()
        }
        Ok(out)
    }
}
/// Missing membership data must fail lookup. A deleted group's CLI label
/// remains private even after D13 has removed all membership rows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GroupScope {
    Personal,
    Internal,
    External,
    Deleted,
}

pub struct Live {
    pub group: GroupScope,
    pub key: String,
    pub socket: Uuid,
    pub generation: Uuid,
    pub stopped: bool,
    pub live_in: String,
    pub via: String,
    pub started_or_continued: bool,
    pub project: Option<String>,
}
impl Live {
    pub fn still_authorized(&self, original: &Live, req: &Request<'_>) -> bool {
        self.allows(&req.key, original.socket)
            && self.generation == original.generation
            && req.scope_error(self).is_none()
            && (!matches!(req.command, Command::Memory(_) | Command::Kb(_))
                || (self.group == original.group && self.project == original.project))
    }
    pub fn allows(&self, key: &str, socket: Uuid) -> bool {
        let Ok((_, e, _)) = parse_key(key) else {
            return false;
        };
        self.socket == socket
            && self.key == key
            && !self.stopped
            && self.started_or_continued
            && (self.live_in == "nexbot"
                || self.live_in == "background"
                    && matches!((e, self.via.as_str()), ("pi", "rpc") | ("agy", "acp")))
    }
}
pub struct Reply {
    pub text: Option<String>,
    pub data: Option<Value>,
    pub error: Option<String>,
    pub undelivered: Option<Box<dyn FnOnce() + Send + Sync>>,
}
/// Resource owners resolve the requested id or slug and construct only
/// the public preview. Secret values must not enter the permission card.
pub struct Preview {
    /// Opaque resource-kind and page-set identity, never shown on a card.
    pub snapshot: Option<String>,
    pub id: String,
    pub version: i64,
    pub summary: String,
    pub detail: String,
}
pub struct Confirmation<'a> {
    pub tool: &'static str,
    pub command: Command,
    pub receipt: &'a str,
    pub digest: RequestHash,
    pub preview: &'a Preview,
}
/// D25 confirms the current generation and a successful managed start/continue.
/// Resolve group via D13's durable session binding and active external members,
/// project via device-specific cwd/repo_root. Re-read on every lookup.
pub trait LiveSessions: Send + Sync {
    /// Local liveness only. This runs while holding the workflow lock and
    /// immediately before commit. Never wait on I/O. Fail closed if unavailable.
    fn is_current(&self, _key: &str, _socket: Uuid, _generation: Uuid) -> bool {
        false
    }

    /// D25 issues a ten-minute core permission card bound to the original
    /// workspace, socket, session generation, command, receipt, id and version.
    /// Close the card before returning on deadline, disconnection or cancellation.
    /// Persist an explicit refusal via cli_record_denial(card.receipt, card.digest)
    /// in the card decision transaction. Only human denial returns Ok(false).
    /// Busy indicates cancellation,
    /// Timeout indicates the supplied deadline elapsed. Never infer approval.
    fn confirm<'a>(
        &'a self,
        ctx: &'a WorkspaceContext,
        live: &'a Live,
        card: Confirmation<'a>,
        call: &'a Call,
    ) -> Pending<'a, bool>;
    fn lookup<'a>(
        &'a self,
        ctx: &'a WorkspaceContext,
        key: &'a str,
        socket: Uuid,
    ) -> Pending<'a, Option<Live>>;
}
/// Register one provider per family: Secret D16, Todo D10 (Linux via D04),
/// Memory D27 (including find), Kb D26. ctx is the authenticated device or
/// trusted job, never a user token. Resolve ownership from this workspace.
/// Validate resource visibility and version inside the domain transaction.
/// Persist a domain receipt under (wid, receipt) with any mutation. replay
/// must only read that result, re-authorize it, and fail closed if missing,
/// forgotten or pending. A committed deletion is acknowledged by the router
/// without reopening the deleted target. Never cache raw secrets or issue a new grant.
pub trait Commands: Send + Sync {
    /// Only called on fresh commands requiring permission. Resolve the
    /// target from this workspace and refuse unsupported operations.
    fn preview<'a>(
        &'a self,
        ctx: &'a WorkspaceContext,
        live: &'a Live,
        req: &'a Request<'_>,
        call: &'a Call,
    ) -> Pending<'a, Preview>;
    /// For writes call tx.cli_accept_command(req, receipt) immediately after
    /// lock_workflow(), before business writes. It installs the final session
    /// check on the same transaction. On Some(id), do not
    /// mutate again. Compare approved() and approved_snapshot() to the
    /// locked target. Pure reads never claim a write fence or a receipt.
    fn execute<'a>(
        &'a self,
        ctx: &'a WorkspaceContext,
        live: &'a Live,
        req: &'a Request<'_>,
        receipt: &'a str,
        call: &'a Call,
    ) -> Pending<'a, Reply>;
    fn replay<'a>(
        &'a self,
        ctx: &'a WorkspaceContext,
        live: &'a Live,
        req: &'a Request<'_>,
        receipt: &'a str,
        call: &'a Call,
    ) -> Pending<'a, Reply>;
}
#[cfg(test)]
mod version_tests {
    use super::*;
    #[test]
    fn legacy_samples() {
        let rows: Value = serde_json::from_str(include_str!(
            "../../../../../fixtures/D24/nex-versions.json"
        ))
        .unwrap();
        for row in rows.as_array().unwrap() {
            for (f, k) in [
                (Family::Secret, "secret"),
                (Family::Memory, "memory"),
                (Family::Kb, "memory"),
            ] {
                for name in ["expectedVersion", "version"] {
                    let mut args = json!({});
                    if let Some(v) = row.get("value") {
                        args[name] = v.clone()
                    }
                    let value = version(f, &args)
                        .map(|n| json!(n))
                        .unwrap_or_else(|_| json!("invalid"));
                    assert_eq!(value, row[k], "{name}: {row}");
                }
            }
        }
        assert_eq!(
            version(Family::Kb, &json!({"expectedVersion":null,"version":3.0})),
            Ok(Some(3))
        );
        assert!(version(Family::Secret, &json!({"expectedVersion":null,"version":3})).is_err());
    }
}
