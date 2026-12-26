//! Legacy nex find uses memory.recall or memory.show on the device.
use super::*;
use crate::{
    access::{RequestHash, WorkspaceContext},
    legacy_digest::{canonical, hash},
    ports::Call,
};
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
    Todo { List=>"list", Show=>"show", LinuxCommand=>"linux.command" },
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
pub struct Request<'a> {
    pub id: &'a str,
    pub request: &'a str,
    pub command: Command,
    pub key: String,
    pub args: &'a Value,
    approved: Option<(String, i64)>,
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
        })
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
            && self.args["scope"] == "bot")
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
            Command::Memory(Memory::Delete | Memory::Forget) => Some("nexbot:memory:confirm"),
            Command::Kb(Kb::Delete) => Some("nexbot:kb:confirm"),
            _ => None,
        }
    }
    pub fn approved(&self) -> Option<(&str, i64)> {
        self.approved
            .as_ref()
            .map(|(id, version)| (id.as_str(), *version))
    }
    pub async fn confirm(
        &mut self,
        ctx: &WorkspaceContext,
        live: &Live,
        receipt: &str,
        commands: &dyn Commands,
        sessions: &dyn LiveSessions,
        call: &Call,
    ) -> Result<()> {
        let Some(tool) = self.confirmation_tool() else {
            return Ok(());
        };
        let preview = commands.preview(ctx, live, self, call).await?;
        if preview.id.trim().is_empty() || preview.version < 0 {
            return Err(CoreError::Invalid);
        }
        if let Some(v) = self
            .args
            .get("expectedVersion")
            .filter(|x| !x.is_null())
            .or(self.args.get("version"))
        {
            let supplied = v.as_i64().or_else(|| v.as_str()?.trim().parse().ok());
            if supplied != Some(preview.version) {
                return Err(CoreError::Conflict);
            }
        }
        let card = Confirmation {
            tool,
            receipt,
            command: self.command,
            preview: &preview,
        };
        let deadline = call
            .deadline
            .min(tokio::time::Instant::now() + std::time::Duration::from_secs(540));
        let approved = tokio::select! {
            biased;
            ()=call.cancel.cancelled()=>return Err(CoreError::Busy),
            result=tokio::time::timeout_at(deadline,sessions.confirm(ctx,live,card,call))=>
                result.map_err(|_|CoreError::Timeout)??,
        };
        if !approved {
            return Err(CoreError::Forbidden);
        }
        self.approved = Some((preview.id, preview.version));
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
    pub fn fail(&self, error: impl Into<String>) -> Value {
        json!({"type":self.command.family().result(),"callId":self.id,"ok":false,"error":error.into()})
    }
    pub fn unavailable(&self) -> Value {
        let mut reply = self.fail("电脑刚连上 NexBot，会话列表还没同步，请稍后重试");
        reply["data"] = json!({"retryable":true});
        reply
    }
    pub fn response(&self, r: &Reply) -> Result<Value> {
        let mut out =
            json!({"type":self.command.family().result(),"callId":self.id,"ok":r.error.is_none()});
        if let Some(error) = r.error {
            out["error"] = json!(error)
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
    pub error: Option<&'static str>,
    pub undelivered: Option<Box<dyn FnOnce() + Send + Sync>>,
}
/// Resource owners resolve the requested id or slug and construct only
/// the public preview. Secret values must not enter the permission card.
pub struct Preview {
    pub id: String,
    pub version: i64,
    pub summary: String,
    pub detail: String,
}
pub struct Confirmation<'a> {
    pub tool: &'static str,
    pub command: Command,
    pub receipt: &'a str,
    pub preview: &'a Preview,
}
/// D25 confirms the current generation and a successful managed start/continue.
/// Resolve group via D13's durable session binding and active external members,
/// project via device-specific cwd/repo_root. Re-read on every lookup.
pub trait LiveSessions: Send + Sync {
    /// D25 issues a ten-minute core permission card bound to the original
    /// workspace, socket, session generation, command, receipt, id and version.
    /// Drop or cancel the waiter on disconnect, cancellation or timeout.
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
/// forgotten or pending. Never cache raw secret material or issue a new grant.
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
    /// Compare req.approved() to the effective resource id and locked
    /// version in the write transaction before applying a confirmed change.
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
