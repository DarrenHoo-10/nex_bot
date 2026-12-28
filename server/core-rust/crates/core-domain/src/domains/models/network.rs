use super::{Result, fail, text};
use serde_json::Value;
use std::net::IpAddr;
pub use url::Url;

#[derive(Clone, PartialEq, Eq)]
pub enum Network {
    /// Admin, internal or disposable fixture. Private HTTPS is permitted.
    Local,
    /// Only exact preconfigured DNS names may resolve to nonpublic addresses.
    Public { exceptions: Vec<String> },
}
pub fn forbidden(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(v) => {
            let [a, b, c, _] = v.octets();
            matches!(a, 0 | 10 | 127 | 224..=255)
                || matches!(
                    (a, b),
                    (100, 64..=127) | (169, 254) | (172, 16..=31) | (192, 168) | (198, 18 | 19)
                )
                || matches!(
                    (a, b, c),
                    (192, 0, 0 | 2) | (192, 88, 99) | (198, 51, 100) | (203, 0, 113)
                )
        }
        IpAddr::V6(v) => {
            let [a, b, c, ..] = v.segments();
            a & 0xe000 != 0x2000
                || a == 0x2002
                || (a == 0x3fff && b & 0xf000 == 0)
                || (a == 0x2001 && (matches!(b, 0 | 0x0db8 | 0x10..=0x2f) || (b == 2 && c == 0)))
        }
    }
}
// Match WHATWG URL handling for decimal, hex and octal IPv4, including
// numeric spellings which a resolver might accept after removing final dots.
fn literal(host: &str) -> std::result::Result<Option<IpAddr>, ()> {
    if let Ok(ip) = host.parse() {
        return Ok(Some(ip));
    }
    let mut parts = host.split('.');
    if parts.clone().count() > 4
        || !parts.all(|part| {
            if let Some(hex) = part.strip_prefix("0x") {
                !hex.is_empty() && hex.bytes().all(|b| b.is_ascii_hexdigit())
            } else {
                !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit())
            }
        })
    {
        return Ok(None);
    }
    match url::Host::parse(host) {
        Ok(url::Host::Ipv4(ip)) => Ok(Some(IpAddr::V4(ip))),
        _ => Err(()),
    }
}

pub fn image_forbidden(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(v) => matches!(v.octets(), [0, ..] | [169, 254, ..]),
        IpAddr::V6(v) => {
            if let [0x64, 0xff9b, 0, 0, 0, 0, hi, lo] = v.segments() {
                let addr = (u32::from(hi) << 16) | u32::from(lo);
                return forbidden(IpAddr::V4(addr.into()));
            }
            v.is_unspecified() || v.is_unicast_link_local()
        }
    }
}

pub fn private_name(host: &str) -> bool {
    let normalized = host
        .trim()
        .trim_end_matches('.')
        .trim_matches(['[', ']'])
        .to_ascii_lowercase();
    let h = normalized.as_str();
    match literal(h) {
        Ok(Some(ip)) => return forbidden(ip),
        Err(()) => return true,
        Ok(None) => {}
    }
    !h.contains('.')
        || h.contains('%')
        || [
            ".localhost",
            ".local",
            ".internal",
            ".home.arpa",
            ".localdomain",
        ]
        .iter()
        .any(|s| h.ends_with(s))
}

/// Parses a comma/whitespace-separated list of exact public DNS hostnames
/// exempted from private-IP DNS rejection for model endpoints only, matching
/// legacy `parseAllowedPrivateHosts` (`net-guard.ts`). Rejects IP literals,
/// single-label hosts, local/internal suffixes, wildcards, ports, paths, and schemes.
pub fn parse_allowed_private_hosts(raw: &str) -> Vec<String> {
    let mut accepted = std::collections::BTreeSet::new();
    for entry in raw.split(|c: char| c.is_whitespace() || c == ',') {
        let host = entry.trim().to_ascii_lowercase();
        let host = host.trim_end_matches('.');
        if host.is_empty()
            || host.len() > 253
            || !host
                .bytes()
                .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'.' | b'-'))
        {
            continue;
        }
        if !matches!(literal(host), Ok(None)) || private_name(host) {
            continue;
        }
        accepted.insert(host.to_owned());
    }
    accepted.into_iter().collect()
}

pub fn allowed_private_hosts_from_env() -> Vec<String> {
    std::env::var("NEX_ALLOWED_PRIVATE_MODEL_HOSTS")
        .map(|raw| parse_allowed_private_hosts(&raw))
        .unwrap_or_default()
}
#[derive(PartialEq, Eq, Clone, Copy)]
pub enum Purpose {
    Save,
    List,
    Image,
    Limits,
}
pub fn endpoint(value: &Value, network: &Network, kind: Purpose) -> Result<String> {
    let raw = match kind {
        Purpose::Save => text(value, 2048)?,
        _ => value
            .as_str()
            .filter(|v| {
                !matches!(kind, Purpose::Limits | Purpose::Image)
                    || v.encode_utf16().count() <= 2048
            })
            .ok_or_else(|| fail("请输入有效的 API 基础地址"))?,
    };
    let url = Url::parse(raw).map_err(|_| {
        fail(if matches!(kind, Purpose::List | Purpose::Image) {
            "请输入有效的 API 基础地址"
        } else {
            "Invalid URL"
        })
    })?;
    let public = kind != Purpose::Limits && matches!(network, Network::Public { .. });
    let host = url.host_str().unwrap_or_default();
    let local_http =
        !public && url.scheme() == "http" && matches!(host, "127.0.0.1" | "[::1]" | "localhost");
    if !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some_and(|s| !s.is_empty())
        || url.fragment().is_some_and(|s| !s.is_empty())
        || (url.scheme() != "https" && !local_http)
    {
        return Err(fail(match (kind, public) {
            (Purpose::Save, true) => "API 地址须为公网 HTTPS 地址",
            (Purpose::Save, false) => "API 地址须为 HTTPS；本地模型可使用 HTTP localhost",
            (_, true) => "请使用公网 HTTPS 地址",
            _ => "请使用 HTTPS 地址，本机服务可使用 HTTP",
        }));
    }
    if kind == Purpose::Image
        && literal(host.trim_end_matches('.').trim_matches(['[', ']']))
            .map_err(|_| fail("请输入有效的 API 基础地址"))?
            .is_some_and(image_forbidden)
    {
        return Err(fail("不允许访问本机或私有网络地址"));
    }
    if public && private_name(host) {
        return Err(fail("不允许访问本机或私有网络地址"));
    }
    Ok(url.as_str().trim_end_matches('/').to_owned())
}
pub fn provider(v: &Value, save: bool) -> Result<&str> {
    let p = if save {
        text(v, 30)?
    } else {
        v.as_str().unwrap_or_default()
    };
    match p {
        "openai" | "anthropic" => Ok(p),
        _ => Err(fail(if save {
            "不支持的协议"
        } else {
            "请选择 API 协议"
        })),
    }
}
