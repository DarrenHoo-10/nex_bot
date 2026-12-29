//! D21. Shared policy and validation of the Stock wire format.
pub use crate::domains::identity::{error, now, text};
use crate::{
    CoreError, Result,
    legacy_digest::{canonical, hash},
};
use serde_json::{Value, json};
use uuid::Uuid;
pub mod internal;
mod upstream;
pub use upstream::*;
pub const FORBIDDEN: &str = "此委托只可访问本人的金融助手";
pub const MISMATCH: &str = "金融委托与当前账号或服务不匹配";
pub const MIGRATING: &str = "Stock 历史正在迁移，请稍后重试";
pub const REMOVED: &str = "此话题已移除";
pub const CHANGED: &str = "话题在压缩时已变化，原文保持不变";
pub const MAX: i64 = 9_007_199_254_740_991;
pub type Reply<'a, T> = std::pin::Pin<Box<dyn Future<Output = Result<T>> + Send + 'a>>;
pub fn s(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}
pub fn field(v: &Value, max: usize) -> Result<&str> {
    v.as_str()
        .filter(|v| !v.is_empty() && v.encode_utf16().count() <= max && !v.chars().any(|c| c < ' '))
        .ok_or(error(502, "Stock 返回的字段无效"))
}
pub fn number(v: &Value) -> Option<i64> {
    v.as_i64().filter(|n| (0..=MAX).contains(n))
}
/// Scope carried by the signed proxy grant. Both sides must bind the
/// same workspace, session generation and current finance assistant.
pub fn proxy_scope(wid: Uuid, session: &crate::access::Session, bot: &str) -> String {
    hash(&json!([wid, session.id, session.version, bot]).to_string())
}
pub fn scope(binding: &Value) -> String {
    hash(&canonical(
        &json!({"instanceId":binding["instance_id"],"issuer":binding["issuer"],"subject":binding["subject"]}),
    ))
}
/// Single allowlist for G forwarding and W admission. A POST with a target
/// field needs the same decoded object the handler will receive.
#[derive(Clone, Copy)]
pub enum Restriction {
    QueryBot,
    Body(&'static str),
    Finance,
}

pub fn restriction(method: &str, path: &str) -> Result<Restriction> {
    match (method, path) {
        (
            "GET",
            "/api/agents/topics"
            | "/api/agents/messages"
            | "/api/agents/tasks"
            | "/api/agents/context",
        ) => Ok(Restriction::QueryBot),
        (
            "POST",
            "/api/agents/input"
            | "/api/agents/read"
            | "/api/agents/cancel"
            | "/api/agents/retry"
            | "/api/agents/edit"
            | "/api/agents/delete-topic",
        ) => Ok(Restriction::Body("botId")),
        ("POST", "/api/bots/model") => Ok(Restriction::Body("id")),
        (
            "GET",
            "/api/agents/finance"
            | "/api/agents/skills"
            | "/api/finance/models"
            | "/api/finance/alias"
            | "/api/finance/aliases"
            | "/api/finance/alias/context",
        )
        | (
            "POST",
            "/api/finance/alias" | "/api/finance/alias/compact" | "/api/finance/alias/delete",
        ) => Ok(Restriction::Finance),
        _ => Err(error(403, FORBIDDEN)),
    }
}

/// Exact method/path pairs only. The caller supplies the original, undecoded query.
pub fn allowed(method: &str, path: &str, query: &str, body: &Value, bot: &str) -> Result<()> {
    if bot.is_empty() {
        return Err(error(403, "此账号尚未连接金融助手"));
    }
    let ok = match restriction(method, path)? {
        Restriction::QueryBot => {
            let mut bots =
                url::form_urlencoded::parse(query.as_bytes()).filter(|(k, _)| k == "bot");
            bots.next().is_some_and(|(_, v)| v == bot) && bots.next().is_none()
        }
        Restriction::Body(field) => body[field] == bot,
        Restriction::Finance => true,
    };
    if ok {
        Ok(())
    } else {
        Err(error(403, FORBIDDEN))
    }
}
pub fn tools(v: &Value) -> Result<Value> {
    let mut names = std::collections::HashSet::new();
    let mut out = vec![];
    for t in v["tools"]
        .as_array()
        .filter(|v| !v.is_empty())
        .ok_or(error(502, "Stock 工具目录无效"))?
    {
        if !t["inputSchema"].is_object() {
            return Err(error(502, "Stock 工具定义无效"));
        }
        let name = field(&t["name"], 200)?;
        if !names.insert(name) {
            return Err(error(502, "Stock 工具名称重复"));
        }
        let mut view =
            json!({"name":name,"description":s(&t["description"]),"inputSchema":t["inputSchema"]});
        if t["annotations"].is_object() {
            view["annotations"] = json!({"readOnlyHint":t["annotations"]["readOnlyHint"]==true,"destructiveHint":t["annotations"]["destructiveHint"]==true})
        }
        out.push(view)
    }
    Ok(Value::Array(out))
}
pub struct HistoryPage {
    pub version: i64,
    pub next: i64,
    pub more: bool,
    pub tombstones: bool,
    pub messages: Vec<Value>,
}
impl HistoryPage {
    pub fn parse(v: &Value, after: i64, previous_version: i64) -> Result<Self> {
        let version = if v["cursorVersion"].is_null() {
            1
        } else {
            v["cursorVersion"].as_i64().unwrap_or(0)
        };
        if !matches!(version, 1 | 2) || version < previous_version {
            return Err(error(502, "Stock 历史游标协议不可降级"));
        }
        let invalid = error(502, "Stock 历史分页无效");
        let more = v["hasMore"].as_bool().ok_or(invalid.clone())?;
        let next = number(&v["nextCursor"])
            .filter(|n| *n > after || !more && *n == after)
            .ok_or(invalid.clone())?;
        let mut messages = v["messages"]
            .as_array()
            .filter(|v| v.len() <= 100)
            .ok_or(invalid)?
            .clone();
        let mut previous = after;
        for row in &mut messages {
            let id = number(&row["id"])
                .filter(|id| *id > 0)
                .ok_or(error(502, "Stock 历史消息标识无效"))?;
            if s(&row["sessionId"]).is_empty() || s(&row["sessionId"]).encode_utf16().count() > 200
            {
                return Err(error(502, "Stock 历史消息标识无效"));
            }
            if row["cursor"].is_null() {
                row["cursor"] = json!(id)
            }
            previous = number(&row["cursor"])
                .filter(|v| *v > previous && *v <= next)
                .ok_or(error(502, "Stock 历史游标乱序"))?;
            if row["deleted"] != true
                && row["sessionDeleted"] != true
                && (!matches!(s(&row["role"]), "user" | "assistant")
                    || !row["content"].is_string()
                    || number(&row["createdAt"]).is_none())
            {
                return Err(error(502, "Stock 历史消息内容无效"));
            }
        }
        Ok(Self {
            version,
            next,
            more,
            tombstones: version == 2 && v["capabilities"]["deletions"] == true,
            messages,
        })
    }
}
#[derive(Clone, Copy, Eq, PartialEq)]
pub enum Feed {
    Private,
    Public,
}
impl Feed {
    pub fn name(self) -> &'static str {
        if self == Self::Public {
            "public"
        } else {
            "private"
        }
    }
    pub fn path(self) -> &'static str {
        if self == Self::Public {
            "reports/public-events"
        } else {
            "reports/events"
        }
    }
    pub fn page(self, data: &Value, instance: &str, after: i64) -> Result<(i64, Vec<Value>)> {
        let invalid = error(502, "Stock 报告游标无效");
        let next = number(&data["nextCursor"])
            .filter(|n| *n >= after)
            .ok_or(invalid.clone())?;
        let mut last = after;
        let mut reports = vec![];
        for event in data["events"].as_array().ok_or(invalid)? {
            let bad = error(502, "Stock 报告事件归属无效");
            last = number(&event["cursor"])
                .filter(|v| *v > last && *v <= next && event["instanceId"] == instance)
                .ok_or(bad.clone())?;
            let mut views = vec![];
            for view in event["views"].as_array().ok_or(bad)? {
                if view["verified"] != true
                    || !matches!(s(&view["audience"]), "public" | "private")
                    || !view["content"].is_string()
                {
                    return Err(error(502, "Stock 报告视图无效"));
                }
                if self == Self::Public && view["audience"] != "public" {
                    return Err(error(502, "公开报告返回了私人视图"));
                }
                if view["audience"] == self.name() {
                    views.push(
                        json!({"audience":self.name(),"verified":true,"content":view["content"]}),
                    )
                }
            }
            if !views.is_empty() {
                let mut report = json!({"instanceId":instance,"views":views,"tradingDay":null});
                for k in ["reportId", "version", "kind", "tradingDay", "reportDate"] {
                    if matches!(k, "tradingDay" | "reportDate") && event[k].is_null() {
                        continue;
                    }
                    report[k] = json!(field(&event[k], 250)?)
                }
                reports.push(report);
            }
        }
        Ok((next, reports))
    }
}
/// Issuer, membership, revocation and owner proofs are supplied by G, never by the HTTP body.
pub trait Identity: Send + Sync {
    /// A regular owner check cannot establish that G issued a Stock session.
    /// Return its current generation, never a bearer or digest.
    fn active_delegation<'a>(
        &'a self,
        _wid: Uuid,
        _session: &'a str,
        _issuer: &'a str,
        _subject: &'a str,
    ) -> Reply<'a, u64> {
        Box::pin(async { Err(CoreError::Unauthorized) })
    }
    fn active<'a>(
        &'a self,
        wid: Uuid,
        session: Option<&'a str>,
        issuer: &'a str,
        subject: &'a str,
    ) -> Reply<'a, ()>;
    fn revoke<'a>(&'a self, wid: Uuid, session: &'a str) -> Reply<'a, ()>;
}
pub trait Reports<W>: Send + Sync {
    /// Stage D18's durable receipt in this transaction. A duplicate returns success.
    fn stage<'a>(&'a self, tx: &'a mut W, key: &'a str, report: &'a Value) -> Reply<'a, ()>;
}
pub trait Assistant<R, W>: Send + Sync {
    /// D08 projection entries with id, turnStart, logical and text, plus model/window/trigger and current token counts.
    fn projection<'a>(&'a self, tx: &'a mut R, conversation: &'a str) -> Reply<'a, Value>;
    fn summarize<'a>(
        &'a self,
        conversation: &'a str,
        instruction: &'a str,
        source: Value,
        max_output: i64,
    ) -> Reply<'a, String>;
    /// D08 compares original digest and actual projected token counts before replacing the branch.
    fn compact<'a>(
        &'a self,
        tx: &'a mut W,
        conversation: &'a str,
        original: &'a str,
        summary: &'a str,
        first_kept: &'a str,
    ) -> Reply<'a, String>;
    fn invalidate<'a>(&'a self, tx: &'a mut W, conversation: &'a str) -> Reply<'a, ()>;
}

/// D18 verifies managed-app ownership and serializes the G-side transfer.
pub trait Managed: Send + Sync {
    fn ownership<'a>(&'a self, app: &'a str) -> Reply<'a, Value>;
    fn quiesce<'a>(&'a self, app: &'a str) -> Reply<'a, ()>;
    /// Idempotent, including recovery after losing the final COMMIT reply.
    fn resume<'a>(&'a self, app: &'a str) -> Reply<'a, ()>;
    /// Preserve VERSION_CONFLICT across the adapter. A CAS to the current
    /// owner advances the version and fences delayed requests as well.
    fn transfer<'a>(&'a self, app: &'a str, version: i64, owner: &'a str) -> Reply<'a, Value>;
}

#[cfg(test)]
mod tests;
