//! Pure stop-reason classification and display formatting shared by team turns,
//! status views, and collaboration cards. Aligned with `shared/cli-agents.ts`
//! (`modelFailureReason`) and `shared/cli-team.ts` (`cliTeamStopReason`).
use crate::domains::cli_sessions::{REPORTING_ZONE, supervision};
use regex::Regex;
use serde_json::{Value, json};
use std::sync::LazyLock;

const MAX_RESET_WINDOW_MS: i64 = 7 * 86_400_000;

macro_rules! re {
    ($pattern:literal) => {{
        static RE: LazyLock<Regex> =
            LazyLock::new(|| Regex::new($pattern).expect("team stop pattern"));
        &*RE
    }};
}

fn http_status(raw: &str) -> Option<u16> {
    let caps = re!(r"(?i)\((\d{3})\)|HTTP\s+(\d{3})|\bstatus[:\s]+(\d{3})\b").captures(raw)?;
    (1..=3)
        .find_map(|i| caps.get(i))
        .and_then(|m| m.as_str().parse::<u16>().ok())
}

fn is_model_error_shape(raw: &str) -> bool {
    let api_prefixed = re!(
        r"(?i)^(?:api error|api_error)\b|request rejected|overloaded_error|rate_limit_error|authentication_error|invalid_request_error|\bHTTP\s+[45]\d\d\b"
    )
    .is_match(raw);
    let bare_transport_or_server = !raw.starts_with('{')
        && re!(
            r"(?i)\b(?:connection (?:error|reset|closed|lost|refused|timed out)|fetch failed|premature close|stream disconnected|socket hang up|terminated|internal server error|bad gateway|service unavailable|gateway timeout|too many requests|rate[\s_-]?limit(?:ed| exceeded)?|request timed out|timed out|overloaded|econnreset|econnrefused|econnaborted|etimedout|enotfound|eai_again|epipe)\b"
        )
        .is_match(raw);
    api_prefixed || bare_transport_or_server
}

fn is_quota(raw: &str) -> bool {
    supervision::usage_limit(raw)
        || re!(
            r"(?i)\b(?:resource_exhausted|credit|credits|billing|balance|insufficient[\s_-]?(?:quota|balance|credit|funds))\b|余额"
        )
        .is_match(raw)
}

fn is_proxy_403(raw: &str, status: Option<u16>) -> bool {
    status == Some(403) && re!(r"(?i)request not allowed").is_match(raw)
}

fn is_auth(raw: &str, status: Option<u16>) -> bool {
    if is_proxy_403(raw, status) {
        return false;
    }
    matches!(status, Some(401 | 403))
        || re!(
            r"(?i)\b(?:authentication(?:_error)?|unauthenticated|unauthori[sz]ed|invalid_grant|invalid[\s_-]?api[\s_-]?key|api[\s_-]?key|forbidden|access[\s_-]?denied|token[\s_-]?expired|oauth|sign[\s-]?in|not logged in)\b|登录失效|未登录|重新登录|登录\s*Google|密钥无效|密钥错误|没有权限|权限不足|认证失败"
        )
        .is_match(raw)
}

fn is_network(raw: &str, status: Option<u16>) -> bool {
    is_proxy_403(raw, status)
        || matches!(status, Some(408 | 429 | 500 | 502 | 503 | 504 | 529))
        || re!(
            r"(?i)\b(?:rate[\s_-]?limit(?:ed|_error| exceeded)?|too many requests|overloaded(?:_error)?|service unavailable|temporarily unavailable|bad gateway|gateway timeout|internal server error|request timed out|timed out|timeout|connection (?:error|reset|closed|lost|refused|timed out)|fetch failed|premature close|stream disconnected|socket hang up|network(?: error)?|econnreset|econnrefused|econnaborted|etimedout|enotfound|eai_again|epipe)\b|连接不上|网络错误|网络连接|响应超时|请求超时|请求太频繁|限流|暂时不可用"
        )
        .is_match(raw)
}

/// Format an instant in the shared workspace reporting timezone (`Asia/Shanghai`).
pub fn format_reset_clock(at: i64) -> Option<String> {
    let wall = REPORTING_ZONE.wall(at).ok()?;
    Some(format!("{:02}:{:02}", wall.hour(), wall.minute()))
}

/// Extract a bounded future reset instant from a provider quota message.
pub fn reset_time(raw: &str, now: i64) -> Option<i64> {
    let at = supervision::reset_time(raw, now)?;
    let delta = at.checked_sub(now)?;
    (delta > 0 && delta <= MAX_RESET_WINDOW_MS).then_some(at)
}

/// Build the user-facing stop reason JSON (`{ kind, text, resetsAt? }`).
pub fn classify(raw: &str, now: i64, crashed: bool, no_report: bool) -> Option<Value> {
    if no_report {
        return Some(json!({"kind": "no_report", "text": "停下后没有汇报"}));
    }
    let text = raw.trim();
    if text.is_empty() {
        return crashed.then(|| json!({"kind": "crashed", "text": "会话异常退出"}));
    }
    if is_quota(text) {
        let resets_at = reset_time(text, now);
        let display = match resets_at.and_then(format_reset_clock) {
            Some(clock) => format!("额度用完，约 {clock} 恢复"),
            None => "额度用完".into(),
        };
        let mut out = json!({"kind": "quota", "text": display});
        if let Some(at) = resets_at {
            out["resetsAt"] = at.into();
        }
        return Some(out);
    }
    let status = http_status(text);
    if is_auth(text, status) {
        return Some(json!({"kind": "auth", "text": "登录失效"}));
    }
    if is_network(text, status) {
        return Some(json!({"kind": "network", "text": "网络连接中断"}));
    }
    if crashed || is_model_error_shape(text) {
        return Some(json!({"kind": "crashed", "text": "会话异常退出"}));
    }
    None
}

/// Render a persisted `stop_json` value into the canonical Chinese display line
/// shared by `nex status`, collaboration cards, collaboration panels, and lead notices.
pub fn display(reason: &Value) -> String {
    let text = reason["text"].as_str().unwrap_or_default();
    if reason["kind"] == "quota"
        && !text.contains("恢复")
        && let Some(clock) = reason["resetsAt"].as_i64().and_then(format_reset_clock)
    {
        return format!("{text}，约 {clock} 恢复");
    }
    text.to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_stop_reason_fixture_matches_contract() {
        let fixture: Value = serde_json::from_str(include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../../shared/cli-team-stop-cases.json"
        )))
        .expect("shared fixture");
        let now = fixture["now"].as_i64().unwrap();
        for case in fixture["cases"].as_array().unwrap() {
            let name = case["name"].as_str().unwrap();
            let raw = case["raw"].as_str().unwrap();
            let crashed = case["crashed"].as_bool().unwrap();
            let no_report = case["noReport"].as_bool().unwrap();
            let actual = classify(raw, now, crashed, no_report);
            let expected = if case["expected"].is_null() {
                None
            } else {
                Some(case["expected"].clone())
            };
            assert_eq!(actual, expected, "case {name}: {raw}");
            if let Some(val) = &actual {
                assert_eq!(
                    display(val),
                    val["text"].as_str().unwrap(),
                    "display idempotence {name}"
                );
            }
        }
    }

    #[test]
    fn display_formats_legacy_short_quota_text_in_reporting_zone() {
        // 2026-01-01T15:00:00Z = 2026-01-01 23:00 Asia/Shanghai
        let v = json!({"kind": "quota", "text": "额度用完", "resetsAt": 1767279600000_i64});
        assert_eq!(display(&v), "额度用完，约 23:00 恢复");
    }
}
