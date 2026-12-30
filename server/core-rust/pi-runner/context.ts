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

export const HANDOVER_IDLE_TIMEOUT_MS = 90_000;
export const HANDOVER_FOREGROUND_TIMEOUT_MS = 3 * 60_000;
export const HANDOVER_FOREGROUND_EXTENDED_TIMEOUT_MS = 5 * 60_000;
export const HANDOVER_BACKGROUND_TIMEOUT_MS = 10 * 60_000;
export const HANDOVER_PREPARE_NEW_TOKENS = 8_000;
export const HANDOVER_MIN_OUTPUT_RESERVE_CAP = 32_000;
export const HANDOVER_SWAP_SHORT_GAP_MS = 60 * 60_000;
export const HANDOVER_SWAP_LONG_GAP_MS = 6 * 60 * 60_000;
export const HANDOVER_SWAP_MIN_SAVING_TOKENS = 30_000;
export const HANDOVER_RETAINED_TURNS = 2;

export function handoverMinOutputReserve(contextWindow: number, maxOutputTokens: number): number {
  const cap = Math.min(HANDOVER_MIN_OUTPUT_RESERVE_CAP, Math.floor(contextWindow * 0.15));
  return Math.max(256, Math.min(maxOutputTokens, cap));
}

export type HandoverReasoning = "off" | "low" | "medium" | "high" | "xhigh" | "max";

export function handoverReasoning(
  provider: string,
  reasoning: HandoverReasoning | undefined,
  maintain: boolean,
): Exclude<HandoverReasoning, "off"> | undefined {
  if (!reasoning || reasoning === "off") return undefined;
  if (!maintain && provider !== "anthropic") return "low";
  return reasoning;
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

export function formatHandoverRequest(params: {
  workingNote: string | null;
  jobReports: readonly HandoverJobReport[];
  entryIndex: readonly string[];
}): string {
  const parts: string[] = [HANDOVER_INSTRUCTION];
  parts.push(`当前工作笔记（含编号）：\n${params.workingNote?.trim() ? params.workingNote.trim() : "（无）"}`);
  if (params.jobReports.length > 0) {
    const lines = params.jobReports.map((report) => {
      const head = `- [${report.state}] 后台任务「${report.title}」（jobId:${report.jobId}，${report.ref}）\n  结论：${report.summary}`;
      return report.detail ? `${head}\n  明细：\n${report.detail}` : head;
    });
    parts.push(`上一份交接说明之后到达的后台任务回报（资料，不在对话历史里）：\n${lines.join("\n")}`);
  }
  if (params.entryIndex.length > 0) {
    parts.push(`对话条目索引（按顺序，用于准确标注出处 entry:<id>）：\n${params.entryIndex.join("\n")}`);
  }
  return parts.join("\n\n");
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
  for (const [n, start] of starts.entries()) {
    if (toFree <= 0) break;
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
