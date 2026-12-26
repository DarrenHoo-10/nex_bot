//! Legacy nex find uses memory.recall or memory.show on the device.
use super::*;
use crate::{
    access::{RequestHash, WorkspaceContext},
    legacy_digest::{canonical, hash},
    ports::Call,
};
use uuid::Uuid;

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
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
    pub fn accepts(self, c: &str) -> bool {
        match self {
            Self::Secret => matches!(
                c,
                "list"
                    | "show"
                    | "request"
                    | "ack"
                    | "reveal"
                    | "material"
                    | "put"
                    | "rename"
                    | "delete"
            ),
            Self::Todo => matches!(c, "list" | "get" | "show" | "linux.command"),
            Self::Memory => matches!(
                c,
                "recall"
                    | "list"
                    | "show"
                    | "create"
                    | "update"
                    | "delete"
                    | "forget"
                    | "embed"
                    | "status"
            ),
            Self::Kb => matches!(
                c,
                "list"
                    | "toc"
                    | "read"
                    | "search"
                    | "create-book"
                    | "create"
                    | "update"
                    | "links"
                    | "delete"
            ),
        }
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
    pub family: Family,
    pub id: &'a str,
    pub request: &'a str,
    pub command: &'a str,
    pub key: String,
    pub args: &'a Value,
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
        let command = text(&v["command"], 64)?;
        let args = &v["args"];
        check(args.is_object() && plain(args, 0))?;
        Ok(Self {
            family,
            id,
            request,
            command,
            key,
            args,
        })
    }
    pub fn allowed(&self) -> bool {
        if !self.family.accepts(self.command) {
            return false;
        }
        // Never allow a CLI argument to replace the authenticated principal or link.
        if [
            "wid",
            "ownerUserId",
            "workspaceId",
            "deviceId",
            "sessionKey",
            "sessionId",
            "botId",
        ]
        .iter()
        .any(|k| self.args.get(k).is_some())
        {
            return false;
        }
        if self.family == Family::Memory {
            let p = self.args["project"]
                .as_str()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            let scope = self.args["scope"].as_str().unwrap_or("").trim();
            if scope == "bot"
                || self.command == "create"
                    && (p == "all"
                        || self.args["all"] == true
                        || scope == "project" && matches!(p.as_str(), "global" | "workspace")
                        || scope == "workspace"
                            && !matches!(p.as_str(), "" | "workspace" | "global" | "auto"))
            {
                return false;
            }
        }
        !(self.family == Family::Kb
            && matches!(self.command, "create" | "create-book")
            && self.args["scope"] == "bot")
    }
    pub fn receipt(&self) -> (String, RequestHash) {
        let key =
            hash(&json!([self.family.result(), self.key, self.command, self.request]).to_string());
        (key, RequestHash::of(canonical(self.args).as_bytes()))
    }
    pub fn fail(&self, error: impl Into<String>) -> Value {
        json!({"type":self.family.result(),"callId":self.id,"ok":false,"error":error.into()})
    }
    pub fn unavailable(&self) -> Value {
        let mut reply = self.fail("电脑刚连上 NexBot，会话列表还没同步，请稍后重试");
        reply["data"] = json!({"retryable":true});
        reply
    }
    pub fn response(&self, r: &Reply) -> Result<Value> {
        let mut out = json!({"type":self.family.result(),"callId":self.id,"ok":r.error.is_none()});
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
pub struct Live {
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
/// D25 confirms the current live generation and a successful managed start/continue.
pub trait LiveSessions: Send + Sync {
    fn lookup<'a>(
        &'a self,
        ctx: &'a WorkspaceContext,
        key: &'a str,
        socket: Uuid,
    ) -> Pending<'a, Option<Live>>;
}
/// One instance per business domain. Apply resource visibility on both first
/// delivery and replay. The receipt identifies the original request even if
/// callId changes. Do not replay a reveal after deletion or revocation.
pub trait Commands: Send + Sync {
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
