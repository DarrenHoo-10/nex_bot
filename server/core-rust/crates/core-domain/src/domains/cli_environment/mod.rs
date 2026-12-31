//! D24. HTTP arguments, DCP messages and session ownership are separate trust boundaries.
pub mod accounts;
pub mod calls;
pub mod replies;
pub mod sessions;
pub mod stats;

use crate::{
    CoreError, Result,
    access::{Principal, WorkspaceContext},
};
use core_wire::public::CliErrorCode as Code;
use serde_json::{Value, json};
use std::{borrow::Cow, future::Future, pin::Pin};

pub type Pending<'a, T> = Pin<Box<dyn Future<Output = Result<T>> + Send + 'a>>;

pub fn owner(ctx: &WorkspaceContext) -> Result<&str> {
    if !matches!(ctx.principal(),Principal::User(id) if id=="local-owner") {
        return Err(CoreError::Legacy {
            status: 403,
            message: "此账号没有使用 Agent 会话的权限".into(),
            code: None,
        });
    }
    ctx.session()
        .map(|s| s.id.as_str())
        .ok_or(CoreError::Unauthorized)
}
pub fn cli(code: Code, message: impl Into<Cow<'static, str>>) -> CoreError {
    CoreError::Cli {
        code,
        message: message.into(),
    }
}
pub fn invalid() -> CoreError {
    cli(Code::Invalid, "")
}
pub fn check(ok: bool) -> Result<()> {
    if ok { Ok(()) } else { Err(invalid()) }
}
pub fn string(v: &Value, min: usize, max: usize) -> Result<&str> {
    v.as_str()
        .filter(|s| !s.contains('\0') && (min..=max).contains(&s.encode_utf16().count()))
        .ok_or_else(invalid)
}
pub fn text(v: &Value, max: usize) -> Result<&str> {
    string(v, 1, max)
}
pub fn token(s: &str, extra: &str, max: usize) -> bool {
    s.len() <= max
        && s.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c) || extra.contains(c))
}
pub fn device(v: &Value) -> Result<&str> {
    let s = text(v, 128)?;
    check(token(s, "", 128))?;
    Ok(s)
}
pub fn engine(v: &Value) -> Result<&str> {
    let s = text(v, 8)?;
    check(is_engine(s))?;
    Ok(s)
}
pub fn is_engine(s: &str) -> bool {
    matches!(s, "claude" | "codex" | "agy" | "zcode" | "pi")
}
pub fn parse_key(key: &str) -> Result<(&str, &str, &str)> {
    let (dev, r) = key.split_once(':').ok_or_else(invalid)?;
    let (e, n) = r.split_once(':').ok_or_else(invalid)?;
    check(token(dev, "", 128) && is_engine(e) && token(n, "=", 200))?;
    Ok((dev, e, r))
}
pub fn absolute(v: &Value) -> Result<&str> {
    let p = text(v, 4096)?;
    let bytes = p.as_bytes();
    let drive = bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'/' | b'\\');
    let slash = p.replace('\\', "/");
    let unc = slash
        .strip_prefix("//")
        .and_then(|s| s.split_once('/'))
        .is_some_and(|(host, dir)| {
            !host.is_empty()
                && !host.starts_with(['?', '.'])
                && !dir.is_empty()
                && !dir.starts_with('/')
        });
    check(drive || unc || (p.starts_with('/') && !p.starts_with("//")))?;
    Ok(p)
}
pub fn path_key(raw: &str) -> String {
    let lower = raw.trim().to_lowercase();
    let input = lower
        .strip_prefix(r"\\?\unc\")
        .map(|rest| format!("//{rest}"))
        .unwrap_or_else(|| lower.strip_prefix(r"\\?\").unwrap_or(&lower).to_owned());
    let mut out = String::new();
    for c in input.chars() {
        if matches!(c, '/' | '\\') {
            if !out.ends_with('/') {
                out.push('/')
            }
        } else {
            out.push(c)
        }
    }
    if out != "/" && out.ends_with('/') {
        out.pop();
    }
    if out.len() == 2 && out.as_bytes()[0].is_ascii_alphabetic() && out.ends_with(':') {
        out.push('/')
    }
    out
}
pub fn fields(v: &Value, names: &[&str]) -> Value {
    Value::Object(
        names
            .iter()
            .filter_map(|k| v.get(*k).map(|x| ((*k).to_string(), x.clone())))
            .collect(),
    )
}
pub struct Operation<'a> {
    pub device: &'a str,
    pub name: &'static str,
    pub feature: Option<&'static str>,
    pub args: Value,
    pub deadline_ms: i64,
}
impl<'a> Operation<'a> {
    pub fn parse(route: &str, v: &'a Value) -> Result<Self> {
        let dev = if route == "sessions/git" {
            parse_key(text(&v["key"], 344)?)?.0
        } else {
            device(&v["deviceId"])?
        };
        let (name, feature, mut args, seconds) = match route {
            "sessions/git" => (
                "git",
                "",
                json!({"ref":parse_key(text(&v["key"],344)?)?.2,"action":"info"}),
                20,
            ),
            "dirs" => {
                let path = match v.get("path") {
                    None => "",
                    Some(x) if x == "" => "",
                    Some(x) => absolute(x)?,
                };
                ("dirs", "dirs", json!({"path":path}), 8)
            }
            "branches" => (
                "branches",
                "gitBranch",
                json!({"cwd":absolute(&v["cwd"])?}),
                8,
            ),
            "skills" => {
                let e = engine(&v["engine"])?;
                let cwd = match v.get("cwd") {
                    None => "",
                    Some(x) if x == "" => "",
                    Some(x) => absolute(x)?,
                };
                let mut a = json!({"engine":e,"cwd":cwd});
                if let Some(k) = v.get("key").filter(|k| *k != "") {
                    let (d, eng, r) = parse_key(text(k, 344)?)?;
                    check(dev == d && eng == e)?;
                    a["ref"] = json!(r)
                }
                ("skills", "skills", a, 15)
            }
            "models" => {
                let mut a = json!({"engine":engine(&v["engine"])?});
                if let Some(id) = v.get("accountId") {
                    a["accountId"] = json!(accounts::id(id)?)
                }
                ("models", "models", a, 30)
            }
            "accounts/upsert" => {
                let a = accounts::upsert(v)?;
                (
                    "account_upsert",
                    if a.get("agyPool").is_some() {
                        "agyPool"
                    } else if a.get("api").is_some() || a.get("team").is_some() {
                        "accountApi"
                    } else {
                        "accounts"
                    },
                    a,
                    20,
                )
            }
            "accounts/pool-scan" => ("account_pool_scan", "agyPool", json!({}), 10),
            "accounts/shell-scan" => ("account_shell_scan", "accountShell", json!({}), 20),
            "accounts/shell-import" => (
                "account_shell_import",
                "accountShell",
                accounts::shell_ids(&v["ids"])?,
                30,
            ),
            "accounts/remove" | "accounts/default" | "accounts/probe" => {
                let id = v
                    .get("id")
                    .filter(|x| !x.is_null())
                    .or_else(|| v.get("accountId").filter(|x| !x.is_null()));
                let mut a = json!({});
                if let Some(i) = id {
                    a["id"] = json!(accounts::id(i)?)
                } else {
                    check(route == "accounts/probe")?
                }
                if route == "accounts/probe" {
                    if v["includeQuota"].is_boolean() {
                        a["includeQuota"] = v["includeQuota"].clone()
                    }
                    ("account_probe", "accounts", a, 30)
                } else {
                    (
                        if route == "accounts/default" {
                            "account_set_default"
                        } else {
                            "account_remove"
                        },
                        "accounts",
                        a,
                        10,
                    )
                }
            }
            "auth/start" => ("auth_start", "accounts", accounts::start(v)?, 20),
            "auth/submit" => {
                let value = text(&v["value"], 16384)?.trim();
                check(!value.is_empty() && !value.contains(['\r', '\n']))?;
                (
                    "auth_submit",
                    "accounts",
                    json!({"flowId":text(&v["flowId"],128)?,"value":value}),
                    20,
                )
            }
            "auth/cancel" => (
                "auth_cancel",
                "accounts",
                json!({"flowId":text(&v["flowId"],128)?}),
                10,
            ),
            "harnesses/status" => (
                "harness_status",
                "harnesses",
                if v["refresh"] == true {
                    json!({"refresh":true})
                } else {
                    json!({})
                },
                20,
            ),
            "harnesses/install" => {
                let e = engine(&v["engine"])?;
                check(e != "zcode")?;
                (
                    "harness_install",
                    "harnessInstall",
                    json!({"engine":e}),
                    300,
                )
            }
            "harnesses/upgrade" => (
                "harness_upgrade",
                "harnesses",
                json!({"engine":engine(&v["engine"])?}),
                300,
            ),
            _ => return Err(invalid()),
        };
        if let Some(a) = args.as_object_mut() {
            a.retain(|_, x| !x.is_null())
        }
        Ok(Self {
            device: dev,
            name,
            feature: (!feature.is_empty()).then_some(feature),
            args,
            deadline_ms: seconds * 1000,
        })
    }
    /// Read-only device RPCs must not enter the mutation journal.
    pub fn read_only(&self) -> bool {
        matches!(
            self.name,
            "branches" | "dirs" | "models" | "skills" | "harness_status" | "account_shell_scan" | "account_pool_scan"
        ) || self.name == "git" && self.args["action"] == "info"
    }
    pub fn negotiate(&mut self, features: &[String]) -> Result<()> {
        let has = |f: &str| features.iter().any(|s| s == f);
        if self.feature.is_some_and(|f| !has(f)) {
            return Err(cli(Code::Invalid, "电脑端版本过旧，升级后可用"));
        }
        if self.name == "models"
            && !has("accounts")
            && let Some(a) = self.args.as_object_mut()
        {
            a.remove("accountId");
        }
        if self.name == "harness_upgrade" && !has("harnessUpgrade5m") {
            self.deadline_ms = 120000
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
