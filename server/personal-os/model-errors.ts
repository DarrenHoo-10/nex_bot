export const MODEL_CONNECTION_FAILURE = "模型连接异常";

/** Only surface known causes. The combined error can include model IDs, URLs and untrusted response text. */
export function compactionFailureReason(error: unknown): string {
  const detail = error instanceof Error ? error.message : '';
  const statuses = new Set(Array.from(detail.matchAll(/模型服务返回 ([45]\d{2})\b/g), match => match[1]));
  if (statuses.size) return `模型服务返回 HTTP ${[...statuses].join('、')}`;
  if (/模型整理未完整结束|压缩输出被截断/.test(detail)) return '模型未返回完整摘要';
  if (detail.includes('待整理内容超出模型窗口')) return '待整理内容超出压缩模型窗口';
  if (detail.includes('摘要未缩小')) return '摘要未能缩短原文';
  if (detail.includes('段落档案无效')) return '模型返回的段落档案无效';
  if (/timeout|timed out/i.test(detail)) return '模型服务超时';
  if (detail.includes('fetch failed')) return MODEL_CONNECTION_FAILURE;
  return '';
}

/** Old workers persisted the SDK's status and response body as the error text. */
export function publicModelFailure(detail: string): string {
  return /^5\d{2}\s*:?\s*\{\s*(?:"type"\s*:\s*"error"\s*,\s*)?"error"\s*:/u.test(detail.trimStart())
    ? MODEL_CONNECTION_FAILURE : detail;
}

// Report bounded transport metadata, never arbitrary exception messages,
// request headers, bodies, URL queries or credentials from a fetch cause.
export function modelConnectionError(error: unknown, url: URL): Error {
  const codes: string[] = [];
  let current: unknown = error;
  for (let depth = 0; depth < 5 && current && typeof current === "object"; depth++) {
    const value = current as { code?: unknown; name?: unknown; message?: unknown; cause?: unknown };
    if (typeof value.code === "string" && /^[A-Z][A-Z0-9_]{1,70}$/.test(value.code)) codes.push(value.code);
    if (value.name === "TimeoutError" || value.name === "AbortError") codes.push(String(value.name));
    if (value.message === "bad port") codes.push("FETCH_BAD_PORT");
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
