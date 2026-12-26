//! D17. The directory only routes a callback. W owns consumption and the credential.

use crate::{CoreError, Result, legacy_digest::hash};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use regex::Regex;
use ring::{
    digest, hmac,
    rand::{SecureRandom, SystemRandom},
};
use serde_json::{Value, json};
use std::sync::LazyLock;
pub mod monitor;
pub use url::{Url, form_urlencoded};
pub const GH: &str = "https://api.github.com";
pub const MAIL: &str = "https://gmail.googleapis.com/gmail/v1/users/me/";
pub const MAIL_SCOPE: &str = "https://www.googleapis.com/auth/gmail.readonly";
pub const GH_SCOPE: &str = "repo notifications read:org workflow";
pub const STALE: &str = "连接器已变化，请刷新后重试";
pub const MISSING: &str = "连接请求已过期，请重试";
pub const CHANGED: &str = "监视配置已修改，请刷新后重试";
pub fn now() -> i64 {
    (time::OffsetDateTime::now_utc().unix_timestamp_nanos() / 1_000_000) as i64
}
pub fn error(message: &'static str) -> CoreError {
    CoreError::Legacy {
        status: 400,
        message: message.into(),
        code: None,
    }
}
pub fn s(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}
pub fn text(v: &Value, max: usize) -> Result<&str> {
    let raw = s(v);
    if raw.trim().is_empty() || raw.encode_utf16().count() > max {
        return Err(error("请输入有效内容（长度超出限制或为空）"));
    }
    Ok(raw.trim())
}
pub fn clip(t: &str, n: usize) -> String {
    let mut len = 0;
    t.chars()
        .take_while(|c| {
            len += c.len_utf16();
            len <= n
        })
        .collect()
}
pub fn random<const N: usize>() -> Result<[u8; N]> {
    let mut b = [0; N];
    SystemRandom::new()
        .fill(&mut b)
        .map_err(|_| CoreError::Internal)?;
    Ok(b)
}
pub fn hex(b: &[u8]) -> String {
    b.iter().map(|v| format!("{v:02x}")).collect()
}
pub fn pkce() -> Result<(String, String, String)> {
    let state = URL_SAFE_NO_PAD.encode(random::<32>()?);
    let verifier = URL_SAFE_NO_PAD.encode(random::<32>()?);
    let challenge = URL_SAFE_NO_PAD.encode(digest::digest(&digest::SHA256, verifier.as_bytes()));
    Ok((state, verifier, challenge))
}
pub fn state_digest(query: &str) -> Result<String> {
    let mut state = form_urlencoded::parse(query.as_bytes()).filter(|(k, _)| k == "state");
    let raw = state.next().ok_or(CoreError::Invalid)?.1;
    if raw.is_empty() || raw.len() > 200 || state.next().is_some() {
        return Err(CoreError::Invalid);
    }
    Ok(hash(&raw))
}
pub fn code(query: &str, github: bool) -> Result<String> {
    let params: Vec<_> = form_urlencoded::parse(query.as_bytes()).collect();
    if params.iter().any(|(k, _)| k == "error") {
        return Err(error(if github {
            "GitHub 授权未完成，请重试"
        } else {
            "Google 授权未完成，请重试"
        }));
    }
    let mut codes = params.iter().filter(|(k, _)| k == "code");
    if let Some((_, v)) = codes.next()
        && codes.next().is_none()
    {
        return Ok(text(&json!(v), 8192)?.into());
    }
    Err(error(if github {
        "GitHub 授权码无效，请重试"
    } else {
        "Google 授权码无效，请重试"
    }))
}
pub fn verify(raw: &[u8], signature: &str, secret: &str) -> std::result::Result<(), &'static str> {
    let sig = signature
        .strip_prefix("sha256=")
        .ok_or("missing signature")?;
    if sig.len() != 64 || !sig.is_ascii() {
        return Err("bad signature");
    }
    let mut bytes = [0; 32];
    for (i, b) in bytes.iter_mut().enumerate() {
        *b = u8::from_str_radix(&sig[i * 2..i * 2 + 2], 16).map_err(|_| "bad signature")?
    }
    hmac::verify(
        &hmac::Key::new(hmac::HMAC_SHA256, secret.as_bytes()),
        raw,
        &bytes,
    )
    .map_err(|_| "bad signature")
}
pub fn parse_body(raw: &[u8], form: bool) -> Option<Value> {
    let v: Value = if form {
        let data = form_urlencoded::parse(raw)
            .find(|(k, _)| k == "payload")
            .map(|x| x.1);
        serde_json::from_str(data.as_deref().unwrap_or("{}")).ok()?
    } else {
        serde_json::from_slice(if raw.is_empty() { b"{}" } else { raw }).ok()?
    };
    v.is_object().then_some(v)
}
pub fn connector_url(raw: &str, private: bool) -> Result<String> {
    let invalid = error("请使用 HTTPS 地址；本机或私有网络可使用 HTTP。令牌请填写在独立字段。");
    let u = Url::parse(raw).map_err(|_| invalid.clone())?;
    let local = match u.host() {
        Some(url::Host::Ipv4(ip)) => ip.is_private() || ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        Some(url::Host::Domain("localhost")) => true,
        _ => false,
    };
    if !u.username().is_empty()
        || u.password().is_some()
        || u.query().is_some()
        || u.fragment().is_some()
        || !(u.scheme() == "https" || u.scheme() == "http" && local && private)
        || (!private && local)
    {
        return Err(invalid);
    }
    match u.host() {
        Some(url::Host::Ipv4(ip)) if ip.is_link_local() || ip.is_unspecified() => {
            return Err(error("不能连接未指定地址或链路本地地址"));
        }
        Some(url::Host::Ipv6(ip)) if ip.is_unicast_link_local() || ip.is_unspecified() => {
            return Err(error("不能连接未指定地址或链路本地地址"));
        }
        _ => (),
    }
    Ok(u.to_string())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn raw_signature_and_single_state() {
        let raw = br#"{ "ok":true }"#;
        let sig = format!(
            "sha256={}",
            hex(hmac::sign(&hmac::Key::new(hmac::HMAC_SHA256, b"test"), raw).as_ref())
        );
        assert!(verify(raw, &sig, "test").is_ok());
        assert!(verify(br#"{"ok":true}"#, &sig, "test").is_err());
        assert!(state_digest("state=a&state=a").is_err());
        assert!(code("code=1&code=1", false).is_err());
        assert_eq!(
            parse_body(b"payload=%7B%22ok%22%3Atrue%7D", true),
            Some(json!({"ok":true}))
        );
    }
}
