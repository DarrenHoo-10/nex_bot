mod timing;
use regex::Regex;
use std::sync::OnceLock;
pub use timing::*;

/// Only a known transient failure may generate a new continue command.
/// A transport timeout of the previous command is never a turn event.
pub fn backoff(error: &str, attempt: i64) -> Option<i64> {
    if !(1..=3).contains(&attempt) {
        return None;
    }
    static PATTERNS: OnceLock<[Regex; 3]> = OnceLock::new();
    let [stop,rate,transient]=PATTERNS.get_or_init(||[
 r"(?i)usage limit|limit reached|(?:reached|hit) your .{0,30}limit|quota|(?:5|five)[\s-]hour limit|weekly limit|额度|用量|使用上限|次数上限|unauthori[sz]ed|\b40[01234]\b|invalid[\s_-]?api[\s_-]?key|invalid[\s_-]?request|bad request|model[\s_-]?not[\s_-]?found|authentication|credit balance|billing|insufficient|prompt is too long|context (?:length|window)|content policy|permission denied|拒绝了当前网络|检查代理|余额|欠费|鉴权|认证|无效|上下文",
 r"(?i)rate[\s_-]?limit|too many requests|\b429\b|限流|频率",
 r"(?i)overloaded|\b5\d\d\b|timeout|timed out|ETIMEDOUT|ECONNRESET|ECONNREFUSED|ECONNABORTED|EPIPE|EAI_AGAIN|network|socket|fetch failed|premature close|stream disconnected|\bterminated\b|connection (?:error|reset|closed|lost)|temporar|unavailable|bad gateway|gateway timeout|service error|internal server error|server error|超时|网络|连接|暂时|繁忙|过载"
 ].map(|p|Regex::new(p).expect("constant matcher")));
    if stop.is_match(error) {
        return None;
    }
    let base = if rate.is_match(error) {
        60000
    } else if transient.is_match(error) {
        15000
    } else {
        return None;
    };
    Some(base << (attempt - 1))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bounded_retry() {
        assert_eq!(backoff("overloaded", 1), Some(15000));
        assert_eq!(backoff("429", 3), Some(240000));
        assert_eq!(backoff("invalid api key: network", 1), None);
        assert_eq!(backoff("quota", 1), None);
        assert_eq!(backoff("network", 4), None);
    }
}
