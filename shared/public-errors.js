/** Only for failure fields. Never inspect user input or successful model output. */
export const SERVICE_BUSY = "模型服务暂时繁忙，请稍后再试。";
export const TASK_FAILED = "任务未能完成，请稍后再试。";
export const REQUEST_FAILED = "操作失败，请稍后重试";
const technical = [
    /[{}\r\n]|^\s*\[|<\/?[a-z!]|https?:\/\/|(?:[a-z]:\\|\/(?:home|users|var|tmp|opt|usr|etc|srv|app)\/)/i,
    /\b(?:bearer|authorization|cookie|traceback|stack trace|exception|request[_ -]?id|x-api-key|sqlite\w*|errno|ECONN\w*|ENOTFOUND|ETIMEDOUT|ERR_[A-Z_]+|[a-z]+Error)\b/i,
    /(?:api[_ -]?key|token|secret|password|authorization|cookie|密钥|令牌|请求地址|错误代码|服务响应|错误堆栈|原始响应)\s*[:=：]/i,
    /(?:sk-|ghp_|github_pat_)[\w-]{6,}|[\w-]{40,}|(?:\d{1,3}\.){3}\d{1,3}|\bat .+:\d+:\d+/i,
    /unexpected token|not valid json|json\.parse|cannot read propert|is not a function|failed to execute|\b(?:SELECT|INSERT|DELETE|UPDATE)\b.+\b(?:FROM|INTO|WHERE|SET)\b/i,
];
function unsafeErrorDetail(text) {
    return text.length > 320 || technical.some(pattern => pattern.test(text));
}
// The SDK may throw a string, an Error, or a provider envelope. Read bounded
// fields for classification only. A provider's message is never UI copy.
function diagnostic(value) {
    if (typeof value === "string")
        return value.slice(0, 4096);
    if (!value || typeof value !== "object")
        return "";
    const record = value;
    const nested = record.error && typeof record.error === "object" ? record.error : undefined;
    return [record.type, record.code, record.status, record.message, record.error, nested?.type, nested?.code, nested?.message]
        .filter((item) => typeof item === "string" || typeof item === "number")
        .map(item => String(item).slice(0, 1024)).join(" ");
}
export function publicFailureText(value, fallback = REQUEST_FAILED) {
    const text = (value instanceof Error ? value.message : typeof value === "string" ? value : "").trim();
    const raw = diagnostic(value);
    if (/service_unavailable_error|overloaded(?:_error)?|server (?:is )?busy|temporarily unavailable|internal server error|bad gateway|service unavailable|\b529\b/i.test(raw))
        return SERVICE_BUSY;
    if (/insufficient_quota|usage limit reached|insufficient[_ ](?:balance|credits)|billing_error|credit balance is too low/i.test(raw))
        return "模型服务额度不足，请检查账户余额或更换模型。";
    if (/rate[_ -]?limit|too many requests|\b429\b/i.test(raw))
        return "请求太频繁，请稍后再试。";
    if (/context_length_exceeded|context window exceeded|prompt is too long|maximum context length/i.test(raw))
        return "内容超出模型上下文长度，请缩短内容后重试。";
    if (/authentication_error|invalid[_ ]api[_ ]key|permission_error|incorrect api key/i.test(raw))
        return "模型服务鉴权失败，请检查密钥和模型权限。";
    if (/模型服务返回 404|model_not_found|model .*does not exist/i.test(raw))
        return "找不到模型，请检查模型名称和服务地址。";
    if (/模型服务连接超时|gateway timeout|timeout|timed out|ETIMEDOUT|\b(?:408|504)\b/i.test(raw))
        return "服务响应超时，请稍后重试";
    if (/^模型服务(?:连接失败|域名解析失败|TLS |服务拒绝连接|连接被服务端中断|请求端口)|\b5\d\d\b\s*:?\s*\{|ECONN(?:RESET|REFUSED|ABORTED)|ENOTFOUND|EAI_AGAIN|EPIPE|socket hang up|connection (?:error|reset|closed|lost|refused)|premature close|stream disconnected|fetch failed|\bterminated\b/i.test(raw))
        return "模型连接异常";
    if (/failed to fetch|networkerror|network request failed|load failed/i.test(raw))
        return "网络连接失败，请检查网络后重试";
    if (text === "[已遗忘]")
        return text;
    // Keep concise product guidance, including validation and recovery actions.
    // Unknown SDK strings, stack traces, HTML and partial JSON use the fallback.
    if (!text || unsafeErrorDetail(text) || !/[\u3400-\u9fff]/.test(text) || /^(?:\d{3}\b|(?:api )?error\b|data:)/i.test(text))
        return fallback;
    return text;
}
/** Preserve the app-generated title when projecting historical error reports. */
export function taskFailureParts(value) {
    const match = /^((?:定时任务|后台任务)「[^\r\n]{1,200}」)\s*/.exec(value);
    const title = match && !unsafeErrorDetail(match[1]) ? match[1] : "";
    const reason = publicFailureText(value.slice(match?.[0].length ?? 0), TASK_FAILED);
    return { title, reason, stopped: /^(?:用户取消|已取消|已停止|任务已取消|任务已停止|已中断|你已停止)/.test(reason) };
}
export function publicTaskFailure(value) {
    const { title, reason } = taskFailureParts(value);
    return title ? title + "\n" + reason : reason;
}
/** Old compact snapshots had no message kind. Only recognize a framed error
 * envelope there, without interpreting arbitrary code pasted in a chat. */
export function messagePreviewText(value, kind) {
    const legacy = !kind && /^(?:定时任务|后台任务)「[^\r\n]{1,200}」\s*(?:\d{3}\s*:?\s*)?\{\s*"(?:type"\s*:\s*"error"|error"\s*:)/.test(value);
    return kind === "error" || legacy ? publicTaskFailure(value) : value;
}
/** Only these machine signals are consumed by the account-switch confirmation flow. */
export function isSwitchSignal(value) {
    return /^(?:session_busy|handoff_start_unknown(?::[a-z0-9_-]{1,128})?)$/i.test(value);
}
/** The line for a failed HTTP status when the server sent no wording of its own. */
export function httpErrorText(status) {
    if (status === 0)
        return "网络连接失败，请检查网络后重试";
    if (status === 401)
        return "登录已过期，请重新登录";
    if (status === 403)
        return "没有权限执行这个操作";
    if (status === 404)
        return "当前服务版本不支持这个功能";
    if (status === 408 || status === 504)
        return "服务响应超时，请稍后重试";
    if (status === 413)
        return "内容太大，无法发送";
    if (status === 429)
        return "请求太频繁，请稍后再试";
    if (status === 502 || status === 503)
        return "服务暂时不可用，可能正在更新，请稍后重试";
    if (status >= 500)
        return "服务出错了，请稍后重试";
    return "请求失败，请稍后重试";
}
