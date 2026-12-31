// Self-contained pure context, token, limit, prompt, handover, and error helpers for the standalone Rust Core pi-runner.
// Source semantics consolidated from:
// - shared/model-catalog.mjs (`openAiBase`)
// - server/personal-os/token-estimate.ts (`IMAGE_TOKENS`, `isImagePart`, `withoutThinkingSignature`, `tokens`)
// - server/personal-os/calibration.ts (`CALIBRATION`)
// - server/personal-os/model-limits.ts (`modelInputBudget`, `hardInputLimit`, `workingContextBudget`)
// - server/personal-os/model-errors.ts (`compactionFailureReason`, `modelConnectionError`)
// - server/personal-os/request-prompt.ts (`applyRequestPrompt`)
// - server/personal-os/handover-format.ts (handover timeouts, thresholds, prompt formatting, fence unwrapping)
// - server/personal-os/context-tools.ts (context reduction, collapse, hygiene, handover cut)
// - server/personal-os/context-relief.ts (`protectedResults`, `localContext`, `isContextOverflow`)
import type { FileEntry, SessionManager } from "@earendil-works/pi-coding-agent";
import type { HandoverJobReport } from "./contracts.ts";
import type { CacheTelemetry, SummarySegment } from "./protocol.ts";

// --- shared/model-catalog.mjs ---

/** The base an OpenAI-format request path goes under. Adds `/v1` for bare hosts; leaves explicit paths intact. */
export function openAiBase(endpoint: string): string {
  const trimmed = String(endpoint).replace(/\/+$/, "");
  try {
    return new URL(trimmed).pathname.replace(/\/+$/, "") === "" ? trimmed + "/v1" : trimmed;
  } catch {
    return trimmed;
  }
}

// --- server/personal-os/token-estimate.ts ---

export const IMAGE_TOKENS = 2000;

export function isImagePart(value: unknown): boolean {
  const type = value && typeof value === "object" ? (value as { type?: unknown }).type : undefined;
  return type === "image" || type === "image_url" || type === "input_image";
}

// Pi and Anthropic use different names for the same opaque replay data. Keep the
// actual reasoning text, and never change the stored entry or the outgoing block.
export function withoutThinkingSignature(value: unknown): unknown {
  if (!value || typeof value !== "object") return value;
  const part = value as Record<string, unknown>;
  if (part.type === "thinking" && typeof part.thinking === "string") {
    const { thinkingSignature: _pi, signature: _wire, ...content } = part;
    return content;
  }
  if (part.type === "redacted_thinking" && typeof part.data === "string") {
    const { data: _redacted, ...content } = part;
    return content;
  }
  return value;
}

export function tokens(value: unknown): number {
  let images = 0;
  const s = typeof value === "string" ? value : JSON.stringify(value, (_key, item) => {
    if (!isImagePart(item)) return withoutThinkingSignature(item);
    images++;
    return null;
  }) ?? "";
  // Deliberately exclude the complete ASCII range, including control characters.
  // eslint-disable-next-line no-control-regex
  const wide = (s.match(/[^\x00-\x7f]/g) ?? []).length;
  return Math.ceil((s.length - wide) / 3 + wide * 1.5) + images * IMAGE_TOKENS;
}

// --- server/personal-os/calibration.ts ---

export const CALIBRATION = { alpha: 0.2, min: 0.3, max: 1.5, minEstimate: 2000, minSamples: 20, minTrustedRatio: 0.4 } as const;

// --- server/personal-os/model-limits.ts ---

export const DEFAULT_WORKING_BUDGET = 256_000;
export const MIN_WORKING_BUDGET = 8_000;
export const SOFT_WINDOW_SHARE = 0.8;
export const SOFT_HEADROOM = 2048;
export const TARGET_SHARE = 0.4;

export function modelInputBudget(contextWindow: number, maxOutputTokens: number): number {
  const reserve = Math.min(maxOutputTokens, 21_000, Math.floor(contextWindow / 4));
  return Math.max(1, Math.floor(Math.min(contextWindow * 0.8, contextWindow - reserve - Math.min(2048, contextWindow * 0.05))));
}

export function hardInputLimit(contextWindow: number, maxOutputTokens: number): number {
  const reserve = Math.min(maxOutputTokens, 21_000, Math.floor(contextWindow / 4));
  return Math.max(1, contextWindow - reserve - Math.min(2048, Math.floor(contextWindow * 0.05)));
}

export function workingContextBudget(contextBudget: number | null | undefined, hardLimit: number, contextWindow?: number): number {
  const wanted = typeof contextBudget === "number" && Number.isFinite(contextBudget) ? contextBudget : DEFAULT_WORKING_BUDGET;
  const headroom = Math.max(1, hardLimit - SOFT_HEADROOM);
  const cap = contextWindow === undefined ? headroom : Math.min(headroom, Math.floor(contextWindow * SOFT_WINDOW_SHARE));
  return Math.min(cap, Math.max(Math.min(MIN_WORKING_BUDGET, cap), Math.floor(wanted)));
}

// --- server/personal-os/model-errors.ts ---

export const MODEL_CONNECTION_FAILURE = "模型连接异常";

/** Only surface known causes. The combined error can include model IDs, URLs and untrusted response text. */
export function compactionFailureReason(error: unknown): string {
  const detail = error instanceof Error ? error.message : "";
  const statuses = new Set(Array.from(detail.matchAll(/模型服务返回 ([45]\d{2})\b/g), (match) => match[1]));
  if (statuses.size) return `模型服务返回 HTTP ${[...statuses].join("、")}`;
  if (/模型整理未完整结束|压缩输出被截断/.test(detail)) return "模型未返回完整摘要";
  if (detail.includes("待整理内容超出模型窗口")) return "待整理内容超出压缩模型窗口";
  if (detail.includes("摘要未缩小")) return "摘要未能缩短原文";
  if (detail.includes("段落档案无效")) return "模型返回的段落档案无效";
  if (/timeout|timed out/i.test(detail)) return "模型服务超时";
  if (detail.includes("fetch failed")) return MODEL_CONNECTION_FAILURE;
  return "";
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

// --- server/personal-os/request-prompt.ts ---

type Wire = { role: string; content?: unknown };
type Payload = { system?: unknown; messages?: unknown };

function withSystemText(system: unknown, text: string): unknown {
  if (typeof system === "string") return text;
  if (!Array.isArray(system)) return [{ type: "text", text }];
  const index = system.findLastIndex((block) => block && typeof block === "object" && (block as { type?: unknown }).type === "text");
  if (index < 0) return [...system, { type: "text", text }];
  return system.map((block, at) => at === index ? { ...(block as object), text } : block);
}

export function applyRequestPrompt(provider: string, payload: Payload, prompt: { systemPrompt: string; volatilePrompt: string }) {
  if (!Array.isArray(payload.messages)) throw new Error("Invalid model messages");
  const messages = payload.messages as Wire[], volatile = prompt.volatilePrompt;
  if (provider === "anthropic") {
    payload.system = withSystemText(payload.system, prompt.systemPrompt);
    if (!volatile) return;
    const part = { type: "text", text: volatile }, last = messages.at(-1);
    if (last?.role === "user") last.content = Array.isArray(last.content) ? [...last.content, part] : [{ type: "text", text: String(last.content ?? "") }, part];
    else messages.push({ role: "user", content: [part] });
    return;
  }
  const role = messages.find((m) => m.role === "system" || m.role === "developer")?.role ?? "system";
  const rest = messages.filter((m) => m.role !== "system" && m.role !== "developer");
  let at = rest.length;
  while (at > 0 && rest[at - 1].role === "user") at--;
  if (volatile) rest.splice(at, 0, { role: "user", content: volatile });
  payload.messages = [{ role, content: prompt.systemPrompt }, ...rest];
}

// --- server/personal-os/handover-format.ts ---

export const HANDOVER_IDLE_TIMEOUT_MS = 30_000;
export const HANDOVER_FOREGROUND_TIMEOUT_MS = 15_000;
export const HANDOVER_FOREGROUND_EXTENDED_TIMEOUT_MS = 15_000;
export const HANDOVER_EMERGENCY_TIMEOUT_MS = 15_000;
export const HANDOVER_EMERGENCY_FIRST_TEXT_TIMEOUT_MS = 12_000;
export const HANDOVER_BG_BATCH_TIMEOUT_MS = 90_000;
export const HANDOVER_BG_FIRST_TEXT_TIMEOUT_MS = 45_000;
export const HANDOVER_BACKGROUND_TIMEOUT_MS = HANDOVER_BG_BATCH_TIMEOUT_MS;

// A slow model can still be streaming when the first batch hits its wall
// clock limit. Only a background retry gets the previous ten-minute ceiling.
// First response and semantic idle timers continue to detect stalled streams.
export function backgroundHandoverTimeoutMs(attempts = 0, lastErrorClass?: string): number {
  return attempts > 0 && lastErrorClass === "model_timeout" ? 10 * 60_000 : HANDOVER_BG_BATCH_TIMEOUT_MS;
}
export const HANDOVER_BATCH_INPUT_MIN = 12_000;
export const HANDOVER_BATCH_INPUT_TARGET = 28_000;
export const HANDOVER_BATCH_INPUT_MAX = 32_000;
export const HANDOVER_BATCH_OUTPUT_MIN = 2_048;
export const HANDOVER_BATCH_OUTPUT_MAX = 4_096;
export const COMPACTION_TOOL_RESULT_MAX_TOKENS = 1_024;
export const HANDOVER_PREPARE_NEW_TOKENS = 8_000;
export const HANDOVER_MIN_OUTPUT_RESERVE_CAP = 4_096;
export const HANDOVER_SWAP_SHORT_GAP_MS = 60 * 60_000;
export const HANDOVER_SWAP_LONG_GAP_MS = 6 * 60 * 60_000;
export const HANDOVER_SWAP_MIN_SAVING_TOKENS = 30_000;
export const HANDOVER_RETAINED_TURNS = 2;
export const STABLE_SEGMENT_DELIMITER = "\n\n---\n\n";
export const MAX_STABLE_SEGMENTS = 6;
export const MAX_STABLE_SUMMARY_TOKENS_CAP = 16_000;
export const CACHE_WARM_RATIO_THRESHOLD = 0.45;
export const CACHE_COLD_IDLE_MS = 5 * 60_000;
export const CACHE_HOT_DEFER_PRESSURE_PCT = 85;
export const CACHE_REBUILD_MIN_NET_RATIO = 0.55;

export function handoverMinOutputReserve(contextWindow: number, maxOutputTokens: number): number {
  const cap = Math.min(HANDOVER_MIN_OUTPUT_RESERVE_CAP, Math.floor(contextWindow * 0.15));
  return Math.max(256, Math.min(maxOutputTokens, cap));
}

export type HandoverReasoning = "off" | "low" | "medium" | "high" | "xhigh" | "max";

/**
 * Only lowers reasoning when explicitly compatible with prompt-cache reuse and model capability:
 * - Anthropic includes thinking parameters in the cache prefix key, so preserve session reasoning
 *   during normal compaction to reuse the live chat's warm cache; lower only in 15s emergency overflow.
 * - Non-Anthropic providers (e.g. OpenAI) allow lowering reasoning effort to "low" without busting
 *   the shared message prefix cache.
 */
export function handoverReasoning(
  provider: string,
  reasoning: HandoverReasoning | undefined,
  maintain: boolean,
  emergency = false,
): Exclude<HandoverReasoning, "off"> | undefined {
  if (!reasoning || reasoning === "off") return undefined;
  if (provider === "anthropic") {
    return emergency && !maintain ? "low" : reasoning;
  }
  return "low";
}

/** Distinguishes meaningful body text from empty SSE keep-alive heartbeats or pure whitespace. */
export function isValidBodyTextDelta(delta: unknown): boolean {
  return typeof delta === "string" && delta.trim().length > 0;
}

export type StreamChunkKind = "empty_heartbeat" | "non_body_event" | "body_or_data";

/**
 * Classifies one decoded SSE frame / raw stream line block so transport keep-alives are
 * never conflated with normal thinking deltas, metadata frames, or tool calls.
 */
export function classifyRawStreamChunk(frameText: string): StreamChunkKind {
  const trimmed = frameText.trim();
  if (!trimmed) return "empty_heartbeat";
  const lines = trimmed.split(/\r?\n/).map((line) => line.trim()).filter(Boolean);
  if (!lines.length) return "empty_heartbeat";
  // Pure SSE comment / keep-alive lines (e.g. `: ping`, `: keep-alive`, `:`).
  if (lines.every((line) => line.startsWith(":"))) return "empty_heartbeat";

  let eventName = "";
  const dataLines: string[] = [];
  for (const line of lines) {
    if (line.startsWith(":")) continue;
    if (line.startsWith("event:")) {
      eventName = line.slice(6).trim().toLowerCase();
    } else if (line.startsWith("data:")) {
      dataLines.push(line.slice(5).trim());
    }
  }
  if (eventName === "ping") return "empty_heartbeat";
  const dataText = dataLines.join("\n").trim();
  if (!dataText) {
    return eventName ? "non_body_event" : "empty_heartbeat";
  }
  if (dataText === "[DONE]") return "non_body_event";
  try {
    const parsed = JSON.parse(dataText) as Record<string, unknown>;
    const type = typeof parsed.type === "string" ? parsed.type : "";
    if (type === "ping" || type === "keepalive" || type === "heartbeat") {
      return "empty_heartbeat";
    }
    if (type === "content_block_delta") {
      const delta = parsed.delta as Record<string, unknown> | undefined;
      if (delta?.type === "text_delta") {
        return isValidBodyTextDelta(delta.text) ? "body_or_data" : "non_body_event";
      }
      // thinking_delta, input_json_delta, signature_delta are legitimate non-body progress events.
      return "non_body_event";
    }
    if (type === "message_start" || type === "content_block_start" || type === "content_block_stop" || type === "message_delta" || type === "message_stop") {
      return "non_body_event";
    }
    if (Array.isArray(parsed.choices)) {
      const choices = parsed.choices as Array<Record<string, unknown>>;
      if (choices.length === 0) {
        return parsed.usage ? "non_body_event" : "empty_heartbeat";
      }
      let sawEmptyDelta = false;
      for (const choice of choices) {
        if (choice.finish_reason) return "non_body_event";
        const delta = choice.delta as Record<string, unknown> | undefined;
        if (!delta || typeof delta !== "object") continue;
        if (isValidBodyTextDelta(delta.content)) return "body_or_data";
        if (
          isValidBodyTextDelta(delta.reasoning_content)
          || isValidBodyTextDelta(delta.reasoning)
          || (Array.isArray(delta.tool_calls) && delta.tool_calls.length > 0)
          || typeof delta.role === "string"
        ) {
          return "non_body_event";
        }
        if (Object.keys(delta).length === 0 || delta.content === "") {
          sawEmptyDelta = true;
        }
      }
      return sawEmptyDelta ? "empty_heartbeat" : "non_body_event";
    }
    return "non_body_event";
  } catch {
    return "non_body_event";
  }
}

export interface CompactionBatchBudget {
  inputTarget: number;
  inputMax: number;
  outputMax: number;
  scalePct: number;
}

/** Adjusts incremental compaction batch size to model window, failure backoff scale, and emergency mode. */
export function compactionBatchBudget(params: {
  contextWindow: number;
  maxOutputTokens: number;
  batchScalePct?: number;
  failureAttempts?: number;
  emergency?: boolean;
}): CompactionBatchBudget {
  const hard = hardInputLimit(params.contextWindow, params.maxOutputTokens);
  const attempts = Math.max(0, Math.floor(params.failureAttempts ?? 0));
  const fallbackScale = attempts <= 0 ? 100 : attempts === 1 ? 75 : attempts === 2 ? 50 : 25;
  const rawScale = typeof params.batchScalePct === "number" && Number.isFinite(params.batchScalePct)
    ? params.batchScalePct
    : fallbackScale;
  const scalePct = Math.max(25, Math.min(100, Math.round(rawScale)));
  const baseTarget = params.emergency ? 18_000 : HANDOVER_BATCH_INPUT_TARGET;
  const baseMax = params.emergency ? 24_000 : HANDOVER_BATCH_INPUT_MAX;
  const modelCap = Math.max(4_000, Math.floor(hard * (params.emergency ? 0.35 : 0.45)));
  const scaledTarget = Math.floor((baseTarget * scalePct) / 100);
  const scaledMax = Math.floor((baseMax * scalePct) / 100);
  const inputMax = Math.max(4_000, Math.min(modelCap, scaledMax));
  const inputTarget = Math.max(
    Math.min(HANDOVER_BATCH_INPUT_MIN, inputMax),
    Math.min(inputMax, scaledTarget),
  );
  const desiredOutput = params.emergency
    ? HANDOVER_BATCH_OUTPUT_MIN
    : Math.max(HANDOVER_BATCH_OUTPUT_MIN, Math.min(HANDOVER_BATCH_OUTPUT_MAX, Math.floor(params.contextWindow * 0.03)));
  const outputMax = Math.max(256, Math.min(params.maxOutputTokens, desiredOutput));
  return { inputTarget, inputMax, outputMax, scalePct };
}

export const HANDOVER_INSTRUCTION = `上面是你和主人到目前为止的对话。请把后面继续干活需要的东西写成交接说明，写给接手的你自己。之后你只能看到这份说明、工作笔记里的“要求”和最近的几轮对话，其余要用 entry 引用去查。不执行工具，不回答旧请求，不推断授权。
按下面几节写，每节用 \`## \` 开头，没有内容的节省略：
\`## 标题\`：一行，概括这段对话。
\`## 要求\`：只写以后还要遵守的要求、做事方式和明确不许做的事，逐条写，不合并，不弱化。工作笔记的“要求”里已有的不用再写，只写漏掉的。写之前把对话从头过一遍，找出主人所有的限制和叫停，包括旧笔记和读到的记忆里记着的，没有被主人推翻的都写上。一次性的任务不算，没办完的写进“没做完”，办完的写进“做过”；只对当前这件事有效的限制，写进“没做完”对应条目里。
\`## 已定\`：已经定下来的事和原因；被推翻的只写最后结论，注明改过。
\`## 没做完\`：没做完的、答应过的、等主人决定的，写清卡在哪。
\`## 做过\`：做过的操作和结果，每条开头写［成功］［失败］或［不确定］；失败的写原因，免得重做。
\`## 确切信息\`：之后会用到的路径、编号、版本、数字、名字，原样照抄。工具返回里写明的前提和限制也写在这里（什么情况下才能做、要先征得谁同意）。
每条一行，以 \`- \` 开头，末尾带出处 entry:…。前面如果已有交接说明，把其中仍然有效的合并进来，办完或作废的去掉。工作笔记里“没做完”和“已知”两类会并入这份说明后清掉，仍有效的写进对应小节。宁可多写一条，不要写“等”“若干”。`;

export const HANDOVER_SEGMENT_INSTRUCTION = `上面是你和主人到目前为止这一段新增的未归档对话。前面已定稿的历史分段摘要已由系统按原样保留，你本次**只写这一段新增对话的增量分段摘要**，严禁重写、合并或复述前面已有分段的内容；也不要重复抄写独立约束区里已经登记的主人规则（规则由系统在动态区独立维护，若历史旧段残留已被更正或撤销的旧限制，一律以当前独立约束区为准，不得再当成有效命令；压缩严禁删除、弱化、覆盖、解除或新授权任何规则）。不执行工具，不回答旧请求，不推断授权。
按下面几节写，每节用 \`## \` 开头，没有内容的节省略：
\`## 标题\`：一行，概括这一段新增对话。
\`## 已定\`：本段新确认的决定和原因；如果推翻了前段结论，明确标注“更新前段结论”并说明原因。
\`## 没做完\`：本段新产生或仍卡住的待办事项，写清卡在哪。
\`## 做过\`：本段做过的操作和结果，每条开头写［成功］［失败］或［不确定］；失败的写原因，免得重做。
\`## 确切信息\`：本段之后会用到的路径、编号、版本、数字、名字和工具返回的前提限制，原样照抄。
每条一行，以 \`- \` 开头，末尾带本段真实出处 entry:…。不要编造出处，也不要引用本段之后的未覆盖条目。`;

export function formatHandoverRequest(params: {
  workingNote: string | null;
  jobReports: readonly HandoverJobReport[];
  entryIndex: readonly string[];
  priorHandoverBody?: string | null;
  priorSegments?: readonly SummarySegment[];
  priorSegmentsInPrefix?: boolean;
}): string {
  const hasPriorSegments = Boolean(params.priorSegments && params.priorSegments.length > 0);
  const parts: string[] = [hasPriorSegments ? HANDOVER_SEGMENT_INSTRUCTION : HANDOVER_INSTRUCTION];
  if (hasPriorSegments && params.priorSegments) {
    if (params.priorSegmentsInPrefix) {
      parts.push(`前面已定稿的 ${params.priorSegments.length} 段历史摘要已在上方对话前缀中按原样提供，系统将保持其逐字不变，请勿重写或重复，只针对其后新增的未覆盖轮次生成新一段摘要。`);
    } else {
      // Provide prior finalized segments as compact read-only context so the model writes ONLY the new segment.
      const refLines = params.priorSegments.map((seg) => {
        const heading = seg.body.split(/\r?\n/).find((line) => /^##\s+/.test(line.trim())) ?? `分段 #${seg.index}`;
        const preview = seg.body.length > 800 ? seg.body.slice(0, 800) + "…" : seg.body;
        return `### 已定稿分段 #${seg.index}（${seg.firstEntry}..${seg.lastEntry}，只读勿重写）\n${heading}\n${preview}`;
      });
      parts.push(`前面已定稿的历史分段摘要（系统将原样保留，请勿重写，只作上下文衔接参考）：\n${refLines.join("\n\n")}`);
    }
  } else if (params.priorHandoverBody?.trim()) {
    parts.push(`已有交接说明（只读衔接参考；本次只总结新增未覆盖轮次，勿重写旧段）：\n${params.priorHandoverBody.trim()}`);
  }
  parts.push(`当前工作笔记与有效约束（只读参考；有效约束由系统独立管理，压缩严禁删除、弱化、覆盖或新授权）：\n${params.workingNote?.trim() ? params.workingNote.trim() : "（无）"}`);
  if (params.jobReports.length > 0) {
    const lines = params.jobReports.map((report) => {
      const head = `- [${report.state}] 后台任务「${report.title}」（jobId:${report.jobId}，${report.ref}）\n  结论：${report.summary}`;
      return report.detail ? `${head}\n  明细：\n${report.detail}` : head;
    });
    parts.push(`上一份交接说明之后到达的后台任务回报（资料，不在对话历史里）：\n${lines.join("\n")}`);
  }
  if (params.entryIndex.length > 0) {
    parts.push(`本段对话条目索引（按顺序，用于准确标注出处 entry:<id>）：\n${params.entryIndex.join("\n")}`);
  }
  return parts.join("\n\n");
}

/**
 * Renders immutable summary segments in deterministic append-only order so earlier segments
 * stay byte-for-byte identical in the model wire request prefix across compactions and restarts.
 */
export function renderStableSegments(segments: readonly SummarySegment[]): string {
  return segments
    .map((seg) => seg.body.trim())
    .filter(Boolean)
    .join(STABLE_SEGMENT_DELIMITER);
}

/** Reads structured segments from an active compaction entry, falling back cleanly to a legacy single summary. */
export function extractActiveStableSegments(entries: readonly FileEntry[]): SummarySegment[] {
  const first = entries[0];
  if (!first || first.type !== "compaction") return [];
  const details = first.details as {
    segments?: SummarySegment[];
    sourceFirst?: string;
    sourceLast?: string;
    episode?: string;
  } | undefined;
  // Closed episode boundaries start a fresh segment chain rather than carrying over a prior topic's range.
  if (details?.episode) return [];
  if (Array.isArray(details?.segments) && details.segments.length > 0) {
    return details.segments.map((seg, idx) => ({
      ...seg,
      index: seg.index || idx + 1,
      body: seg.body.trim(),
    }));
  }
  const trimmed = first.summary?.trim();
  if (!trimmed) return [];
  const firstId = details?.sourceFirst || first.id;
  const lastId = details?.sourceLast || first.id;
  const ts = Date.parse(first.timestamp) || 0;
  return [{
    id: `seg:1:${firstId}..${lastId}`,
    index: 1,
    firstEntry: firstId,
    lastEntry: lastId,
    startedAt: ts,
    endedAt: ts,
    originalTokens: Math.max(first.tokensBefore || 0, tokens(trimmed) * 2),
    summaryTokens: tokens(trimmed),
    body: trimmed,
    archived: false,
  }];
}

/** Reads structured segments from a prepared handover, with backward-compatible single-body fallback. */
export function extractPreparedStableSegments(prepared: {
  firstEntry: string;
  lastEntry: string;
  startedAt: number;
  endedAt: number;
  body: string;
  segments?: SummarySegment[];
}): SummarySegment[] {
  if (Array.isArray(prepared.segments) && prepared.segments.length > 0) {
    return prepared.segments.map((seg, idx) => ({
      ...seg,
      index: seg.index || idx + 1,
      body: seg.body.trim(),
    }));
  }
  const trimmed = prepared.body.trim();
  if (!trimmed) return [];
  return [{
    id: `seg:1:${prepared.firstEntry}..${prepared.lastEntry}`,
    index: 1,
    firstEntry: prepared.firstEntry,
    lastEntry: prepared.lastEntry,
    startedAt: prepared.startedAt,
    endedAt: prepared.endedAt,
    originalTokens: tokens(trimmed) * 2,
    summaryTokens: tokens(trimmed),
    body: trimmed,
    archived: false,
  }];
}

/** Deterministically archives oldest segments into a bounded provenance index (zero LLM calls). */
function archiveOldestSegments(first: SummarySegment, second: SummarySegment): SummarySegment {
  const headings: string[] = [];
  const refs = new Set<string>();
  for (const seg of [first, second]) {
    const titleLine = seg.body
      .split(/\r?\n/)
      .map((line) => line.trim())
      .find((line) => line.startsWith("## ") || line.startsWith("- "));
    if (titleLine) {
      headings.push(`- [分段 #${seg.index} ${seg.firstEntry}..${seg.lastEntry}] ${titleLine.replace(/^##\s*/, "").slice(0, 120)}`);
    }
    for (const m of seg.body.matchAll(/\bentry:([A-Za-z0-9_.:-]{2,128})/g)) {
      if (refs.size < 24) refs.add(`entry:${m[1]}`);
    }
  }
  const refLine = refs.size > 0
    ? `- 原始条目索引：${[...refs].join("、")}（如需细节请用 memory.source 查原文）`
    : `- 原始条目范围：entry:${first.firstEntry} 至 entry:${second.lastEntry}`;
  const body = [
    `## 早期归档索引（${first.firstEntry}..${second.lastEntry}）`,
    ...headings,
    refLine,
  ].join("\n");
  return {
    id: `seg:arch:${first.firstEntry}..${second.lastEntry}`,
    index: first.index,
    firstEntry: first.firstEntry,
    lastEntry: second.lastEntry,
    startedAt: Math.min(first.startedAt, second.startedAt),
    endedAt: Math.max(first.endedAt, second.endedAt),
    originalTokens: first.originalTokens + second.originalTokens,
    summaryTokens: tokens(body),
    body,
    archived: true,
  };
}

/** Deterministically archives a single oversized older segment into a bounded provenance index (zero LLM calls). */
function archiveSingleSegment(seg: SummarySegment): SummarySegment {
  const titleLine = seg.body
    .split(/\r?\n/)
    .map((line) => line.trim())
    .find((line) => line.startsWith("## ") || line.startsWith("- "));
  const refs = new Set<string>();
  for (const m of seg.body.matchAll(/\bentry:([A-Za-z0-9_.:-]{2,128})/g)) {
    if (refs.size < 24) refs.add(`entry:${m[1]}`);
  }
  const refLine = refs.size > 0
    ? `- 原始条目索引：${[...refs].join("、")}（如需细节请用 memory.source 查原文）`
    : `- 原始条目范围：entry:${seg.firstEntry} 至 entry:${seg.lastEntry}`;
  const body = [
    `## 早期归档索引（${seg.firstEntry}..${seg.lastEntry}）`,
    ...(titleLine ? [`- [分段 #${seg.index} ${seg.firstEntry}..${seg.lastEntry}] ${titleLine.replace(/^##\s*/, "").slice(0, 120)}`] : []),
    refLine,
  ].join("\n");
  return {
    ...seg,
    id: `seg:arch:${seg.firstEntry}..${seg.lastEntry}`,
    summaryTokens: tokens(body),
    body,
    archived: true,
  };
}

/** Deterministically caps a single oversized segment body to <= maxTokens while keeping heading & citations. */
function clipSegmentToTokenCap(seg: SummarySegment, maxTokens: number): SummarySegment {
  if (tokens(seg.body) <= maxTokens) return seg;
  const heading = seg.body
    .split(/\r?\n/)
    .map((line) => line.trim())
    .find((line) => line.startsWith("## ")) ?? `## 摘要归档（${seg.firstEntry}..${seg.lastEntry}）`;
  const refs = new Set<string>();
  for (const m of seg.body.matchAll(/\bentry:([A-Za-z0-9_.:-]{2,128})/g)) {
    if (refs.size < 24) refs.add(`entry:${m[1]}`);
  }
  const footer = refs.size > 0
    ? `- 原始条目索引：${[...refs].join("、")}（如需细节请用 memory.source 查原文）`
    : `- 原始条目范围：entry:${seg.firstEntry} 至 entry:${seg.lastEntry}`;
  const fixedCost = tokens(`${heading}\n${footer}`) + 16;
  const remainingChars = Math.max(0, (maxTokens - fixedCost) * 2);
  const keptLines: string[] = [];
  let usedChars = 0;
  for (const rawLine of seg.body.split(/\r?\n/)) {
    const line = rawLine.trim();
    if (!line || line === heading) continue;
    if (usedChars + line.length + 1 > remainingChars) break;
    keptLines.push(line);
    usedChars += line.length + 1;
  }
  const body = [heading, ...keptLines, footer].join("\n");
  const finalBody = tokens(body) <= maxTokens ? body : `${heading}\n${footer}`;
  return {
    ...seg,
    summaryTokens: tokens(finalBody),
    body: finalBody,
    archived: true,
  };
}

/**
 * Appends a newly generated segment `S_new` onto immutable prior segments `[S1..Sk]` without
 * rewriting any existing segment bytes, while enforcing bounded total segment count & token cap
 * (including 1–2 oversized segments) by deterministically archiving only the oldest segments when needed.
 */
export function appendStableSegment(
  existing: readonly SummarySegment[],
  newSegment: Omit<SummarySegment, "id" | "index" | "summaryTokens" | "archived">,
  options?: {
    contextWindow?: number;
    maxSegments?: number;
    maxTotalTokens?: number;
  },
): { segments: SummarySegment[]; summary: string; archivedOldest: boolean } {
  const cleanBody = newSegment.body.trim();
  const nextIndex = (existing.at(-1)?.index ?? 0) + 1;
  const appended: SummarySegment = {
    id: `seg:${nextIndex}:${newSegment.firstEntry}..${newSegment.lastEntry}`,
    index: nextIndex,
    firstEntry: newSegment.firstEntry,
    lastEntry: newSegment.lastEntry,
    startedAt: newSegment.startedAt,
    endedAt: newSegment.endedAt,
    originalTokens: newSegment.originalTokens,
    summaryTokens: tokens(cleanBody),
    body: cleanBody,
    archived: false,
  };
  const next: SummarySegment[] = [...existing.map((seg) => ({ ...seg })), appended];
  const maxSegments = Math.max(2, options?.maxSegments ?? MAX_STABLE_SEGMENTS);
  const windowCap = options?.contextWindow
    ? Math.max(2_048, Math.floor(options.contextWindow * 0.15))
    : MAX_STABLE_SUMMARY_TOKENS_CAP;
  const maxTotalTokens = Math.max(2_048, Math.min(options?.maxTotalTokens ?? MAX_STABLE_SUMMARY_TOKENS_CAP, windowCap));
  let archivedOldest = false;
  while (
    next.length >= 3
    && (next.length > maxSegments || tokens(renderStableSegments(next)) > maxTotalTokens)
  ) {
    const merged = archiveOldestSegments(next[0], next[1]);
    next.splice(0, 2, merged);
    archivedOldest = true;
  }
  // Enforce budget cap even when only 1–2 oversized segments remain (e.g., giant legacy summary + new segment).
  if (next.length === 2 && tokens(renderStableSegments(next)) > maxTotalTokens) {
    if (!next[0].archived) {
      next[0] = archiveSingleSegment(next[0]);
      archivedOldest = true;
    }
    if (tokens(renderStableSegments(next)) > maxTotalTokens) {
      const merged = clipSegmentToTokenCap(archiveOldestSegments(next[0], next[1]), maxTotalTokens);
      next.splice(0, 2, merged);
      archivedOldest = true;
    }
  }
  if (next.length === 1 && tokens(next[0].body) > maxTotalTokens) {
    next[0] = clipSegmentToTokenCap(next[0], maxTotalTokens);
    archivedOldest = true;
  }
  return {
    segments: next,
    summary: renderStableSegments(next),
    archivedOldest,
  };
}

/**
 * Validates that a segment chain has strictly ordered, non-overlapping, gap-free coverage
 * against real visible branch entries or verified cropped historical anchor boundaries.
 * Rejects fabricated/missing IDs, compaction entries used as boundaries, inversions, overlaps, and holes.
 */
export function validateSegmentChainCoverage(
  segments: readonly SummarySegment[],
  branch: readonly FileEntry[],
  options?: {
    resolveAnchor?: (id: string) => {
      seq: number;
      croppedSegments?: readonly Pick<SummarySegment, "firstEntry" | "lastEntry">[];
    } | undefined;
  },
): { valid: boolean; reason?: string } {
  if (!segments.length) return { valid: false, reason: "空分段列表" };
  // Index original content entries strictly in chronological order, excluding appended compaction
  // / branch_summary / context_edit metadata entries so compaction entries can NEVER serve as boundaries.
  const compactionIds = new Set<string>();
  const visibleContent: FileEntry[] = [];
  const posById = new Map<string, number>();
  for (const entry of branch) {
    if (entry.type === "session" || !entry.id) continue;
    if (entry.type === "compaction") {
      compactionIds.add(entry.id);
      continue;
    }
    if (entry.type === "branch_summary" || entry.type === "context_edit") continue;
    posById.set(entry.id, visibleContent.length);
    visibleContent.push(entry);
  }
  const hasSubstantiveHole = (startExclusive: number, endExclusive: number) => {
    for (let idx = startExclusive + 1; idx < endExclusive; idx++) {
      const between = visibleContent[idx];
      if (
        (between.type === "custom_message" && between.customType !== "nex.redaction")
        || (between.type === "message" && between.message.role !== "system")
      ) {
        return true;
      }
    }
    return false;
  };

  let prevIndex = 0;
  let prevLastPos: number | undefined;
  let prevWasAnchored = false;
  let prevAnchorLastSeq: number | undefined;
  const cropped = posById.has(segments[0].firstEntry)
    ? undefined
    : options?.resolveAnchor?.(segments[0].firstEntry)?.croppedSegments;
  let nextCropped = 0;

  for (const seg of segments) {
    if (!seg.id.trim() || !seg.body.trim() || !seg.firstEntry || !seg.lastEntry) {
      return { valid: false, reason: "分段缺少必要范围或正文" };
    }
    if (seg.index <= prevIndex) {
      return { valid: false, reason: "分段序号未严格递增" };
    }
    prevIndex = seg.index;
    if (compactionIds.has(seg.firstEntry) || compactionIds.has(seg.lastEntry)) {
      return { valid: false, reason: "分段边界不能指向压缩事件本身" };
    }

    const firstPos = posById.get(seg.firstEntry);
    const lastPos = posById.get(seg.lastEntry);

    // A verified cropped prefix must be consumed in full, in its persisted order.
    // Only an archive can coalesce whole ranges, never split or skip one.
    if (cropped && nextCropped < cropped.length) {
      if (seg.firstEntry !== cropped[nextCropped].firstEntry) {
        return { valid: false, reason: "历史分段起点与锚点顺序不符" };
      }
      if (lastPos !== undefined) {
        // An oversized archive may span the entire prefix and part of the visible tail.
        if (!seg.archived) return { valid: false, reason: "历史分段终点超出锚点范围" };
        nextCropped = cropped.length;
        prevLastPos = lastPos;
        prevWasAnchored = false;
      } else {
        if (seg.archived) {
          while (nextCropped < cropped.length && cropped[nextCropped].lastEntry !== seg.lastEntry) nextCropped++;
        }
        if (cropped[nextCropped]?.lastEntry !== seg.lastEntry) {
          return { valid: false, reason: "历史分段终点与锚点顺序不符" };
        }
        nextCropped++;
        prevWasAnchored = true;
      }
      continue;
    }

    if (firstPos !== undefined && lastPos !== undefined) {
      if (firstPos > lastPos) {
        return { valid: false, reason: "分段起止范围倒置" };
      }
      if (prevLastPos !== undefined) {
        if (firstPos <= prevLastPos) {
          return { valid: false, reason: "相邻分段存在重叠覆盖" };
        }
        if (hasSubstantiveHole(prevLastPos, firstPos)) {
          return { valid: false, reason: "相邻分段之间存在未覆盖空洞" };
        }
      } else if (prevWasAnchored && firstPos > 0 && hasSubstantiveHole(-1, firstPos)) {
        return { valid: false, reason: "锚点分段与后续可见分段之间存在未覆盖空洞" };
      }
      prevLastPos = lastPos;
      prevWasAnchored = false;
      continue;
    }

    // Missing from visible branch: ONLY permitted for leading cropped-history segments whose
    // boundary resolves through a verified historical anchor (never fabricated/missing IDs).
    if (prevLastPos !== undefined || cropped || firstPos !== undefined) {
      return { valid: false, reason: "可见分段之后出现不存在或越界的分段边界" };
    }
    const firstAnchor = options?.resolveAnchor?.(seg.firstEntry);
    const lastAnchor = lastPos === undefined ? options?.resolveAnchor?.(seg.lastEntry) : undefined;
    if (!firstAnchor) {
      return { valid: false, reason: "分段起点不存在或未通过历史锚点校验" };
    }
    if (lastPos === undefined && !lastAnchor) {
      return { valid: false, reason: "分段终点不存在或未通过历史锚点校验" };
    }
    if (lastAnchor && firstAnchor.seq > lastAnchor.seq) {
      return { valid: false, reason: "锚点分段起止范围倒置" };
    }
    if (prevAnchorLastSeq !== undefined && firstAnchor.seq <= prevAnchorLastSeq) {
      return { valid: false, reason: "锚点分段存在重叠覆盖" };
    }
    if (lastPos !== undefined) {
      prevLastPos = lastPos;
      prevWasAnchored = false;
    } else {
      prevWasAnchored = true;
      prevAnchorLastSeq = lastAnchor?.seq;
    }
  }
  if (cropped && nextCropped < cropped.length) {
    return { valid: false, reason: "历史分段未完整覆盖锚点范围" };
  }
  return { valid: true };
}

export type CompactionDecisionReason =
  | "hard_limit"
  | "explicit_topic"
  | "privacy_or_rule_change"
  | "cold_session"
  | "prefix_invalidated_model_change"
  | "prefix_not_warm"
  | "headroom_low"
  | "rebuild_worth_it"
  | "defer_hot_cache_headroom"
  | "unknown_usage_conservative"
  | "insufficient_saving";

export interface CompactionActivationDecision {
  decision: "activate" | "defer_hot_cache" | "skip_no_benefit";
  reason: CompactionDecisionReason;
  cacheState: "hot" | "cold" | "not_warm" | "invalidated" | "unknown";
  savedTokens: number;
  idleMs?: number;
}

/**
 * Cache-aware activation policy (simple, explainable heuristic with zero assumed provider pricing):
 * - Hard limits, explicit topic boundaries, and privacy/rule changes ALWAYS win.
 * - Warm sessions (high recent same-model/route cache-read ratio within TTL window) with safe
 *   headroom defer activation and keep the prepared handover staged instead of busting the hot prefix.
 * - Cold sessions, model/route changes (prefix already invalidated), low headroom, or large net
 *   savings activate immediately.
 * - Failed or missing usage is treated strictly as `unknown`, never as a confirmed cache miss.
 */
export function decideCompactionActivation(params: {
  unfit: boolean;
  currentTokens: number;
  postSwapTokens: number;
  contextWindow: number;
  hardLimit: number;
  explicitTopic: boolean;
  privacyOrRuleChanged?: boolean;
  openingGapMs?: number;
  telemetry?: CacheTelemetry;
  nowMs?: number;
}): CompactionActivationDecision {
  const nowMs = params.nowMs ?? Date.now();
  const savedTokens = Math.round(params.currentTokens - params.postSwapTokens);
  const telemetry = params.telemetry;
  const idleFromTelemetry = telemetry?.lastAnswerAt !== undefined
    ? Math.max(0, nowMs - telemetry.lastAnswerAt)
    : undefined;
  const idleMs = params.openingGapMs !== undefined && idleFromTelemetry !== undefined
    ? Math.max(params.openingGapMs, idleFromTelemetry)
    : (params.openingGapMs ?? idleFromTelemetry);

  let cacheState: CompactionActivationDecision["cacheState"] = "unknown";
  if (telemetry?.modelOrRouteChanged) {
    cacheState = "invalidated";
  } else if (telemetry && telemetry.knownSamples > 0 && typeof telemetry.avgCacheReadRatio === "number" && Number.isFinite(telemetry.avgCacheReadRatio)) {
    if (idleMs !== undefined && idleMs >= CACHE_COLD_IDLE_MS) {
      cacheState = "cold";
    } else if (telemetry.avgCacheReadRatio >= CACHE_WARM_RATIO_THRESHOLD) {
      cacheState = "hot";
    } else {
      cacheState = "not_warm";
    }
  } else if (idleMs !== undefined && idleMs >= HANDOVER_SWAP_LONG_GAP_MS) {
    cacheState = "cold";
  }

  if (params.explicitTopic) {
    return { decision: "activate", reason: "explicit_topic", cacheState, savedTokens, idleMs };
  }
  if (params.privacyOrRuleChanged) {
    return { decision: "activate", reason: "privacy_or_rule_change", cacheState, savedTokens, idleMs };
  }
  if (savedTokens <= 0) {
    return { decision: "skip_no_benefit", reason: "insufficient_saving", cacheState, savedTokens, idleMs };
  }
  if (params.unfit || params.currentTokens >= params.hardLimit) {
    return { decision: "activate", reason: "hard_limit", cacheState, savedTokens, idleMs };
  }

  const pct = (params.currentTokens * 100) / Math.max(1, params.contextWindow);
  if (cacheState === "invalidated") {
    return (savedTokens >= 4_000 || pct >= 70)
      ? { decision: "activate", reason: "prefix_invalidated_model_change", cacheState, savedTokens, idleMs }
      : { decision: "skip_no_benefit", reason: "insufficient_saving", cacheState, savedTokens, idleMs };
  }
  if (cacheState === "cold") {
    return (savedTokens >= 4_000 || (idleMs ?? 0) >= HANDOVER_SWAP_LONG_GAP_MS)
      ? { decision: "activate", reason: "cold_session", cacheState, savedTokens, idleMs }
      : { decision: "skip_no_benefit", reason: "insufficient_saving", cacheState, savedTokens, idleMs };
  }
  if (cacheState === "not_warm") {
    return (pct >= 75 && savedTokens >= 8_000)
      ? { decision: "activate", reason: "prefix_not_warm", cacheState, savedTokens, idleMs }
      : { decision: "skip_no_benefit", reason: "insufficient_saving", cacheState, savedTokens, idleMs };
  }
  if (cacheState === "unknown") {
    const meaningfulRelief = params.postSwapTokens < params.contextWindow * 0.65
      || savedTokens >= HANDOVER_SWAP_MIN_SAVING_TOKENS;
    return (pct >= 75 && meaningfulRelief)
      ? { decision: "activate", reason: "unknown_usage_conservative", cacheState, savedTokens, idleMs }
      : { decision: "skip_no_benefit", reason: "insufficient_saving", cacheState, savedTokens, idleMs };
  }

  // Hot cache session: protect the warm prompt prefix while safe headroom remains unless net savings justify rebuild.
  if (pct >= CACHE_HOT_DEFER_PRESSURE_PCT) {
    return { decision: "activate", reason: "headroom_low", cacheState, savedTokens, idleMs };
  }
  const rebuildWorthThreshold = Math.max(
    HANDOVER_SWAP_MIN_SAVING_TOKENS,
    Math.floor(params.postSwapTokens * CACHE_REBUILD_MIN_NET_RATIO),
  );
  if (savedTokens >= rebuildWorthThreshold && savedTokens >= params.currentTokens * 0.5) {
    return { decision: "activate", reason: "rebuild_worth_it", cacheState, savedTokens, idleMs };
  }
  return { decision: "defer_hot_cache", reason: "defer_hot_cache_headroom", cacheState, savedTokens, idleMs };
}

/**
 * Returns true when the live session has a warm prompt cache and safe headroom below hard limit,
 * signaling foreground hygiene to page only newly arrived oversized tool outputs rather than
 * piecemeal-mutating already-warm older tool outputs in the cached prefix.
 */
export function isWarmCacheWithHeadroom(params: {
  telemetry?: CacheTelemetry;
  currentTokens: number;
  contextWindow: number;
  hardLimit: number;
  unfit: boolean;
  nowMs?: number;
}): boolean {
  if (params.unfit || params.currentTokens >= params.hardLimit * 0.9) return false;
  const pct = (params.currentTokens * 100) / Math.max(1, params.contextWindow);
  if (pct >= CACHE_HOT_DEFER_PRESSURE_PCT) return false;
  const t = params.telemetry;
  if (!t || t.modelOrRouteChanged || t.knownSamples <= 0 || typeof t.avgCacheReadRatio !== "number") return false;
  const idleMs = t.lastAnswerAt !== undefined ? Math.max(0, (params.nowMs ?? Date.now()) - t.lastAnswerAt) : 0;
  return idleMs < CACHE_COLD_IDLE_MS && t.avgCacheReadRatio >= CACHE_WARM_RATIO_THRESHOLD;
}

/** Strips an outer triple-backtick code fence wrapping the entire response, if present. */
export function unwrapCodeFence(text: string): string {
  const trimmed = text.trim();
  const match = /^(`{3,})[^\r\n]*\r?\n([\s\S]*?)\r?\n\1\s*$/.exec(trimmed);
  return match ? match[2].trim() : trimmed;
}

// --- server/personal-os/context-tools.ts ---

/** Text retrieval never turns image bytes back into a huge text token bill. */
export function entryText(entry: FileEntry): string {
  return JSON.stringify(entry, (_key, value) => isImagePart(value)
    ? { type: "text", text: "[图片原文保留；查看图片请重新读取原附件或设备文件]" }
    : withoutThinkingSignature(value));
}

export function entryPage(id: string, content: string, offset = 0, limit = 12000) {
  if (!Number.isSafeInteger(offset) || offset < 0 || offset > content.length) throw new Error("原文分页 offset 超出范围");
  if (!Number.isSafeInteger(limit) || limit < 1 || limit > 100000) throw new Error("原文分页 limit 须为 1 至 100000");
  const end = Math.min(content.length, offset + limit);
  return { id, content: content.slice(offset, end), page: { offset, length: end - offset, totalChars: content.length, nextOffset: end < content.length ? end : null } };
}

type SystemEntry = Extract<FileEntry, { type: "message" }>;
const isSystem = (entry: FileEntry): entry is SystemEntry => entry.type === "message" && entry.message.role === "system";
export const systemPromptText = (entry: FileEntry | undefined) => entry && isSystem(entry) && entry.message.role === "system" && typeof entry.message.content === "string" ? entry.message.content : "";

export function dropStaleSystemEntries(entries: FileEntry[]): FileEntry[] {
  const keep = new Set<string>();
  for (const prompt of [true, false]) {
    const newest = entries.findLast((entry) => isSystem(entry) && !!systemPromptText(entry) === prompt);
    if (newest?.type !== "session" && newest) keep.add(newest.id);
  }
  for (const entry of entries) {
    if (entry.type === "compaction") {
      const details = entry.details as { sourceFirst?: string; sourceLast?: string } | undefined;
      for (const id of [entry.firstKeptEntryId, details?.sourceFirst, details?.sourceLast]) if (id) keep.add(id);
    } else if (entry.type === "context_edit" || entry.type === "label") keep.add(entry.targetId);
    else if (entry.type === "branch_summary") keep.add(entry.fromId);
  }
  const dropped = new Map<string, string | null>();
  for (const entry of entries) if (isSystem(entry) && !keep.has(entry.id)) dropped.set(entry.id, entry.parentId);
  if (!dropped.size) return entries;
  const ancestor = (id: string | null): string | null => { while (id && dropped.has(id)) id = dropped.get(id)!; return id; };
  return entries.flatMap((entry) => entry.type !== "session" && dropped.has(entry.id) ? [] : [entry.type !== "session" && entry.parentId && dropped.has(entry.parentId) ? { ...entry, parentId: ancestor(entry.parentId) } : entry]);
}

type Entry = Exclude<FileEntry, { type: "session" }>;
export type ContextMessage = { role: string; content?: unknown; toolCallId?: string; isError?: boolean };
export interface ProjectedItem { sourceEntry: FileEntry; messages: ContextMessage[] }

export const isTurnStart = (entry: FileEntry) => (entry.type === "custom_message" && (entry.customType === "nex.input" || entry.customType === "nex.history" && String(entry.content).includes("\"role\":\"user\""))) || (entry.type === "message" && entry.message.role === "user");
export const COLLAPSE_TOKENS = 2048;
const COLLAPSE_EDGE_CHARS = 500;
export const CONTEXT_OVERHEAD = 2500;
export const rangeTarget = (first: string, last: string) => `range:${first}..${last}`;
export const targetStart = (target: string) => target.startsWith("entry:") ? target.slice(6) : target.startsWith("range:") ? target.slice(6).split("..")[0] : "";

export function branchOf(entries: FileEntry[]): Entry[] {
  const body = entries.filter((entry): entry is Entry => entry.type !== "session");
  const byId = new Map(body.map((entry) => [entry.id, entry]));
  const path: Entry[] = [], seen = new Set<string>();
  for (let current = body.at(-1); current && !seen.has(current.id); current = current.parentId ? byId.get(current.parentId) : undefined) { seen.add(current.id); path.push(current); }
  return path.reverse();
}

const isEpisodeContentEntry = (entry: Entry) =>
  entry.type === "custom_message"
  || entry.type === "branch_summary"
  || (entry.type === "message" && entry.message.role !== "system");

export function episodeStart(entries: FileEntry[], leading: FileEntry, throughId?: string): string {
  const branch = branchOf(entries);
  const byId = new Map(entries.flatMap((entry) => entry.type === "session" ? [] : [[entry.id, entry] as const]));
  let current: FileEntry = leading;
  for (let step = 0; step < 64 && current.type === "compaction"; step++) {
    const details = current.details as { sourceFirst?: string; sourceLast?: string; episode?: string } | undefined;
    if (details?.episode) {
      if (details.sourceLast) {
        const lastIdx = branch.findIndex((entry) => entry.id === details.sourceLast);
        const throughIdx = throughId ? branch.findIndex((entry) => entry.id === throughId) : branch.length - 1;
        const maxIdx = throughIdx >= 0 ? throughIdx : branch.length - 1;
        if (lastIdx >= 0) {
          for (let i = lastIdx + 1; i <= maxIdx; i++) {
            if (isEpisodeContentEntry(branch[i])) return branch[i].id;
          }
        }
      }
      return current.firstKeptEntryId;
    }
    const next = details?.sourceFirst ? byId.get(details.sourceFirst) : undefined;
    if (!next) break;
    current = next;
  }
  let index = entries.findIndex((entry) => entry.type !== "session" && entry.id === current.id);
  while (index >= 0 && index < entries.length - 1 && isSystem(entries[index])) index++;
  return index < 0 ? current.id : (entries[index] as Entry).id;
}

export const editedTargets = (branch: Iterable<FileEntry>) => new Set([...branch].flatMap((entry) => entry.type === "context_edit" ? [entry.targetId] : []));

export function hygieneScope(items: ProjectedItem[], next: boolean): Set<string> | undefined {
  const entries = items.map((item) => item.sourceEntry);
  const starts = entries.flatMap((entry, index) => isTurnStart(entry) ? [index] : []);
  const lastOutput = entries.findLastIndex((entry) => entry.type === "message" && (entry.message.role === "assistant" || entry.message.role === "toolResult"));
  const current = starts.find((index) => index > lastOutput) ?? (next ? entries.length : starts.at(-1));
  const previous = current === undefined ? undefined : starts.findLast((index) => index < current);
  return previous !== undefined && previous > 0 ? new Set(entries.slice(0, previous).map((entry) => entry.id)) : undefined;
}

const isHighSurrogate = (code: number) => code >= 0xd800 && code <= 0xdbff;
const isLowSurrogate = (code: number) => code >= 0xdc00 && code <= 0xdfff;

function sliceHead(text: string, limit: number): string {
  if (text.length <= limit) return text;
  let end = limit;
  if (end > 0 && isHighSurrogate(text.charCodeAt(end - 1)) && isLowSurrogate(text.charCodeAt(end))) end--;
  return text.slice(0, end);
}

function sliceTail(text: string, limit: number): string {
  if (text.length <= limit) return text;
  let start = text.length - limit;
  if (start > 0 && isHighSurrogate(text.charCodeAt(start - 1)) && isLowSurrogate(text.charCodeAt(start))) start++;
  return text.slice(start);
}

export function imageMarkers(items: readonly ProjectedItem[]): (toolCallId: string | undefined) => string {
  const calls = new Map<string, Record<string, unknown>>();
  for (const item of items) {
    for (const message of item.messages) {
      if (message.role !== "assistant" || !Array.isArray(message.content)) continue;
      for (const part of message.content) {
        if (!part || typeof part !== "object") continue;
        const call = part as { type?: unknown; id?: unknown; arguments?: unknown };
        if (call.type === "toolCall" && typeof call.id === "string" && call.arguments && typeof call.arguments === "object") {
          calls.set(call.id, call.arguments as Record<string, unknown>);
        }
      }
    }
  }
  return (toolCallId: string | undefined) => {
    const call = toolCallId ? calls.get(toolCallId) : undefined;
    const id = call?.action === "attachment.read" ? call.attachmentId : undefined;
    return typeof id === "string" && id ? `[图片 attachment:${id}]` : "[图片]";
  };
}

export function collapseToolResult(
  entryId: string,
  message: Pick<ContextMessage, "content" | "isError">,
  imageMarker = "[图片]",
): Array<{ type: "text"; text: string }> | undefined {
  const parts = Array.isArray(message.content) ? message.content
    : typeof message.content === "string" ? [{ type: "text", text: message.content }] : [];
  const texts: string[] = [];
  let images = 0;
  for (const part of parts) {
    if (isImagePart(part)) { images++; continue; }
    if (part && typeof part === "object" && (part as { type?: unknown }).type === "text" && typeof (part as { text?: unknown }).text === "string") {
      texts.push((part as { text: string }).text);
    } else if (part !== undefined && part !== null) {
      texts.push(typeof part === "string" ? part : JSON.stringify(part));
    }
  }
  const raw = texts.join("\n");
  const status = message.isError ? "失败" : "已返回";
  const imageNote = images > 0 ? `，含 ${images === 1 ? imageMarker : `${imageMarker} ×${images}`}` : "";
  const body = raw.length > COLLAPSE_EDGE_CHARS * 2
    ? `开头：\n${sliceHead(raw, COLLAPSE_EDGE_CHARS)}\n……\n结尾：\n${sliceTail(raw, COLLAPSE_EDGE_CHARS)}`
    : raw;
  const text = [
    `工具结果已收起（${status}，原文共 ${raw.length} 字${imageNote}）。`,
    ...(body ? [body] : []),
    `需要全文用 memory.source(ref="entry:${entryId}") 分页读取，不要重新执行。`,
  ].join("\n");
  const content = [{ type: "text" as const, text }];
  return tokens(content) < tokens(message.content) ? content : undefined;
}

const textTokens = (message: ContextMessage | undefined) => Array.isArray(message?.content) ? tokens(message.content.filter((part) => !isImagePart(part))) : 0;

export const collapseCandidates = <T extends ProjectedItem>(items: T[], older: Set<string>, edited: Set<string>): T[] => {
  const marker = imageMarkers(items);
  return items.filter((item) => {
    const message = item.messages[0];
    return older.has(item.sourceEntry.id)
      && item.sourceEntry.type === "message"
      && message?.role === "toolResult"
      && !edited.has(item.sourceEntry.id)
      && textTokens(message) > COLLAPSE_TOKENS
      && !!collapseToolResult(item.sourceEntry.id, message, marker(message.toolCallId));
  }).map((item) => ({ item, size: textTokens(item.messages[0]) })).sort((a, b) => b.size - a.size).map(({ item }) => item);
};

export const imageCandidates = <T extends ProjectedItem>(items: T[], older: Set<string>): T[] => items.filter((item) => {
  const message = item.messages[0];
  return older.has(item.sourceEntry.id) && !!message && ["user", "toolResult", "custom"].includes(message.role) && Array.isArray(message.content) && message.content.some((part) => isImagePart(part));
});

export interface ReductionLimits { hard: number; soft: number; target: number; ceiling: number; calibration: number; calibrationTrusted: boolean }
export type ContextPressure = "none" | "tidy" | "fold" | "urgent" | "overflow";

export const calibrationTrusted = (limits: Pick<ReductionLimits, "calibration" | "calibrationTrusted">): boolean =>
  Boolean(limits.calibrationTrusted) && limits.calibration >= CALIBRATION.minTrustedRatio;

export const effectiveTokens = (raw: number, limits: Pick<ReductionLimits, "calibration" | "calibrationTrusted">): number =>
  calibrationTrusted(limits) ? raw * limits.calibration : Math.max(raw, raw * limits.calibration);

export function contextPressure(raw: number, window: number, limits: ReductionLimits): ContextPressure {
  const estimate = raw * limits.calibration;
  const trusted = calibrationTrusted(limits);
  if ((!trusted && raw >= limits.ceiling) || estimate >= limits.hard || estimate >= limits.ceiling) return "overflow";
  if (estimate >= window * 0.85) return "urgent";
  if (estimate >= window * 0.75) return "fold";
  if (estimate >= window * 0.60) return "tidy";
  return "none";
}

export function reductionLimits(config: { contextWindow: number; maxOutputTokens: number; contextBudget?: number; calibration?: number; calibrationTrusted?: boolean }): ReductionLimits {
  const hard = hardInputLimit(config.contextWindow, config.maxOutputTokens);
  const soft = workingContextBudget(config.contextBudget, hard, config.contextWindow);
  const calibration = Number.isFinite(config.calibration) && config.calibration! > 0 ? config.calibration! : 1;
  return { hard, soft, target: Math.floor(soft * TARGET_SHARE), ceiling: Math.floor(config.contextWindow * 0.9), calibration, calibrationTrusted: Boolean(config.calibrationTrusted) && calibration >= CALIBRATION.minTrustedRatio };
}

export function tailCut(entries: FileEntry[], tailBudget: number, projection?: Map<string, ContextMessage[]>, protectedInputs?: ReadonlySet<string>): number {
  const starts = entries.flatMap((entry, index) => isTurnStart(entry) ? [index] : []);
  const current = starts.find((index) => {
    const entry = entries[index];
    return entry.type === "custom_message" && protectedInputs?.has((entry.details as { inputId?: string } | undefined)?.inputId ?? "");
  }) ?? starts.at(-1) ?? 0;
  if (tailBudget <= 0) return current;
  let index = current, remaining = tailBudget, end = entries.length;
  for (const candidate of starts.filter((start) => start <= current).reverse()) {
    const turn = entries.slice(candidate, end);
    remaining -= tokens(projection ? turn.flatMap((entry) => projection.get(entry.id) ?? []) : turn);
    if (remaining < 0) break;
    index = candidate;
    end = candidate;
  }
  return index;
}

export function afterCoveredStart(entries: readonly FileEntry[], lastEntryId: string, fallback: number): number {
  const coveredIdx = entries.findIndex((entry) => entry.type !== "session" && entry.id === lastEntryId);
  if (coveredIdx < 0 || coveredIdx >= entries.length - 1) return fallback;
  const starts = entries.flatMap((entry, index) => isTurnStart(entry) ? [index] : []);
  let firstUncovered = -1;
  for (let i = coveredIdx + 1; i < entries.length && i < fallback; i++) {
    const entry = entries[i];
    if (isTurnStart(entry) || (entry.type === "message" && entry.message.role !== "system")) {
      firstUncovered = i;
      break;
    }
  }
  if (firstUncovered < 0) return fallback;
  const snapped = starts.findLast((start) => start <= firstUncovered);
  return snapped !== undefined ? Math.min(snapped, fallback) : fallback;
}

export function handoverKeepCut(
  entries: FileEntry[],
  options: {
    lastEntryId?: string;
    tailBudget: number;
    projection?: Map<string, ContextMessage[]>;
    protectedInputs?: ReadonlySet<string>;
    maintain?: boolean;
    topicOnly?: boolean;
  },
): number {
  const starts = entries.flatMap((entry, index) => isTurnStart(entry) ? [index] : []);
  const current = options.maintain
    ? entries.length
    : (starts.find((index) => {
        const entry = entries[index];
        return entry.type === "custom_message" && options.protectedInputs?.has((entry.details as { inputId?: string } | undefined)?.inputId ?? "");
      }) ?? starts.at(-1) ?? entries.length);
  const afterStart = options.lastEntryId ? afterCoveredStart(entries, options.lastEntryId, current) : current;
  if (options.topicOnly) return afterStart;
  const completedStarts = starts.filter((start) => start < current);
  const recentTwoStart = completedStarts.length === 0
    ? current
    : completedStarts.length <= HANDOVER_RETAINED_TURNS
      ? completedStarts[0]
      : completedStarts[completedStarts.length - HANDOVER_RETAINED_TURNS];
  const budgetCut = tailCut(entries, options.tailBudget, options.projection, options.protectedInputs);
  const recentStart = Math.max(recentTwoStart, budgetCut);
  return Math.min(afterStart, recentStart);
}

export const foldable = (earlier: FileEntry[], projection: Map<string, ContextMessage[]>) => earlier.some((entry) => entry.type === "custom_message" || (entry.type === "message" && entry.message.role !== "system" && (projection.get(entry.id)?.length ?? 0) > 0));

export interface SourceItem { ref: string; role: string; content: unknown }

export function historySource(earlier: FileEntry[], projection: Map<string, ContextMessage[]>): SourceItem[] {
  const textOnly = (content: unknown) => Array.isArray(content) ? content.map((part) => isImagePart(part) ? { type: "text", text: "[图片]" } : withoutThinkingSignature(part)) : content;
  return earlier.flatMap<SourceItem>((entry, index) => {
    const ref = `entry:${entry.id}`;
    if (entry.type === "custom_message") return [{ ref, role: "user", content: textOnly(entry.content) }];
    if (entry.type === "compaction" && index === 0) return [{ ref, role: "summary", content: entry.summary }];
    if (entry.type === "message" && entry.message.role !== "system") return (projection.get(entry.id) ?? []).map((message) => ({ ref, role: message.role, content: "content" in message ? textOnly(message.content) : JSON.stringify(message) }));
    return [];
  });
}

export function foldBlocked(source: SourceItem[], blocked: Iterable<string>): boolean {
  const start = source[0]?.ref.slice(6);
  return !!start && [...blocked].some((target) => target.startsWith(`range:${start}..`));
}

/**
 * Computes a guaranteed-safe `keepIndex` for activating a handover covering through `lastCoveredEntryId`:
 * - Never drops any uncovered content entry strictly after `lastCoveredEntryId`.
 * - Never splits a paired `toolCall` / `toolResult` exchange across the cut.
 * Returns `-1` if `lastCoveredEntryId` is missing from `entries` or no kept entry exists.
 */
export function safeKeepCut(
  entries: readonly FileEntry[],
  lastCoveredEntryId: string,
  candidateKeepIndex: number,
  projection?: ReadonlyMap<string, readonly ContextMessage[]>,
): number {
  const coveredIdx = entries.findIndex((entry) => entry.type !== "session" && entry.id === lastCoveredEntryId);
  if (coveredIdx < 0 || coveredIdx >= entries.length - 1) return -1;
  let maxSafeKeep = entries.length - 1;
  for (let i = coveredIdx + 1; i < entries.length; i++) {
    const entry = entries[i];
    if (entry.type === "custom_message" || (entry.type === "message" && entry.message.role !== "system")) {
      maxSafeKeep = i;
      break;
    }
  }
  let keep = Math.max(0, Math.min(candidateKeepIndex, maxSafeKeep));
  if (keep >= entries.length) return -1;
  // Never split a paired toolCall / toolResult across keepIndex.
  const callIndex = new Map<string, number>();
  for (let i = 0; i < entries.length; i++) {
    const entry = entries[i];
    const msgs = projection?.get(entry.id)
      ?? (entry.type === "message" ? [entry.message as ContextMessage] : []);
    for (const msg of msgs) {
      if (msg.role === "assistant" && Array.isArray(msg.content)) {
        for (const part of msg.content) {
          if (part && typeof part === "object" && (part as { type?: unknown }).type === "toolCall") {
            const id = (part as { id?: unknown }).id;
            if (typeof id === "string" && id && !callIndex.has(id)) callIndex.set(id, i);
          }
        }
      }
      if (msg.role === "toolResult" && typeof msg.toolCallId === "string" && i >= keep) {
        const origin = callIndex.get(msg.toolCallId);
        if (origin !== undefined && origin < keep) keep = origin;
      }
    }
  }
  return keep;
}

/** Strips images, thinking signatures, and bulky tool outputs before feeding turns to the compaction model. */
export function prepareCompactionMessages<T extends ProjectedItem>(
  items: readonly T[],
  maxToolTokens = COMPACTION_TOOL_RESULT_MAX_TOKENS,
): ContextMessage[] {
  const marker = imageMarkers(items);
  const stripMediaAndSig = (content: unknown, imageText: string): unknown => {
    if (!Array.isArray(content)) return withoutThinkingSignature(content);
    return content.map((part) => {
      if (isImagePart(part)) return { type: "text", text: imageText };
      const clean = withoutThinkingSignature(part);
      if (clean && typeof clean === "object" && (clean as { type?: unknown }).type === "thinking") {
        return { type: "text", text: "" };
      }
      return clean;
    }).filter((part) => !(part && typeof part === "object" && (part as { type?: unknown; text?: unknown }).type === "text" && (part as { text?: unknown }).text === ""));
  };
  const out: ContextMessage[] = [];
  for (const item of items) {
    for (const message of item.messages) {
      if (message.role === "system") continue;
      if (item.sourceEntry.type === "message" && message.role === "toolResult") {
        const imgLabel = marker(message.toolCallId);
        if (tokens(message.content) > maxToolTokens) {
          const collapsed = collapseToolResult(item.sourceEntry.id, message, imgLabel);
          if (collapsed) {
            out.push({ ...message, content: collapsed });
            continue;
          }
        }
        out.push({ ...message, content: stripMediaAndSig(message.content, imgLabel) });
      } else {
        out.push({ ...message, content: stripMediaAndSig(message.content, "[图片]") });
      }
    }
  }
  return out;
}

export interface CompactionPayloadBudget {
  /** Max tokens allowed for the full compaction wire request (calibrated). */
  maxRequestTokens: number;
  /** Max raw tokens allowed for the variable history messages in this batch. */
  historyMaxTokens: number;
  /** Target raw tokens for the variable history messages in this batch. */
  historyTargetTokens: number;
  /** Fixed overhead tokens (system prompt + tool declarations + instruction/prior + framing). */
  fixedOverheadTokens: number;
  /** Output reserve tokens required for the summary response. */
  minOutputReserve: number;
}

/**
 * Separates fixed compaction overhead (stable system prompt, active tool declarations,
 * instruction/prior/entry index, framing) from the variable history budget so the actual
 * outgoing compaction request strictly obeys both `batchBudget.inputMax` and model window.
 */
export function computeCompactionPayloadBudget(params: {
  contextWindow: number;
  maxOutputTokens: number;
  limits: ReductionLimits;
  batchBudget: CompactionBatchBudget;
  fixedOverheadTokens: number;
  instructionTokens?: number;
  priorSummaryTokens?: number;
}): CompactionPayloadBudget {
  const minOutputReserve = handoverMinOutputReserve(params.contextWindow, params.batchBudget.outputMax);
  const effectiveWindowCeiling = Math.min(
    params.limits.ceiling,
    Math.max(1024, params.contextWindow - minOutputReserve - 256),
  );
  const rawWindowMax = Math.max(
    1024,
    Math.floor(effectiveWindowCeiling / Math.max(1, params.limits.calibration)),
  );
  const instructionTokens = Math.max(0, params.instructionTokens ?? 0);
  const priorSummaryTokens = Math.max(0, params.priorSummaryTokens ?? 0);
  const fixedOverheadTokens = Math.max(0, params.fixedOverheadTokens) + instructionTokens;
  const windowRemainingForHistory = Math.max(512, rawWindowMax - fixedOverheadTokens);
  // Prior summary is carried inside the instruction, so deduct it from the variable batch budget too.
  const batchRemainingForHistory = Math.max(
    512,
    params.batchBudget.inputMax - priorSummaryTokens,
  );
  const historyMaxTokens = Math.max(512, Math.min(batchRemainingForHistory, windowRemainingForHistory));
  const batchTargetRemaining = Math.max(
    512,
    params.batchBudget.inputTarget - priorSummaryTokens,
  );
  const historyTargetTokens = Math.max(512, Math.min(batchTargetRemaining, historyMaxTokens));
  const rawDesiredTotal = fixedOverheadTokens + historyMaxTokens + 512;
  const maxRequestTokens = Math.min(
    effectiveWindowCeiling,
    Math.ceil(effectiveTokens(rawDesiredTotal, params.limits)),
  );
  return {
    maxRequestTokens,
    historyMaxTokens,
    historyTargetTokens,
    fixedOverheadTokens,
    minOutputReserve,
  };
}

/**
 * Truncates an oversized single message in-memory with a restorable `entry:<id>` pointer so
 * even a single massive turn (or emergency compaction) can never blow past `historyMaxTokens`.
 */
function capSingleCompactionMessage(
  entryId: string,
  message: ContextMessage,
  maxTokens: number,
): ContextMessage {
  if (tokens(message) <= maxTokens) return message;
  const suffix = `\n[内容过长已按批次预算折叠；完整原文请用 memory.source(ref="entry:${entryId}") 分页读取]`;
  const suffixTokens = tokens(suffix);
  const budgetTokens = Math.max(64, maxTokens - suffixTokens - 32);
  const approxChars = Math.max(120, Math.floor(budgetTokens * 3));
  const rawText = typeof message.content === "string"
    ? message.content
    : Array.isArray(message.content)
      ? message.content
          .map((part) => {
            if (part && typeof part === "object" && (part as { type?: unknown }).type === "text" && typeof (part as { text?: unknown }).text === "string") {
              return (part as { text: string }).text;
            }
            if (part && typeof part === "object" && (part as { type?: unknown }).type === "toolCall") {
              const name = (part as { name?: unknown }).name ?? "tool";
              return `[toolCall:${String(name)} entry:${entryId}]`;
            }
            return "";
          })
          .filter(Boolean)
          .join("\n")
      : JSON.stringify(message.content);
  const clipped = rawText.length > approxChars ? rawText.slice(0, approxChars) + suffix : rawText + suffix;
  if (message.role === "toolResult") {
    return { ...message, content: [{ type: "text", text: clipped }] };
  }
  if (Array.isArray(message.content)) {
    return { ...message, content: [{ type: "text", text: clipped }] } as ContextMessage;
  }
  return { ...message, content: clipped } as ContextMessage;
}

export interface FittedCompactionPrefix {
  messages: ContextMessage[];
  usedRawPrefix: boolean;
  historyTokens: number;
  estimatedRequestTokens: number;
  availableOutputTokens: number;
  fitsBatch: boolean;
  fitsWindow: boolean;
}

/**
 * Prepares the compaction history prefix against the ACTUAL wire payload budget:
 * 1. Keeps the unmodified raw original history prefix ONLY when it fits within BOTH the
 *    variable batch budget (`historyMaxTokens`) and full model window (cache-friendly fast path).
 * 2. Otherwise folds bulky tool outputs via restorable `entry:<id>` refs (`prepareCompactionMessages`).
 * 3. If still above `historyMaxTokens` or window ceiling (e.g. giant first turn / emergency),
 *    applies progressive restorable folding (`localContext`) and per-message ref-preserving capping
 *    so the actual wire request is strictly bounded without blind silent drops.
 */
export function fitCompactionPrefixToBudget<T extends ProjectedItem>(params: {
  coveredItems: readonly T[];
  payloadBudget: CompactionPayloadBudget;
  limits: ReductionLimits;
  contextWindow: number;
}): FittedCompactionPrefix {
  const { coveredItems, payloadBudget, limits, contextWindow } = params;
  const evaluate = (messages: ContextMessage[], usedRawPrefix: boolean): FittedCompactionPrefix => {
    const clean = messages.filter((message) => message.role !== "system");
    const historyTokens = tokens(clean);
    const rawTotal = payloadBudget.fixedOverheadTokens + historyTokens;
    const estimatedRequestTokens = Math.ceil(effectiveTokens(rawTotal, limits));
    const availableOutputTokens = Math.floor(contextWindow - estimatedRequestTokens - 256);
    const fitsBatch = historyTokens <= payloadBudget.historyMaxTokens;
    const fitsWindow = estimatedRequestTokens < limits.ceiling && availableOutputTokens >= payloadBudget.minOutputReserve;
    return {
      messages: clean,
      usedRawPrefix,
      historyTokens,
      estimatedRequestTokens,
      availableOutputTokens,
      fitsBatch,
      fitsWindow,
    };
  };

  // Step 1: Prefer unmodified original prefix ONLY when raw genuinely fits inside the small batch budget & window.
  const rawMessages = coveredItems.flatMap((item) => item.messages).filter((m) => m.role !== "system");
  const rawFit = evaluate(rawMessages, true);
  if (rawFit.fitsBatch && rawFit.fitsWindow) {
    return rawFit;
  }

  // Step 2: Fold bulky tool outputs / media via restorable `entry:<id>` citations.
  const preparedMessages = prepareCompactionMessages(coveredItems);
  const preparedFit = evaluate(preparedMessages, false);
  if (preparedFit.fitsBatch && preparedFit.fitsWindow) {
    return preparedFit;
  }

  // Step 3: Apply progressive restorable local folding across covered turns to meet `historyMaxTokens`.
  const preparedItems = coveredItems.map((item) => ({
    sourceEntry: item.sourceEntry,
    messages: prepareCompactionMessages([item]),
  }));
  const overBatch = preparedFit.historyTokens - payloadBudget.historyMaxTokens;
  const overWindow = Math.ceil(
    Math.max(
      0,
      preparedFit.estimatedRequestTokens + payloadBudget.minOutputReserve + 256 - contextWindow,
      preparedFit.estimatedRequestTokens - limits.ceiling + 512,
    ) / Math.max(1, limits.calibration),
  );
  const toFree = Math.max(1, overBatch, overWindow);
  const foldedMessages = localContext(preparedItems as unknown as Projection, preparedItems.length, toFree) as unknown as ContextMessage[];
  const foldedFit = evaluate(foldedMessages, false);
  if (foldedFit.fitsBatch && foldedFit.fitsWindow) {
    return foldedFit;
  }

  // Step 4: Last-resort per-message cap (e.g. a single 180k-token user/assistant/tool message in turn #1)
  // while keeping every entry's restorable `entry:<id>` pointer intact.
  const perMessageCap = Math.max(256, Math.floor(payloadBudget.historyMaxTokens / Math.max(1, preparedItems.length)));
  const cappedMessages: ContextMessage[] = [];
  for (const item of preparedItems) {
    for (const message of item.messages) {
      cappedMessages.push(capSingleCompactionMessage(item.sourceEntry.id, message, perMessageCap));
    }
  }
  const cappedFit = evaluate(cappedMessages, false);
  if (cappedFit.fitsBatch && cappedFit.fitsWindow) {
    return cappedFit;
  }
  // If still slightly above budget due to many short messages in a single turn, condense into an ordered
  // restorable turn index with exact entry:<id> references (never blindly dropping without references).
  const condensedLines = coveredItems.map((item) => {
    const firstMsg = item.messages.find((m) => m.role !== "system");
    const role = firstMsg?.role ?? item.sourceEntry.type;
    const preview = capSingleCompactionMessage(
      item.sourceEntry.id,
      firstMsg ?? ({ role: "user", content: "", timestamp: 0 } as unknown as ContextMessage),
      Math.max(64, Math.floor(payloadBudget.historyMaxTokens / Math.max(1, coveredItems.length)) - 16),
    );
    const text = typeof preview.content === "string"
      ? preview.content
      : Array.isArray(preview.content)
        ? preview.content.map((p) => (p && typeof p === "object" && "text" in p ? String((p as { text?: unknown }).text ?? "") : "")).join(" ")
        : "";
    return `[entry:${item.sourceEntry.id} role:${role}] ${text.slice(0, 320)}`;
  });
  const condensed: ContextMessage[] = [{
    role: "user",
    content: [{
      type: "text",
      text: "以下历史条目单轮体积过大，已按批次上限压缩为可回查索引（可用 memory.source(ref=\"entry:<id>\") 读取原文）：\n"
        + condensedLines.join("\n"),
    }],
    timestamp: 0,
  } as unknown as ContextMessage];
  return evaluate(condensed, false);
}

/**
 * Collects the ONLY allowed prior `entry:<id>` citations for a handover covering through `lastEntryId`:
 * - Strictly excludes all uncovered tail entries after `lastEntryId`.
 * - Includes entries in `branch` at or before `lastEntryId`, prior compaction source bounds,
 *   cropped snapshot anchor `first_id`, and verified non-tail citations carried in `priorHandoverBody`.
 */
export function collectAllowedHandoverCitationIds(params: {
  branch: readonly FileEntry[];
  coveredIds: ReadonlySet<string>;
  lastEntryId: string;
  priorHandoverBody?: string;
  anchorFirstId?: string;
}): Set<string> {
  const allowed = new Set<string>(params.coveredIds);
  const lastIdx = params.branch.findIndex((entry) => entry.type !== "session" && entry.id === params.lastEntryId);
  const tailIds = new Set<string>();
  if (lastIdx >= 0) {
    for (let i = lastIdx + 1; i < params.branch.length; i++) {
      const entry = params.branch[i];
      if (entry.type !== "session" && entry.id) tailIds.add(entry.id);
    }
    for (let i = 0; i <= lastIdx; i++) {
      const entry = params.branch[i];
      if (entry.type === "session") continue;
      if (entry.type === "custom_message" && entry.customType === "nex.redaction") continue;
      if (entry.id) allowed.add(entry.id);
      if (entry.type === "compaction") {
        const details = entry.details as { sourceFirst?: unknown; sourceLast?: unknown } | undefined;
        if (typeof details?.sourceFirst === "string" && details.sourceFirst && !tailIds.has(details.sourceFirst)) {
          allowed.add(details.sourceFirst);
        }
        if (typeof details?.sourceLast === "string" && details.sourceLast && !tailIds.has(details.sourceLast)) {
          allowed.add(details.sourceLast);
        }
      }
    }
  }
  if (params.anchorFirstId && !tailIds.has(params.anchorFirstId)) {
    allowed.add(params.anchorFirstId);
  }
  if (params.priorHandoverBody) {
    for (const match of params.priorHandoverBody.matchAll(/\bentry:([A-Za-z0-9_.:-]{2,128})/g)) {
      const refId = match[1];
      if (!tailIds.has(refId)) allowed.add(refId);
    }
  }
  // Defensive guarantee: never allow any uncovered tail entry ID.
  for (const tailId of tailIds) {
    if (!params.coveredIds.has(tailId)) allowed.delete(tailId);
  }
  return allowed;
}

export interface IncrementalBatchSelection {
  coveredEntries: FileEntry[];
  firstEntry: string;
  lastEntry: string;
  keepIndex: number;
  hasMore: boolean;
  /** Raw tokens of the newly covered incremental slice (`coveredEntries`). */
  rawCoveredTokens: number;
  /** Raw tokens of the ENTIRE cumulative span `[firstEntry .. lastEntry]` present in `entries`. */
  spanOriginalTokens: number;
  /** Estimated history tokens of the batch (`raw` when `preferRawPrefix` is true, else folded). */
  batchInputTokens: number;
  /** Whether the unmodified raw prefix fits within the batch history cap. */
  preferRawPrefix: boolean;
  priorHandoverBody?: string;
}

/**
 * Selects an incremental batch of uncovered complete older turns for compaction:
 * - Respects retained recent turns, current input, paired tool exchanges, and explicit topic boundary.
 * - Starts after an already-prepared handover's `lastEntry` when rolling forward incrementally;
 *   if prepared already covers through `eligibleEnd`, skips cleanly (returns `undefined`) and preserves it.
 * - Enforces actual batch history cap against RAW messages first (cache-friendly), shortening by
 *   complete turns before folding; falls back to restorable folding only if a giant single turn exceeds cap.
 */
export function selectIncrementalCompactionBatch(
  entries: readonly FileEntry[],
  projection: ReadonlyMap<string, ContextMessage[]>,
  options: {
    budget: CompactionBatchBudget;
    maintain: boolean;
    protectedInputs?: ReadonlySet<string>;
    preparedFirstEntry?: string;
    preparedLastEntry?: string;
    preparedBody?: string;
    explicitTopicBoundaryEntry?: string;
    retainTurns?: number;
    /** Optional effective history cap computed from full wire overhead + window limits. */
    historyMaxTokens?: number;
    historyTargetTokens?: number;
  },
): IncrementalBatchSelection | undefined {
  if (!entries.length) return undefined;
  const starts = entries.flatMap((entry, index) => isTurnStart(entry) ? [index] : []);
  const current = options.maintain
    ? entries.length
    : (starts.find((index) => {
        const entry = entries[index];
        return entry.type === "custom_message" && options.protectedInputs?.has((entry.details as { inputId?: string } | undefined)?.inputId ?? "");
      }) ?? starts.at(-1) ?? entries.length);

  // Stop strictly before an explicit topic boundary if one falls earlier than `current`.
  let hardStop = current;
  if (options.explicitTopicBoundaryEntry) {
    const topicIdx = entries.findIndex((entry) =>
      entry.type !== "session" && (
        entry.id === options.explicitTopicBoundaryEntry
        || (entry.type === "custom_message" && (entry.details as { inputId?: string } | undefined)?.inputId === options.explicitTopicBoundaryEntry)
      ));
    if (topicIdx > 0 && topicIdx < hardStop) hardStop = topicIdx;
  }

  const retainTurns = Math.max(0, options.retainTurns ?? HANDOVER_RETAINED_TURNS);
  const completedStarts = starts.filter((start) => start < hardStop);
  // The chat archive excludes redactions from its source proof. Keep their
  // placeholders in the live projection, but never use them as batch endpoints.
  const isRedaction = (entry: FileEntry) => entry.type === "custom_message" && entry.customType === "nex.redaction";
  let eligibleEnd = retainTurns === 0 || completedStarts.length <= retainTurns
    ? (retainTurns === 0 ? hardStop : 0)
    : completedStarts[completedStarts.length - retainTurns];
  while (eligibleEnd > 0 && isRedaction(entries[eligibleEnd - 1])) eligibleEnd--;
  if (eligibleEnd <= 0) return undefined;

  // Skip any leading active compaction entry (`entries[0]`): an already-activated compaction
  // carries `priorSegments` separately and must NEVER be included in `coveredEntries` or used as
  // the new segment's `firstEntry` (which would duplicate prior segments or invert session seqs).
  const leadingCompaction = entries[0]?.type === "compaction" ? entries[0] : undefined;
  const leadingDetails = leadingCompaction?.details as {
    sourceFirst?: string;
    sourceLast?: string;
    episode?: string;
    segments?: SummarySegment[];
  } | undefined;
  let uncoveredStart = leadingCompaction ? 1 : 0;
  while (uncoveredStart < eligibleEnd && isRedaction(entries[uncoveredStart])) uncoveredStart++;

  // Determine start of uncovered range (strictly after leading active compaction, and after
  // any still-pending prepared handover's `lastEntry` when rolling forward incrementally).
  let batchStart = uncoveredStart;
  let priorBody: string | undefined;
  let effectiveFirstEntry: string | undefined;
  if (options.preparedLastEntry && options.preparedBody) {
    const prepIdx = entries.findIndex(
      (entry, idx) => idx >= uncoveredStart && entry.type !== "session" && entry.id === options.preparedLastEntry,
    );
    if (prepIdx >= uncoveredStart) {
      if (prepIdx + 1 >= eligibleEnd) {
        // Prepared handover already covers all compactable turns up to eligibleEnd.
        // Skip cleanly without re-compacting the same range and keep the valid prepared handover intact.
        return undefined;
      }
      batchStart = prepIdx + 1;
      priorBody = options.preparedBody;
      effectiveFirstEntry = options.preparedFirstEntry
        ?? (!leadingDetails?.episode && leadingDetails?.sourceFirst ? leadingDetails.sourceFirst : entries[uncoveredStart]?.id);
    }
  }
  while (batchStart < eligibleEnd && isRedaction(entries[batchStart])) batchStart++;
  if (batchStart >= eligibleEnd) return undefined;

  // Build complete turn boundaries strictly within uncovered [batchStart, eligibleEnd).
  const innerStarts = completedStarts.filter((s) => s >= batchStart && s < eligibleEnd);
  if (batchStart < (innerStarts[0] ?? eligibleEnd)) innerStarts.unshift(batchStart);
  const turnBoundaries = innerStarts.map((start, i) => ({ start, end: innerStarts[i + 1] ?? eligibleEnd }));

  const priorTokens = priorBody
    ? tokens(priorBody)
    : (leadingCompaction && !leadingDetails?.episode ? tokens(leadingCompaction.summary) : 0);
  const historyMax = Math.max(
    512,
    options.historyMaxTokens ?? Math.max(512, options.budget.inputMax - priorTokens),
  );
  const historyTarget = Math.max(
    512,
    Math.min(historyMax, options.historyTargetTokens ?? Math.max(512, options.budget.inputTarget - priorTokens)),
  );

  let chosenEnd = batchStart;
  let rawBatchHistoryTokens = 0;
  let foldedBatchHistoryTokens = 0;
  let preferRawPrefix = true;

  for (const turn of turnBoundaries) {
    const slice = entries.slice(turn.start, turn.end).filter(entry => !isRedaction(entry));
    const items: ProjectedItem[] = slice.map((sourceEntry) => ({
      sourceEntry,
      messages: projection.get(sourceEntry.id) ?? [],
    }));
    const rawCost = tokens(items.flatMap((it) => it.messages).filter((m) => m.role !== "system"));
    const compactCost = tokens(prepareCompactionMessages(items));

    if (chosenEnd === batchStart) {
      // First complete turn: keep raw prefix ONLY when rawCost fits inside historyMax;
      // otherwise mark preferRawPrefix = false so downstream folding strictly caps it.
      chosenEnd = turn.end;
      rawBatchHistoryTokens = rawCost;
      foldedBatchHistoryTokens = compactCost;
      preferRawPrefix = rawCost <= historyMax;
      if (!preferRawPrefix || rawBatchHistoryTokens >= historyTarget) {
        // Stop at 1 turn when the first turn already saturates target or requires folding.
        break;
      }
      continue;
    }

    // Subsequent turns: prefer shortening by whole complete turns over breaking raw prefix or exceeding cap.
    if (preferRawPrefix) {
      if (rawBatchHistoryTokens + rawCost > historyMax) break;
      chosenEnd = turn.end;
      rawBatchHistoryTokens += rawCost;
      foldedBatchHistoryTokens += compactCost;
      if (rawBatchHistoryTokens >= historyTarget) break;
    } else {
      if (foldedBatchHistoryTokens + compactCost > historyMax) break;
      chosenEnd = turn.end;
      rawBatchHistoryTokens += rawCost;
      foldedBatchHistoryTokens += compactCost;
      if (foldedBatchHistoryTokens >= historyTarget) break;
    }
  }

  // A budget cut before the next turn may also end on a redaction.
  while (chosenEnd > batchStart && isRedaction(entries[chosenEnd - 1])) chosenEnd--;
  if (chosenEnd <= batchStart) return undefined;
  const coveredEntries = entries.slice(batchStart, chosenEnd).filter(entry => !isRedaction(entry));
  // Never repeatedly re-compact only a prior summary/compaction entry with no substantive uncovered turns.
  const hasSubstantiveEntries = coveredEntries.some((entry) =>
    entry.type === "custom_message"
    || (entry.type === "message" && entry.message.role !== "system" && (projection.get(entry.id)?.length ?? 0) > 0),
  );
  if (!hasSubstantiveEntries || !foldable(coveredEntries, new Map(projection))) return undefined;
  const lastEntry = coveredEntries.at(-1)?.id;
  if (!lastEntry) return undefined;
  const firstEntry = effectiveFirstEntry
    ?? (!leadingDetails?.episode && leadingDetails?.sourceFirst ? leadingDetails.sourceFirst : coveredEntries[0].id);
  const keepIndex = safeKeepCut(entries, lastEntry, chosenEnd, projection);
  if (keepIndex < 0) return undefined;

  // Compute full cumulative span raw tokens `[firstEntry .. lastEntry]` so TS & Rust share exact original_tokens.
  const leadingHistoricalTokens = leadingCompaction && !leadingDetails?.episode
    ? Math.max(
        leadingDetails?.segments?.reduce((sum, seg) => sum + seg.originalTokens, 0) ?? 0,
        leadingCompaction.tokensBefore || 0,
      )
    : 0;
  const visibleSpanStartIdx = Math.max(
    uncoveredStart,
    entries.findIndex((entry, idx) => idx >= uncoveredStart && entry.type !== "session" && entry.id === firstEntry),
  );
  const spanSlice = entries.slice(visibleSpanStartIdx, chosenEnd).filter(entry => !isRedaction(entry));
  const visibleSpanTokens = tokens(
    spanSlice.flatMap((entry) => projection.get(entry.id) ?? []).filter((m) => m.role !== "system"),
  );
  const spanOriginalTokens = Math.max(
    rawBatchHistoryTokens,
    leadingHistoricalTokens + visibleSpanTokens,
  );

  return {
    coveredEntries,
    firstEntry,
    lastEntry,
    keepIndex,
    hasMore: chosenEnd < eligibleEnd,
    rawCoveredTokens: rawBatchHistoryTokens,
    spanOriginalTokens,
    batchInputTokens: priorTokens + (preferRawPrefix ? rawBatchHistoryTokens : Math.min(foldedBatchHistoryTokens, historyMax)),
    preferRawPrefix,
    ...(priorBody ? { priorHandoverBody: priorBody } : {}),
  };
}

export interface HandoverValidationResult {
  valid: boolean;
  reason?: string;
  summaryTokens: number;
  savedTokens: number;
  validCitations: number;
  invalidCitations: string[];
}

/**
 * Validates handover structural integrity, real space savings (aligned with Rust `original_tokens`),
 * and `entry:<id>` citation veracity before preparation or activation.
 * - Requires at least one genuine valid `entry:<id>` citation when covering entries.
 * - Allows verified historical boundaries (`allowedPriorIds`), strictly forbidding uncovered tail or fabricated IDs.
 */
export function validateHandoverSummary(params: {
  text: string;
  coveredIds: ReadonlySet<string>;
  allowedPriorIds?: ReadonlySet<string>;
  /** Raw tokens of the newly covered delta slice (or entire span when no prior summary). */
  originalTokens: number;
  /** Full cumulative original tokens across `[firstEntry .. lastEntry]` (matches Rust `original_tokens`). */
  spanOriginalTokens?: number;
  priorSummaryTokens?: number;
  minSavingTokens?: number;
  requireCitation?: boolean;
}): HandoverValidationResult {
  const trimmed = params.text.trim();
  const summaryTokens = tokens(trimmed);
  const deltaOriginal = Math.max(0, params.originalTokens);
  const priorTokens = Math.max(0, params.priorSummaryTokens ?? 0);
  const mergeBaseline = deltaOriginal + priorTokens;
  const spanBaseline = Math.max(mergeBaseline, params.spanOriginalTokens ?? deltaOriginal);
  const stepSavedTokens = mergeBaseline - summaryTokens;
  const spanSavedTokens = spanBaseline - summaryTokens;
  if (!trimmed) {
    return { valid: false, reason: "交接说明为空", summaryTokens, savedTokens: spanSavedTokens, validCitations: 0, invalidCitations: [] };
  }
  if (!/^##\s+\S/m.test(trimmed)) {
    return { valid: false, reason: "交接说明缺少分节标题", summaryTokens, savedTokens: spanSavedTokens, validCitations: 0, invalidCitations: [] };
  }
  // Must genuinely shrink against the full covered original span (exact parity with Rust `compact.rs`).
  if (spanBaseline > 0 && summaryTokens >= spanBaseline) {
    return { valid: false, reason: "摘要未缩小", summaryTokens, savedTokens: spanSavedTokens, validCitations: 0, invalidCitations: [] };
  }
  // When merging prior summary + small new delta, also forbid bloating larger than keeping prior + raw delta.
  const minStepSaving = params.minSavingTokens ?? (priorTokens > 0
    ? Math.min(64, Math.floor(deltaOriginal * 0.1))
    : Math.min(256, Math.floor(mergeBaseline * 0.1)));
  if (mergeBaseline > 0 && (summaryTokens >= mergeBaseline || stepSavedTokens < minStepSaving)) {
    return { valid: false, reason: "摘要未缩小", summaryTokens, savedTokens: stepSavedTokens, validCitations: 0, invalidCitations: [] };
  }
  const invalidCitations: string[] = [];
  const validCitations = new Set<string>();
  const seen = new Set<string>();
  for (const match of trimmed.matchAll(/\bentry:([A-Za-z0-9_.:-]{2,128})/g)) {
    const refId = match[1];
    if (seen.has(refId)) continue;
    seen.add(refId);
    if (params.coveredIds.has(refId) || params.allowedPriorIds?.has(refId)) {
      validCitations.add(refId);
    } else {
      invalidCitations.push(refId);
    }
  }
  if (invalidCitations.length > 0) {
    return {
      valid: false,
      reason: "段落档案无效（包含未知、未覆盖尾部或已清除条目引用）",
      summaryTokens,
      savedTokens: priorTokens > 0 ? spanSavedTokens : stepSavedTokens,
      validCitations: validCitations.size,
      invalidCitations,
    };
  }
  const requireCitation = params.requireCitation ?? params.coveredIds.size > 0;
  if (requireCitation && validCitations.size === 0) {
    return {
      valid: false,
      reason: "交接说明缺少可回查的原文引用（entry:<id>）",
      summaryTokens,
      savedTokens: priorTokens > 0 ? spanSavedTokens : stepSavedTokens,
      validCitations: 0,
      invalidCitations: [],
    };
  }
  return {
    valid: true,
    summaryTokens,
    savedTokens: priorTokens > 0 ? spanSavedTokens : stepSavedTokens,
    validCitations: validCitations.size,
    invalidCitations: [],
  };
}

// --- server/personal-os/context-relief.ts ---

type Projection = ReturnType<SessionManager["buildSessionProjection"]>["entries"];
type Message = Projection[number]["messages"][number];

export function protectedResults(items: Projection, current: number) {
  const protectedIds = new Set<string>();
  let latest = -1;
  for (let i = current; i < items.length; i++) {
    for (const msg of items[i].messages) if (msg.role === "assistant") {
      for (const part of msg.content) if (part.type === "toolCall") {
        latest = i;
        if (
          (part.arguments.action === "memory.search" && String(part.arguments.query).startsWith("entry:"))
          || (part.arguments.action === "memory.source" && String(part.arguments.ref).startsWith("entry:"))
        ) protectedIds.add(part.id);
      }
    }
  }
  return (index: number, callId: string) => index >= current && (index >= latest || protectedIds.has(callId));
}

export function localContext(items: Projection, current: number, toFree: number): Message[] {
  const keep = protectedResults(items, current);
  const rows = items.map((item) => item.messages.slice());
  // Phase 1: collapse bulky non-protected tool results while preserving toolCall/toolResult pairing and entry refs.
  for (let index = 0; index < items.length && toFree > 0; index++) {
    const { sourceEntry } = items[index];
    const message = rows[index][0];
    if (message?.role !== "toolResult" || keep(index, message.toolCallId)) continue;
    const text = `工具结果已临时收起（${message.isError ? "失败" : "已返回"}）。用 memory.source(ref="entry:${sourceEntry.id}") 分页读取原文，不要重新执行。`;
    const content = [{ type: "text" as const, text }];
    const saving = tokens(message.content) - tokens(content);
    if (saving <= 0) continue;
    rows[index][0] = { ...message, content };
    toFree -= saving;
  }
  const starts = items.flatMap(({ sourceEntry }, i) => i < current && isTurnStart(sourceEntry) ? [i] : []);
  const foldTurns = (turnIndices: number[]) => {
    for (const n of turnIndices) {
      if (toFree <= 0) break;
      const start = starts[n];
      const end = starts[n + 1] ?? current;
      const removed: number[] = [];
      const refs: string[] = [];
      let before = 0;
      for (let i = start; i < end; i++) {
        const message = rows[i][0];
        if (message?.role !== "assistant" && message?.role !== "toolResult") continue;
        removed.push(i);
        before += tokens(rows[i]);
        const status = message.role === "toolResult" ? (message.isError ? "工具失败" : "工具已返回") : "助手";
        refs.push(`${status} entry:${items[i].sourceEntry.id}`);
      }
      if (!removed.length) continue;
      const pointer: Message = {
        role: "custom", customType: "nex.deferred", display: false, timestamp: 0,
        content: "以上为历史请求，回复已临时收起。先用 memory.source 查原文，不要重复执行。" + refs.join("，"),
      };
      const saving = before - tokens(pointer);
      if (saving <= 0) continue;
      for (const i of removed) rows[i] = [];
      rows[removed[0]] = [pointer];
      toFree -= saving;
    }
  };
  // Phase 2: fold older complete turns first, preserving the most recent HANDOVER_RETAINED_TURNS complete turns.
  const recentBoundary = Math.max(0, starts.length - HANDOVER_RETAINED_TURNS);
  const olderTurns = Array.from({ length: recentBoundary }, (_, idx) => idx);
  foldTurns(olderTurns);
  // Phase 3: only if still over budget, fold remaining pre-current turns while keeping user inputs & current turn intact.
  if (toFree > 0) {
    const recentTurns = Array.from({ length: starts.length - recentBoundary }, (_, idx) => recentBoundary + idx);
    foldTurns(recentTurns);
  }
  return rows.flat();
}

const OVERFLOW_PATTERNS = [
  /prompt (?:is )?too long/i,
  /prompt exceeds max length/i,
  /request_too_large/i,
  /input is too long for requested model/i,
  /exceeds the context window/i,
  /exceeds (?:the )?(?:model'?s )?maximum context length/i,
  /input token count.*exceeds the maximum/i,
  /maximum prompt length is \d+/i,
  /reduce the length of the messages/i,
  /maximum context length is \d+ tokens/i,
  /exceeds (?:the )?maximum allowed input length/i,
  /input \(\d+ tokens\) is longer than the model'?s context length/i,
  /exceeds the limit of \d+/i,
  /exceeds the available context size/i,
  /greater than the context length/i,
  /context window exceeds limit/i,
  /context window exceeded/i,
  /exceeded model token limit/i,
  /too large for model with \d+ maximum context length/i,
  /prompt has [\d,]+ tokens?, but the configured context size is [\d,]+ tokens?/i,
  /model_context_window_exceeded/i,
  /prompt too long; exceeded (?:max )?context length/i,
  /range of input length should be/i,
  /context[_ ]length[_ ]exceeded/i,
  /too many tokens/i,
  /token limit exceeded/i,
];

const NON_OVERFLOW_PATTERNS = [
  /^(?:Throttling error|Service unavailable):/i,
  /rate[_ -]?limit/i,
  /too many requests/i,
  /insufficient[_ ](?:quota|balance|credits)/i,
  /billing[_ ]error/i,
  /credit balance is too low/i,
  /usage limit reached/i,
  /quota[_ ]exceeded/i,
];

export interface OverflowCheckMessage {
  stopReason?: string;
  errorMessage?: string;
  usage?: { input?: number; output?: number; cacheRead?: number };
}

export function isContextOverflow(message: OverflowCheckMessage | undefined, contextWindow?: number, httpStatus?: number): boolean {
  if (!message) return false;
  if (httpStatus !== undefined && (httpStatus === 401 || httpStatus === 402 || httpStatus === 403 || httpStatus === 404 || httpStatus === 429 || httpStatus >= 500)) {
    return false;
  }
  if (message.stopReason === "error" && message.errorMessage) {
    if (NON_OVERFLOW_PATTERNS.some((pattern) => pattern.test(message.errorMessage!))) return false;
    return OVERFLOW_PATTERNS.some((pattern) => pattern.test(message.errorMessage!));
  }
  if (contextWindow && message.stopReason === "length" && (message.usage?.output ?? 0) === 0) {
    const inputTokens = (message.usage?.input ?? 0) + (message.usage?.cacheRead ?? 0);
    if (inputTokens >= contextWindow * 0.99) return true;
  }
  return false;
}
