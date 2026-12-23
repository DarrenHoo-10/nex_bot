import { modelFailureReason } from "../../shared/cli-agents.ts";
import { publicFailureText, publicTaskFailure } from "../../shared/public-errors.ts";
export const MODEL_CONNECTION_FAILURE = "模型连接异常";
/** Only surface known causes. The combined error can include model IDs, URLs and untrusted response text. */
export function compactionFailureReason(error) {
    const detail = error instanceof Error ? error.message : '';
    const statuses = new Set(Array.from(detail.matchAll(/模型服务返回 ([45]\d{2})\b/g), match => match[1]));
    if (statuses.size)
        return `模型服务返回 HTTP ${[...statuses].join('、')}`;
    if (/模型整理未完整结束|压缩输出被截断/.test(detail))
        return '模型未返回完整摘要';
    if (detail.includes('待整理内容超出模型窗口'))
        return '待整理内容超出压缩模型窗口';
    if (detail.includes('摘要未缩小'))
        return '摘要未能缩短原文';
    if (detail.includes('段落档案无效'))
        return '模型返回的段落档案无效';
    if (/timeout|timed out/i.test(detail))
        return '模型服务超时';
    if (detail.includes('fetch failed'))
        return MODEL_CONNECTION_FAILURE;
    return '';
}
/** Works for old reports and unprefixed SDK failures as well as HTTP errors. */
export const publicModelFailure = publicTaskFailure;
export function publicTask(row) {
    return (row.status === "failed" || row.status === "rejected") && typeof row.result_summary === "string"
        ? { ...row, result_summary: publicModelFailure(row.result_summary) } : row;
}
/** Keep the failed delegation's identity and status while replacing its result. */
export function publicDelegation(row) {
    if (row.status !== "failed" || typeof row.result !== "string")
        return row;
    let summary;
    try {
        summary = JSON.parse(row.result)?.result;
    }
    catch { /* legacy plain text */ }
    const result = { agentId: row.receiver_bot_id, taskId: row.child_task_id, status: row.status, result: publicFailureText(summary, "协作任务未能完成，请稍后再试。") };
    return { ...row, result: JSON.stringify(result) };
}
export function publicToolFailure(raw) {
    let detail = raw;
    try {
        const output = JSON.parse(raw);
        detail = output?.error ?? output?.message ?? output;
    }
    catch { /* old text-only results */ }
    return publicFailureText(detail, "操作未能完成，请稍后再试。");
}
export function publicMessage(row) {
    if (row.role === "user" || typeof row.content !== "string")
        return row;
    // Transcript rows predate agent message kinds. Keep successful replies and
    // ordinary system activity (including quoted JSON) intact.
    const failure = row.kind === "error" || (row.role === "system" && !row.kind && String(row.source_key ?? "").startsWith("error:"));
    return failure ? { ...row, content: publicModelFailure(row.content) } : row;
}
// Report bounded transport metadata, never arbitrary exception messages,
// request headers, bodies, URL queries or credentials from a fetch cause.
export function modelConnectionError(error, url) {
    const codes = [];
    let current = error;
    for (let depth = 0; depth < 5 && current && typeof current === "object"; depth++) {
        const value = current;
        if (typeof value.code === "string" && /^[A-Z][A-Z0-9_]{1,70}$/.test(value.code))
            codes.push(value.code);
        if (value.name === "TimeoutError" || value.name === "AbortError")
            codes.push(String(value.name));
        if (value.message === "bad port")
            codes.push("FETCH_BAD_PORT");
        current = value.cause;
    }
    const detail = codes.some((code) => /TIMEOUT|TimeoutError/.test(code)) ? "连接超时"
        : codes.some((code) => /ENOTFOUND|EAI_AGAIN/.test(code)) ? "域名解析失败"
            : codes.some((code) => /CERT|TLS|SSL/.test(code)) ? "TLS 证书或安全连接失败"
                : codes.includes("ECONNREFUSED") ? "服务拒绝连接"
                    : codes.some((code) => /ECONNRESET|UND_ERR_SOCKET/.test(code)) ? "连接被服务端中断"
                        : codes.includes("FETCH_BAD_PORT") ? "请求端口被网络运行时拒绝"
                            : "连接失败";
    return new Error(`模型服务${detail}。请求地址：${url.origin}${url.pathname}。${codes.length ? `错误代码：${[...new Set(codes)].join(" / ")}。` : ""}请检查模型服务与网络连接；未自动重试。`);
}
/** Sanitize the copy sent to clients. The supervisor still classifies the
 * original device failure when deciding whether it is safe to resume. */
export function publicCliItem(item) {
    if (item.kind !== "notice" || item.level !== "error")
        return item;
    const reason = modelFailureReason(item.text);
    return { ...item, text: reason ? "模型调用失败：" + reason : publicModelFailure(item.text) };
}
