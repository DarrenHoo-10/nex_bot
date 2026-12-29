//! Mirrors the string case of shared/public-errors.ts. Treat diagnostic strings
//! only as classifiers; never interpolate them into an error message.
use regex::RegexSet;
use std::sync::LazyLock;

pub(super) fn http_text(status: u16) -> &'static str {
    match status {
        401 => "登录已过期，请重新登录",
        403 => "没有权限执行这个操作",
        404 => "当前服务版本不支持这个功能",
        408 | 504 => "服务响应超时，请稍后重试",
        413 => "内容太大，无法发送",
        429 => "请求太频繁，请稍后再试",
        502 | 503 => "服务暂时不可用，可能正在更新，请稍后重试",
        500.. => "服务出错了，请稍后重试",
        _ => "请求失败，请稍后重试",
    }
}

pub(super) fn switch_signal(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    matches!(lower.as_str(), "session_busy" | "handoff_start_unknown")
        || lower
            .strip_prefix("handoff_start_unknown:")
            .is_some_and(|id| {
                (1..=128).contains(&id.len())
                    && id
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-')
            })
}

const RULES: &[(&str, &str)] = &[
    (
        r"service_unavailable_error|overloaded(_error)?|server (is )?busy|temporarily unavailable|internal server error|bad gateway|service unavailable|(?-u:\b529\b)",
        "模型服务暂时繁忙，请稍后再试。",
    ),
    (
        r"insufficient_quota|usage limit reached|insufficient[_ ](balance|credits)|billing_error|credit balance is too low",
        "模型服务额度不足，请检查账户余额或更换模型。",
    ),
    (
        r"rate[_ -]?limit|too many requests|(?-u:\b429\b)",
        "请求太频繁，请稍后再试。",
    ),
    (
        r"context_length_exceeded|context window exceeded|prompt is too long|maximum context length",
        "内容超出模型上下文长度，请缩短内容后重试。",
    ),
    (
        r"authentication_error|invalid[_ ]api[_ ]key|permission_error|incorrect api key",
        "模型服务鉴权失败，请检查密钥和模型权限。",
    ),
    (
        r"模型服务返回 404|model_not_found|model .*does not exist",
        "找不到模型，请检查模型名称和服务地址。",
    ),
    (
        r"模型服务连接超时|gateway timeout|timeout|timed out|ETIMEDOUT|(?-u:\b(408|504)\b)",
        "服务响应超时，请稍后重试",
    ),
    (
        r"^模型服务(连接失败|域名解析失败|TLS |服务拒绝连接|连接被服务端中断|请求端口)|(?-u:\b5\d\d\b)\s*:?\s*\{|ECONN(RESET|REFUSED|ABORTED)|ENOTFOUND|EAI_AGAIN|EPIPE|socket hang up|connection (error|reset|closed|lost|refused)|premature close|stream disconnected|fetch failed|(?-u:\bterminated\b)",
        "模型连接异常",
    ),
    (
        r"failed to fetch|networkerror|network request failed|load failed",
        "网络连接失败，请检查网络后重试",
    ),
];

const UNSAFE_DETAIL: &[&str] = &[
    r"[{}\r\n]|^\s*\[|</?[a-z!]|https?://|[a-z]:\\|/(home|users|var|tmp|opt|usr|etc|srv|app)/",
    r"(?-u:\b(bearer|authorization|cookie|traceback|stack trace|exception|request[_ -]?id|x-api-key|sqlite\w*|errno|ECONN\w*|ENOTFOUND|ETIMEDOUT|ERR_[A-Z_]+|[a-z]+Error)\b)",
    r"(api[_ -]?key|token|secret|password|authorization|cookie|密钥|令牌|请求地址|错误代码|服务响应|错误堆栈|原始响应)\s*[:=：]",
    r"(?-u:\bat) .+:\d+:\d+",
    r"(?-u:(sk-|ghp_|github_pat_)[\w-]{6,}|[\w-]{40,}|(\d{1,3}\.){3}\d{1,3})",
    r"unexpected token|not valid json|json\.parse|cannot read propert|is not a function|failed to execute|(?-u:\b(SELECT|INSERT|DELETE|UPDATE)\b).+(?-u:\b(FROM|INTO|WHERE|SET)\b)",
    r"^(?-u:\d{3}\b|(api )?error\b|data:)",
];

static FILTER: LazyLock<Option<RegexSet>> = LazyLock::new(|| {
    let patterns = RULES
        .iter()
        .map(|r| r.0)
        .chain(UNSAFE_DETAIL.iter().copied());
    regex::RegexSetBuilder::new(patterns)
        .case_insensitive(true)
        .build()
        .ok()
});

pub(super) fn public_text<'a>(value: &'a str, fallback: &'a str) -> &'a str {
    let text = value.trim();
    let Some(filter) = FILTER.as_ref() else {
        return fallback;
    };
    let mut units = 0;
    let end = value
        .char_indices()
        .find_map(|(i, c)| {
            units += c.len_utf16();
            (units > 4096).then_some(i)
        })
        .unwrap_or(value.len());
    if let Some(index) = filter.matches(&value[..end]).iter().next()
        && let Some((_, message)) = RULES.get(index)
    {
        return message;
    }
    if text == "[已遗忘]" {
        return text;
    }
    if text.encode_utf16().count() > 320
        || !text.chars().any(|c| ('\u{3400}'..='\u{9fff}').contains(&c))
        || filter.is_match(text)
    {
        return fallback;
    }
    text
}

pub fn task_failure(value: &str) -> String {
    let mut reason = value;
    let mut title = "";
    if (value.starts_with("定时任务「") || value.starts_with("后台任务「"))
        && let Some((prefix, rest)) = value.split_once('」')
        && (1..=200).contains(&prefix.chars().skip(5).count())
        && !prefix.contains(['\r', '\n'])
    {
        reason = rest.trim_start();
        let candidate = &value[..value.len() - rest.len()];
        if public_text(candidate, "") == candidate {
            title = candidate;
        }
    }
    let text = public_text(reason, "任务未能完成，请稍后再试。");
    if title.is_empty() {
        text.to_owned()
    } else {
        format!("{title}\n{text}")
    }
}

/// Mirrors `publicToolFailure` in `server/personal-os/model-errors.ts`.
pub fn tool_failure(raw: &str) -> String {
    const FALLBACK: &str = "操作未能完成，请稍后再试。";
    let Ok(parsed) = serde_json::from_str::<serde_json::Value>(raw) else {
        return public_text(raw, FALLBACK).to_owned();
    };
    let detail = parsed
        .as_object()
        .and_then(|o| {
            o.get("error")
                .filter(|v| !v.is_null())
                .or_else(|| o.get("message").filter(|v| !v.is_null()))
        })
        .unwrap_or(&parsed);
    if let Some(text) = detail.as_str() {
        return public_text(text, FALLBACK).to_owned();
    }
    if let Some(obj) = detail.as_object() {
        let nested = obj.get("error").and_then(|v| v.as_object());
        let mut diag = String::new();
        for value in [
            obj.get("type"),
            obj.get("code"),
            obj.get("status"),
            obj.get("message"),
            obj.get("error"),
            nested.and_then(|n| n.get("type")),
            nested.and_then(|n| n.get("code")),
            nested.and_then(|n| n.get("message")),
        ]
        .into_iter()
        .flatten()
        {
            let piece = match value {
                serde_json::Value::String(s) => s.as_str().to_owned(),
                serde_json::Value::Number(n) => n.to_string(),
                _ => continue,
            };
            if !diag.is_empty() {
                diag.push(' ');
            }
            let mut units = 0;
            let end = piece
                .char_indices()
                .find_map(|(i, c)| {
                    units += c.len_utf16();
                    (units > 1024).then_some(i)
                })
                .unwrap_or(piece.len());
            diag.push_str(&piece[..end]);
        }
        if let Some(filter) = FILTER.as_ref()
            && let Some(index) = filter.matches(&diag).iter().next()
            && let Some((_, message)) = RULES.get(index)
        {
            return (*message).to_owned();
        }
    }
    FALLBACK.to_owned()
}
