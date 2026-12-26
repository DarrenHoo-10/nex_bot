use super::*;
use regex::Regex;
use ring::hmac;
use serde::Serialize;
use std::net::IpAddr;
use std::sync::LazyLock;
use url::Url;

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
    if let Ok(ip) = host.parse() {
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
    if answers.is_empty() || !answers.iter().copied().all(public) {
        return Err(invalid("不允许访问本机或私有网络地址"));
    }
    Ok(answers)
}
/// A transport must connect only to these answers with the original TLS name and no redirects.
pub struct Post<'a> {
    pub url: &'a Url,
    pub addresses: Vec<IpAddr>,
    pub raw: &'a [u8],
    pub signature: String,
}
pub struct Fetch<'a> {
    pub url: &'a Url,
    pub addresses: Vec<IpAddr>,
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
    fn fetch<'a>(&'a self, request: Fetch<'a>) -> Pending<'a, Received>;
    fn resolve<'a>(&'a self, host: &'a str) -> Pending<'a, Vec<IpAddr>>;
    fn post<'a>(&'a self, request: Post<'a>) -> Pending<'a, u16>;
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
    let next = address(
        current
            .join(location)
            .map_err(|_| invalid("重定向地址无效"))?
            .as_str(),
        false,
    )?;
    if current.scheme() == "https" && next.scheme() == "http" {
        return Err(invalid("不允许从 HTTPS 降级重定向到 HTTP"));
    }
    let cross = next.origin() != current.origin();
    if secret && cross {
        return Err(invalid("带密钥的请求不允许跨源重定向"));
    }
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
    let keep = !convert && args.get("body").is_some() && !matches!(method.as_str(), "GET" | "HEAD");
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
    static TAGS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new("(?is)<script[^>]*>.*?</script>|<style[^>]*>.*?</style>|<[^>]*>")
            .expect("constant")
    });
    TAGS.replace_all(s, " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
        .replace("&nbsp;", " ")
}
