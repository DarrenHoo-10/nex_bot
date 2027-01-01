import { PublicNetGuardError } from "./net-guard.ts";
import { Refusal } from "./protocol.ts";

export type Reason = "context_overflow" | "compaction_failed" | "service_busy" | "endpoint_not_found"
  | "auth_failed" | "rate_limited" | "network_blocked" | "invalid_config" | "permit_denied"
  | "model_timeout" | "dns_failure" | "tls_failure" | "connection_refused" | "connection_reset"
  | "invalid_port" | "provider_error" | "invalid_request" | "truncated" | "invalid_summary"
  | "summary_too_long" | "model_unavailable" | "cancelled";

export class ModelFailure extends Error {
  readonly code: Reason;
  constructor(code: Reason) {
    super(code);
    this.code = code;
  }
}

// Only the returned allowlisted category can cross the pipe. Never include
// provider response bodies, request URLs or the SDK error in a Failure frame.
export function reason(error: unknown, status?: number): Reason {
  if (error instanceof ModelFailure) return error.code;
  if (error instanceof Refusal) return "permit_denied";
  if (error instanceof PublicNetGuardError) return "network_blocked";
  if (status === 503 || status === 529) return "service_busy";
  if (status === 404) return "endpoint_not_found";
  if (status === 401 || status === 403) return "auth_failed";
  if (status === 429) return "rate_limited";
  if (status === 504 || status === 408) return "model_timeout";
  if (status === 413) return "context_overflow";
  if (status && status >= 500) return "provider_error";
  if (status && status >= 400) return "invalid_request";
  const detail = error instanceof Error ? error.message : "";
  if (/超出模型窗口|超出上下文窗口|资料太多/.test(detail)) return "context_overflow";
  if (/上下文(?:自动|应急)压缩失败/.test(detail)) return "compaction_failed";
  if (/截断/.test(detail)) return "truncated";
  if (/交接说明比原文更长|摘要未缩小/.test(detail)) return "summary_too_long";
  if (/交接说明.*(工具调用|为空|缺少|未完整)/.test(detail)) return "invalid_summary";
  if (/超时|超过总时限|秒无新内容|秒无有效输出|秒未输出首个有效正文/.test(detail)) return "model_timeout";
  if (/域名解析失败/.test(detail)) return "dns_failure";
  if (/TLS 证书/.test(detail)) return "tls_failure";
  if (/服务拒绝连接/.test(detail)) return "connection_refused";
  if (/连接被服务端中断/.test(detail)) return "connection_reset";
  if (/请求端口被/.test(detail)) return "invalid_port";
  if (/Invalid URL|Model registration|Unsupported model/.test(detail)) return "invalid_config";
  if (/Expired permit/.test(detail)) return "auth_failed";
  if (/Blocked model/.test(detail)) return "network_blocked";
  return "model_unavailable";
}
