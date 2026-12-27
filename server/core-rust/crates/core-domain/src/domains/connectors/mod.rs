//! D17. Provider I/O is performed only by a sender that has committed its outbox attempt.
use crate::{
    CoreError, Result,
    access::{Principal, WorkspaceContext},
    domains::{
        external_bots::{prefix, sha},
        todos::{Pending, invalid, text},
    },
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use ring::{
    digest,
    rand::{SecureRandom, SystemRandom},
};
use serde_json::{Value, json};
use url::Url;
pub mod github;
pub mod mail;
pub mod monitor;
pub mod provider;
pub const WORK: &str = "connectors.work";
pub const TICK: &str = "connectors.scan";
pub const CHANGED: &str = "连接器已变化，请刷新后重试";
pub const STALE: &str = "连接请求已过期，请重试";
pub const MONITOR_STALE: &str = "监视配置已修改，请刷新后重试";
pub const GMAIL: &str = "https://gmail.googleapis.com/gmail/v1/users/me/";
pub const GITHUB: &str = "https://api.github.com";
pub const MAIL_SCOPE: &str = "https://www.googleapis.com/auth/gmail.readonly";
pub const GH_SCOPE: &str = "repo notifications read:org workflow";
pub const GMAIL_AUTH: &str = "Gmail 授权已失效，请重新连接";
pub const GH_REFRESH_UNKNOWN: &str = "GitHub 授权刷新结果未确认，请重新连接";
pub const GH_AUTH: &str = "GitHub 授权已失效，请重新连接";
pub fn owner(c: &WorkspaceContext) -> Result<&crate::access::Session> {
    if matches!(c.principal(),Principal::User(id) if id=="local-owner") {
        return c.session().ok_or(CoreError::Unauthorized);
    }
    Err(CoreError::Legacy {
        status: 403,
        message: "此账号没有管理连接器的权限".into(),
        code: None,
    })
}
pub struct Config {
    pub origin: String,
    pub google: Option<Client>,
    pub github: Option<Client>,
    pub allow_private: bool,
}
pub struct Client {
    pub id: String,
    pub secret: String,
    pub redirect: Option<String>,
}
pub enum RouteChange<'a> {
    State {
        hash: &'a str,
        session: &'a str,
        expires: i64,
    },
    Consumed(&'a str),
    Monitor(&'a str, bool),
}
pub struct Delivery<'a> {
    pub bot: &'a str,
    pub source: &'a str,
    pub title: &'a str,
    pub content: &'a str,
    pub task: bool,
}
/// Only check the local projection, in the caller's transaction. Writes
/// lock the matching rows. Read snapshots never acquire row locks.
pub trait SessionCheck<T>: Send + Sync {
    fn session<'a>(&'a self, tx: &'a mut T, id: &'a str, version: i64) -> Pending<'a, bool>;
}
pub trait Runtime<T, R>: SessionCheck<T> + SessionCheck<R> {
    /// Consult G outside any database transaction.
    fn active<'a>(
        &'a self,
        ctx: &'a WorkspaceContext,
        id: &'a str,
        version: i64,
    ) -> Pending<'a, bool>;
    fn route<'a>(&'a self, tx: &'a mut T, change: RouteChange<'a>) -> Pending<'a, ()>;
    fn deliver<'a>(&'a self, tx: &'a mut T, event: Delivery<'a>) -> Pending<'a, Option<String>>;
    fn audit<'a>(&'a self, tx: &'a mut T, action: &'static str, id: &'a str) -> Pending<'a, ()>;
    fn finance_test<'a>(&'a self, tx: &'a mut T, id: &'a str, version: i64) -> Pending<'a, Value>;
}
pub enum Answer {
    Done(Value),
    Pending(String),
    Refresh(String),
}
pub fn tools(provider: &str) -> Result<Value> {
    let all: Value =
        serde_json::from_str(include_str!("tools.json")).map_err(|_| CoreError::Internal)?;
    match provider {
        "gmail" | "github" => Ok(all[provider].clone()),
        "mcp" => Ok(json!([])),
        _ => Err(invalid("不支持此连接器")),
    }
}
pub fn random() -> Result<String> {
    let mut b = [0; 32];
    SystemRandom::new()
        .fill(&mut b)
        .map_err(|_| CoreError::Internal)?;
    Ok(URL_SAFE_NO_PAD.encode(b))
}
pub fn redirect(config: &Config, provider: &str) -> Result<String> {
    let origin = &config.origin;
    let path = if provider == "gmail" {
        "/api/connectors/oauth/google/callback"
    } else {
        "/api/connectors/oauth/github/callback"
    };
    let s = if provider == "gmail" {
        config.google.as_ref().and_then(|g| g.redirect.clone())
    } else {
        None
    }
    .unwrap_or_else(|| format!("{origin}{path}"));
    let bad = || {
        invalid(if provider == "gmail" {
            "当前 Core 地址与 Google 回调地址不一致"
        } else {
            "GitHub OAuth 回调地址无效"
        })
    };
    let u = Url::parse(&s).map_err(|_| bad())?;
    if (u.scheme() != "https"
        && !(u.scheme() == "http"
            && matches!(u.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"))))
        || u.path() != path
        || u.origin().ascii_serialization() != *origin
        || u.password().is_some()
        || !u.username().is_empty()
        || u.fragment().is_some()
        || u.query().is_some()
    {
        return Err(bad());
    }
    Ok(s)
}
pub fn authorization(
    config: &Config,
    provider: &str,
    state: &str,
    verifier: &str,
    callback: &str,
) -> Result<String> {
    let gmail = provider == "gmail";
    let mut url = Url::parse(if gmail {
        "https://accounts.google.com/o/oauth2/v2/auth"
    } else {
        "https://github.com/login/oauth/authorize"
    })
    .map_err(|_| CoreError::Internal)?;
    let client = if gmail {
        config.google.as_ref()
    } else {
        config.github.as_ref()
    }
    .ok_or_else(|| invalid("服务端尚未配置 Google 登录"))?;
    url.query_pairs_mut().extend_pairs([
        ("client_id", client.id.as_str()),
        ("redirect_uri", callback),
        ("response_type", "code"),
        ("scope", if gmail { MAIL_SCOPE } else { GH_SCOPE }),
        ("state", state),
    ]);
    if gmail {
        let challenge =
            URL_SAFE_NO_PAD.encode(digest::digest(&digest::SHA256, verifier.as_bytes()));
        url.query_pairs_mut().extend_pairs([
            ("code_challenge", challenge.as_str()),
            ("code_challenge_method", "S256"),
            ("access_type", "offline"),
            ("prompt", "consent select_account"),
        ]);
    }
    Ok(url.to_string())
}
pub fn connector_url(raw: &Value, private: bool) -> Result<String> {
    let s = text(raw, 2048)?;
    let bad = || {
        invalid(if private {
            "请使用 HTTPS 地址；本机或私有网络可使用 HTTP。令牌请填写在独立字段。"
        } else {
            "请使用公网 HTTPS 地址；令牌请填写在独立字段。"
        })
    };
    let url = Url::parse(s).map_err(|_| bad())?;
    if url.query().is_some()
        || url.fragment().is_some()
        || url.password().is_some()
        || !url.username().is_empty()
    {
        return Err(bad());
    }
    if !private {
        if url.scheme() != "https" {
            return Err(bad());
        }
        crate::domains::external_bots::net::address(s, true)
            .map_err(|_| invalid("不允许连接本机或私有网络地址"))?;
    } else {
        let host = url.host_str().ok_or_else(bad)?.trim_matches(['[', ']']);
        let local = matches!(host, "localhost" | "::1")
            || host
                .parse::<std::net::Ipv4Addr>()
                .is_ok_and(|ip| ip.is_private() || ip.is_loopback());
        if !(url.scheme() == "https" || local && url.scheme() == "http") {
            return Err(bad());
        }
        if host.parse().is_ok_and(private_forbidden) {
            return Err(invalid("不能连接未指定地址或链路本地地址"));
        }
    }
    Ok(url.to_string())
}
pub fn failure(p: &str) -> &'static str {
    if p == "github" {
        "GitHub 连接失败，请重试"
    } else {
        "Gmail 连接失败，请重试"
    }
}
pub fn warning(p: &str) -> Value {
    json!({"ok":true,"warning":if p=="github"{"已断开本地连接；GitHub 授权暂未自动撤销，可在 GitHub 设置的 Applications 中移除。"}else{"已断开本地连接；Google 授权暂未撤销，可在 Google 账号中移除 NexBot 访问权限。"}})
}
pub fn credential(provider: &str, plain: &[u8], now: i64) -> Result<Value> {
    let value = serde_json::from_slice::<Value>(plain)
        .ok()
        .filter(|v| v["accessToken"].is_string());
    if provider == "github" && value.is_none() {
        return Ok(
            json!({"accessToken":std::str::from_utf8(plain).map_err(|_|CoreError::Internal)?,"refreshToken":"","expiresAt":now+180*86400000i64,"scope":""}),
        );
    }
    value.ok_or_else(|| {
        invalid(if provider == "github" {
            GH_AUTH
        } else {
            GMAIL_AUTH
        })
    })
}
pub fn decode(row: &Value, name: &str) -> Value {
    row[name]
        .as_str()
        .and_then(|s| serde_json::from_str(s).ok())
        .unwrap_or(Value::Null)
}
pub fn clipped(v: &Value, n: usize) -> String {
    prefix(v.as_str().unwrap_or(""), n)
}
pub fn catalog(c: &Config) -> Value {
    json!([{"id":"gmail","name":"Gmail","available":c.google.is_some()},{"id":"github","name":"GitHub","available":true}])
}
pub fn html(provider: &str, connected: bool) -> String {
    let name = if provider == "gmail" {
        "Gmail"
    } else {
        "GitHub"
    };
    let heading = if connected {
        format!("{name} 已连接")
    } else {
        "连接未完成".into()
    };
    let action = if !connected {
        "查看连接状态并重试。"
    } else if provider == "gmail" {
        "选择可使用邮件的助手。"
    } else {
        "查看连接状态。"
    };
    format!(
        "<!doctype html><html lang=\"zh-CN\"><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width,initial-scale=1\"><title>{name} · NexBot</title><body style=\"font:16px system-ui;margin:80px auto;padding:24px;max-width:480px\"><h1>{heading}</h1><p>请返回 NexBot {action}</p></body></html>"
    )
}

pub fn callback_query(query: &str) -> Vec<(String, String)> {
    url::form_urlencoded::parse(query.as_bytes())
        .into_owned()
        .collect()
}
fn private_forbidden(ip: std::net::IpAddr) -> bool {
    // D15's address rules already handle mapped IPv4. In local mode
    // apply the local IPv4 policy even for an address carried by NAT64.
    let ip = match ip {
        std::net::IpAddr::V6(v) if v.segments()[..6] == [0x64, 0xff9b, 0, 0, 0, 0] => {
            std::net::IpAddr::V4((u128::from(v) as u32).into())
        }
        ip => ip,
    };
    crate::domains::models::network::image_forbidden(ip)
}

/// Resolve once, check every answer and pass those same addresses to the transport.
pub async fn connector_addresses(
    transport: &dyn provider::Transport,
    url: &str,
    private: bool,
) -> Result<Vec<std::net::IpAddr>> {
    let host = public_host(url)?;
    let addresses = match host.trim_matches(['[', ']']).parse() {
        Ok(ip) => vec![ip],
        Err(_) => transport.resolve(&host).await?,
    };
    if !private {
        return crate::domains::external_bots::net::checked_dns(addresses);
    }
    if addresses.is_empty() {
        return Err(invalid("无法解析目标域名"));
    }
    if addresses.iter().copied().any(private_forbidden) {
        return Err(invalid("不能连接未指定地址或链路本地地址"));
    }
    Ok(addresses)
}

pub fn public_host(url: &str) -> Result<String> {
    Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_owned))
        .ok_or(CoreError::Invalid)
}

pub fn webhook_url(origin: &str, monitor_id: &str) -> Result<String> {
    if origin.trim().is_empty() {
        return Err(invalid("Core 尚未配置公网 HTTPS 地址"));
    }
    Url::parse(origin)
        .and_then(|base| base.join(&format!("/hooks/github/{monitor_id}")))
        .map(|u| u.to_string())
        .map_err(|_| invalid("Core 尚未配置公网 HTTPS 地址"))
}

/// Validates optional `risk` and `riskReason` markers on assistant tool calls.
pub fn validate_call_risk(args: &Value) -> Result<()> {
    if let Some(risk) = args.get("risk").filter(|v| !v.is_null())
        && !matches!(risk.as_str(), Some("standard" | "dangerous"))
    {
        return Err(invalid("操作风险标记无效"));
    }
    if let Some(reason) = args.get("riskReason").filter(|v| !v.is_null())
        && reason
            .as_str()
            .is_none_or(|s| s.encode_utf16().count() > 500)
    {
        return Err(invalid("操作风险说明无效"));
    }
    Ok(())
}

/// Legacy `risk.ts:connectorNeedsApproval`: determines whether a `connector.call`
/// is a write/destructive operation that requires user approval before execution.
pub fn call_needs_approval(args: &Value, tool: Option<&Value>) -> bool {
    use regex::Regex;
    use std::sync::LazyLock;
    static CAMEL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"([a-z])([A-Z])").unwrap());
    static DANGER: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)(?:^|[^a-z])(?:delete|remove|drop|truncate|destroy|send|publish|post|pay|payment|purchase|transfer|checkout|charge|refund|install|uninstall)(?:$|[^a-z])").unwrap()
    });
    static READ: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)(?:^|[^a-z])(?:get|read|list|search|fetch|query|lookup|count|describe)(?:$|[^a-z])").unwrap()
    });
    static SQL_WRITE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)(?:^|;)\s*(?:delete\s+from|drop\s+(?:table|database)|truncate\s+table|update\s+\S+\s+set)\b").unwrap()
    });

    if args["risk"] == "dangerous" {
        return true;
    }
    let raw_name = args["tool"].as_str().unwrap_or("");
    let name = CAMEL.replace_all(raw_name, "$1 $2");
    let danger = DANGER.find(&name);
    let read = READ.find(&name);
    if let Some(d) = danger
        && read.is_none_or(|r| d.start() < r.start())
    {
        return true;
    }
    let params = args.get("parameters").and_then(Value::as_object);
    if let Some(p) = params {
        for key in ["action", "operation", "method"] {
            if p.get(key)
                .and_then(Value::as_str)
                .is_some_and(|v| DANGER.is_match(v))
            {
                return true;
            }
        }
        for key in ["sql", "query"] {
            if p.get(key)
                .and_then(Value::as_str)
                .is_some_and(|v| SQL_WRITE.is_match(v))
            {
                return true;
            }
        }
        if p.get("command").and_then(Value::as_str).is_some() {
            return true;
        }
    }
    if tool.is_some_and(|t| t["annotations"]["destructiveHint"] == true) {
        return true;
    }
    if tool.is_some_and(|t| t["annotations"]["readOnlyHint"] == true) {
        return false;
    }
    args["risk"] != "standard"
}

#[cfg(test)]
mod approval_tests {
    use super::*;

    #[test]
    fn write_and_destructive_connector_calls_require_approval() {
        let ro = json!({"annotations": {"readOnlyHint": true, "destructiveHint": false}});
        let rw = json!({"annotations": {"readOnlyHint": false, "destructiveHint": true}});
        assert!(!call_needs_approval(
            &json!({"tool": "github.pr.list"}),
            Some(&ro)
        ));
        assert!(!call_needs_approval(
            &json!({"tool": "gmail.search"}),
            Some(&ro)
        ));
        assert!(call_needs_approval(
            &json!({"tool": "github.merge"}),
            Some(&rw)
        ));
        assert!(call_needs_approval(
            &json!({"tool": "github.comment"}),
            Some(&rw)
        ));
        assert!(call_needs_approval(
            &json!({"tool": "deleteItem"}),
            Some(&ro)
        ));
        assert!(call_needs_approval(
            &json!({"tool": "query_db", "parameters": {"sql": "DELETE FROM orders"}}),
            Some(&ro)
        ));
        assert!(call_needs_approval(
            &json!({"tool": "unknown_mcp_tool"}),
            None
        ));
        assert!(!call_needs_approval(
            &json!({"tool": "unknown_mcp_tool", "risk": "standard"}),
            None
        ));
        assert!(call_needs_approval(
            &json!({"tool": "github.me", "risk": "dangerous"}),
            Some(&ro)
        ));
    }
}
