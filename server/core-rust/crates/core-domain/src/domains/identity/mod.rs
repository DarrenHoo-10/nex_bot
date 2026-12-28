//! Shared identity protocol. The master vault and transport keys are unrelated.
mod crypto;
use crate::{CoreError, Result, access::Session, ports::Call};
use core_wire::domains::identity::{Client, Login, Upstream};
pub use crypto::*;
use serde_json::Value;
use std::{collections::BTreeSet, future::Future, pin::Pin};
use uuid::Uuid;

pub const MONTH: i64 = 30 * 86_400_000;

/// Only a G/W-signed nonce may carry a financial scope. Plain native and
/// resource nonces keep their existing wire format.
pub fn finance_scope(salt: &str) -> Result<Option<&str>> {
    let Some((random, tag)) = salt.split_once('~') else {
        return Ok(None);
    };
    if !tag.split('~').any(|part| part == "finance") {
        return Ok(None);
    }
    let scope = tag.strip_prefix("finance~").ok_or(CoreError::Forbidden)?;
    if random.len() != 43
        || scope.len() != 64
        || !scope
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
    {
        return Err(CoreError::Forbidden);
    }
    Ok(Some(scope))
}
pub fn bind_finance_scope(nonce: &mut String, scope: &str) -> Result<()> {
    let (salt, path) = nonce.split_once('.').ok_or(CoreError::Invalid)?;
    let tagged = format!("{salt}~finance~{scope}");
    if finance_scope(&tagged)? != Some(scope) {
        return Err(CoreError::Forbidden);
    }
    *nonce = format!("{tagged}.{path}");
    Ok(())
}
pub fn finance_capability(scope: &str) -> String {
    format!("finance:{scope}")
}
pub fn finance_capability_scope(ctx: &crate::access::WorkspaceContext) -> Option<&str> {
    ctx.capabilities()
        .iter()
        .find_map(|entry| entry.strip_prefix("finance:"))
}

#[test]
fn finance_nonce_scope_is_canonical_and_distinct_from_native_and_resource_grants() {
    let salt = "x".repeat(43);
    let scope = hash("fixture");
    let mut nonce = format!("{salt}.{}", hash("/api/agents/topics?bot=a"));
    bind_finance_scope(&mut nonce, &scope).unwrap();
    let (tagged, path) = nonce.split_once('.').unwrap();
    assert_eq!(path, hash("/api/agents/topics?bot=a"));
    assert_eq!(finance_scope(tagged).unwrap(), Some(scope.as_str()));
    assert!(finance_scope(&format!("{tagged}~native")).is_err());
    assert!(finance_scope(&format!("{salt}~finance~bad")).is_err());
    assert!(finance_scope(&format!("{salt}~native~finance~{scope}")).is_err());
    assert_eq!(finance_scope(&format!("{salt}~native")).unwrap(), None);
    assert_eq!(
        finance_scope(&format!("{salt}~ext~{scope}~1")).unwrap(),
        None
    );
}

pub fn now() -> i64 {
    (time::OffsetDateTime::now_utc().unix_timestamp_nanos() / 1_000_000) as i64
}
pub fn error(status: u16, message: &'static str) -> CoreError {
    CoreError::Identity {
        status,
        message: message.into(),
        code: None,
    }
}
pub fn expired() -> CoreError {
    error(401, "登录已失效，请重新登录")
}
pub fn invalid_challenge() -> CoreError {
    error(401, "登录事务无效或已过期，请重新登录")
}
pub fn text(value: &Value, max: usize) -> Result<&str> {
    value
        .as_str()
        .filter(|s| s.encode_utf16().count() <= max)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or(error(400, "请输入有效内容（长度超出限制或为空）"))
}
pub fn email(s: &str) -> bool {
    let s = s.trim();
    s.encode_utf16().count() <= 254
        && !s.chars().any(|c| c.is_ascii_control())
        && regex::Regex::new(
            r"^[^\s@]+@(?:[A-Za-z0-9](?:[A-Za-z0-9-]{0,61}[A-Za-z0-9])?\.)+[A-Za-z]{2,63}$",
        )
        .is_ok_and(|r| r.is_match(s))
}
pub fn default_name(display: &str, mail: &str) -> String {
    let display = display.trim();
    let candidate = if email(display) {
        display.split('@').next()
    } else if !display.is_empty() && !display.eq_ignore_ascii_case("owner") {
        Some(display)
    } else if email(mail) {
        mail.trim().split('@').next()
    } else {
        None
    };
    let cleaned = candidate
        .unwrap_or_default()
        .replace(|c: char| c.is_ascii_control(), " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let name = cleaned.chars().take(32).collect::<String>();
    if name.trim().is_empty() {
        "NexorAI 用户".into()
    } else {
        name.trim().into()
    }
}
pub fn suggested_nickname(raw: &str) -> Option<String> {
    if email(raw) {
        return None;
    }
    let cleaned = raw
        .replace(|c: char| c.is_ascii_control(), " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(32)
        .collect::<String>();
    let name = cleaned.trim();
    if name.is_empty()
        || email(name)
        || name.eq_ignore_ascii_case("owner")
        || name == "NexorAI 用户"
    {
        return None;
    }
    Some(name.to_owned())
}

pub fn nickname(value: &Value) -> Result<&str> {
    let s = value.as_str().ok_or(error(400, "请输入有效昵称"))?;
    if s.chars().any(|c| c.is_ascii_control()) {
        return Err(error(400, "昵称不能包含换行或控制字符"));
    }
    let s = s.trim();
    if s.is_empty() {
        return Err(error(400, "昵称不能为空"));
    }
    if s.chars().count() > 32 {
        return Err(error(400, "昵称不能超过 32 个字符"));
    }
    Ok(s)
}

pub type Pending<'a, T> = Pin<Box<dyn Future<Output = Result<T>> + Send + 'a>>;
/// D04 supplies the live device projection. A missing projection cannot be
/// treated as an empty device list during eviction.
pub trait Devices: Send + Sync {
    fn list<'a>(
        &'a self,
        clients: &'a [Client],
        current: &'a str,
        call: &'a Call,
    ) -> Pending<'a, Value>;
    fn login<'a>(
        &'a self,
        instance: Option<&'a str>,
        call: &'a Call,
    ) -> Pending<'a, DeviceSnapshot>;
}
pub struct DeviceSnapshot {
    pub online: BTreeSet<String>,
    pub name: Option<String>,
}
pub struct LegacyGrant<'a> {
    pub id: &'a str,
    pub target: Uuid,
    pub upstream: &'a Upstream,
    /// Some means a verified new account, including an empty suggestion for email.
    pub new_account: Option<&'a str>,
    pub instance: Option<&'a str>,
    pub name: &'a str,
}
/// Only the legacy session authority may consume a grant. The grant id must
/// be committed with the SQLite receipt before returning.
pub trait LegacyAccounts: Send + Sync {
    /// Preparing twice with the same old token returns the same sealed reply.
    /// Confirmation is idempotent, even if N has already changed the version.
    fn prepare_refresh<'a>(
        &'a self,
        wid: Uuid,
        session: &'a Session,
        token: &'a str,
        call: &'a Call,
    ) -> Pending<'a, Login>;
    fn confirm_refresh<'a>(
        &'a self,
        wid: Uuid,
        session: &'a Session,
        digest: &'a str,
        call: &'a Call,
    ) -> Pending<'a, ()>;
    fn logout<'a>(&'a self, wid: Uuid, session: &'a Session, call: &'a Call) -> Pending<'a, ()>;
    fn quarantine<'a>(
        &'a self,
        wid: Uuid,
        deletion: Uuid,
        hold: bool,
        call: &'a Call,
    ) -> Pending<'a, ()>;
    fn enroll<'a>(
        &'a self,
        wid: Uuid,
        subject: &'a str,
        material: &'a str,
        call: &'a Call,
    ) -> Pending<'a, ()>;
    fn accept<'a>(&'a self, grant: LegacyGrant<'a>, call: &'a Call) -> Pending<'a, Login>;
    /// Retire this undelivered grant, including a possible late accept.
    /// An unconnected adapter cannot acknowledge cleanup on N's behalf.
    fn cancel_grant<'a>(&'a self, _wid: Uuid, _grant: Uuid, _call: &'a Call) -> Pending<'a, ()> {
        Box::pin(async { Err(CoreError::MissingService) })
    }
    /// N revalidates the original credential and the exact session before
    /// granting G permission to block a different client or isolate an account.
    fn prepare_revoke<'a>(
        &'a self,
        wid: Uuid,
        session: &'a Session,
        token: &'a str,
        client: &'a str,
        call: &'a Call,
    ) -> Pending<'a, ()>;
    fn prepare_delete<'a>(
        &'a self,
        id: Uuid,
        wid: Uuid,
        session: &'a Session,
        token: &'a str,
        call: &'a Call,
    ) -> Pending<'a, Upstream>;
}

/// G publishes committed references. Consumers use (wid, id) for durable
/// deduplication and acknowledge only after committing the W/N transaction.
/// Scoped projection carried only by the private G -> W channel.
#[derive(Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Facts {
    pub session: String,
    pub version: i64,
    pub expires: i64,
    pub revoked: Option<i64>,
    pub name: Option<String>,
    pub machine: Option<String>,
    pub internal: bool,
}
#[derive(serde::Serialize, serde::Deserialize)]
pub struct Change {
    pub facts: Option<Facts>,
    pub id: String,
    pub kind: String,
    pub reference: String,
    pub session_version: Option<i64>,
    pub instance: Option<String>,
}
#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct CallbackRoute {
    pub kind: String,
    pub digest: String,
    pub principal: String,
    pub version: i64,
    pub expires: i64,
}
pub const DIRECTORY: &str = "/internal/identity/directory";
pub const CHANGES: &str = "/internal/identity/changes";
#[derive(serde::Serialize, serde::Deserialize)]
pub enum DirectoryOp {
    DeviceRelease {
        platform: String,
        version: String,
        lookup: super::devices::UpdateLookup,
    },
    Offline,
    DevicePair {
        key: String,
        registration: super::devices::PairRegistration,
        probe: bool,
    },
    Device {
        key: String,
        device: String,
        version: i64,
        digest: Option<String>,
    },
    Applied {
        key: String,
    },
    Callback(CallbackRoute),
    Rename {
        session: Option<String>,
        machine: Option<String>,
        name: String,
    },
    Revoke {
        session: String,
    },
}
pub trait CallbackSink: Send + Sync {
    fn publish<'a>(
        &'a self,
        target: Uuid,
        epoch: u64,
        route: &'a CallbackRoute,
        call: &'a Call,
    ) -> Pending<'a, ()>;
}
pub trait IdentityChanges: Send + Sync {
    fn deliver<'a>(&'a self, change: &'a Change, call: &'a Call) -> Pending<'a, ()>;
}

/// Only deterministic, item-specific refusals count against a delivery.
/// Never persist a peer's free-form error, or infer a refusal from an HTTP
/// status, a failed envelope check, a lost ack or a database conflict.
#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Rejection {
    Invalid,
    Mismatch,
    TooLarge,
}
impl Rejection {
    pub fn from_error(error: &CoreError) -> Option<Self> {
        match error {
            CoreError::Invalid => Some(Self::Invalid),
            CoreError::InputMismatch => Some(Self::Mismatch),
            CoreError::TooLarge => Some(Self::TooLarge),
            _ => None,
        }
    }
    pub fn error(self) -> CoreError {
        match self {
            Self::Invalid => CoreError::Invalid,
            Self::Mismatch => CoreError::InputMismatch,
            Self::TooLarge => CoreError::TooLarge,
        }
    }
    pub fn reason(self) -> &'static str {
        match self {
            Self::Invalid => "invalid",
            Self::Mismatch => "mismatch",
            Self::TooLarge => "too_large",
        }
    }
}

// GrantVerifier::check also uses Unauthorized for malformed/expired internal
// envelopes. Only explicit session failures may cross that boundary as 401.
pub fn confirmed_failure(e: CoreError) -> CoreError {
    if e == CoreError::Unauthorized {
        expired()
    } else {
        CoreError::Busy
    }
}
pub fn private_failure(e: CoreError) -> CoreError {
    if matches!(e, CoreError::Identity { status: 401, .. }) {
        CoreError::Unauthorized
    } else {
        CoreError::Busy
    }
}
