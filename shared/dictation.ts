/** NexBot dictation v1. Audio is signed little-endian PCM16, mono, at 16 kHz.
 * Each transcript replaces the entire current dictation, including any earlier interim text. */
export const DICTATION_PATH = "/api/dictation/stream";
export const DICTATION_VERSION = 1;
export const DICTATION_SAMPLE_RATE = 16_000;
export const DICTATION_MAX_MS = 5 * 60_000;
export type DictationCommand = { type: "start"; version: typeof DICTATION_VERSION } | { type: "stop" } | { type: "cancel" };
export type DictationErrorCode = "unavailable" | "busy" | "invalid" | "timeout" | "failed" | "unauthorized";
export type DictationEvent = { type: "ready" } | { type: "transcript"; text: string; final: boolean } | { type: "error"; code: DictationErrorCode };
export const dictationErrors: Record<DictationErrorCode, string> = {
  unavailable: "Core 尚未配置语音识别", busy: "语音识别繁忙，请稍后再试", invalid: "听写协议不兼容，请更新客户端",
  timeout: "语音识别超时", failed: "语音识别连接失败", unauthorized: "登录已过期，请重新登录",
};

export function parseDictationEvent(raw: string): DictationEvent | undefined {
  let value;
  try { value = JSON.parse(raw); } catch { return; }
  if (!value || typeof value !== "object") return;
  if (value.type === "ready") return { type: "ready" };
  if (value.type === "transcript" && typeof value.text === "string" && typeof value.final === "boolean") return { type: "transcript", text: value.text, final: value.final };
  if (value.type === "error" && typeof value.code === "string" && Object.hasOwn(dictationErrors, value.code)) return { type: "error", code: value.code as DictationErrorCode };
}
