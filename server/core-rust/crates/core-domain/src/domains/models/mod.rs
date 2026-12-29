//! D15 model selection and compatibility rules, independent of the provider transport.
pub mod limits;
pub mod network;
mod select;
use crate::{CoreError, Result};
pub use core_wire::domains::models::{Directory, Manual, Selection};
pub use select::*;
use serde_json::Value;
use std::{borrow::Cow, future::Future, pin::Pin};

pub const EFFORT: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];
pub fn fail(message: impl Into<Cow<'static, str>>) -> CoreError {
    error(400, message)
}
pub fn error(status: u16, message: impl Into<Cow<'static, str>>) -> CoreError {
    CoreError::Legacy {
        status,
        message: message.into(),
        code: None,
    }
}
pub fn text(v: &Value, max: usize) -> Result<&str> {
    v.as_str()
        .filter(|s| s.encode_utf16().count() <= max)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| fail("请输入有效内容（长度超出限制或为空）"))
}
pub fn choice(v: &Value) -> Result<Option<&str>> {
    v.get("reasoning")
        .map(|value| {
            value
                .as_str()
                .filter(|s| *s == "off" || EFFORT.contains(s))
                .ok_or_else(|| fail("思考强度无效"))
        })
        .transpose()
}
pub fn list(v: &Value, images: bool) -> Result<Option<Vec<String>>> {
    if v.get("models") == Some(&Value::Null) && !images {
        return Ok(None);
    }
    let bad = || {
        fail(if images {
            "生图模型选择无效"
        } else {
            "显示模型列表无效"
        })
    };
    let array = v["models"]
        .as_array()
        .filter(|a| a.len() <= if images { 100 } else { 10000 })
        .ok_or_else(bad)?;
    let mut seen = std::collections::HashSet::new();
    let mut output = Vec::new();
    for item in array {
        let m = text(item, 200).map_err(|_| bad())?;
        if seen.insert(m) {
            output.push(m.to_owned())
        }
    }
    Ok(Some(output))
}
pub fn version(v: &Value, n: i64) -> bool {
    v.as_f64() == Some(n as f64)
}
pub fn now() -> i64 {
    (time::OffsetDateTime::now_utc().unix_timestamp_nanos() / 1_000_000) as i64
}
pub type Pending<'a, T> = Pin<Box<dyn Future<Output = Result<T>> + Send + 'a>>;
/// Remote verification requirement for an `image.generate` call.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub enum ImageAuth {
    /// Direct owner user request; `recheck_job` delegates to standard `recheck(ctx)`.
    User,
    /// Workspace job acting under one or more candidate `native-v1` owner
    /// `(session_id, version)` sessions; `recheck_job` verifies with G that at
    /// least one candidate is live and fails closed (`Unauthorized`) if none are.
    Sessions(Vec<(String, i64)>),
    /// Same as [`Self::Sessions`], with a verified personal channel fallback
    /// (matching legacy `identity.ts:985-986`).
    SessionsOrChannel(Vec<(String, i64)>),
    /// Shared/managed Feishu task (`binding IS NOT NULL`): accepts a live
    /// owner `native-v1` session verified on G; otherwise verifies the shared
    /// `scope` on G (`Command::Check`) and for private chats (`private_chat`)
    /// additionally requires Stock managed owner authorization.
    SharedFeishu {
        sessions: Vec<(String, i64)>,
        scope: Value,
        private_chat: bool,
    },
    /// Explicitly authorized by a bound personal channel (WeCom or personal
    /// Feishu) whose live binding was verified in W.
    Channel,
}
/// Only this operation may contact G. The caller must first release the database snapshot.
pub trait SessionCheck: Send + Sync {
    fn recheck<'a>(&'a self, ctx: &'a crate::access::WorkspaceContext) -> Pending<'a, ()>;
    /// Confirms a workspace job caller's task-bound `native-v1` session(s) on G,
    /// or a verified bound/managed channel authorization.
    /// Non-job callers always fall back to standard user `recheck`.
    fn recheck_job<'a>(
        &'a self,
        ctx: &'a crate::access::WorkspaceContext,
        _auth: &'a ImageAuth,
    ) -> Pending<'a, ()> {
        self.recheck(ctx)
    }
}
/// D02 checks the local session projection, owner and bot inside the supplied transaction.
pub trait Links<W, R>: Send + Sync {
    fn recheck<'a>(&'a self, ctx: &'a crate::access::WorkspaceContext) -> Pending<'a, ()>;
    /// Rechecks session validity for an `image.generate` operation.
    fn recheck_image<'a>(
        &'a self,
        ctx: &'a crate::access::WorkspaceContext,
        _auth: &'a ImageAuth,
    ) -> Pending<'a, ()> {
        self.recheck(ctx)
    }
    /// Repeat the same session and scope checks in a read-only snapshot, without row locks.
    fn authorize_read<'a>(&'a self, tx: &'a mut R, bot: Option<&'a str>) -> Pending<'a, Account>;
    fn authorize<'a>(&'a self, tx: &'a mut W, bot: Option<&'a str>) -> Pending<'a, Account>;
    /// Authorizes an `image.generate` read for `operation`, returning the remote
    /// verification requirement for G recheck when called by a workspace job.
    fn authorize_image_read<'a>(
        &'a self,
        tx: &'a mut R,
        _operation: &'a str,
    ) -> Pending<'a, (Account, ImageAuth)> {
        let fut = self.authorize_read(tx, None);
        Box::pin(async move { Ok((fut.await?, ImageAuth::User)) })
    }
    /// Authorizes an `image.generate` write/save for `operation` and `bot`.
    fn authorize_image<'a>(
        &'a self,
        tx: &'a mut W,
        _operation: &'a str,
        bot: &'a str,
    ) -> Pending<'a, (Account, ImageAuth)> {
        let fut = self.authorize(tx, Some(bot));
        Box::pin(async move { Ok((fut.await?, ImageAuth::User)) })
    }
    fn running<'a>(&'a self, tx: &'a mut W, id: &'a str) -> Pending<'a, bool>;
    /// D06: None as old assigns active, unbound, non-external bots.
    fn reassign<'a>(
        &'a self,
        tx: &'a mut W,
        old: Option<&'a str>,
        new: Option<&'a str>,
    ) -> Pending<'a, ()>;
    /// D08 must bind the authorized operation to the current, unrevoked
    /// task run. D15 also checks the status and generation before publishing.
    fn image_task<'a>(&'a self, tx: &'a mut W, operation: &'a str) -> Pending<'a, String>;
    /// Persist the authorized D08/D14 business result inside the receipt
    /// transaction. No external I/O. Return a stable, non-secret result id.
    /// The receipt "models.image.discarded" is reserved for late results.
    fn save_image<'a>(
        &'a self,
        tx: &'a mut W,
        operation: &'a str,
        model_id: &'a str,
        mime: &'a str,
        bytes: &'a [u8],
    ) -> Pending<'a, String>;
    fn changed<'a>(&'a self, tx: &'a mut W, change: Change<'a>) -> Pending<'a, ()>;
}
pub struct Change<'a> {
    pub audit: Option<(&'static str, &'a str, Value)>,
    /// None: no CLI update, Some(None): legacy default, Some(Some(id)): this provider.
    pub summary: Option<Option<&'a str>>,
}
#[derive(Clone, PartialEq, Eq)]
pub struct Account {
    pub owner: bool,
    pub network: network::Network,
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Config,
    Save,
    Default,
    Remove,
    Options,
    Visibility,
    Images,
    Limits,
    Refresh,
    List,
    Retired,
    Operations,
}
impl Action {
    pub fn check(self, owner: bool) -> Result<()> {
        use Action::*;
        if owner || matches!(self, Retired) {
            return Ok(());
        }
        Err(error(
            403,
            match self {
                Images => "此账号没有修改模型选择的权限",
                Limits | Refresh => "此账号没有读取模型配置的权限",
                List => "此账号没有读取模型列表的权限",
                _ => "此账号没有修改模型配置的权限",
            },
        ))
    }
}

#[cfg(test)]
mod tests;
