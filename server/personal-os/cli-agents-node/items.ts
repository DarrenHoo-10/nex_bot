// Pure mappers from Claude Code / Codex transcript records to CliItem
// (plan 3.4). Nothing here touches the disk. Unknown record types are
// ignored, every text field is cut with truncateUtf8, and a tool result
// completes the matching running tool item through ctx.tools.
import {
  CLI_COMPACT_TEXT,
  CLI_LIMITS,
  ITEM_TEXT_MAX,
  SUMMARY_MAX,
  TOOL_OUTPUT_MAX,
  cliAgentMessageItem,
  cliTaskEnd,
  cliTaskNotice,
  formatCliAgentSender,
  isCliCommandRecord,
  modelFailureReason,
  parseCliAgentMessage,
  parseCliTaskNotification,
  truncateUtf8,
  unwrapPastedContent,
  type CliItem,
  type CliNoticeLevel,
  type CliSessionWire,
  type CliTaskEnd,
  type CliToolStatus,
} from "../../../shared/cli-agents.ts";
import { fileURLToPath } from "node:url";
import { createHash } from "node:crypto";
import { isVideoFileName, stripLocalCliMediaHints, videoExtension } from "../../../shared/cli-images.ts";
import { publicFailureText } from "../../../shared/public-errors.ts";
import { formatCompactTokens } from "../../../shared/token-count.ts";
import { claudeCompactUsage } from "./context-usage.ts";
import { isCodexCompactRecord, isSuccessfulCodexCompactItem } from "./native-compact.ts";
import { unwrapInboxWords } from "./inbox.ts";
import { revisedUserText } from "./regeneration.ts";
import { ASK_USER_QUESTION_TOOL, parseAskQuestions } from "../../../shared/ask-question.ts";
import { toolEdits } from "../../../shared/cli-tool-edits.ts";
import { CODEX_ASYNC_QUESTION_TOOL, parseCodexAsyncQuestions, parseCodexQuestionReply } from "./codex-questions.ts";

/** Full device-local tool input/output requested only by the turn ledger. */
export type LedgerToolInputs = Map<string, { input: unknown; output: unknown }>;
export type ToolItem = Extract<CliItem, { kind: "tool" }>;

/** How a message reaches a session that runs outside nex_bot's terminals. Device only: the socket
 * path and the key file location never go to Core, which only learns `sendVia`. */
export type SendRoute =
  | { via: "inbox"; configDir: string; pid: number; socketPath: string; sessionId: string }
  | { via: "daemon"; home: string; threadId: string }
  | { via: "codexQueue"; home: string; threadId: string; version: string }
  | { via: "host"; home: string; sessionId: string };

/** A Codex chat that exists only in the App's database (no rollout file). */
export interface AppChat {
  home: string;
  threadId: string;
}

/** Device-only local process identity for native caller verification. Never sent to Core. */
export interface LocalProcessIdentity {
  pids: number[];
  /** OS process creation timestamp recorded by the harness (e.g. Claude `procStart` / `procStartFt`). */
  procStart?: string;
  /** True when the PID may be shared across multiple sessions/threads. */
  sharedPid?: boolean;
}

/** A session row as the scanners and the discovery keep it on the computer.
 * `transcript` is the session file path (empty when none exists yet) and is
 * never sent to Core; neither are `route`, `appChat`, and `localProcess`. */
export type LocalSession = CliSessionWire & {
  transcript: string;
  route?: SendRoute;
  appChat?: AppChat;
  localProcess?: LocalProcessIdentity;
};

/** Cuts to `max` UTF-16 units without splitting a surrogate pair (the wire
 * parsers cap strings in units). */
export function clipUnits(text: string, max: number): string {
  if (text.length <= max) return text;
  let end = max;
  const code = text.charCodeAt(end - 1);
  if (code >= 0xd800 && code <= 0xdbff) end -= 1;
  return text.slice(0, end);
}

/** Session-row fields a record can update. Metadata records produce only this. */
export interface RowUpdate {
  customTitle?: string;
  aiTitle?: string;
  agentName?: string;
  mode?: string;
  prUrl?: string;
  model?: string;
}

export interface MappedRecord {
  items: CliItem[];
  row?: RowUpdate;
}

export interface TranscriptImage { kind: "file" | "inline" | "marker" | "markdown"; value: string }
export function imageLocator(offset: number, source: TranscriptImage): string {
  return `history:${offset}:${createHash("sha256").update(source.kind).update("\0").update(source.value).digest("hex")}`;
}

export interface ItemContext {
  imageRef?: (offset: number, source: TranscriptImage) => string;
  /** file segment name, the stable prefix of ids without a native id */
  segment: string;
  /** byte offset of the line in its file */
  offset: number;
  /** Codex: the file carries event_msg/item_completed, so only those are used */
  codexV2?: boolean;
  /** timestamp used when a record has none */
  fallbackTs?: number;
  /** running tool items by tool_use_id / call_id. A result mutates the item in
   * place and returns it again, so callers that keep the map see the update. */
  tools?: Map<string, ToolItem>;
  /** emit the registered tool object itself instead of a copy (paging: later
   * results complete items that are already in the page) */
  shareTools?: boolean;
  /** Backward history scans encounter a result before its call when they are in different blocks. */
  pendingResults?: Map<string, Pick<ToolItem, "status" | "output">>;
}

/** Rewrite local Markdown image/video destinations only. Keep literal examples inside code intact. */
export function localImageLinks(item: CliItem, ctx: ItemContext): CliItem {
  const imageRef = ctx.imageRef;
  if (!imageRef || (item.kind !== "assistant" && item.kind !== "user") || !item.text.includes("](")) return item;
  let count = 0;
  const text = item.text.replace(/`{3}[\s\S]*?`{3}|`[^`\n]*`|(!?\[([^\]\n]*)\]\()\s*(?:<([^<>\n]+)>|([^\]\n]*?\.(?:png|jpe?g|webp|mp4|m4v|webm|mov)))\s*\)/gi,
    (match, before?: string, label?: string, quoted?: string, bare?: string) => {
      if (!before || count >= 20) return match;
      let value = (quoted ?? bare ?? "").trim();
      if (/^file:\/\//i.test(value)) {
        try { value = fileURLToPath(value); } catch { return match; }
      } else {
        if (/^(?:[a-z][a-z+.-]{1,}:|[\\/]{2}|\/api\/)/i.test(value)) return match;
        try { value = decodeURIComponent(value).replace(/^\/([a-z]:[\\/])/i, "$1"); } catch { /* a literal percent in a filename */ }
      }
      const videoExt = videoExtension(value);
      const isImg = /\.(?:png|jpe?g|webp)$/i.test(value);
      if (!isImg && !videoExt) return match;
      if (isImg && !before.startsWith("!")) return match;
      count++;
      const locator = imageRef(ctx.offset, { kind: "markdown", value });
      if (videoExt) {
        const cleanLabel = (label ?? "").trim();
        const fallbackName = value.split(/[\\/]/).pop() || `视频.${videoExt}`;
        const finalLabel = cleanLabel
          ? (isVideoFileName(cleanLabel) ? cleanLabel : `${cleanLabel}.${videoExt}`)
          : fallbackName;
        return `![${finalLabel.replace(/[[\]\\\r\n]/g, "_")}](${locator})`;
      }
      return before + locator + ")";
    });
  return text === item.text ? item : { ...item, text };
}

export function itemHasImage(item: CliItem, itemId: string, locator: string): boolean {
  return item.id === itemId && (item.kind === "user" || item.kind === "assistant") &&
    ((item.kind === "user" && !!item.images?.includes(locator)) || item.text.includes("(" + locator + ")"));
}

export const COMPACT_TEXT = CLI_COMPACT_TEXT;
/** Stop pressed in NexBot, as the session's record shows it. */
export const REMOTE_STOP_TEXT = "你在 NexBot 上按了停止";
const TOOL_INDEX_MAX = 2000;
/** a text block made only of `<system-reminder>` sections */
const SYSTEM_REMINDER_BLOCK = /^\s*(?:<system-reminder>(?:(?!<\/system-reminder>)[\s\S])*<\/system-reminder>\s*)+$/;
const ID_MAX = 200;

type Rec = Record<string, unknown>;

function isRec(value: unknown): value is Rec {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function asStr(value: unknown): string | undefined {
  return typeof value === "string" ? value : undefined;
}

function nonEmpty(value: unknown): string | undefined {
  return typeof value === "string" && value.length > 0 ? value : undefined;
}

function parseTs(value: unknown, fallback: number | undefined): number {
  if (typeof value === "string") {
    const ms = Date.parse(value);
    if (Number.isFinite(ms) && ms >= 0) return Math.trunc(ms);
  } else if (typeof value === "number" && Number.isFinite(value) && value >= 0) {
    return Math.trunc(value < 1e11 ? value * 1000 : value);
  }
  return fallback ?? 0;
}

function clipId(id: string): string {
  return id.length > ID_MAX ? id.slice(0, ID_MAX) : id;
}

function fallbackId(ctx: ItemContext, suffix?: string | number): string {
  const base = `${ctx.segment}:${ctx.offset}`;
  return clipId(suffix === undefined ? base : `${base}:${suffix}`);
}

function cleanUserText(text: string): string {
  return stripLocalCliMediaHints(revisedUserText(text));
}

function itemText(text: string): string {
  return truncateUtf8(text, ITEM_TEXT_MAX);
}

function summary(text: string): string {
  return truncateUtf8(text, SUMMARY_MAX);
}

function output(text: string): string {
  return truncateUtf8(text, TOOL_OUTPUT_MAX);
}

function notice(id: string, ts: number, level: "info" | "error", text: string): CliItem {
  return { kind: "notice", id: clipId(id), ts, level, text: truncateUtf8(text, 4096) };
}

function registerTool(ctx: ItemContext, callId: string | undefined, item: ToolItem): void {
  if (!callId) return;
  const tools = (ctx.tools ??= new Map());
  tools.delete(callId);
  tools.set(callId, item);
  if (tools.size > TOOL_INDEX_MAX) {
    const oldest = tools.keys().next().value;
    if (oldest !== undefined) tools.delete(oldest);
  }
}

/** Completes a registered tool item in place. Returns it (a copy unless
 * ctx.shareTools), or null when unknown. */
function completeTool(ctx: ItemContext, callId: string | undefined, status: "ok" | "error", text: string | undefined): ToolItem | null {
  if (!callId) return null;
  const tool = ctx.tools?.get(callId);
  if (!tool) {
    ctx.pendingResults?.set(callId, { status, ...(text ? { output: output(text) } : {}) });
    return null;
  }
  tool.status = status;
  if (text !== undefined && text !== "") tool.output = output(text);
  return ctx.shareTools ? tool : { ...tool };
}

const SUMMARY_KEYS: readonly string[] = [
  "command",
  "commandline",
  "cmd",
  "file_path",
  "filepath",
  "targetfile",
  "path",
  "pattern",
  "url",
  "query",
  "searchpath",
  "directorypath",
  "task_name",
  "taskname",
  "description",
  "prompt",
];

/** One short line for a tool call's arguments, at most SUMMARY_MAX bytes.
 * Matches canonical snake_case, camelCase and PascalCase keys across harnesses;
 * future harnesses may pass extra priority keys without changing this helper. */
export function summarizeInput(input: unknown, extraKeys?: readonly string[]): string {
  if (typeof input === "string") return summary(input);
  if (!isRec(input)) return input === undefined || input === null ? "" : summary(String(input));
  if (input.run_in_background === true) {
    const command = typeof input.command === "string" ? truncateUtf8(input.command, 200) : undefined;
    const title = input.description ?? input.prompt;
    const description = typeof title === "string" ? truncateUtf8(title, 200) : undefined;
    if (command || description) return summary(JSON.stringify({ run_in_background: true, command, description }));
  }
  if (typeof input.subject === "string" && typeof input.description === "string") {
    return summary(JSON.stringify({ subject: truncateUtf8(input.subject, 200), taskId: input.taskId, status: input.status }));
  }
  const byLower = new Map<string, unknown>();
  for (const [key, value] of Object.entries(input)) {
    const normalized = key.toLowerCase();
    if (!byLower.has(normalized)) byLower.set(normalized, value);
  }
  // a sub-agent call names its task (Claude's Agent `description`, Codex's spawn_agent `task_name`);
  // `prompt` and `message` are the whole brief
  const keys = extraKeys?.length ? [...extraKeys.map((key) => key.toLowerCase()), ...SUMMARY_KEYS] : SUMMARY_KEYS;
  for (const key of keys) {
    const value = byLower.get(key);
    if (typeof value === "string" && value) return summary(value);
    if ((key === "command" || key === "cmd") && Array.isArray(value) && value.every((part) => typeof part === "string")) {
      return summary(value.join(" "));
    }
  }
  try {
    return summary(JSON.stringify(input) ?? "");
  } catch {
    return "";
  }
}

/** Wire-safe CliItem builders shared by every harness adapter so limits and
 * argument summarization stay identical across Claude, Codex, AGY, ZCode and
 * future harnesses. */
export function buildUserItem(input: {
  id: string;
  ts: number;
  text: string;
  images?: string[];
  queued?: boolean;
  queuedByUser?: boolean;
}): Extract<CliItem, { kind: "user" }> {
  const images = input.images?.filter(Boolean).slice(0, CLI_LIMITS.images).map((entry) => clipUnits(entry, CLI_LIMITS.imagePath));
  return {
    kind: "user",
    id: clipId(input.id),
    ts: input.ts,
    text: itemText(revisedUserText(input.text)),
    ...(images?.length ? { images } : {}),
    ...(input.queued ? { queued: true } : {}),
    ...(input.queuedByUser ? { queuedByUser: true } : {}),
  };
}

export function buildAssistantItem(input: {
  id: string;
  ts: number;
  text: string;
  replyPhase?: "commentary" | "final" | "artifact";
}): Extract<CliItem, { kind: "assistant" }> {
  return {
    kind: "assistant",
    id: clipId(input.id),
    ts: input.ts,
    text: itemText(input.text),
    ...(input.replyPhase ? { replyPhase: input.replyPhase } : {}),
  };
}

export function buildThinkingItem(input: { id: string; ts: number; text: string }): Extract<CliItem, { kind: "thinking" }> {
  return { kind: "thinking", id: clipId(input.id), ts: input.ts, text: summary(input.text) };
}

export function buildToolItem(input: {
  id: string;
  ts: number;
  name: string;
  input?: unknown;
  status: CliToolStatus;
  output?: unknown;
  inputKeys?: readonly string[];
}): ToolItem {
  const renderedOutput = input.output === undefined ? "" : output(jsonText(input.output));
  const edits = input.input === undefined ? undefined : toolEdits(input.name, input.input);
  return {
    kind: "tool",
    id: clipId(input.id),
    ts: input.ts,
    name: clipUnits(input.name, CLI_LIMITS.toolName),
    input: input.input === undefined ? "" : summarizeInput(input.input, input.inputKeys),
    status: input.status,
    ...(renderedOutput ? { output: renderedOutput } : {}),
    ...(edits ? { edits } : {}),
  };
}

export function buildNoticeItem(input: {
  id: string;
  ts: number;
  level: CliNoticeLevel;
  text: string;
  taskEnd?: CliTaskEnd;
}): Extract<CliItem, { kind: "notice" }> {
  return {
    kind: "notice",
    id: clipId(input.id),
    ts: input.ts,
    level: input.level,
    text: truncateUtf8(input.text, CLI_LIMITS.noticeText),
    ...(input.taskEnd ? { taskEnd: input.taskEnd } : {}),
  };
}

/** Appends a streaming chunk to an assistant or thinking item under the wire cap. */
export function appendItemText(item: Extract<CliItem, { kind: "assistant" | "thinking" }>, delta: string): void {
  item.text = item.kind === "thinking" ? summary(item.text + delta) : itemText(item.text + delta);
}

/** Applies a streaming tool update under the same caps as transcript readers. */
export function updateToolItem(
  item: ToolItem,
  patch: { name?: string; status?: CliToolStatus; rawInput?: unknown; rawOutput?: unknown; inputKeys?: readonly string[] },
): void {
  if (patch.name) item.name = clipUnits(patch.name, CLI_LIMITS.toolName);
  if (patch.status) item.status = patch.status;
  if (patch.rawInput !== undefined) item.input = summarizeInput(patch.rawInput, patch.inputKeys);
  if (patch.rawOutput !== undefined) item.output = output(jsonText(patch.rawOutput));
}

function jsonText(value: unknown): string {
  if (typeof value === "string") return value;
  try {
    return JSON.stringify(value) ?? "";
  } catch {
    return "";
  }
}

/** Text of a message.content-like value: a string, or text-ish blocks. */
function blocksText(content: unknown, imagePlaceholder = false, skipReminders = false): string {
  if (typeof content === "string") return content;
  if (!Array.isArray(content)) return "";
  const parts: string[] = [];
  for (const block of content) {
    if (typeof block === "string") {
      if (!skipReminders || !SYSTEM_REMINDER_BLOCK.test(block)) parts.push(block);
    } else if (isRec(block)) {
      const text = asStr(block.text);
      if (text !== undefined && (block.type === undefined || /text/i.test(String(block.type)))) {
        if (!skipReminders || !SYSTEM_REMINDER_BLOCK.test(text)) parts.push(text);
      } else if (imagePlaceholder && typeof block.type === "string" && /image/i.test(block.type)) {
        parts.push("[image]");
      }
    }
  }
  return parts.join("\n");
}

const IMAGE_SOURCE_RE = /\[Image(?: #\d+)?: source: ([^\]\n]+)\]/g;

/** Pulls `[Image: source: <path>]` markers out of text. */
function extractImagePaths(text: string): { text: string; images: string[] } {
  const images: string[] = [];
  const cleaned = text.replace(IMAGE_SOURCE_RE, (_m, p: string) => {
    images.push(p.trim());
    return "";
  });
  return { text: images.length > 0 ? cleaned.trim() : text, images };
}

// ---------------------------------------------------------------------------
// Claude

function remoteInboxItem(remote: { text: string } | { stop: true }, baseId: string, ts: number): CliItem {
  return "stop" in remote
    ? notice(baseId, ts, "info", REMOTE_STOP_TEXT)
    : { kind: "user", id: baseId, ts, text: itemText(cleanUserText(remote.text)) };
}

function claudePeerItem(origin: Rec, fallbackText: string, baseId: string, ts: number): CliItem | null {
  if (origin.kind !== "peer") return null;
  const body = typeof origin.body === "string" ? origin.body : undefined;
  const remote = (body ? unwrapInboxWords(body) : null) ?? unwrapInboxWords(fallbackText);
  if (remote) return remoteInboxItem(remote, baseId, ts);
  const parsed = parseCliAgentMessage(fallbackText);
  const cleanBody = (body ?? parsed?.body ?? "").trim();
  if (!cleanBody) return null;
  const rawFrom = nonEmpty(origin.from) ?? nonEmpty(origin.senderTaskId);
  const rawName = nonEmpty(origin.name);
  const isAgent =
    parsed?.source === "agent" ||
    nonEmpty(origin.senderTaskId) !== undefined ||
    (rawFrom !== undefined && !rawFrom.startsWith("uds:") && !rawFrom.startsWith("local_"));
  const source: "agent" | "session" = isAgent ? "agent" : "session";
  const sender = formatCliAgentSender(source, rawFrom, rawName) ?? parsed?.sender ?? (isAgent ? "子 Agent" : "其他会话");
  return cliAgentMessageItem(baseId, ts, { source, sender, body: cleanBody });
}

export function claudeRecordToItems(record: unknown, ctx: ItemContext): MappedRecord {
  const none: MappedRecord = { items: [] };
  if (!isRec(record)) return none;
  const type = asStr(record.type);
  if (!type) return none;

  switch (type) {
    case "custom-title": {
      const customTitle = nonEmpty(record.customTitle);
      return customTitle ? { items: [], row: { customTitle } } : none;
    }
    case "ai-title": {
      const aiTitle = nonEmpty(record.aiTitle);
      return aiTitle ? { items: [], row: { aiTitle } } : none;
    }
    case "agent-name": {
      const agentName = nonEmpty(record.agentName);
      return agentName ? { items: [], row: { agentName } } : none;
    }
    case "mode": {
      const mode = nonEmpty(record.mode);
      return mode ? { items: [], row: { mode } } : none;
    }
    case "pr-link": {
      const prUrl = nonEmpty(record.prUrl) ?? nonEmpty(record.url);
      return prUrl ? { items: [], row: { prUrl } } : none;
    }
    case "user":
    case "assistant":
    case "system":
    case "attachment":
      break;
    default:
      return none; // queue-operation, last-prompt, file-history-*, api-request*, cost-state, ...
  }

  if (record.isSidechain === true) return none; // sub-agent records
  const ts = parseTs(record.timestamp, ctx.fallbackTs);
  const uuid = nonEmpty(record.uuid);
  const baseId = clipId(uuid ?? fallbackId(ctx));
  const message = isRec(record.message) ? record.message : undefined;

  if (type === "user") {
    if (record.isCompactSummary === true) return { items: [notice(baseId, ts, "info", COMPACT_TEXT)] };
    const origin = isRec(record.origin) ? record.origin : undefined;
    if (origin?.kind === "task-notification") {
      const task = parseCliTaskNotification(blocksText(message?.content));
      return task ? { items: [cliTaskNotice(baseId, ts, task)] } : none;
    }
    if (origin?.kind === "peer") {
      const peer = claudePeerItem(origin, blocksText(message?.content, false, true), baseId, ts);
      return peer ? { items: [peer] } : none;
    }
    if (record.isMeta === true) {
      const remote = unwrapInboxWords(blocksText(message?.content, false, true));
      if (remote) return { items: [remoteInboxItem(remote, baseId, ts)] };
      const task = parseCliTaskNotification(blocksText(message?.content));
      return task ? { items: [cliTaskNotice(baseId, ts, task)] } : none;
    }
    return { items: claudeUser(record, message, ctx, baseId, ts) };
  }

  if (type === "assistant") return claudeAssistant(record, message, ctx, uuid, ts);

  if (type === "attachment") {
    const attachment = isRec(record.attachment) ? record.attachment : undefined;
    if (attachment?.type === "task_notification") {
      const task = cliTaskEnd(attachment.taskId, attachment.status);
      return task ? { items: [cliTaskNotice(baseId, ts, task)] } : none;
    }
    if (!attachment || attachment.type !== "queued_command") return none;
    const raw = attachment.prompt ?? attachment.content ?? attachment.text;
    const text = unwrapPastedContent(blocksText(raw, false, true));
    const origin = isRec(attachment.origin) ? attachment.origin : undefined;
    if (attachment.commandMode === "task-notification" || origin?.kind === "task-notification") {
      const task = parseCliTaskNotification(text);
      return task ? { items: [cliTaskNotice(baseId, ts, task)] } : none;
    }
    if (origin?.kind === "peer") {
      const peer = claudePeerItem(origin, text, baseId, ts);
      return peer ? { items: [peer] } : none;
    }
    const remote = unwrapInboxWords(text);
    if (remote) return { items: [remoteInboxItem(remote, baseId, ts)] };
    const peer = parseCliAgentMessage(text);
    if (peer) return { items: [cliAgentMessageItem(baseId, ts, peer)] };
    if (attachment.isMeta === true) return none;
    const cleaned = cleanUserText(text);
    if (!cleaned.trim()) return none;
    return { items: [{ kind: "user", id: baseId, ts, text: itemText(cleaned), queued: true, ...(attachment.commandMode === "prompt" ? { queuedByUser: true } : {}) }] };
  }

  // system
  const subtype = asStr(record.subtype);
  if (subtype === "api_error") {
    const raw = systemErrorText(record);
    if (isRetryingApiError(record)) {
      const attempt = typeof record.retryAttempt === "number" ? record.retryAttempt : undefined;
      const max = typeof record.maxRetries === "number" ? record.maxRetries : undefined;
      const progress = attempt !== undefined && max !== undefined ? `（${attempt}/${max}）` : "";
      const reason = modelFailureReason(raw) ?? publicFailureText(raw, "请求异常");
      return { items: [notice(baseId, ts, "info", `模型请求重试中${progress}：${reason}`)] };
    }
    return { items: [notice(baseId, ts, "error", raw)] };
  }
  if (subtype === "compact_boundary") {
    const { before, after } = claudeCompactUsage(record.compactMetadata);
    const label = before && after ? `${COMPACT_TEXT} · ${formatCompactTokens(before)} → ${formatCompactTokens(after)}` : COMPACT_TEXT;
    return { items: [notice(baseId, ts, "info", label)] };
  }
  if (subtype === "local_command") {
    const text = stripTags(asStr(record.content) ?? blocksText(record.content));
    if (!text) return none;
    return { items: [notice(baseId, ts, "info", text)] };
  }
  return none;
}

function stripTags(text: string): string {
  return text
    .replace(/<\/?[a-z][\w-]*>/gi, " ")
    .replace(/[ \t]+/g, " ")
    .replace(/\s*\n\s*/g, "\n")
    .trim();
}

/** True when Claude's `system/api_error` record is an intermediate SDK retry rather than a terminal failure. */
export function isRetryingApiError(record: Rec): boolean {
  const attempt = typeof record.retryAttempt === "number" ? record.retryAttempt : undefined;
  const max = typeof record.maxRetries === "number" ? record.maxRetries : undefined;
  if (attempt !== undefined && max !== undefined) return max > 0 && attempt < max;
  return attempt !== undefined && attempt > 0 && typeof record.retryInMs === "number" && record.retryInMs > 0;
}

/** Only send a short, classified reason to Core. API bodies can contain credentials. */
export function claudeApiFailure(record: Rec): string | undefined {
  if (record.isSidechain === true || isRetryingApiError(record)) return;
  if (record.type === "assistant" && record.isApiErrorMessage === true) {
    const message = isRec(record.message) ? blocksText(record.message.content) : "";
    return modelFailureReason("API error: " + (asStr(record.error) ?? "") + " " + message) ?? "模型请求失败";
  }
  if (record.type === "system" && record.subtype === "api_error") {
    return modelFailureReason("API error: " + systemErrorText(record)) ?? "模型请求失败";
  }
}

function systemErrorText(record: Rec): string {
  const direct = nonEmpty(record.content) ?? nonEmpty(record.message);
  if (direct) return direct;
  const error = record.error;
  if (typeof error === "string") return error;
  if (isRec(error)) {
    const inner = isRec(error.error) ? error.error : undefined;
    const deep = inner && isRec(inner.error) ? inner.error : undefined;
    const cause = isRec(error.cause) ? error.cause : undefined;
    const status = typeof error.status === "number" ? error.status : undefined;
    const innerType = nonEmpty(inner?.type);
    const kind = nonEmpty(deep?.type) ?? (innerType && innerType !== "error" ? innerType : undefined) ?? nonEmpty(error.type);
    const code = nonEmpty(error.code) ?? nonEmpty(cause?.code);
    const message = nonEmpty(deep?.message) ?? nonEmpty(inner?.message) ?? nonEmpty(error.message) ?? nonEmpty(cause?.message);
    const headParts: string[] = [];
    if (status !== undefined) headParts.push(`HTTP ${status}`);
    if (kind && (!message || !message.toLowerCase().includes(kind.toLowerCase()))) headParts.push(kind);
    if (code && (!message || !message.toLowerCase().includes(code.toLowerCase()))) headParts.push(code);
    const head = headParts.join(" ");
    if (head && message) return `${head}: ${message}`;
    if (message) return message;
    if (head) return head;
  }
  return "API error";
}

function claudeUser(record: Rec, message: Rec | undefined, ctx: ItemContext, baseId: string, ts: number): CliItem[] {
  const content = message?.content;
  const out: CliItem[] = [];
  const texts: string[] = [];
  const images: string[] = [];
  let sawImage = false;

  if (typeof content === "string") {
    texts.push(content);
  } else if (Array.isArray(content)) {
    for (const block of content) {
      if (!isRec(block)) continue;
      switch (block.type) {
        case "text":
          // the desktop app sends its own context (worktree path, dates) as separate reminder blocks
          if (typeof block.text === "string" && !SYSTEM_REMINDER_BLOCK.test(block.text)) texts.push(block.text);
          break;
        case "image": {
          sawImage = true;
          const source = isRec(block.source) ? block.source : undefined;
          const path = nonEmpty(source?.path) ?? nonEmpty(block.path) ?? (source?.type === "file" ? nonEmpty(source.file_path) : undefined);
          if (path) images.push(ctx.imageRef?.(ctx.offset, { kind: "file", value: path }) ?? path);
          else if (source?.type === "base64" && typeof source.data === "string" && source.data && ctx.imageRef) {
            images.push(ctx.imageRef(ctx.offset, { kind: "inline", value: source.data }));
          }
          break;
        }
        case "tool_result": {
          const id = asStr(block.tool_use_id);
          const text = blocksText(block.content, true);
          const tool = completeTool(ctx, id, block.is_error === true ? "error" : "ok", text);
          if (tool) out.push(tool);
          break;
        }
        default:
          break;
      }
    }
  }

  // `/model` and other commands: their bookkeeping records are not the user's words
  if (texts.length > 0 && texts.every(isCliCommandRecord)) texts.length = 0;
  let text = unwrapPastedContent(texts.join("\n\n"));
  const remote = unwrapInboxWords(text);
  if (remote && "stop" in remote) {
    out.unshift(notice(baseId, ts, "info", REMOTE_STOP_TEXT));
    return out;
  }
  if (remote) text = remote.text;
  text = cleanUserText(text);
  const extracted = extractImagePaths(text);
  text = extracted.text;
  // Claude may include both the pasted bytes and a textual source marker for the same image.
  if (!ctx.imageRef || !images.length) {
    images.push(...extracted.images.map(value => ctx.imageRef?.(ctx.offset, { kind: "marker", value }) ?? value));
  }
  if (text.trim() === "" && images.length === 0 && sawImage) text = "[image]";
  if (text.trim() !== "" || images.length > 0) {
    const user: CliItem = { kind: "user", id: baseId, ts, text: itemText(text) };
    if (images.length > 0) user.images = images.slice(0, 20);
    if (record.isQueued === true) user.queued = true;
    out.unshift(user);
  }
  return out;
}

function claudeAssistant(record: Rec, message: Rec | undefined, ctx: ItemContext, uuid: string | undefined, ts: number): MappedRecord {
  const row: RowUpdate = {};
  const model = nonEmpty(message?.model);
  if (model && !model.startsWith("<")) row.model = model;
  const result = (items: CliItem[]): MappedRecord => (row.model ? { items, row } : { items });
  const content = message?.content;
  const idFor = (index: number) => clipId(uuid ? `${uuid}:${index}` : fallbackId(ctx, index));

  if (record.isApiErrorMessage === true) {
    const text = blocksText(content) || asStr(record.error) || "API error";
    if (isRetryingApiError(record)) return result([notice(idFor(0), ts, "info", "模型请求重试中")]);
    return result([notice(idFor(0), ts, "error", text)]);
  }
  const blocks: unknown[] = typeof content === "string" ? [{ type: "text", text: content }] : Array.isArray(content) ? content : [];
  const items: CliItem[] = [];
  blocks.forEach((block, index) => {
    if (!isRec(block)) return;
    switch (block.type) {
      case "text": {
        const text = asStr(block.text);
        if (text && text.trim()) {
          const reason = message?.stop_reason;
          const phase = reason === "tool_use" ? "commentary" : reason === "end_turn" || reason === "stop_sequence" ? "final" : undefined;
          items.push({ kind: "assistant", id: idFor(index), ts, text: itemText(text), ...(phase && { replyPhase: phase }) });
        }
        break;
      }
      case "thinking": {
        const text = asStr(block.thinking) ?? asStr(block.text);
        if (text && text.trim()) items.push({ kind: "thinking", id: idFor(index), ts, text: summary(text) });
        break;
      }
      case "tool_use": {
        const name = asStr(block.name) ?? "tool";
        const questions = name === ASK_USER_QUESTION_TOOL ? parseAskQuestions(block.input) : null;
        const edits = questions ? undefined : toolEdits(name, block.input);
        const tool: ToolItem = {
          kind: "tool",
          id: idFor(index),
          ts,
          name: truncateUtf8(name, 200),
          input: questions ? summary(questions.map((entry) => entry.question).join("\n")) : summarizeInput(block.input),
          status: "running",
          ...(edits ? { edits } : {}),
        };
        registerTool(ctx, asStr(block.id), tool);
        items.push(ctx.shareTools ? tool : { ...tool });
        break;
      }
      default:
        break;
    }
  });
  return result(items);
}

// ---------------------------------------------------------------------------
// Codex

/** Returns the lower-cased type with separators removed: `UserMessage`,
 * `user_message` and `userMessage` all become `usermessage`. */
function norm(value: unknown): string {
  return typeof value === "string" ? value.toLowerCase().replace(/[_-]/g, "") : "";
}

const CODEX_INJECTED_USER = /^\s*(<environment_context>|<user_instructions>|<turn_aborted>|<permissions instructions>|# AGENTS\.md instructions|<INSTRUCTIONS>)/;

/** A Codex app answer to `request_user_input_async` (the reply envelope) as the person's message: the answers alone. */
function codexReplyItem(id: string, ts: number, text: string): MappedRecord | null {
  const rows = parseCodexQuestionReply(text);
  if (!rows) return null;
  const answers = rows.map((row) => row.answer.trim()).filter(Boolean).join("\n");
  return { items: answers ? [{ kind: "user", id, ts, text: itemText(answers) }] : [] };
}

function codexSubagentNotification(text: string): CliTaskEnd | undefined {
  const match = /^\s*<subagent_notification>([\s\S]*?)<\/subagent_notification>\s*$/.exec(text);
  if (!match) return undefined;
  try {
    const parsed = JSON.parse(match[1]!.trim());
    if (!isRec(parsed) || typeof parsed.agent_path !== "string") return undefined;
    const status = isRec(parsed.status) ? Object.keys(parsed.status)[0] : typeof parsed.status === "string" ? parsed.status : undefined;
    return cliTaskEnd(parsed.agent_path, status);
  } catch {
    return undefined;
  }
}

export function codexRecordToItems(record: unknown, ctx: ItemContext): MappedRecord {
  const none: MappedRecord = { items: [] };
  if (!isRec(record)) return none;
  const type = asStr(record.type);
  const payload = isRec(record.payload) ? record.payload : undefined;
  if (!type || !payload) return none;
  const ts = parseTs(record.timestamp, ctx.fallbackTs);

  switch (type) {
    case "turn_context": {
      const model = nonEmpty(payload.model);
      return model ? { items: [], row: { model } } : none;
    }
    case "compacted":
    case "event_msg":
      if (type === "compacted" || payload.type === "context_compacted") {
        return isCodexCompactRecord(record) ? { items: [notice(fallbackId(ctx), ts, "info", COMPACT_TEXT)] } : none;
      }
      return codexEvent(payload, ctx, ts);
    case "response_item":
      return ctx.codexV2 ? none : codexResponseItem(payload, ctx, ts);
    default:
      return none; // session_meta, world_state, unknown
  }
}

/** Fallback label when a Codex turn explicitly fails without a classified reason. */
export const CODEX_TURN_FAILURE = "Codex 执行失败";

// Native errors can be an enum string or an externally tagged object. Use
// only categories and short diagnostic fields, never display the raw message.
function codexErrorInfo(value: unknown): { kind: string; detail?: Rec } {
  if (typeof value === "string") return { kind: norm(value.trim()) };
  if (!isRec(value)) return { kind: "" };
  const direct = nonEmpty(value.type) ?? nonEmpty(value.kind) ?? nonEmpty(value.code);
  if (direct || value.message || value.httpStatusCode || value.http_status_code || value.status) {
    return { kind: norm(direct?.trim()), detail: value };
  }
  for (const [name, entry] of Object.entries(value)) {
    if (isRec(entry)) return { kind: norm(name), detail: entry };
    if (typeof entry === "string" && entry.trim()) return { kind: norm(name), detail: { message: entry } };
  }
  return { kind: "" };
}

function codexHttpStatus(...sources: (Rec | undefined)[]): number | undefined {
  for (const source of sources) {
    const status = source?.httpStatusCode ?? source?.http_status_code ?? source?.status;
    if (typeof status === "number" && Number.isInteger(status) && status >= 400 && status <= 599) return status;
  }
  return undefined;
}

export function codexTurnFailure(error: unknown): string | undefined {
  const outer = isRec(error) ? error : {};
  const inner = isRec(outer.error) ? outer.error : undefined;
  const deep = isRec(inner?.error) ? inner.error : undefined;
  const cause = isRec(outer.cause) ? outer.cause : undefined;
  const { kind, detail } = codexErrorInfo(outer.codex_error_info ?? outer.codexErrorInfo ?? inner?.codex_error_info ?? inner?.codexErrorInfo);
  const status = codexHttpStatus(detail, deep, inner, outer);
  const text = [error, outer.error, deep?.message, inner?.message, outer.message, cause?.message, outer.content,
    detail?.message, outer.additional_details, outer.additionalDetails, deep?.code, inner?.code, outer.code,
    cause?.code, deep?.type, inner?.type, outer.type]
    .flatMap(value => typeof value === "string" ? [value.slice(0, 4096)] : []).join(" ").trim().slice(0, 4096);
  if (!kind && !status && !text) return;
  if (/failed to load workspace requirements/i.test(text)) return "Codex 无法加载工作区要求";

  // A local process can time out or exit with code 500. Only provider
  // errors should trigger Core's model retry policy.
  switch (kind) {
    case "sandboxerror": return "Codex 沙箱执行失败";
    case "other": case "threadrollbackfailed": return CODEX_TURN_FAILURE;
    case "contextwindowexceeded": case "contextlengthexceeded": return "对话内容超出了模型的上下文长度";
    case "usagelimitexceeded": case "insufficientquota": return "模型服务的额度已用完";
    case "unauthorized": case "authenticationerror": case "permissiondenied": case "forbidden":
      return (status === 403 || /\b403\b/.test(text)) && /request not allowed/i.test(text)
        ? "模型服务拒绝了当前网络，请检查代理" : "模型服务的密钥无效或没有权限";
    case "modelnotfound": return "找不到这个模型，请换一个模型";
    case "ratelimitexceeded": case "ratelimited": case "toomanyrequests": return "模型服务请求太频繁，被限流了";
    case "timeout": case "requesttimeout": case "gatewaytimeout": return "模型服务响应超时";
    case "serveroverloaded": case "internalservererror": case "serviceunavailable": return "模型服务暂时不可用";
  }
  if (/usage[_ -]?limit|insufficient[_ -]?quota|quota[_ -]?exceeded|exceeded your current quota|billing[_ -]?error|credit balance is too low/i.test(text)) {
    return "模型服务的额度已用完";
  }
  if (/context[_ -]?(?:window|length)[_ -]?exceeded|maximum context length|prompt is too long/i.test(text)) return "对话内容超出了模型的上下文长度";
  if (/authentication_error|invalid[_ -]?api[_ -]?key|incorrect api key|permission_error/i.test(text)) return "模型服务的密钥无效或没有权限";
  if (/model_not_found|model\b[^.\n]{0,60}\bdoes not exist/i.test(text)) return "找不到这个模型，请换一个模型";
  const classified = modelFailureReason(status ? `HTTP ${status} ${text}` : text);
  if (classified) return classified;
  if (kind === "responsetoomanyfailedattempts") return "模型服务暂时不可用";
  if (["httpconnectionfailed", "responsestreamconnectionfailed", "responsestreamdisconnected"].includes(kind)) {
    return "连接不上模型服务";
  }
  return CODEX_TURN_FAILURE;
}

// Keep the native turn ID first so the history reader can seek to this item.
const CODEX_FAILURE_SUFFIX = ":codex-turn-error";

export function codexFailureNotice(id: string, ts: number, reason: string): CliItem {
  return notice(id.slice(0, ID_MAX - CODEX_FAILURE_SUFFIX.length) + CODEX_FAILURE_SUFFIX, ts, "error", reason);
}

export function isCodexFailureNotice(item: CliItem): item is Extract<CliItem, { kind: "notice" }> & { level: "error" } {
  return item.kind === "notice" && item.level === "error" && item.id.endsWith(CODEX_FAILURE_SUFFIX);
}

/** Extracts the native Codex turn ID from a mapped turn marker or failure notice, excluding synthetic `<segment>:<offset>` IDs. */
export function codexTurnIdFromItem(item: CliItem, segment?: string): string | undefined {
  if (isCodexFailureNotice(item)) {
    const raw = item.id.slice(0, -CODEX_FAILURE_SUFFIX.length);
    if (!raw) return undefined;
    if (segment && raw.startsWith(segment + ":") && /^\d+$/.test(raw.slice(segment.length + 1))) return undefined;
    return raw;
  }
  if (item.kind === "turn") {
    const suffix = `:${item.phase}`;
    if (!item.id.endsWith(suffix)) return undefined;
    return item.id.slice(0, -suffix.length) || undefined;
  }
  return undefined;
}

function codexEvent(payload: Rec, ctx: ItemContext, ts: number): MappedRecord {
  const none: MappedRecord = { items: [] };
  const kind = asStr(payload.type);
  switch (kind) {
    case "task_started":
    case "turn_started":
    case "task_complete":
    case "turn_complete":
    case "turn_aborted": {
      const phase = kind === "task_started" || kind === "turn_started" ? "started"
        : kind === "task_complete" || kind === "turn_complete" ? "ended" : "aborted";
      const turnId = nonEmpty(payload.turn_id);
      const turn: CliItem = { kind: "turn", id: clipId(turnId ? `${turnId}:${phase}` : fallbackId(ctx)), ts, phase };
      const failure = phase === "ended"
        ? (codexTurnFailure(payload.error) ?? (asStr(payload.status) === "failed" ? CODEX_TURN_FAILURE : undefined))
        : undefined;
      return { items: failure ? [codexFailureNotice(turnId ?? fallbackId(ctx), ts, failure), turn] : [turn] };
    }
    case "item_completed":
      return ctx.codexV2 && isRec(payload.item) ? codexThreadItem(payload.item, ctx, ts) : none;
    default:
      return none; // agent_message, user_message, token_count, ...
  }
}

function codexToolStatus(item: Rec): "running" | "ok" | "error" {
  const status = norm(item.status);
  if (status === "failed" || status === "error" || status === "declined" || status === "cancelled") return "error";
  if (status === "inprogress" || status === "running" || status === "pending") return "running";
  const exit = item.exit_code ?? item.exitCode;
  if (typeof exit === "number" && exit !== 0) return "error";
  return "ok";
}

function codexImage(part: Rec, ctx: ItemContext): string | undefined {
  const kind = norm(part.type);
  if (kind === "localimage" && nonEmpty(part.path)) {
    const value = String(part.path);
    return ctx.imageRef?.(ctx.offset, { kind: "file", value }) ?? value;
  }
  const url = part.image_url ?? part.imageUrl ?? part.url;
  if ((kind === "inputimage" || kind === "image") && typeof url === "string" && ctx.imageRef) {
    const prefix = /^data:image\/[\w.+-]+;base64,/i.exec(url);
    if (prefix) return ctx.imageRef(ctx.offset, { kind: "inline", value: url.slice(prefix[0].length) });
  }
  return undefined;
}

function codexUserText(item: Rec, ctx: ItemContext): { text: string; images: string[] } {
  const images: string[] = [];
  const texts: string[] = [];
  const content = item.content;
  if (Array.isArray(content)) {
    for (const part of content) {
      if (!isRec(part)) continue;
      const t = norm(part.type);
      if (t === "text" || t === "inputtext") {
        const text = asStr(part.text);
        if (text) texts.push(text);
      } else {
        const image = codexImage(part, ctx);
        if (image) images.push(image);
      }
    }
  } else if (typeof item.message === "string") {
    texts.push(item.message);
  } else if (typeof item.text === "string") {
    texts.push(item.text);
  }
  return { text: texts.join("\n\n"), images };
}

function codexAgentText(item: Rec): string {
  if (typeof item.text === "string") return item.text;
  if (typeof item.message === "string") return item.message;
  return blocksText(item.content);
}

function stringList(value: unknown): string[] {
  if (typeof value === "string") return [value];
  if (!Array.isArray(value)) return [];
  const out: string[] = [];
  for (const entry of value) {
    if (typeof entry === "string") out.push(entry);
    else if (isRec(entry) && typeof entry.text === "string") out.push(entry.text);
  }
  return out;
}

function codexReply(item: Rec, id: string, ts: number, text: string): MappedRecord {
  const phase = norm(item.phase);
  // Codex also labels asynchronously delivered questions as final_answer. Keep them
  // in the conversation as non-terminal output, even after the real answer arrives.
  const replyPhase = norm(item.delivery) === "async" ? "artifact"
    : phase === "commentary" ? "commentary" : phase === "finalanswer" ? "final" : undefined;
  return { items: text.trim() ? [{ kind: "assistant", id, ts, text: itemText(text), ...(replyPhase && { replyPhase }) }] : [] };
}

function generatedImage(item: Rec, ctx: ItemContext, id: string, ts: number): MappedRecord {
  if (!ctx.imageRef) return { items: [] };
  const result = nonEmpty(item.result);
  const file = nonEmpty(item.saved_path) ?? nonEmpty(item.savedPath);
  const source: TranscriptImage | undefined = result ? { kind: "inline", value: result.replace(/^data:image\/[\w.+-]+;base64,/i, "") }
    : file ? { kind: "markdown", value: file } : undefined;
  return { items: source ? [{ kind: "assistant", id, ts, replyPhase: "artifact", text: `![生成图片](${ctx.imageRef(ctx.offset, source)})` }] : [] };
}

function codexThreadItem(item: Rec, ctx: ItemContext, ts: number): MappedRecord {
  const none: MappedRecord = { items: [] };
  const kind = norm(item.type);
  const nativeId = nonEmpty(item.id);
  const id = clipId(nativeId ?? fallbackId(ctx));
  switch (kind) {
    case "imagegeneration":
    case "imagegenerationcall":
      return generatedImage(item, ctx, id, ts);
    case "usermessage": {
      const { text: rawText, images } = codexUserText(item, ctx);
      const text = cleanUserText(rawText);
      if (text.trimStart().startsWith("<subagent_notification>")) {
        const task = codexSubagentNotification(text);
        return task ? { items: [cliTaskNotice(id, ts, task)] } : none;
      }
      const answered = codexReplyItem(id, ts, text);
      if (answered) return answered;
      if (text.trim() === "" && images.length === 0) return none;
      const user: CliItem = { kind: "user", id, ts, text: itemText(text) };
      if (images.length > 0) user.images = images.slice(0, 20);
      return { items: [user] };
    }
    case "agentmessage": {
      return codexReply(item, id, ts, codexAgentText(item));
    }
    case "reasoning": {
      const parts = [...stringList(item.summary_text), ...stringList(item.summary)];
      const text = parts.join("\n").trim() || [...stringList(item.content), ...stringList(item.raw_content)].join("\n").trim();
      return text ? { items: [{ kind: "thinking", id, ts, text: summary(text) }] } : none;
    }
    case "commandexecution": {
      const command = item.command;
      const out = asStr(item.aggregated_output) ?? asStr(item.aggregatedOutput) ?? asStr(item.output) ?? asStr(item.stdout);
      return { items: [codexTool(id, ts, "shell", summarizeInput({ command }), codexToolStatus(item), out)] };
    }
    case "mcptoolcall": {
      const server = asStr(item.server);
      const tool = asStr(item.tool) ?? asStr(item.name) ?? "tool";
      const name = server ? `${server}.${tool}` : tool;
      const err = isRec(item.error) ? (asStr(item.error.message) ?? jsonText(item.error)) : asStr(item.error);
      const text = err ?? (item.result === undefined || item.result === null ? undefined : jsonText(item.result));
      const status = err ? "error" : codexToolStatus(item);
      return { items: [codexTool(id, ts, name, summarizeInput(item.arguments ?? item.input), status, text)] };
    }
    case "filechange": {
      const changes: Rec[] = Array.isArray(item.changes) ? item.changes.filter(isRec) : isRec(item.changes) ? Object.entries(item.changes).map(([path, change]) => ({ path, ...(isRec(change) ? change : {}) })) : [];
      const paths = changes.map((c) => asStr(c.path)).filter((p): p is string => !!p);
      const diffs = changes.map((c) => asStr(c.diff) ?? asStr(c.unified_diff) ?? asStr(c.content)).filter((d): d is string => !!d);
      return { items: [codexTool(id, ts, "apply_patch", summary(paths.join("\n")), codexToolStatus(item), diffs.join("\n") || undefined)] };
    }
    case "imageview":
      return { items: [codexTool(id, ts, "view_image", summarizeInput(item.path ?? item.image_path), codexToolStatus(item), undefined)] };
    case "extension": {
      const name = asStr(item.name) ?? asStr(item.tool) ?? asStr(item.extension) ?? "extension";
      return { items: [codexTool(id, ts, name, summarizeInput(item.arguments ?? item.input ?? item.params), codexToolStatus(item), item.output === undefined ? undefined : jsonText(item.output))] };
    }
    case "contextcompaction":
      if (!isSuccessfulCodexCompactItem(item)) return none;
      return { items: [notice(id, ts, "info", COMPACT_TEXT)] };
    case "subagentactivity": {
      const label = asStr(item.description) ?? asStr(item.name) ?? asStr(item.agent_name) ?? asStr(item.status) ?? "";
      if (item.status) return { items: [codexTool(id, ts, "Agent", summary(label), codexToolStatus(item), undefined)] };
      return { items: [notice(id, ts, "info", label ? `子 Agent：${label}` : "子 Agent 活动")] };
    }
    default:
      return none;
  }
}

/** One Codex v2 thread item (the App's database rows and the shared daemon's notifications) as items. */
export function codexThreadItemToItems(item: unknown, ctx: ItemContext, ts: number): CliItem[] {
  return isRec(item) ? codexThreadItem(item, { ...ctx, codexV2: true }, ts).items.map(entry => localImageLinks(entry, ctx)) : [];
}

function codexTool(id: string, ts: number, name: string, input: string, status: "running" | "ok" | "error", text: string | undefined): ToolItem {
  const tool: ToolItem = { kind: "tool", id, ts, name: truncateUtf8(name, 200), input, status };
  if (text !== undefined && text !== "") tool.output = output(text);
  return tool;
}

function codexResponseItem(payload: Rec, ctx: ItemContext, ts: number): MappedRecord {
  const none: MappedRecord = { items: [] };
  const kind = asStr(payload.type);
  const nativeId = nonEmpty(payload.id);
  const id = clipId(nativeId ?? fallbackId(ctx));
  switch (kind) {
    case "image_generation_call":
      return generatedImage(payload, ctx, id, ts);
    case "message": {
      const role = payload.role;
      if (role !== "user" && role !== "assistant") return none;
      const content = Array.isArray(payload.content) ? payload.content : [];
      const texts: string[] = [];
      const images: string[] = [];
      for (const part of content) {
        if (!isRec(part)) continue;
        const t = norm(part.type);
        if ((t === "inputtext" || t === "outputtext" || t === "text") && typeof part.text === "string") texts.push(part.text);
        else if (role === "user") {
          const image = codexImage(part, ctx);
          if (image) images.push(image);
        }
      }
      const text = texts.join("\n\n");
      if (role === "user") {
        const userBody = cleanUserText(text);
        if (userBody.trimStart().startsWith("<subagent_notification>")) {
          const task = codexSubagentNotification(userBody);
          return task ? { items: [cliTaskNotice(id, ts, task)] } : none;
        }
        if (CODEX_INJECTED_USER.test(userBody)) return none;
        const answered = codexReplyItem(id, ts, userBody);
        if (answered) return answered;
        if (userBody.trim() === "" && images.length === 0) return none;
        const user: CliItem = { kind: "user", id, ts, text: itemText(userBody) };
        if (images.length > 0) user.images = images.slice(0, 20);
        return { items: [user] };
      }
      return codexReply(payload, id, ts, text);
    }
    case "reasoning": {
      const text = stringList(payload.summary).join("\n").trim();
      return text ? { items: [{ kind: "thinking", id, ts, text: summary(text) }] } : none;
    }
    case "function_call":
    case "custom_tool_call":
    case "local_shell_call": {
      const callId = nonEmpty(payload.call_id) ?? nativeId;
      let input: unknown = payload.arguments ?? payload.input;
      if (kind === "local_shell_call") input = isRec(payload.action) ? payload.action : input;
      if (typeof input === "string") {
        try {
          input = JSON.parse(input);
        } catch {
          // keep the raw string
        }
      }
      const name = kind === "local_shell_call" ? "shell" : (asStr(payload.name) ?? "tool");
      const asked = name === CODEX_ASYNC_QUESTION_TOOL ? parseCodexAsyncQuestions(input) : null;
      const edits = asked ? undefined : toolEdits(name, input);
      const tool: ToolItem = {
        kind: "tool",
        id: clipId(callId ?? fallbackId(ctx)),
        ts,
        name: truncateUtf8(name, 200),
        input: asked ? summary(asked.map((entry) => entry.title).join("\n")) : summarizeInput(input),
        status: "running",
        ...(edits ? { edits } : {}),
      };
      registerTool(ctx, callId, tool);
      return { items: [ctx.shareTools ? tool : { ...tool }] };
    }
    case "function_call_output":
    case "custom_tool_call_output": {
      const callId = nonEmpty(payload.call_id);
      const { text, failed } = codexOutputText(payload.output);
      const tool = completeTool(ctx, callId, failed ? "error" : "ok", text);
      return tool ? { items: [tool] } : none;
    }
    case "web_search_call": {
      const action = isRec(payload.action) ? payload.action : undefined;
      const query = asStr(action?.query) ?? asStr(payload.query) ?? "";
      const status = codexToolStatus(payload);
      return { items: [codexTool(id, ts, "web_search", summary(query), status, undefined)] };
    }
    default:
      return none;
  }
}

/** Function outputs are a string, often JSON `{output, metadata:{exit_code}}`,
 * or `{content, success}`. */
function codexOutputText(value: unknown): { text: string; failed: boolean } {
  let data: unknown = value;
  if (typeof value === "string") {
    if (value.trimStart().startsWith("{")) {
      try {
        data = JSON.parse(value);
      } catch {
        return { text: value, failed: false };
      }
    } else return { text: value, failed: false };
  }
  if (isRec(data)) {
    const text = asStr(data.output) ?? asStr(data.content) ?? blocksText(data.content) ?? "";
    const metadata = isRec(data.metadata) ? data.metadata : undefined;
    const exit = metadata?.exit_code ?? data.exit_code;
    const failed = data.success === false || (typeof exit === "number" && exit !== 0);
    return { text: text || jsonText(data), failed };
  }
  return { text: jsonText(data), failed: false };
}
