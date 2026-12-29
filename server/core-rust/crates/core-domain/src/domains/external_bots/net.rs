use super::*;
use crate::domains::vault::Masks;
use regex::Regex;
use ring::hmac;
use serde::Serialize;
use std::net::IpAddr;
use std::sync::LazyLock;
use url::{Host, Url};

pub fn public(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(ip) => !matches!(
            ip.octets(),
            [0 | 10 | 127 | 224..=255, ..]
                | [100, 64..=127, ..]
                | [169, 254, ..]
                | [172, 16..=31, ..]
                | [192, 0, 0 | 2, _]
                | [192, 88, 99, _]
                | [192, 168, ..]
                | [198, 18 | 19, ..]
                | [198, 51, 100, _]
                | [203, 0, 113, _]
        ),
        IpAddr::V6(ip) => {
            let [a, b, c, ..] = ip.segments();
            (a & 0xe000) == 0x2000
                && a != 0x2002
                && !(a == 0x3fff && b < 4096)
                && !(a == 0x2001 && (matches!(b, 0 | 0xdb8 | 16..=47) || (b == 2 && c == 0)))
        }
    }
}
pub fn address(raw: &str, hook: bool) -> Result<Url> {
    let u = Url::parse(raw)
        .map_err(|_| invalid("url 格式无效，请提供完整的 http:// 或 https:// 地址"))?;
    if u.scheme() != "https" && (hook || u.scheme() != "http") {
        return Err(invalid("仅支持 http:// 或 https:// 协议"));
    }
    if !u.username().is_empty() || u.password().is_some() {
        return Err(invalid("地址不允许包含用户名或密码"));
    }
    let bad = || invalid("不允许访问本机或私有网络地址");
    let host = u
        .host_str()
        .ok_or_else(bad)?
        .trim_matches(['[', ']'])
        .trim_end_matches('.');
    static NUMERIC: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^(?:0x[0-9a-f]+|[0-9]+)(?:\.(?:0x[0-9a-f]+|[0-9]+)){0,3}$").expect("constant")
    });
    if NUMERIC.is_match(host) {
        let normalized = Url::parse(&format!("http://{host}/")).map_err(|_| bad())?;
        if !matches!(normalized.host(),Some(Host::Ipv4(ip)) if public(ip.into())) {
            return Err(bad());
        }
    } else if let Ok(ip) = host.parse() {
        if !public(ip) {
            return Err(bad());
        }
    } else if !host.contains('.')
        || host.contains('%')
        || [
            ".localhost",
            ".local",
            ".internal",
            ".home.arpa",
            ".localdomain",
        ]
        .iter()
        .any(|s| host.ends_with(s))
    {
        return Err(bad());
    }
    if hook && u.fragment().is_some_and(|f| !f.is_empty()) {
        return Err(bad());
    }
    Ok(u)
}
pub fn webhook(raw: &Value) -> Result<String> {
    text(raw, 2048)
        .and_then(|s| address(s, true))
        .map(|u| u.to_string())
        .map_err(|_| invalid("请使用有效的公网 HTTPS Webhook 地址"))
}
pub fn checked_dns(answers: Vec<IpAddr>) -> Result<Vec<IpAddr>> {
    if answers.is_empty() {
        return Err(invalid("无法解析目标域名"));
    }
    if !answers.iter().copied().all(public) {
        return Err(invalid("不允许访问本机或私有网络地址"));
    }
    Ok(answers)
}
/// Set on the first HTTP request byte written, never on DNS, connect or TLS.
/// Remains observable by the worker when it drops a timed-out transport future.
#[derive(Default)]
pub struct Transmission(std::sync::atomic::AtomicBool);
impl Transmission {
    pub fn mark_sent(&self) {
        self.0.store(true, std::sync::atomic::Ordering::Release)
    }
    pub fn sent(&self) -> bool {
        self.0.load(std::sync::atomic::Ordering::Acquire)
    }
}
/// A transport must connect only to these answers with the original TLS name and no redirects.
pub struct Post<'a> {
    pub url: &'a Url,
    pub addresses: Vec<IpAddr>,
    pub transmission: &'a Transmission,
    pub raw: &'a [u8],
    pub signature: String,
}
pub struct Fetch<'a> {
    pub url: &'a Url,
    pub addresses: Vec<IpAddr>,
    pub transmission: &'a Transmission,
    pub method: &'a str,
    pub headers: &'a Value,
    pub body: Option<&'a str>,
}
pub struct Received {
    pub status: u16,
    pub location: Option<String>,
    pub content_type: String,
    pub text: String,
    pub truncated: bool,
}
pub trait Transport: Send + Sync {
    /// Exactly one pinned hop. No redirects, cookies, environment proxy or retry. Bound decoded bytes at 2 MiB.
    /// Both fetch and post must mark transmission at the first write.
    fn fetch<'a>(&'a self, request: Fetch<'a>) -> Pending<'a, Received>;
    fn resolve<'a>(&'a self, host: &'a str) -> Pending<'a, Vec<IpAddr>>;
    fn post<'a>(&'a self, request: Post<'a>) -> Pending<'a, u16>;
}
pub async fn destinations(t: &dyn Transport, url: &Url) -> Result<Vec<IpAddr>> {
    let answers = match url.host().ok_or(CoreError::Invalid)? {
        Host::Ipv4(ip) => vec![ip.into()],
        Host::Ipv6(ip) => vec![ip.into()],
        Host::Domain(name) => t
            .resolve(name)
            .await
            .map_err(|_| invalid("无法解析目标域名"))?,
    };
    checked_dns(answers)
}
pub fn signature(key: &[u8], seconds: i64, body: &[u8]) -> String {
    let k = hmac::Key::new(hmac::HMAC_SHA256, key);
    let mut mac = hmac::Context::with_key(&k);
    mac.update(format!("{seconds}.").as_bytes());
    mac.update(body);
    format!("t={seconds},v1={}", hex(mac.sign().as_ref()))
}
// Serialize fields in the guide's insertion order. Never re-encode a signed JSON value.
#[derive(Serialize)]
#[serde(
    tag = "mode",
    rename_all = "lowercase",
    rename_all_fields = "camelCase"
)]
pub enum Payload<'a> {
    Test {
        bot_id: &'a str,
        ts: i64,
    },
    Hold {
        lease_id: &'a str,
        lease_seq: i64,
        started_at: i64,
        device_id: &'a str,
        max_sec: i64,
        idle_sec: i64,
    },
    Chat {
        chat_id: &'a str,
        #[serde(skip_serializing_if = "Option::is_none")]
        group_id: Option<&'a str>,
        bot_id: &'a str,
        #[serde(skip_serializing_if = "Option::is_none")]
        message_id: Option<&'a str>,
        #[serde(skip_serializing_if = "Option::is_none")]
        from_bot_id: Option<&'a str>,
        #[serde(skip_serializing_if = "Option::is_none")]
        from_bot_name: Option<&'a str>,
        #[serde(skip_serializing_if = "Option::is_none")]
        preview: Option<String>,
    },
}
pub fn validate_fetch(v: &Value) -> Result<()> {
    let url = text(&v["url"], 4096)?;
    address(url, false)?;
    let method = v
        .get("method")
        .map(|m| text(m, 16))
        .transpose()?
        .unwrap_or("GET")
        .to_ascii_uppercase();
    if !matches!(
        method.as_str(),
        "GET" | "POST" | "HEAD" | "PUT" | "PATCH" | "DELETE"
    ) {
        return Err(invalid("不支持的 HTTP 方法"));
    }
    if let Some(limit) = v.get("maxChars")
        && !crate::domains::routines::integer(limit).is_some_and(|n| (100..=100000).contains(&n))
    {
        return Err(invalid("maxChars 须为 100 到 100000 之间的整数"));
    }
    static REF: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"sec_[a-z2-7]{12}\.[a-z][a-z0-9_]{0,31}").expect("constant"));
    static TEMPLATE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\{\{secret:sec_[a-z2-7]{12}\.[a-z][a-z0-9_]{0,31}\}\}").expect("constant")
    });
    let check = |s: &str| {
        if REF.is_match(&TEMPLATE.replace_all(s, "")) {
            Err(invalid(
                "web.fetch 中请使用 {{secret:sec_x.field}} 格式引用密钥",
            ))
        } else {
            Ok(())
        }
    };
    for (key, val) in v.as_object().ok_or(CoreError::Invalid)? {
        match key.as_str() {
            "headers" => {
                for (name, val) in val
                    .as_object()
                    .ok_or_else(|| invalid("headers 须为键值对象"))?
                {
                    let value = val.as_str().ok_or_else(|| invalid("请求头无效"))?;
                    if name.is_empty()
                        || name.contains(['\r', '\n', '\0', ':'])
                        || value.contains(['\r', '\n', '\0'])
                        || ["host", "transfer-encoding", "content-length", "connection"]
                            .iter()
                            .any(|h| name.eq_ignore_ascii_case(h))
                    {
                        return Err(invalid("请求头无效"));
                    }
                    if REF.is_match(name) {
                        return Err(invalid("该参数不支持密钥引用"));
                    }
                    check(value)?
                }
            }
            "body" => {
                let body = val.as_str().ok_or_else(|| invalid("body 须为字符串"))?;
                if body.encode_utf16().count() > 200000 {
                    return Err(invalid("body 超过 200000 字符上限"));
                }
                check(body)?
            }
            _ if REF.is_match(key) || REF.is_match(&val.to_string()) => {
                return Err(invalid("该参数不支持密钥引用"));
            }
            _ => {}
        }
    }
    Ok(())
}
/// Applied before every hop by the fetch adapter, with DNS pinning repeated on each new host.
pub fn redirect(
    current: &Url,
    location: &str,
    secret: bool,
    hops: usize,
    args: &mut Value,
    status: u16,
) -> Result<Url> {
    if hops >= 10 {
        return Err(invalid("重定向次数过多"));
    }
    let next = current
        .join(location)
        .map_err(|_| invalid("重定向地址无效"))?;
    if !matches!(next.scheme(), "http" | "https") {
        return Err(invalid(if secret {
            "带密钥的请求不允许重定向到非 HTTP(S) 协议"
        } else {
            "重定向地址仅支持 http:// 或 https:// 协议"
        }));
    }
    if current.scheme() == "https" && next.scheme() == "http" {
        return Err(invalid("不允许从 HTTPS 降级重定向到 HTTP"));
    }
    let cross = next.origin() != current.origin();
    if secret && cross {
        return Err(invalid("带密钥的请求不允许跨源重定向"));
    }
    let next = address(next.as_str(), false)?;
    let method = args["method"]
        .as_str()
        .unwrap_or("GET")
        .to_ascii_uppercase();
    let convert = (status == 303 && !matches!(method.as_str(), "GET" | "HEAD"))
        || (matches!(status, 301 | 302) && method == "POST");
    if convert {
        args["method"] = json!("GET");
        args.as_object_mut()
            .ok_or(CoreError::Invalid)?
            .remove("body");
    }
    let keep = !convert && args["body"].is_string() && !matches!(method.as_str(), "GET" | "HEAD");
    if let Some(h) = args["headers"].as_object_mut() {
        h.retain(|k, _| {
            let key = k.to_ascii_lowercase();
            let k = key.as_str();
            if cross {
                matches!(k, "user-agent" | "accept" | "accept-language")
                    || (keep && k == "content-type")
            } else {
                !convert
                    || !matches!(
                        k,
                        "content-type"
                            | "content-length"
                            | "content-encoding"
                            | "content-language"
                            | "content-location"
                            | "transfer-encoding"
                    )
            }
        })
    }
    Ok(next)
}

fn templates() -> &'static Regex {
    static TEMPLATE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\{\{secret:(sec_[a-z2-7]{12})\.([a-z][a-z0-9_]{0,31})\}\}").expect("constant")
    });
    &TEMPLATE
}
pub fn references(v: &Value) -> Vec<(String, String)> {
    let mut refs = vec![];
    let strings = v["headers"]
        .as_object()
        .into_iter()
        .flat_map(|o| o.values())
        .chain([&v["body"]]);
    for s in strings.filter_map(Value::as_str) {
        for cap in templates().captures_iter(s) {
            let pair = (cap[1].to_owned(), cap[2].to_owned());
            if !refs.contains(&pair) {
                refs.push(pair)
            }
        }
    }
    refs
}
pub fn substitute(
    v: &mut Value,
    values: &std::collections::BTreeMap<String, String>,
) -> Result<()> {
    let apply = |val: &mut Value, header: bool| -> Result<()> {
        let Some(s) = val.as_str() else { return Ok(()) };
        let mut expanded = String::new();
        let mut last = 0;
        for cap in templates().captures_iter(s) {
            let m = cap.get(0).ok_or(CoreError::Invalid)?;
            expanded.push_str(&s[last..m.start()]);
            expanded.push_str(
                values
                    .get(&format!("{}.{}", &cap[1], &cap[2]))
                    .ok_or(CoreError::Forbidden)?,
            );
            last = m.end();
            if expanded.len() > 2_097_152 {
                return Err(CoreError::TooLarge);
            }
        }
        expanded.push_str(&s[last..]);
        if header && expanded.contains(['\r', '\n', '\0']) {
            return Err(invalid("请求头无效"));
        }
        *val = json!(expanded);
        Ok(())
    };
    if let Some(headers) = v["headers"].as_object_mut() {
        for value in headers.values_mut() {
            apply(value, true)?
        }
    }
    if let Some(body) = v.get_mut("body") {
        apply(body, false)?
    }
    Ok(())
}
pub fn readable(s: &str) -> String {
    static NOISE: LazyLock<Vec<Regex>> = LazyLock::new(|| {
        let mut v = vec![Regex::new(r"(?s)<!--.*?-->").expect("constant")];
        for tag in ["script", "style", "noscript", "template", "svg", "iframe"] {
            v.push(Regex::new(&format!(r"(?is)<{tag}\b[^>]*>.*?</{tag}>")).expect("constant"));
        }
        v
    });
    static NL: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)<(?:br|hr)\s*/?>|</(?:p|div|section|article|main|header|footer|aside|nav|li|ul|ol|tr|table|h[1-6]|pre|blockquote|dd|dt)>|<(?:h[1-6]|li|tr)\b[^>]*>").expect("constant")
    });
    static TAG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"<[^>]+>").expect("constant"));
    static ENTITY: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"&(?:#x[0-9a-fA-F]+|#[0-9]+|[A-Za-z]+);").expect("constant"));
    static SPACE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"[ \t\f\x0b]+").expect("constant"));
    static EDGE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r" *\n *").expect("constant"));
    static GAP: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\n{3,}").expect("constant"));
    let mut html = s.to_owned();
    for pattern in NOISE.iter() {
        if let std::borrow::Cow::Owned(next) = pattern.replace_all(&html, " ") {
            html = next;
        }
    }
    let html = NL.replace_all(&html, "\n");
    let raw = TAG.replace_all(&html, " ");
    let decoded = ENTITY
        .replace_all(&raw, |cap: &regex::Captures<'_>| {
            let token = &cap[0];
            let name = token[1..token.len() - 1].to_ascii_lowercase();
            let ch = match name.as_str() {
                "amp" => Some('&'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "quot" => Some('"'),
                "apos" => Some('\''),
                "nbsp" => Some(' '),
                "mdash" => Some('—'),
                "ndash" => Some('–'),
                "hellip" => Some('…'),
                "copy" => Some('©'),
                _ => name
                    .strip_prefix("#x")
                    .and_then(|s| u32::from_str_radix(s, 16).ok())
                    .or_else(|| name.strip_prefix('#')?.parse().ok())
                    .and_then(char::from_u32),
            };
            ch.map_or_else(|| token.to_owned(), |c| c.to_string())
        })
        .replace("\r\n", "\n")
        .replace('\r', "\n");
    GAP.replace_all(
        &EDGE.replace_all(&SPACE.replace_all(&decoded, " "), "\n"),
        "\n\n",
    )
    .trim()
    .to_owned()
}
/// Bound the body again at the adapter boundary. A byte cut is not an EOF.
pub fn response(url: &str, head: bool, res: Received, masks: &Masks, max: usize) -> Value {
    const MAX: usize = 2 * 1024 * 1024;
    static HTML: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)\b(?:text/html|application/xhtml\+xml)\b").expect("constant")
    });
    let mut hits = 0;
    let mut result = json!({"status":res.status,"ok":(200..300).contains(&res.status),"url":url,"contentType":res.content_type});
    Masks::redact_strings(&mut result, |s| masks.redact_counted(s, &mut hits));
    let cut = !head && (res.truncated || res.text.len() > MAX);
    let mut text = String::new();
    if !head {
        let mut stream = masks.stream();
        let end = res.text.floor_char_boundary(res.text.len().min(MAX));
        text = stream.push(&res.text[..end]);
        if cut {
            stream.discard()
        } else {
            text.push_str(&stream.flush());
        }
        hits += stream.count;
        if HTML.is_match(&res.content_type) {
            let plain = readable(&text);
            let mut stream = masks.stream();
            text = stream.push(&plain);
            if cut {
                stream.discard()
            } else {
                text.push_str(&stream.flush());
            }
            hits += stream.count;
        }
    }
    let n = text.encode_utf16().count();
    result["text"] = json!(prefix(&text, max));
    result["totalChars"] = json!(n);
    result["truncated"] = json!(cut || n > max);
    if hits > 0 {
        result["masked"] = json!(hits);
    }
    result
}
