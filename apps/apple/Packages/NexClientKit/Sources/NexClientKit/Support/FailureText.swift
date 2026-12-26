import Foundation

/// Display-only protection for older Cores and cached error rows. Successful
/// messages, including code and quoted error responses, bypass this formatter.
public enum FailureText {
    private static func matches(_ text: String, _ pattern: String) -> Bool {
        text.range(of: pattern, options: [.regularExpression, .caseInsensitive]) != nil
    }

    public static func isSwitchSignal(_ text: String) -> Bool {
        matches(text, #"^(?:session_busy|handoff_start_unknown(?::[a-z0-9_-]{1,128})?)$"#)
    }

    private static func technical(_ text: String) -> Bool {
        text.count > 320 || matches(text, #"(?:api[_ -]?key|token|secret|password|authorization|cookie)\s*[:=：]|\b(?:SELECT|INSERT|DELETE|UPDATE)\b.+\b(?:FROM|INTO|WHERE|SET)\b"#) || matches(text, #"[\r\n{}]|^\s*\[|</?[a-z!]|https?://|[a-z]:\\|/(?:home|users|var|tmp|opt|usr|etc|srv|app)/|\b(?:bearer|authorization|cookie|traceback|exception|request[_ -]?id|api[_ -]?key\s*[:=]|token\s*[:=]|password\s*[:=]|secret\s*[:=]|sqlite\w*|errno|ECONN\w*|ENOTFOUND|ETIMEDOUT|ERR_[A-Z_]+|[a-z]+Error)\b|(?:密钥|令牌|请求地址|错误代码|服务响应|错误堆栈|原始响应)\s*[:：]|(?:sk-|ghp_|github_pat_)[\w-]{6,}|[\w-]{40,}|(?:\d{1,3}\.){3}\d{1,3}"#)
    }

    public static func message(_ value: String, fallback: String = "任务未能完成，请稍后再试。") -> String {
        let text = String(value.prefix(4096)).trimmingCharacters(in: .whitespacesAndNewlines)
        if matches(text, #"service_unavailable_error|overloaded|server (?:is )?busy|temporarily unavailable|internal server error|bad gateway|service unavailable|\b529\b"#) { return "模型服务暂时繁忙，请稍后再试。" }
        if matches(text, #"insufficient_quota|usage limit reached|insufficient[_ ](?:balance|credits)|billing_error|credit balance is too low"#) { return "模型服务额度不足，请检查账户余额或更换模型。" }
        if matches(text, #"rate[_ -]?limit|too many requests|\b429\b"#) { return "请求太频繁，请稍后再试。" }
        if matches(text, #"context_length_exceeded|context window exceeded|prompt is too long|maximum context length"#) { return "内容超出模型上下文长度，请缩短内容后重试。" }
        if matches(text, #"authentication_error|invalid[_ ]api[_ ]key|permission_error|incorrect api key"#) { return "模型服务鉴权失败，请检查密钥和模型权限。" }
        if matches(text, #"模型服务返回 404|model_not_found|model .*does not exist"#) { return "找不到模型，请检查模型名称和服务地址。" }
        if matches(text, #"模型服务连接超时|gateway timeout|timeout|timed out|ETIMEDOUT|\b(?:408|504)\b"#) { return "服务响应超时，请稍后重试" }
        if matches(text, #"^模型服务(?:连接失败|域名解析失败|TLS |服务拒绝连接|连接被服务端中断|请求端口)|\b5\d\d\b\s*:?\s*\{|ECONN(?:RESET|REFUSED|ABORTED)|ENOTFOUND|EAI_AGAIN|EPIPE|socket hang up|connection (?:error|reset|closed|lost|refused)|premature close|stream disconnected|fetch failed|\bterminated\b"#) { return "模型连接异常" }
        if matches(text, #"failed to fetch|networkerror|network request failed|load failed"#) { return "网络连接失败，请检查网络后重试" }
        if text == "[已遗忘]" { return text }
        guard !technical(text), matches(text, #"[\u3400-\u9fff]"#),
              !matches(text, #"^(?:\d{3}\b|(?:api )?error\b|data:)"#) else { return fallback }
        return text
    }

    public static func preview(_ value: String, kind: String?) -> String {
        if kind == "error" { return report(value) }
        if kind == nil, matches(String(value.prefix(320)), #"^(?:定时任务|后台任务)「[^\r\n]{1,200}」\s*(?:\d{3}\s*:?\s*)?\{\s*"(?:type"\s*:\s*"error"|error"\s*:)"#) {
            return report(value)
        }
        return value
    }

    public static func report(_ value: String) -> String {
        guard let range = value.range(of: #"^(?:定时任务|后台任务)「[^\r\n]{1,200}」"#, options: .regularExpression) else {
            return message(value)
        }
        let title = String(value[range])
        let body = message(String(value[range.upperBound...]))
        return technical(title) ? body : title + "\n" + body
    }
}
