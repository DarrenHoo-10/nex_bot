use crate::domains::vault::Masks;
use regex::Regex;
use serde_json::Value;
use std::sync::LazyLock;

// auto-approval.ts checks the raw string in addition to shared/redact.ts.
// JS word boundaries are ASCII, even alongside non-ASCII surrounding text.
static DIRECT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
    r#"(?i)(?-u:\{\{secret:|\bsec_[a-z2-7]{12}\.)|-----[^\n]*(?-u:PRIVATE KEY)|(?-u:bearer)\s+\S+|(?:(?-u:password|passwd|token|secret|api[_ -]?key|cookie|authorization)|验证码|密码|口令|密钥)["']?\s*[:=：]\s*["']?\S+|(?-u:\bsk-[\w-]{16,})"#
).expect("direct credentials")
});
static TEXT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
    r#"(?-u:\b(?:sk-[\w-]{16,}|xai-[\w-]{20,}|gsk_[A-Za-z0-9]{40,}|csk-[A-Za-z0-9]{32,}|hf_[A-Za-z0-9]{30,}|gh[pousr]_[A-Za-z0-9]{20,}|github_pat_\w{20,}|xox[abposr]-[A-Za-z0-9-]{20,}|AKIA[0-9A-Z]{16}\b|AIza[\w-]{30,}|npm_[A-Za-z0-9]{20,}|eyJ[\w-]{8,}\.[\w-]{8,}\.[\w-]{8,}\b))|"#,
    r#"(?-u:\bBearer)\s+[A-Za-z0-9._~+/=-]{12,}|-----BEGIN [A-Z ]*PRIVATE KEY-----(?s:.*?)-----END [A-Z ]*PRIVATE KEY-----|"#,
    r#"(?i)(?-u:\b[a-z][a-z0-9+.-]*)://[^\s/:@'"]+:[^\s/@'"«»]+@|"#,
    r#"(?-u:\b(?:[a-z0-9_-]*_)?(?:api[_-]?key|secret|token|password|passwd|authorization|auth[_-]?token|access[_-]?key|private[_-]?key)s?)["']?\s*[=:]\s*(?:[a-z0-9._~+/=-]{8,}|"[a-z0-9._~+/=-]{8,}"|'[a-z0-9._~+/=-]{8,}')|"#,
    r#"(?-u:\b[a-z][a-z0-9_-]*[_-]keys?)=(?:[a-z0-9._~+/=-]+|"[a-z0-9._~+/=-]+"|'[a-z0-9._~+/=-]+')|"#,
    r#"--(?-u:token|password|passwd|api-key|apikey|secret|access-key|auth-token)(?:=|\s+)(?:[a-z0-9._~+/=]|"[a-z0-9._~+/=][a-z0-9._~+/=-]*"|'[a-z0-9._~+/=][a-z0-9._~+/=-]*')"#
)).expect("redactSecretsInText")
});
static DEVICE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?-u:\bom[dg]_[\w-]{43})").expect("device"));
static NAME: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i-u:token|secret|password|passwd|apikey|api_key|authorization|(^|[_.-])keys?$|^omb_(gate_upstream|remote_mcp_server)$)").expect("key name")
});
static MARKER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^«redacted [0-9]+ chars»$").expect("already masked"));

fn redact_text(s: &str) -> bool {
    s.encode_utf16().take(8).count() == 8 && (TEXT.is_match(s) || device_credential(s))
}
fn device_credential(s: &str) -> bool {
    // A rejected candidate can contain the start of the next valid token.
    let mut at = 0;
    while let Some(m) = DEVICE.find_at(s, at) {
        if s.as_bytes()
            .get(m.end())
            .is_none_or(|b| !b.is_ascii_alphanumeric() && !b"_-".contains(b))
        {
            return true;
        }
        at = m.start() + 1;
    }
    false
}
fn named(name: &str, s: &str) -> bool {
    NAME.is_match(name) && !MARKER.is_match(s)
}
fn sensitive_json(v: &Value, depth: usize) -> bool {
    match v {
        Value::String(s) => redact_text(s),
        _ if depth > 12 => false,
        Value::Array(a) => a.iter().any(|item| {
            if let (Some(name), Some(s)) = (
                item.get("name").and_then(Value::as_str),
                item.get("value").and_then(Value::as_str),
            ) {
                return named(name, s) || redact_text(s);
            }
            sensitive_json(item, depth + 1)
        }),
        Value::Object(m) => m
            .iter()
            .any(|(k, x)| x.as_str().is_some_and(|s| named(k, s)) || sensitive_json(x, depth + 1)),
        _ => false,
    }
}
pub fn sensitive(s: &str) -> bool {
    DIRECT.is_match(s)
        || redact_text(s)
        || (s.trim_start().starts_with(['[', '{'])
            && serde_json::from_str(s).is_ok_and(|v| sensitive_json(&v, 0)))
}

pub fn excerpt(text: &str, limit: usize, masks: &Masks) -> String {
    if sensitive(text) || masks.contains(text) {
        "[敏感内容已省略]".into()
    } else {
        super::review::clip(text, limit)
    }
}

// shared/secrets.ts secretRefsIn also inspects decoded object keys, and rejects
// excessive nesting. The raw template marker stays app-only even if incomplete.
fn reference(s: &str) -> bool {
    static TOKEN: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^sec_[a-z2-7]{12}\.[a-z][a-z0-9_]{0,31}").expect("vault reference")
    });
    let boundary = |b: &u8| !b.is_ascii_lowercase() && !b.is_ascii_digit() && *b != b'_';
    s.match_indices("sec_").any(|(i, _)| {
        s.as_bytes()[..i].last().is_none_or(boundary)
            && TOKEN
                .find(&s[i..])
                .is_some_and(|m| s.as_bytes().get(i + m.end()).is_none_or(boundary))
    })
}
fn refs(v: &Value, depth: usize) -> bool {
    depth > 32
        || match v {
            Value::String(s) => reference(s),
            Value::Array(a) => a.iter().any(|x| refs(x, depth + 1)),
            Value::Object(m) => m.iter().any(|(k, x)| reference(k) || refs(x, depth + 1)),
            _ => false,
        }
}
pub fn app_only(tool: &str, args: &str, blocked: bool) -> bool {
    blocked
        || tool.starts_with("secret.")
        || tool.starts_with("plan.")
        || args.contains("{{secret:")
        || serde_json::from_str(args).map_or(true, |v| refs(&v, 0))
}
