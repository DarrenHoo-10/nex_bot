// Shared contract for Agent mode ("cli-agent"): the session rows, items,
// device protocol (DCP `cli.*`), browser WebSocket messages, limits and the
// strict parsers every side runs on whatever arrives off the wire. Pure
// TypeScript with no Node-only APIs, so Core, the device and the web client
// import the same file. Every parse* function returns null on any invalid
// input and never throws; objects are rebuilt field by field, so unknown
// extra keys are dropped and nothing from the wire is aliased.
//
// Design: docs/design/agent-mode.md. Plan: docs/plans/2026-11-15-agent-mode-implementation.md.
import {
  isTeamBindingId,
  parseTeamDeviceConfig,
  parseTeamRun,
  parseTeamStartMeta,
  parseTeamRuns,
  type CliTeamDeviceConfig,
  type CliTeamRunView,
  type CliTeamStartMeta,
  type CliTeamWorkerView,
  type CliDispatchLink,
} from "./cli-team.ts";
import { nexMessageArgsError } from "./cli-message-args.mjs";
import {
  DISPATCH_DONE_WHEN_MAX,
  dispatchOutcome,
  isDispatchCheckItem,
  isDispatchOpen,
  parseDispatchStatus,
  type CliDispatchOutcome,
  type CliOpenDispatchStatus,
  type DispatchCheck,
} from "./cli-dispatch.ts";
import { parseCliOssDownload, type CliOssDownload } from "./cli-oss.ts";
import { TURN_BYTES, type TurnDigest } from "./cli-timeline.ts";
import { parseSecretCardView, type SecretCardView } from "./secrets.ts";
import { parseToolEdits, type CliToolEdit } from "./cli-tool-edits.ts";
import {
  CLI_ACCOUNT_LIMITS,
  isCliAccountId,
  parseCliAccountUpsertInput,
  parseCliAccountView,
  parseCliAccountViews,
  parseCliAgyPoolLocalImport,
  parseCliAuthFlowView,
  parseCliAuthStartInput,
  parseCliAuthSubmitInput,
  parseCliShellImportIds,
  parseCliShellImports,
  type CliAccountUpsertInput,
  type CliAccountView,
  type CliAgyPoolLocalImport,
  type CliAuthFlowView,
  type CliAuthStartInput,
  type CliAuthSubmitInput,
  type CliShellImport,
} from "./cli-accounts.ts";

export type { CliTeamDeviceConfig, CliTeamRunView, CliTeamWorkerView, CliTeamStartMeta, CliDispatchLink, SecretCardView };
export * from "./cli-accounts.ts";

// ---------------------------------------------------------------------------
// Constants

export const CLI_AGENTS_PROTOCOL_VERSION = 1;
export const HERDR_CORE_VERSION = "0.1.21";

/** One item's text-ish limits. Byte limits are applied by the device with
 * truncateUtf8; the parsers cap the same numbers as UTF-16 units, which is
 * never stricter than a byte cap the device already honoured. */
export const MAX_SEND_TEXT = 32 * 1024;
export const TOOL_OUTPUT_MAX = 64 * 1024;
export const SUMMARY_MAX = 2 * 1024;
/** live process commentary shown while a turn is running */
export const TURN_PREVIEW_MAX = 32 * 1024;
/** user and assistant text; larger replies are cut by the device */
export const ITEM_TEXT_MAX = 256 * 1024;
export const PAGE_SIZE = 40;
export const CONVERSATION_TURNS = 20;
export const DETAIL_PAGE_SIZE = 50;
export const CORE_ITEM_CACHE = 300;
export const MAX_ITEMS_PER_MESSAGE = 200;

export const TERM_DEFAULT = { cols: 120, rows: 36 } as const;
export const TERM_LIMITS = { minCols: 20, maxCols: 500, minRows: 5, maxRows: 200 } as const;
export const TERM_HISTORY = 2000;

export const STREAM_INITIAL_CREDIT = 256 * 1024;
export const CORE_STREAM_BUFFER_MAX = 1024 * 1024;
export const FRAME_PAYLOAD_MAX = 64 * 1024;
export const CREDIT_CHUNK = 32 * 1024;

export const WS_PING_MS = 20_000;
export const WS_PONG_TIMEOUT_MS = 45_000;

export const SCAN_LIVE_MS = 2000;
export const SCAN_HISTORY_MS = 15_000;
export const HISTORY_DAYS = 14;
export const MAX_SESSIONS = 1000;
export const SESSIONS_COALESCE_MS = 500;

/** Size caps the parsers enforce on session rows and messages. */
export const CLI_LIMITS = {
  title: 300,
  cwd: 4096,
  configDir: 4096,
  gitBranch: 300,
  waitingFor: 300,
  terminal: 512,
  model: 200,
  cliVersion: 100,
  nativeId: 200,
  deviceId: 128,
  itemId: 200,
  toolName: 200,
  noticeText: 4096,
  imagePath: 4096,
  images: 20,
  opId: 64,
  req: 64,
  reason: 200,
  message: 1000,
  deviceName: 200,
  devices: 200,
  /** rows in a browser `list` across all of the user's devices */
  listSessions: 5000,
  /** Default wire limit. Long operations also accept their configured timeout. */
  deadlineMs: 120_000,
  /** pending permission / question requests (cli.request) */
  requestId: 128,
  requestTool: 200,
  requestOptions: 20,
  requestOption: 200,
  requestQuestions: 8,
  requestQuestion: 1000,
  requestDescription: 1000,
  /** the tool's arguments as shown on a permission card */
  requestDetail: 4000,
  requestAnswer: 4096,
  /** error text a cli.turn carries (it may name a usage-limit reset time) */
  turnError: 1000,
  answerMessage: 2000,
  requestsPerSession: 50,
  /** single-line next-step suggestion shown in the composer */
  suggestion: 240,
  /** single-line redacted progress/result summary shown on sidebar session rows */
  lastSummary: 120,
  /** single-line redacted overview brief (matter open/conclusion or lastSummary) */
  brief: 120,
  /** resolved project display name shown in sidebar grouping (UTF-16 code units) */
  projectName: 40,
} as const;

// ---------------------------------------------------------------------------
// Basic vocabulary

export type CliEngine = "claude" | "codex" | "zcode" | "agy" | "pi";
export type CliSessionState = "running" | "waiting" | "idle" | "stopped";
export type CliLiveIn = "nexbot" | "terminal" | "desktop" | "background";
export const CLI_BRIEF_KINDS = ["open", "done", "error"] as const;
export type CliBriefKind = typeof CLI_BRIEF_KINDS[number];

export const CLI_ENGINES: readonly CliEngine[] = ["claude", "codex", "zcode", "agy", "pi"];
export const CLI_SESSION_STATES: readonly CliSessionState[] = ["running", "waiting", "idle", "stopped"];
export const CLI_LIVE_IN: readonly CliLiveIn[] = ["nexbot", "terminal", "desktop", "background"];

/** How the device can put a message into a session: its nex_bot terminal, the
 * inbox of a Claude session running on the computer, a Codex app-server daemon
 * the device joined, or the ZCode host the device attached to. Absent: the
 * session cannot be written to. */
export type CliSendVia = "terminal" | "inbox" | "daemon" | "host" | "acp" | "rpc";
export const CLI_SEND_VIA: readonly CliSendVia[] = ["terminal", "inbox", "daemon", "host", "acp", "rpc"];

/** Provenance of `title`: engine-written/custom (`native`), Core memory library (`memory`), or first user prompt fallback (`prompt`). */
export type CliTitleSource = "native" | "prompt" | "memory";
export const CLI_TITLE_SOURCES: readonly CliTitleSource[] = ["native", "prompt", "memory"];

/** How the user wants a composed message delivered (workbench plan section 3):
 * straight into the session, held in the outbox until the turn ends, or fed to
 * the running turn as guidance. */
export type CliDeliveryAction = "send" | "queue" | "steer";
export const CLI_DELIVERY_ACTIONS: readonly CliDeliveryAction[] = ["send", "queue", "steer"];

/** What a device knows about a sent message: `confirmed` means it was seen in
 * the session, `unconfirmed` that it was handed over but never seen. */
export type CliDelivery = "confirmed" | "unconfirmed";
export const CLI_DELIVERY: readonly CliDelivery[] = ["confirmed", "unconfirmed"];

export function isCliEngine(value: unknown): value is CliEngine {
  return (CLI_ENGINES as readonly unknown[]).includes(value);
}

/** Session id on the device link: `<engine>:<nativeId>`. The device never
 * composes a deviceId; Core's key is `<deviceId>:<ref>`. */
export type CliSessionRef = `${CliEngine}:${string}`;
export type CliSessionKey = `${string}:${CliEngine}:${string}`;

// A native id ends up in `--resume <id>` and in file names, so it is a plain
// token that starts alphanumeric. Device ids are Core-generated tokens.
const NATIVE_ID_RE = /^[A-Za-z0-9][A-Za-z0-9._=-]*$/;
const DEVICE_ID_RE = /^[A-Za-z0-9][A-Za-z0-9._-]*$/;

export function isCliNativeId(value: unknown): value is string {
  return typeof value === "string" && value.length >= 1 && value.length <= CLI_LIMITS.nativeId && NATIVE_ID_RE.test(value);
}

export function isCliDeviceId(value: unknown): value is string {
  return typeof value === "string" && value.length >= 1 && value.length <= CLI_LIMITS.deviceId && DEVICE_ID_RE.test(value);
}

/** Builds a ref. Throws a TypeError on an invalid engine or native id: both
 * come from our own scanners, so a bad one is a bug, not input. */
export function cliRef(engine: CliEngine, nativeId: string): CliSessionRef {
  if (!isCliEngine(engine)) throw new TypeError("invalid cli engine");
  if (!isCliNativeId(nativeId)) throw new TypeError("invalid cli native id");
  return `${engine}:${nativeId}`;
}

export function parseCliRef(value: unknown): { engine: CliEngine; nativeId: string } | null {
  if (typeof value !== "string" || value.length > CLI_LIMITS.nativeId + 8) return null;
  const parts = value.split(":");
  if (parts.length !== 2) return null;
  const [engine, nativeId] = parts;
  if (!isCliEngine(engine) || !isCliNativeId(nativeId)) return null;
  return { engine, nativeId };
}

export function isCliRef(value: unknown): value is CliSessionRef {
  return parseCliRef(value) !== null;
}

/** Throws a TypeError when the device id or ref is invalid. */
export function cliKey(deviceId: string, ref: CliSessionRef | string): CliSessionKey {
  if (!isCliDeviceId(deviceId)) throw new TypeError("invalid cli device id");
  if (!isCliRef(ref)) throw new TypeError("invalid cli ref");
  return `${deviceId}:${ref}`;
}

export function parseCliKey(
  value: unknown,
): { deviceId: string; engine: CliEngine; nativeId: string; ref: CliSessionRef } | null {
  if (typeof value !== "string" || value.length > CLI_LIMITS.deviceId + CLI_LIMITS.nativeId + 16) return null;
  const parts = value.split(":");
  if (parts.length !== 3) return null;
  const [deviceId, engine, nativeId] = parts;
  if (!isCliDeviceId(deviceId) || !isCliEngine(engine) || !isCliNativeId(nativeId)) return null;
  return { deviceId, engine, nativeId, ref: `${engine}:${nativeId}` };
}

export function isCliKey(value: unknown): value is CliSessionKey {
  return parseCliKey(value) !== null;
}

// ---------------------------------------------------------------------------
// Sessions

/** The last request's token count and its model window. */
export interface CliContextUsage {
  used: number;
  window?: number;
  /** Cumulative session usage only when the harness reports it explicitly. */
  totalTokens?: number;
  /** Fraction of this session's input served from cache (0–1). */
  cacheHitRate?: number;
}

/** Verified streaming throughput & first-token latency observed by the local executor. */
export interface CliSessionTelemetry {
  liveTps?: number;
  medianTps?: number;
  meanTps?: number;
  p99Tps?: number;
  ttftMs?: number;
  streaming?: boolean;
  sampleCount?: number;
}

interface CliSessionFields {
  engine: CliEngine;
  nativeId: string;
  configDir: string;
  cwd: string;
  title: string;
  /** Where `title` came from (`native`: engine/custom title, `memory`: matter page title, `prompt`: first user prompt). */
  titleSource?: CliTitleSource;
  gitBranch?: string;
  state: CliSessionState;
  waitingFor?: string;
  liveIn?: CliLiveIn;
  /** herdr-core terminal address, present when the session runs in a nex_bot terminal */
  terminal?: string;
  /** how a message can reach the session; set by the device */
  sendVia?: CliSendVia;
  /** absolute path of the repository's main worktree for `cwd`, as the device
   * sees it (a linked worktree reports its main checkout); absent outside git */
  repoRoot?: string;
  /** nativeId of another session of the same device and engine this one was
   * forked or continued from; only set when that session is in the device's list */
  forkOf?: string;
  /** nativeId of the session (same device and engine) this one is a side chat of
   * (a /btw question in the desktop app): shown in that session's side tabs, not as a row */
  sideOf?: string;
  model?: string;
  /** Effort passed to the running CLI or confirmed by a later session setting, not the launch request. */
  effort?: string;
  cliVersion?: string;
  /** what the last request of the session carried; absent until the CLI wrote one down */
  context?: CliContextUsage;
  /** verified real-time streaming TPS & TTFT observed by the executor */
  telemetry?: CliSessionTelemetry;
  /** epoch ms when the session was originally created, when reported by the device */
  createdAt?: number;
  /** epoch ms */
  lastActivityAt: number;
  /** True when the native harness has archived this session. */
  archived?: boolean;
  /** Stored in a dedicated worker space, independent of current team membership. */
  workerSpace?: true;
  /** The device could not verify who writes the native session. */
  writerUnknown?: boolean;
  /** Resolved per-device account id on nodes with the `accounts` feature. */
  accountId?: string;
}

/** What a device sends for one session. Never a local file path. */
export interface CliSessionWire extends CliSessionFields {
  /** Identifies the worker launch behind a stopped snapshot. Device link only. */
  teamBindingId?: string;
}

/** A running external writer must be released before stop or an account handoff. */
export function isExternalCliSession(session: Pick<CliSessionWire, "state" | "sendVia" | "liveIn">): boolean {
  return session.state !== "stopped" && session.liveIn !== "nexbot" && session.sendVia !== "acp" && session.sendVia !== "rpc";
}


/** What Core sends to browsers. */
export interface CliSessionView extends CliSessionFields {
  /** Set by Core only. Mobile clients require explicit eligibility for notifications. */
  mobileNotify?: boolean;
  key: CliSessionKey;
  deviceId: string;
  hidden: boolean;
  online: boolean;
  /** epoch ms when the session was created (falls back to Core first_seen_at when unreported) */
  createdAt?: number;
  /** user-defined sort score (higher = earlier); when absent, sessions sort by createdAt descending */
  sortOrder?: number;
  /** Commands supported by the current session transport, available before device discovery completes. */
  commands?: SkillOption[];
  /** Last permission mode Core started or continued this session with, when known. */
  permissions?: CliPermissionMode;
  /** Redacted one-sentence progress or latest turn summary (<= 120 chars), set by Core. */
  lastSummary?: string;
  /** Redacted one-sentence overview brief (matter open/conclusion, else lastSummary; <= 120 UTF-16 units), set by Core. */
  brief?: string;
  /** Semantic kind of `brief`: "open" (matter remaining), "done" (conclusion/result), or "error" (short error). Omitted without `brief`. */
  briefKind?: CliBriefKind;
  /** Display project name (<= 40 UTF-16 units) resolved from matched matter or repository/aliases; omitted for loose folders. */
  projectName?: string;
}

// ---------------------------------------------------------------------------
// Items (plan 3.4)

export type CliToolStatus = "running" | "ok" | "error";
export type CliNoticeLevel = "info" | "error";
export type CliTurnPhase = "started" | "ended" | "aborted";
export interface CliTaskEnd { id: string; state: "completed" | "failed" | "cancelled" }
export interface CliActivityEntry { title: string; state: string }
export interface CliSessionActivity { todos: CliActivityEntry[]; agents: CliActivityEntry[]; jobs: CliActivityEntry[] }
export const CLI_PLAN_STATES = ["done", "running", "todo", "failed"] as const;
export type CliPlanState = typeof CLI_PLAN_STATES[number];
export interface CliPlanRow { title: string; state: CliPlanState }
/** One turn's harness task list, sub-agents and background jobs, finished ones included, for its plan card. */
export interface CliTurnPlan { steps: CliPlanRow[]; agents: CliPlanRow[]; jobs: CliPlanRow[] }
export const CLI_PLAN_LIMITS = { steps: 32, tasks: 16, title: 120 } as const;

/** Only the first visible item of a conversation turn carries its live status. */
export interface CliTurnInfo {
  state: "running" | "ended" | "aborted" | "failed";
  startedAt: number;
  endedAt?: number;
  /** Native turn boundary, independent of the session's possibly delayed activity snapshot. */
  nativeComplete?: boolean;
  hasDetails: boolean;
  revision: string;
  preview?: string;
  activity?: string;
  provisionalId?: string;
  pages?: string[];
  files?: string[];
  plan?: CliTurnPlan;
}

export type CliItem = { turnId?: string; turnInfo?: CliTurnInfo } & (
  | { kind: "user"; id: string; ts: number; seq?: number; text: string; pasteRanges?: CliPasteRange[]; images?: string[]; queued?: boolean; queuedByUser?: boolean }
  | { kind: "assistant"; id: string; ts: number; seq?: number; text: string; replyPhase?: "commentary" | "final" | "artifact" }
  | { kind: "thinking"; id: string; ts: number; seq?: number; text: string }
  | {
      kind: "tool";
      id: string;
      ts: number;
      seq?: number;
      name: string;
      input: string;
      status: CliToolStatus;
      output?: string;
      /** the files a file-editing tool changed, so execution details can show the diff (§11) */
      edits?: CliToolEdit[];
    }
  | { kind: "notice"; id: string; ts: number; seq?: number; level: CliNoticeLevel; text: string; taskEnd?: CliTaskEnd }
  | { kind: "turn"; id: string; ts: number; seq?: number; phase: CliTurnPhase }
);

/** A transcript marker for injected text, never proof of sender identity or permission. */
export function isAgentMessagePrompt(text: string): boolean {
  return stripLeadingMemoryContext(text).trimStart().startsWith("[NexAgent 主会话消息]");
}

/** Core reserves this outbox ID prefix for user-authorized session messages. */
export function isAgentMessageDelivery(args: CliOpArgs["send"]): boolean {
  return args.clientMessageId?.startsWith("agent-message:") === true;
}

export function isAgentMessageRequestId(value: unknown): value is string {
  return typeof value === "string" && value.length > 0 && value.length <= CLI_LIMITS.requestId &&
    value.trim() === value && !/[\p{Cc}\p{Cs}]/u.test(value);
}

/** Only the newest delivered prompt of the live turn may be regenerated. A
 * projected turn can finish before discovery observes the idle transition. */
export function cliRegenerationTarget(items: readonly CliItem[], active: boolean): Extract<CliItem, { kind: "user" }> | undefined {
  if (!active) return;
  const turn = items.at(-1)?.turnId;
  let target: Extract<CliItem, { kind: "user" }> | undefined;
  for (let i = items.length - 1; i >= 0; --i) {
    const item = items[i];
    if (item.turnId !== turn) break;
    if (item.turnInfo && item.turnInfo.state !== "running") return;
    if (item.kind === "turn") return item.phase === "started" ? target : undefined;
    if (item.kind === "assistant" && item.replyPhase === "final") return;
    if (item.kind === "notice" && item.level === "error") return;
    if (item.kind !== "user" || item.queued || target) continue;
    if (isInterruptRecord(item.text) || isAgentMessagePrompt(item.text) || /^\s*<!--\s*nexagent-team:/.test(item.text)) return;
    target = item;
    if (!turn) break;
  }
  return target;
}

export function cliTaskEnd(id: unknown, status: unknown): CliTaskEnd | undefined {
  if (typeof id !== "string" || typeof status !== "string" || !/^[\w./:-]{1,128}$/.test(id)) return undefined;
  switch (status.toLowerCase()) {
    case "completed": return { id, state: "completed" };
    case "failed": case "errored": return { id, state: "failed" };
    case "cancelled": case "canceled": case "stopped": case "shutdown": case "not_found": return { id, state: "cancelled" };
    default: return undefined;
  }
}

function cliTaskHeader(text: string): string {
  return text.slice(0, 2048).split(/<(?:summary|result|output)>/, 1)[0]!;
}

function taskIdInHeader(header: string): string | undefined {
  return header.match(/^\s*<task-notification>\s*<task-id>\s*([\w./:-]{1,128})\s*<\/task-id>/)?.[1];
}

export function parseCliTaskNotification(text: string): CliTaskEnd | undefined {
  const header = cliTaskHeader(text);
  const status = header.match(/<status>\s*([\w-]+)\s*<\/status>/)?.[1];
  return cliTaskEnd(taskIdInHeader(header), status);
}

export function cliTaskNotice(id: string, ts: number, taskEnd?: CliTaskEnd): Extract<CliItem, { kind: "notice" }> {
  // V1 peers can still decode the notice, without receiving the original payload.
  return { kind: "notice", id, ts, level: "info", text: "", ...(taskEnd ? { taskEnd } : {}) };
}

export const CLI_AGENT_MESSAGE_TOOL = "AgentMessage";

export interface CliAgentMessage {
  source: "agent" | "session";
  sender: string;
  body: string;
}

function shortPeerId(value: string): string {
  const cleaned = value
    .trim()
    .replace(/^uds:[/\\]+(?:\.[\\/]+pipe[\\/]+)?(?:LOCAL[\\/]+)?(?:cc-msg-)?/i, "")
    .replace(/^local_/i, "");
  if (/^[A-Za-z0-9_-]{12,}$/.test(cleaned)) return cleaned.slice(0, 8);
  return cleaned;
}

export function formatCliAgentSender(
  source: "agent" | "session",
  from?: string,
  name?: string,
): string | undefined {
  const cleanName = name?.trim();
  const cleanFrom = from?.trim();
  const shortFrom = cleanFrom ? shortPeerId(cleanFrom) : "";
  if (source === "session") {
    if (cleanName) return `会话 ${cleanName}`;
    if (shortFrom) return `会话 ${shortFrom}`;
    return "其他会话";
  }
  if (cleanName && cleanName.toLowerCase() !== "general-purpose" && cleanName !== cleanFrom) {
    return shortFrom && !cleanName.includes(shortFrom) ? `子 Agent ${cleanName} (${shortFrom})` : `子 Agent ${cleanName}`;
  }
  if (shortFrom) return `子 Agent ${shortFrom}`;
  return "子 Agent";
}

function xmlAttr(attrs: string, name: string): string | undefined {
  const match = new RegExp(`(?:^|\\s)${name}="([^"<>\\n]+)"`).exec(attrs);
  return match?.[1]?.trim() || undefined;
}

export function parseCliAgentMessage(text: string): CliAgentMessage | undefined {
  const agent = /^\s*<agent-message\b([^>\n]*)>([\s\S]*?)<\/agent-message>\s*$/.exec(text);
  if (agent) {
    const from = xmlAttr(agent[1] ?? "", "from");
    const name = xmlAttr(agent[1] ?? "", "name") ?? xmlAttr(agent[1] ?? "", "from-name");
    const body = (agent[2] ?? "").trim();
    if (!from || !body) return undefined;
    return { source: "agent", sender: formatCliAgentSender("agent", from, name) ?? "子 Agent", body };
  }
  const teammate = /^\s*<teammate-message\b([^>\n]*)>([\s\S]*?)<\/teammate-message>\s*$/.exec(text);
  if (teammate) {
    const id = xmlAttr(teammate[1] ?? "", "teammate_id");
    const body = (teammate[2] ?? "").trim();
    if (!id || !body) return undefined;
    return { source: "agent", sender: formatCliAgentSender("agent", id) ?? "子 Agent", body };
  }
  const session = /^\s*(?:Another Claude session sent a message(?:\s+while you were working)?:\s*\n)?<cross-session-message\b([^>\n]*)>([\s\S]*?)<\/cross-session-message>\s*$/.exec(text);
  if (session) {
    const attrs = session[1] ?? "";
    const from = xmlAttr(attrs, "from");
    const fromName = xmlAttr(attrs, "from-name") ?? xmlAttr(attrs, "name");
    const body = (session[2] ?? "").trim();
    if ((!from && !fromName) || !body) return undefined;
    // NexBot's own remote inbox messages use `[NexBot]` preambles and belong to the user, not peer traffic.
    if (body.startsWith("[NexBot]") || body.startsWith("[NexBot 远程")) return undefined;
    return { source: "session", sender: formatCliAgentSender("session", from, fromName) ?? "其他会话", body };
  }
  return undefined;
}

export function cliAgentMessageItem(id: string, ts: number, message: CliAgentMessage): Extract<CliItem, { kind: "tool" }> {
  return {
    kind: "tool",
    id,
    ts,
    name: CLI_AGENT_MESSAGE_TOOL,
    input: truncateUtf8(message.sender, SUMMARY_MAX),
    status: "ok",
    output: truncateUtf8(message.body, TOOL_OUTPUT_MAX),
  };
}

export function normalizeCliTaskItem(item: CliItem): CliItem {
  const withSeq = (next: CliItem): CliItem => (item.seq !== undefined ? { ...next, seq: item.seq } : next);
  if (item.kind === "notice" && item.taskEnd) return item.text ? withSeq(cliTaskNotice(item.id, item.ts, item.taskEnd)) : item;
  if (item.kind !== "user" && item.kind !== "notice") return item;
  const trimmed = item.text.trimStart();
  if (trimmed.startsWith("<task-notification>")) {
    if (item.kind === "notice" && item.level === "info") return withSeq(cliTaskNotice(item.id, item.ts, parseCliTaskNotification(item.text)));
    if (item.kind === "user" && !item.queuedByUser && !item.images?.length) {
      const head = cliTaskHeader(item.text);
      const hasTaskId = !!taskIdInHeader(head);
      const hasToolUseId = /<tool-use-id>[^<]+<\/tool-use-id>/.test(head);
      const hasOutputFile = /<output-file>[^<]+<\/output-file>/.test(head);
      // Cached queued notifications (V1) or non-meta Claude task-notification records lack origin provenance.
      // Require runtime metadata fields so plain user-pasted XML stays visible as user text.
      if (hasTaskId && (item.queued ? (hasToolUseId || hasOutputFile) : (hasToolUseId && hasOutputFile))) {
        return withSeq(cliTaskNotice(item.id, item.ts, parseCliTaskNotification(head)));
      }
    }
    return item;
  }
  if (item.kind === "user" && !item.images?.length) {
    const peer = parseCliAgentMessage(item.text);
    if (peer) return withSeq(cliAgentMessageItem(item.id, item.ts, peer));
  }
  return item;
}

// ---------------------------------------------------------------------------
// Turn ends and pending requests (design sections 8 and 9)

/** Assistant blocks after an open turn boundary are still streaming. Older
 * transcript formats can lack markers, so a later user message also closes it. */
export function completedCliReplies(items: readonly CliItem[], active: boolean): Set<string> {
  const complete = new Set<string>();
  let closed = !active;
  for (let i = items.length - 1; i >= 0; i--) {
    const item = normalizeCliTaskItem(items[i]!);
    if (item.kind === "assistant" && closed) complete.add(item.id);
    if (item.kind === "user") closed = true;
    if (item.kind === "turn") closed = item.phase !== "aborted";
  }
  return complete;
}

/** Assistant blocks that have finished streaming and can be auto-translated.
 * Unlike turn-level completion, a block already followed by a tool/thinking/next
 * assistant block, or explicitly marked commentary/final, or paused in waiting
 * state, will not grow further and can translate immediately. */
export function translatableCliReplies(items: readonly CliItem[], running: boolean): Set<string> {
  const ready = new Set<string>();
  let settled = !running;
  let aborted = false;
  for (let i = items.length - 1; i >= 0; i--) {
    const item = normalizeCliTaskItem(items[i]!);
    if (item.kind === "turn") {
      aborted = item.phase === "aborted";
      settled = !aborted;
      continue;
    }
    if (item.kind === "user") {
      aborted = false;
      settled = true;
      continue;
    }
    if (item.kind === "assistant") {
      if (!aborted && (settled || item.replyPhase === "final" || item.replyPhase === "commentary" || item.replyPhase === "artifact")) {
        ready.add(item.id);
      }
      if (!aborted) settled = true;
      continue;
    }
    if (!aborted) settled = true;
  }
  return ready;
}

const LITERAL_PROSE_LINE = /^(?:\s*\||\s*(?:diff --git |index [0-9a-f]+\.\.|[+-]{3} |@@ |[+-](?=\S)|[$%]\s+|(?:INFO|WARN|ERROR|DEBUG|TRACE)(?:\s|:)|\d{4}-\d{2}-\d{2}[ T]\d\d:))/;
const LIST_ITEM_PROSE_LINE = /^\s*(?:[-*+]|\d+[.)])\s/;
const INLINE_NON_PROSE = /(?<!`)(`+)(?!`)[\s\S]*?(?<!`)\1(?!`)|\]\((?:[^()\r\n]|\([^()\r\n]*\))*\)|\]\[[^\]\r\n]*\]|<\/?[A-Za-z][^>\r\n]*>|https?:\/\/[^\s<>()]+|(?:[A-Za-z]:[\\/]|~[\\/]|\.{1,2}[\\/]|(?<![\w:/])\/)[\w@.~-][^\s`"'<>),;]*|[\w@.-]+(?:[\\/][\w@.-]+)+|(?<![\w/\\])(?:\.?[\w-]+(?:\.[\w-]+)*)\.(?:tsx?|jsx?|mjs|cjs|json|md|mdx|css|scss|less|html?|xml|svg|png|jpe?g|webp|gif|py|rs|go|java|kts?|swift|c|cpp|h|hpp|sh|zsh|bash|ps1|bat|cmd|ya?ml|toml|ini|env|lock|sql|sqlite3?|db|txt|log|csv|pdf|exe|apk|ipa|dmg|zip|tar|gz|plist|pbxproj|xcodeproj|xcworkspace)\b|(?<![\w.-])\.(?:env|gitignore|dockerignore|npmrc|eslintrc|prettierrc)(?:\.[\w-]+)*\b|\b(?:Dockerfile|Makefile|Procfile)\b|(?<![\w-])--[A-Za-z][\w-]*|\b(?:[0-9a-f]{7,40}|[A-Z][A-Z_0-9]{2,})\b/g;
const HAN_CHAR = /\p{Script=Han}/gu;
const LETTER_CHAR = /\p{L}/gu;

export const CLI_TRANSLATION_POLICY_VERSION = 2;
export type CliTranslationVerdict = "chinese" | "non_chinese";
export type CliTranslationDecider = "jev" | "rule";
export interface CliTranslationVerdictRecord {
  verdict: CliTranslationVerdict;
  offerManual: boolean;
  decidedBy: CliTranslationDecider;
  decision?: "skip" | "translate";
  sourceHash?: string;
  policyVersion?: number;
  confidence?: number;
  /** Only provisional rule decisions expire (Unix milliseconds). */
  retryAt?: number;
}

function stripCliProseLines(source: string): string[] {
  const out: string[] = [];
  let fence: string | undefined;
  for (const line of source.split(/\r?\n/)) {
    const mark = /^[ \t]*(`{3,}|~{3,})/.exec(line)?.[1];
    if (fence) {
      if (mark && mark[0] === fence[0] && mark.length >= fence.length && /^[ \t]*[`~]+[ \t]*$/.test(line)) fence = undefined;
      continue;
    }
    if (mark) { fence = mark; continue; }
    if (/^(?: {4}|\t)/.test(line) && !LIST_ITEM_PROSE_LINE.test(line)) continue;
    if (isCliLiteralLine(line)) continue;
    const cleaned = line.replace(INLINE_NON_PROSE, " ").trim();
    if (cleaned) out.push(cleaned);
  }
  return out;
}

const COMMAND_START = /^(?:git|npm|pnpm|yarn|npx|bun|node|python|pip|cargo|docker|kubectl|curl|sudo)\s/;
export function isCliLiteralLine(line: string): boolean {
  return LITERAL_PROSE_LINE.test(line) || COMMAND_START.test(line.trimStart());
}

const ENGLISH_PHRASE = /(?<![A-Za-z'’-])[A-Za-z]+(?:['’-][A-Za-z]+)*(?:[ \t]+[A-Za-z]+(?:['’-][A-Za-z]+)*){2,}/g;
const SENTENCE_WORD = /\b(?:a|an|the|this|that|i|we|you|it|is|are|was|were|will|can|please)\b/i;

// In Chinese replies, Latin character counts alone give long product names more
// weight than whole sentences. Require a clause, not isolated labels or commands.
function hasEnglishProse(prose: string): boolean {
  if (!/[a-z]{3,}/i.test(prose)) return false;
  if (!/\p{Script=Han}/u.test(prose)) return true;
  for (const [phrase] of prose.matchAll(ENGLISH_PHRASE)) {
    if (COMMAND_START.test(phrase)) continue;
    const words = phrase.split(/[ \t]+/);
    if (words.length === 3 && !SENTENCE_WORD.test(phrase)) continue;
    if (words.filter(word => /^[a-z]/.test(word)).length >= 2) return true;
  }
  return false;
}

/** Core owns the semantic decision. Clients only exclude text with no candidate prose. */
export function hasCliTranslationText(source: string): boolean {
  return stripCliProseLines(source).some(line => /[a-z]{3,}/i.test(line));
}

export function hasTranslatableEnglishCandidate(source: string): boolean {
  return hasEnglishProse(stripCliProseLines(source).join("\n"));
}

export function canOfferManualCliTranslation(source: string): boolean {
  const prose = stripCliProseLines(source).join("\n");
  if (!hasEnglishProse(prose)) return false;
  const letters = prose.match(LETTER_CHAR)?.length ?? 0;
  const han = prose.match(HAN_CHAR)?.length ?? 0;
  return han * 2 < letters;
}

export type CliTurnReason = "end" | "error" | "interrupted";
export const CLI_TURN_REASONS: readonly CliTurnReason[] = ["end", "error", "interrupted"];

export type CliSuggestionSource = "native" | "core";
export const CLI_SUGGESTION_SOURCES: readonly CliSuggestionSource[] = ["native", "core"];

/** Normalizes a next-step suggestion into a single trimmed line capped to `CLI_LIMITS.suggestion` UTF-16 units. */
export function normalizeCliSuggestion(value: string): string {
  const singleLine = value.replace(/[\p{Cc}\p{Zl}\p{Zp}]+/gu, " ").replace(/\s+/g, " ").trim();
  if (singleLine.length <= CLI_LIMITS.suggestion) return singleLine;
  let clipped = singleLine.slice(0, CLI_LIMITS.suggestion);
  const lastCode = clipped.charCodeAt(clipped.length - 1);
  if (lastCode >= 0xd800 && lastCode <= 0xdbff) clipped = clipped.slice(0, -1);
  return clipped.trimEnd();
}

export type CliRequestKind = "permission" | "question" | "secret-fill" | "secret-reveal";
export const CLI_REQUEST_KINDS: readonly CliRequestKind[] = ["permission", "question", "secret-fill", "secret-reveal"];

/** Who closed a request: the CLI in the terminal, the CLI's own timeout,
 * nex_bot's answer, or the session went away. */
export type CliRequestResolvedBy = "terminal" | "timeout" | "nexbot" | "gone";
export const CLI_REQUEST_RESOLVED_BY: readonly CliRequestResolvedBy[] = ["terminal", "timeout", "nexbot", "gone"];

export interface CliRequestQuestion {
  question: string;
  header?: string;
  options: { label: string; description?: string }[];
  multiSelect?: boolean;
  optional?: boolean;
  allowOther?: boolean;
}

/** What a device sends for a pending request. */
export interface CliRequestWire {
  ref: CliSessionRef;
  /** Worker launch that raised this request. Device link only. */
  teamBindingId?: string;
  id: string;
  kind: CliRequestKind;
  tool: string;
  summary: string;
  /** the tool's arguments in full (clipped to CLI_LIMITS.requestDetail) */
  detail?: string;
  options?: string[];
  questions?: CliRequestQuestion[];
  /** the device can allow this kind of call for the rest of the session (answer with `always`) */
  always?: boolean;
  /** present for secret-fill / secret-reveal requests */
  secret?: SecretCardView;
  /** epoch ms */
  expiresAt: number;
}

/** What Core sends to browsers. */
export interface CliRequestView {
  reviewReason?: string;
  mobileTitle?: string;
  mobileSubtitle?: string;
  mobilePreview?: string;
  id: string;
  key: CliSessionKey;
  kind: CliRequestKind;
  tool: string;
  summary: string;
  detail?: string;
  options?: string[];
  questions?: CliRequestQuestion[];
  always?: boolean;
  secret?: SecretCardView;
  /** epoch ms */
  createdAt: number;
  expiresAt: number;
}

/** The sole pending Claude question can be replaced with guidance. */
export function cliQuestionToSteer(requests: readonly CliRequestView[]): string | undefined {
  const [request] = requests;
  return requests.length === 1 && request?.kind === "question" && request.tool === "AskUserQuestion" ? request.id : undefined;
}

/** Only allow/deny cross the device boundary. Core translates the human's card action. */
type CliDeviceDecision = "allow" | "deny";
export type CliAnswerDecision = CliDeviceDecision | "discuss" | "skip";

// ---------------------------------------------------------------------------
// Session attention (Agent area phase 2)

/** What the Agent area shows about a session beyond its own state. */
export type CliAttentionPhase = "error" | "needs_you" | "decide" | "asked" | "done" | "working" | "dispatched" | CliDispatchOutcome | "idle";
export const CLI_ATTENTION_PHASES: readonly CliAttentionPhase[] = [
  "error",
  "needs_you",
  "decide",
  "asked",
  "done",
  "working",
  "dispatched",
  "completed",
  "failed",
  "cancelled",
  "idle",
];
export type CliAttentionDispatchStatus = CliOpenDispatchStatus;
export const CLI_ATTENTION_DISPATCH_STATUSES: readonly CliAttentionDispatchStatus[] = ["running", "needs_user"];
export interface CliAttentionDispatch {
  id: string;
  botId: string;
  title: string;
  status: CliAttentionDispatchStatus;
  reworkCount: number;
  question?: string;
  questionId?: string;
  options?: import("./task-asks.ts").AskOption[];
  doneWhen: string[];
}
export type CliSeenSource = "explicit" | "desktop-auto" | "mobile";
export const CLI_SEEN_SOURCES: readonly CliSeenSource[] = ["explicit", "desktop-auto", "mobile"];

export interface CliAttentionView {
  /** Pre-redacted by Core for lock screens. Never use raw error or tool details here. */
  mobileTitle?: string;
  mobileSubtitle?: string;
  mobilePreview?: string;
  /** Collaboration progress of a lead whose workers are still going. Counts only. */
  mobileTeam?: { total: number; done: number };
  /** A restored result may still appear in the list, but must not alert again. */
  mobileSilent?: boolean;
  /** User-visible worker cards, routed and redacted by Core. */
  workerCards?: { id: string; preview: string }[];
  key: CliSessionKey;
  phase: CliAttentionPhase;
  /** smaller first: error 0, needs_you 10, decide 11, asked 15, done 20, working 30, dispatched 31, idle or past dispatch 40 */
  rank: number;
  /** counted in the Agent badge: error, needs_you, decide */
  counted: boolean;
  /** Core epoch ms when the session entered this phase */
  since: number;
  /** Silent read receipt opportunity for a focused pane before a result surfaces. */
  pendingResult?: boolean;
  /** Mobile-only read receipt opportunity during the 20s grace after desktop auto-seen cleared desktop unread. */
  mobilePendingResult?: boolean;
  /** Only active dispatches expose session actions. */
  dispatch?: CliAttentionDispatch;
  /** The last turn's error text, for a session error or failed dispatch. */
  error?: string;
}

// ---------------------------------------------------------------------------
// Errors (plan 4.6)

export type CliErrorCode =
  | "disabled"
  | "paused"
  | "hc_unavailable"
  | "hc_version"
  | "cli_missing"
  | "cwd_missing"
  | "not_found"
  | "not_in_terminal"
  | "stopped"
  | "open_elsewhere"
  | "read_only"
  | "too_large"
  | "invalid"
  | "busy"
  | "turn_changed"
  | "conflict"
  | "device_offline"
  | "unknown";

export const CLI_ERROR_CODES: readonly CliErrorCode[] = [
  "disabled",
  "paused",
  "hc_unavailable",
  "hc_version",
  "cli_missing",
  "cwd_missing",
  "not_found",
  "not_in_terminal",
  "stopped",
  "open_elsewhere",
  "read_only",
  "too_large",
  "invalid",
  "busy",
  "turn_changed",
  "conflict",
  "device_offline",
  "unknown",
];

export const CLI_ERROR_TEXT: Record<CliErrorCode, string> = {
  disabled: "Agent 会话已关闭",
  paused: "本机控制已暂停",
  hc_unavailable: "终端组件不可用",
  hc_version: "终端组件版本不符",
  cli_missing: "找不到所选运行工具",
  cwd_missing: "工作目录不存在",
  not_found: "会话不存在",
  not_in_terminal: "会话正在电脑其他窗口打开，关闭后可继续",
  stopped: "会话已停止",
  open_elsewhere: "这个会话正在电脑上运行",
  read_only: "只看，不能输入",
  too_large: "内容太长",
  invalid: "参数不合法",
  busy: "上一个操作还没完成",
  turn_changed: "目标轮次已经结束",
  conflict: "内容已被另一端修改，请刷新后重试",
  device_offline: "电脑离线",
  unknown: "结果未知",
};

export function isCliErrorCode(value: unknown): value is CliErrorCode {
  return typeof value === "string" && (CLI_ERROR_CODES as readonly string[]).includes(value);
}

export interface CliError {
  code: CliErrorCode;
  message?: string;
}

// ---------------------------------------------------------------------------
// Capability (hello.cliAgents)

/** What an executor can do beyond the first protocol: content search (`search`),
 * model and effort at launch (`model`/`effort` on `start` and `continue`),
 * attachments written to the computer (`attach`) and the models its CLIs offer
 * (`models`). Older executors send none. */
/** `dirs`: list a computer's folders, and `createDir` on `start` makes a missing folder first.
 * `gitBranch`: list local branches/dirty state (`branches`), switch `cwd` to a branch on `start`, and set `worktree.baseBranch`.
 * `sessionManage`: the executor natively archives, restores and deletes sessions (`archive`, `delete`).
 * `workerHistoryV1`: a bulk archive rechecks the stopped worker and its preview timestamp locally.
 * `teamResumeV1`: the executor verifies a Codex worker checkpoint and echoes the new team binding on start.
 * `dispatchChecks`: fixed, read-only completion checks in the session directory (`dispatch_checks`).
 * `files`: the executor reads a file on the computer for the file viewer and HTML page previews (`file`).
 * `probe`: the executor looks for its CLIs again on request (`probe`), so one installed since it connected shows up.
 * `accountApi`: an account can be a custom endpoint and key, kept on that computer (`account_upsert.api`).
 * `accountShell`: the executor reads such configurations from the user's shell aliases (`account_shell_scan`), and `agyPool` enables the AGY account-pool form. */
export type CliFeature = "search" | "launchOptions" | "attach" | "models" | "dirs" | "permissions" | "inboxSteer" | "permissionModes" | "skills" | "gitBranch" | "sessionManage" | "workerHistoryV1" | "team" | "teamResumeV1" | "files" | "probe" | "conversation" | "compact" | "regenerate" | "dispatchChecks" | "forkAt" | "accounts" | "harnesses" | "terminalRecovery" | "harnessUpgrade5m" | "ossAttach" | "claudeSettings" | "harnessInstall" | "accountApi" | "accountShell" | "agyPool";
/** `permissions`: the executor takes CliLaunchOptions.permissions and starts new sessions with full access unless told "ask".
 * `permissionModes`: it also takes each CLI's other permission modes (cliPermissionModes); without it only "full" and "ask". */
export const CLI_FEATURES: readonly CliFeature[] = ["search", "launchOptions", "attach", "models", "dirs", "permissions", "inboxSteer", "permissionModes", "skills", "gitBranch", "sessionManage", "workerHistoryV1", "team", "teamResumeV1", "files", "probe", "conversation", "compact", "regenerate", "dispatchChecks", "forkAt", "accounts", "harnesses", "terminalRecovery", "harnessUpgrade5m", "ossAttach", "claudeSettings", "harnessInstall", "accountApi", "accountShell", "agyPool"];

/** Where a branch ends: the reply it was made from (`itemId`) and that reply's turn (`turnId`, as items carry it).
 * Only sent to executors that list `forkAt`; without it a branch carries the whole session. */
export interface CliForkPoint { itemId: string; turnId?: string }

export function parseCliForkPoint(value: unknown): CliForkPoint | null {
  if (!value || typeof value !== "object" || Array.isArray(value)) return null;
  const { itemId, turnId } = value as Record<string, unknown>;
  const valid = (v: unknown): v is string => typeof v === "string" && v.length > 0 && v.length <= CLI_LIMITS.itemId;
  if (!valid(itemId) || (turnId !== undefined && !valid(turnId))) return null;
  return turnId === undefined ? { itemId } : { itemId, turnId };
}

export function canCompactSession(session: CliSessionView, features?: readonly string[]): boolean {
  return features?.includes("compact") === true && session.online && session.state !== "stopped" && !session.archived && !session.hidden &&
    ((session.engine === "pi" && session.sendVia === "rpc" && session.liveIn === "background") ||
      (session.liveIn === "nexbot" && !!session.terminal && (session.engine === "claude" || session.engine === "codex")));
}

/** Safe to show in the queue. Never forward raw terminal diagnostics. */
export const CLI_COMPACT_BUSY_HINTS = {
  blocked: "终端有待处理的提示，未执行压缩",
  changed: "终端状态已变化，未执行压缩",
  settling: "终端尚未就绪，未执行压缩",
} as const;

export const CLI_BRANCH_RE = /^[a-zA-Z0-9][a-zA-Z0-9._/-]*$/;
export const CLI_BRANCH_LIMIT = 200;
export const CLI_WORKTREE_LIMIT = 1000;

export function isCliBranchName(value: unknown): value is string {
  return (
    typeof value === "string" &&
    value.length >= 1 &&
    value.length <= 120 &&
    CLI_BRANCH_RE.test(value) &&
    !value.includes("..") &&
    !value.includes("//") &&
    !value.endsWith("/") &&
    !value.endsWith(".") &&
    !value.endsWith(".lock")
  );
}

/** What the page shows when the computer's executor lacks a feature. */
export const CLI_OUTDATED_TEXT = "电脑端版本过旧，升级后可用";

export interface CliAgentsCapability {
  turnLedger?: 1;
  version: 1;
  engines: CliEngine[];
  terminal: { name: "herdr-core"; version: string; ready: boolean; error?: string };
  /** The CLI is installed but lacks the AGY version required for ACP. */
  agyNeedsUpdate?: boolean;
  /** engines whose `start` honours `forkFrom`; absent on executors that predate
   * forks, which would otherwise ignore the field and start a blank session */
  forkEngines?: CliEngine[];
  /** absent on executors that predate them; Core refuses the feature there */
  features?: CliFeature[];
}

export function hasCliFeature(capability: CliAgentsCapability | null | undefined, feature: CliFeature): boolean {
  return capability?.features?.includes(feature) === true;
}

// ---------------------------------------------------------------------------
// Launch options: model and reasoning effort (Claude Code 2.1 `--model` /
// `--effort`, Codex 0.163 `-m` / `-c model_reasoning_effort=`)

/** Effort levels each CLI accepts. */
export const CLI_EFFORTS: Record<CliEngine, readonly string[]> = {
  claude: ["low", "medium", "high", "xhigh", "max"],
  codex: ["minimal", "low", "medium", "high", "xhigh", "max", "ultra"],
  pi: ["minimal", "low", "medium", "high", "xhigh", "max"],
  zcode: ["minimal", "low", "medium", "high", "xhigh", "max", "ultra"],
  agy: ["low", "medium", "high", "xhigh", "max"],
};

/** Suggestions for the model picker; any name matching CLI_MODEL_RE is accepted. */
export const CLI_MODELS: Record<CliEngine, readonly { id: string; label: string }[]> = {
  claude: [
    { id: "fable", label: "Fable" },
    { id: "opus", label: "Opus" },
    { id: "sonnet", label: "Sonnet" },
    { id: "haiku", label: "Haiku" },
  ],
  codex: ["gpt-6.2-sol", "gpt-6.2-astra", "gpt-6.1-terra", "gpt-6.1-sol", "gpt-6-astra"].map((id) => ({ id, label: id })),
  pi: [],
  zcode: [],
  agy: [],
};

// an alias or full model name (`opus[1m]`, `gpt-6.2-sol`, a gateway's `auto/claude-opus-5-5[1m]`,
// or ZCode's `<providerId>/<modelId>`); it starts alphanumeric so it can never read as a flag,
// and carries nothing a shell or cmd.exe interprets
export const CLI_MODEL_RE = /^[A-Za-z0-9][A-Za-z0-9._@:/\-[\]]{0,199}$/;

export type CliModelProviderKind = "plan" | "api";
export const CLI_MODEL_PROVIDER_KINDS: readonly CliModelProviderKind[] = ["plan", "api"];

/** One row of a CLI's own model picker, as the computer reads it from the CLI's settings. */
export interface CliModelOption {
  /** what `--model` / `-m` takes */
  id: string;
  label: string;
  description?: string;
  /** effort levels this model takes; absent when the CLI does not say (every level of the engine is offered) */
  efforts?: string[];
  /** stable provider / plan id when a CLI organizes models under plans or providers (e.g. ZCode) */
  provider?: string;
  /** human-readable provider / plan name (e.g. `Start Plan`, `BigModel`, `智谱`, `CPA`) */
  providerLabel?: string;
  /** concise badge for the provider / plan (e.g. `免费`, `个人`, `套餐`, `API`) */
  providerBadge?: string;
  /** separates subscription plans ("plan") from API-key providers ("api") */
  providerKind?: CliModelProviderKind;
}

export interface CliModelProviderGroup {
  id: string;
  label: string;
  badge?: string;
  kind: CliModelProviderKind;
  models: CliModelOption[];
}

const ZCODE_ACCOUNT_PROVIDER_INFO: Record<string, { label: string; badge: string }> = {
  "account:bigmodel-individual-coding-plan": { label: "BigModel", badge: "个人" },
  "account:bigmodel-team-coding-plan": { label: "BigModel", badge: "团队" },
  "account:bigmodel-start-plan": { label: "Start Plan", badge: "免费" },
  "account:bigmodel-offpeak-idle-plan": { label: "BigModel", badge: "闲时" },
  "account:bigmodel-highspeed-card": { label: "BigModel", badge: "高速" },
  "account:zai-individual-coding-plan": { label: "Z.AI", badge: "个人" },
  "account:zai-team-coding-plan": { label: "Z.AI", badge: "团队" },
  "account:zai-start-plan": { label: "Start Plan", badge: "免费" },
  "account:zai-offpeak-idle-plan": { label: "Z.AI", badge: "闲时" },
  "account:zai-highspeed-card": { label: "Z.AI", badge: "高速" },
};

/** Groups provider-scoped models (e.g. ZCode plans & API providers), placing plans before API providers. */
export function cliModelProviderGroups(models: readonly CliModelOption[]): CliModelProviderGroup[] {
  if (!models.some((row) => row.provider?.trim())) return [];
  const byId = new Map<string, CliModelProviderGroup>();
  const order: CliModelProviderGroup[] = [];
  for (const row of models) {
    const id = row.provider?.trim() || "__other__";
    let group = byId.get(id);
    if (!group) {
      const label = row.providerLabel?.trim() || row.description?.trim() || (id === "__other__" ? "其他" : id);
      const badge = row.providerBadge?.trim() || undefined;
      const kind: CliModelProviderKind = row.providerKind === "plan" ? "plan" : "api";
      group = { id, label, ...(badge ? { badge } : {}), kind, models: [] };
      byId.set(id, group);
      order.push(group);
    }
    group.models.push(row);
  }
  return [...order.filter((g) => g.kind === "plan"), ...order.filter((g) => g.kind !== "plan")];
}

/** Display label for a chosen or running model id, adding the plan/provider name when multiple providers share a label. */
export function cliModelDisplayLabel(models: readonly CliModelOption[], id: string): string {
  const row = models.find((entry) => entry.id === id);
  if (row) {
    const providerLabel = row.providerLabel?.trim();
    if (providerLabel && row.provider) {
      const key = row.label.trim().toLowerCase();
      const duplicates = models.filter((entry) => entry.provider !== row.provider && entry.label.trim().toLowerCase() === key);
      if (duplicates.length > 0) {
        const sameProviderLabel = duplicates.some((entry) => entry.providerLabel?.trim() === providerLabel);
        const prefix = sameProviderLabel && row.providerBadge ? `${providerLabel} ${row.providerBadge}` : providerLabel;
        return `${prefix} · ${row.label}`;
      }
    }
    return row.label;
  }
  const slash = id.indexOf("/");
  if (slash > 0 && slash < id.length - 1) {
    const known = ZCODE_ACCOUNT_PROVIDER_INFO[id.slice(0, slash)];
    if (known) return `${known.label} · ${id.slice(slash + 1)}`;
  }
  return id;
}

export const CLI_REASONING_LEVELS = ["low", "medium", "high", "xhigh", "max"] as const;

export function cliReasoningChoice(value?: string): typeof CLI_REASONING_LEVELS[number] {
  if (value === "minimal") return "low";
  if (value === "ultra") return "max";
  return CLI_REASONING_LEVELS.find((level) => level === value) ?? "high";
}

export function cliModelEfforts(engine: CliEngine, models: readonly CliModelOption[], model: string): readonly string[] {
  return models.find((row) => row.id === model)?.efforts ?? CLI_EFFORTS[engine];
}

/** Prefer high, then the closest available level (lower on a tie). */
export function resolveCliEffort(engine: CliEngine, offered: readonly string[], preferred = "high"): string | undefined {
  if (offered.includes(preferred)) return preferred;
  const order = CLI_EFFORTS[engine];
  const at = order.indexOf(order.includes(preferred) ? preferred : "high");
  return order.filter((level) => offered.includes(level)).sort((a, b) =>
    Math.abs(order.indexOf(a) - at) - Math.abs(order.indexOf(b) - at))[0];
}

/** What the `models` op answers: the CLI's picker rows in its order, and what it starts with when nothing is chosen. */
export interface CliModelCatalog {
  models: CliModelOption[];
  /** the model the CLI's settings choose (`model` in settings.json / config.toml) */
  current?: string;
  /** the effort the CLI's settings choose */
  currentEffort?: string;
}

export const CLI_MODEL_LIMITS = { models: 200, label: 120, description: 200, provider: 120, providerLabel: 120, providerBadge: 32 } as const;

export function isCliModel(value: unknown): value is string {
  return typeof value === "string" && CLI_MODEL_RE.test(value);
}

export function isCliEffort(engine: CliEngine, value: unknown): value is string {
  return typeof value === "string" && (CLI_EFFORTS[engine] ?? []).includes(value);
}

/** How a launched CLI asks before it acts: each CLI's own permission modes, passed through.
 * - "full": nothing is asked (Claude `--dangerously-skip-permissions`, Codex `--dangerously-bypass-approvals-and-sandbox`,
 *   Antigravity's requests answered by the executor).
 * - "ask": the CLI asks, and its prompts reach the request cards (Claude `default`, Codex workspace-write on request,
 *   Antigravity `default`).
 * - "edits": file edits go ahead, other actions ask (Claude `acceptEdits`, Antigravity `auto_edit`).
 * - "plan": Claude plans without changing anything (`plan`).
 * - "auto": legacy Claude setting, normalized to ask on launch.
 * - "readonly": Codex reads but does not write (`read-only` sandbox).
 * A new session (start) defaults to "full", a continued one keeps the CLI's own settings. */
export type CliPermissionMode = "full" | "ask" | "edits" | "plan" | "auto" | "readonly";
export const CLI_PERMISSION_MODES: readonly CliPermissionMode[] = ["full", "ask", "edits", "plan", "auto", "readonly"];
/** The two every executor with `permissions` takes; the rest need `permissionModes`. */
export const CLI_BASIC_PERMISSION_MODES: readonly CliPermissionMode[] = ["full", "ask"];

/** A CLI's permission modes in the order a menu shows them, the most cautious first. */
export function cliPermissionModes(engine: CliEngine, features: readonly string[] = ["permissions", "permissionModes"]): CliPermissionMode[] {
  if (!features.includes("permissions")) return [];
  const all: CliPermissionMode[] = engine === "claude" ? ["plan", "ask", "edits", "full"]
    : engine === "codex" ? ["readonly", "ask", "full"]
      : engine === "pi" ? ["readonly", "ask", "edits", "full"]
      : engine === "zcode" ? ["plan", "ask", "edits", "full"]
        : engine === "agy" ? ["ask", "edits", "full"] : ["ask", "full"];
  return features.includes("permissionModes") ? all : all.filter((mode) => CLI_BASIC_PERMISSION_MODES.includes(mode));
}

/** What a permission mode is called for a CLI (Codex's default writes in its workspace without asking). */
export function cliPermissionLabel(engine: CliEngine, mode: CliPermissionMode): string {
  if (engine === "codex" && mode === "ask") return "默认";
  return { full: "完全访问", ask: "每次询问", edits: "自动接受编辑", plan: "计划模式", auto: "自动审批", readonly: "只读" }[mode];
}

export interface CliLaunchOptions {
  model?: string;
  effort?: string;
  /** only sent to executors that list the `permissions` feature */
  permissions?: CliPermissionMode;
}

// ---------------------------------------------------------------------------
// Search and attachments

export const CLI_SEARCH = { queryMax: 200, defaultLimit: 50, maxLimit: 100, snippetMax: 120 } as const;

/** Decoded bytes of one attachment. Base64 makes it ~11.2 MB on the device link,
 * whose frames the executor accepts up to CLI_LINK_FRAME_MAX. */
export const CLI_ATTACH_MAX_BYTES = 8 * 1024 * 1024;
export const CLI_HISTORY_IMAGE_MAX = 512 * 1024;
export const CLI_HISTORY_VIDEO_MAX = 25 * 1024 * 1024;
export const HISTORY_IMAGE_LOCATOR = /^history:(\d{1,16}):[0-9a-f]{64}$/;
export const CLI_ATTACH_NAME_MAX = 200;
const ATTACH_BASE64_MAX = Math.ceil(CLI_ATTACH_MAX_BYTES / 3) * 4;
/** The most of one file `file` returns: enough for a prototype's images and scripts,
 * small enough for one device message (base64 is 4/3 of it). */
export const CLI_FILE_MAX_BYTES = 8 * 1024 * 1024;
const FILE_BASE64_MAX = Math.ceil(CLI_FILE_MAX_BYTES / 3) * 4;
/** The largest message the executor takes from Core: one attachment plus its envelope. */
export const CLI_LINK_FRAME_MAX = 12 * 1024 * 1024;

const BASE64_RE = /^[A-Za-z0-9+/]*={0,2}$/;

/** Bytes a base64 string decodes to, or -1 when it is not canonical padded base64. */
export function base64DecodedLength(value: string): number {
  if (value.length % 4 !== 0 || !BASE64_RE.test(value)) return -1;
  const padding = value.endsWith("==") ? 2 : value.endsWith("=") ? 1 : 0;
  return (value.length / 4) * 3 - padding;
}

export interface CliDeviceView {
  id: string;
  name: string;
  online: boolean;
  wakeable?: boolean;
  cliAgents: CliAgentsCapability | null;
  accounts?: CliAccountView[];
}

// ---------------------------------------------------------------------------
// Operations (plan 4.2 / 4.4)

export const CLI_OPS = [
  "read",
  "watch",
  "unwatch",
  "start",
  "continue",
  "send",
  "compact",
  "steer",
  "interrupt",
  "answer",
  "git",
  "dispatch_checks",
  "search",
  "attach",
  "history_image",
  "models",
  "skills",
  "dirs",
  "branches",
  "archive",
  "delete",
  "file",
  "probe",
  "account_upsert",
  "account_remove",
  "account_set_default",
  "account_probe",
  "account_shell_scan",
  "account_shell_import",
  "account_pool_scan",
  "auth_start",
  "auth_submit",
  "auth_cancel",
  "stop_session",
  "harness_status",
  "harness_install",
  "harness_upgrade",
] as const;
export type CliOp = (typeof CLI_OPS)[number];

export function isCliOp(value: unknown): value is CliOp {
  return typeof value === "string" && (CLI_OPS as readonly string[]).includes(value);
}

export interface ClaudeSessionSettings {
  model?: string;
  effort?: string;
}

export const CLAUDE_SETTING_HINT = "未确认 Claude 设置已生效，请检查终端后重试";
export const CLAUDE_SETTING_DRAFT_HINT = "Claude 终端输入框里有未发送的内容，请处理后重试";
export const isClaudeSettingHint = (message: unknown): message is string =>
  message === CLAUDE_SETTING_HINT || message === CLAUDE_SETTING_DRAFT_HINT;

export function parseClaudeSettings(value: unknown): ClaudeSessionSettings | null {
  return guard(() => {
    const o = rec(value);
    if (!Object.keys(o).length || Object.keys(o).some(key => key !== "model" && key !== "effort")) fail();
    const { model, effort } = launchOptions(o, "claude");
    if (!model && !effort) fail();
    return pick({ model, effort });
  });
}

export interface CliOpArgs {
  /** `before` is an item id; the page ends right before that item */
  /** A newly created source resumes Core's last accepted epoch. In-flight replies keep their original epoch. */
  read: { ref: CliSessionRef; before?: string; limit?: number; epochFloor?: number; view?: "conversation" | "detail"; turnId?: string; activity?: true };
  watch: { ref: CliSessionRef; epochFloor?: number; view?: "conversation" | "both" };
  unwatch: { ref: CliSessionRef };
  start: {
    engine: CliEngine;
    cwd: string;
    cols?: number;
    rows?: number;
    /** create an independent worktree of the repository at `cwd` first, then
     * run the CLI inside it; the device dedups by requestId */
    worktree?: { branch: string; requestId: string; baseBranch?: string };
    /** switch `cwd` to this existing local branch first; only sent to executors that list `gitBranch` */
    branch?: string;
    /** what happens to uncommitted changes when `branch` needs a switch that a
     * dirty tree would refuse: discard them, or let git carry them over; absent
     * refuses the switch (the composer asks the user first) */
    branchDirty?: "discard" | "keep";
    /** create `branch` via `git switch -c` inside `cwd` when it does not exist yet */
    branchCreate?: boolean;
    /** a real context fork of this session (same device and engine as `engine`):
     * the CLI resumes it into a new session id instead of starting blank. A device
     * that does not list the engine in `capability.forkEngines` must not be sent it. */
    forkFrom?: CliSessionRef;
    /** with `forkFrom`: the branch ends at this reply instead of carrying the whole session */
    forkAt?: CliForkPoint;
    /** make `cwd` (and missing parents) first; only sent to executors that list `dirs` */
    createDir?: boolean;
    /** launch options; only sent to executors that list `launchOptions` */
    model?: string;
    effort?: string;
    /** only sent to executors that list `permissions`; absent means full access for a new session */
    permissions?: CliPermissionMode;
    /** multi-agent collaboration metadata when Core starts a worker; only sent to executors that list `team` */
    team?: CliTeamStartMeta;
    /** per-device account id to launch under; only sent to executors that list `accounts` */
    accountId?: string;
    /** compact prior conversation summary injected on account-switch handoff */
    handoffContext?: string;
  };
  /** `permissions` absent: the CLI keeps its own settings */
  continue: { ref: CliSessionRef; cols?: number; rows?: number; model?: string; effort?: string; permissions?: CliPermissionMode; accountId?: string };
  /** Core pins recovery of a human message to the managed terminal it was composed for. */
  send: { ref: CliSessionRef; text: string; clientMessageId?: string; regenerateFrom?: string; recoverTerminal?: string; claudeSettings?: ClaudeSessionSettings };
  compact: { ref: CliSessionRef; instructions?: string; requestedAt: number };
  /** guidance into a turn that is already running; the device only accepts it
   * while the session has an active turn (workbench plan section 3) */
  steer: { ref: CliSessionRef; text: string };
  interrupt: { ref: CliSessionRef };
  /** answers the pending request `id`; `answers` maps a question to its chosen label(s);
   * `always` (with allow, only for a request that offered it) also allows such calls for the rest of the session */
  answer: { id: string; decision: CliDeviceDecision; answers?: Record<string, string>; message?: string; always?: boolean };
  /** Fixed read-only predicates evaluated in the session's own working directory. */
  dispatch_checks: { ref: CliSessionRef; items: string[] };
  /** a Git query or worktree creation for the session's repository on the device */
  git: { ref: CliSessionRef; action: "info"; base?: string; fingerprint?: boolean } | { ref: CliSessionRef; action: "worktree"; branch: string; requestId: string };
  /** every listed session's user and assistant text, newest sessions first */
  search: { query: string; limit?: number };
  /** writes a file next to the session's other attachments; `data` is base64 */
  history_image: { ref: CliSessionRef; itemId: string; locator: string };
  attach: { ref: CliSessionRef; name: string } & ({ data: string; download?: never } | { download: CliOssDownload; data?: never });
  /** the model picker rows of one CLI on the computer */
  models: { engine: CliEngine; accountId?: string };
  skills: { engine: CliEngine; cwd: string; ref?: CliSessionRef };
  /** the sub-folders of an absolute folder; "" lists the roots (drives and the home folder) */
  dirs: { path: string };
  /** local Git branches and working-tree cleanliness for `cwd` */
  branches: { cwd: string };
  /** natively archive or unarchive (restore) a session on the computer */
  archive: { ref: CliSessionRef; archived: boolean; workerHistoryAt?: number };
  /** permanently delete a native session on the computer */
  delete: { ref: CliSessionRef };
  /** read-only: the first `maxBytes` of a file. `path` is absolute or relative to the
   * session's folder; with `root` (an absolute folder) the file must lie inside it. */
  file: { ref: CliSessionRef; path: string; root?: string; maxBytes: number };
  /** look for the CLIs again; only sent to executors that list `probe` */
  probe: Record<string, never>;
  account_upsert: CliAccountUpsertInput;
  account_remove: { id: string };
  account_set_default: { id: string };
  account_probe: { id?: string; includeQuota?: boolean };
  account_shell_scan: Record<string, never>;
  account_shell_import: { ids: string[] };
  account_pool_scan: Record<string, never>;
  auth_start: CliAuthStartInput;
  auth_submit: CliAuthSubmitInput;
  auth_cancel: { flowId: string };
  stop_session: { ref: CliSessionRef; force?: boolean };
  harness_status: { refresh?: boolean };
  harness_install: { engine: CliEngine };
  harness_upgrade: { engine: CliEngine };
}

export interface CliHarnessStatus {
  engine: CliEngine;
  installed: boolean;
  version?: string;
  canInstall?: boolean;
  canUpgrade: boolean;
  /** Absent when the device could not compare its version with the vendor channel. */
  updateAvailable?: boolean;
  running: number;
}

export interface CliHarnessUpgradeResult {
  engine: CliEngine;
  ok: boolean;
  upgraded: boolean;
  /** Only true when the installed version was checked against the release channel. */
  current?: boolean;
  previousVersion?: string;
  version?: string;
  error?: string;
  output?: string;
}

export interface CliSearchHit {
  ref: CliSessionRef;
  snippet: string;
}

/** What a device answers for `git` (workbench plan section 3: Git lives on the
 * device that owns the repository). `source` says how much the answer knows. */
export interface CliGitCounts { files: number; added: number; removed: number }
export function isGitObjectId(value: unknown): value is string {
  return typeof value === "string" && /^[a-f0-9]{7,64}$/i.test(value);
}

export interface CliGitInfo {
  /** Optional device-side marker for review snapshots. */
  fingerprint?: string;
  /** Totals before the file-name preview is capped. Line counts exclude untracked files. */
  fileCount?: number;
  untracked?: number;
  committed?: CliGitCounts;
  incomplete?: boolean;
  source: "worktree" | "folder" | "none" | "failed";
  /** the repository root the device resolved */
  project?: string;
  /** the working tree the session runs in */
  worktree?: string;
  /** user-defined alias for `worktree`, populated by Core when bound */
  worktreeName?: string;
  branch?: string;
  head?: string;
  /** changed files, porcelain names relative to the worktree */
  files?: string[];
  added?: number;
  removed?: number;
  /** set when source is "failed": the short reason, no absolute paths */
  error?: string;
}

export interface CliGitWorktree {
  path: string;
  /** Display name only. Absent when HEAD is detached. */
  branch?: string;
}

export const CLI_WORKTREE_NAME_MAX = 60;
export const CLI_NAMED_WORKTREES_LIMIT = 200;

export interface CliNamedWorktree {
  id: string;
  deviceId: string;
  repoRoot: string;
  path: string;
  name: string;
  /** Live branch checked out in this worktree when present on disk. */
  branch?: string;
  /** True when `git worktree list` no longer reports this path. */
  stale?: boolean;
  lastUsedAt?: number;
  createdAt: number;
  updatedAt: number;
}

export interface CliWorktreeClassification {
  kind: "local" | "tool";
  tool?: string;
  folder: string;
}

/** Canonical comparison key for worktree & repo paths across separators, long-path prefixes, and case. */
export function normalizeWorktreePathKey(raw: string): string {
  const clean = raw
    .trim()
    .replace(/^\\\\\?\\UNC\\/i, "\\\\")
    .replace(/^\\\\\?\\/, "")
    .replace(/[\\/]+/g, "/");
  if (clean === "/") return "/";
  if (/^[a-zA-Z]:\/?$/.test(clean)) return `${clean[0].toLowerCase()}:/`;
  return clean.replace(/\/+$/, "").toLowerCase();
}

/** Classifies a git worktree path into user-managed local worktrees vs third-party / temp / team tool worktrees. */
export function classifyWorktreePath(rawPath: string): CliWorktreeClassification {
  const key = normalizeWorktreePathKey(rawPath);
  const parts = rawPath.replace(/^\\\\\?\\/, "").split(/[\\/]+/).filter(Boolean);
  const base = parts[parts.length - 1] || rawPath;
  const tail2 = parts.length >= 2 ? `${parts[parts.length - 2]}/${base}` : base;

  if (/\/\.codex\/worktrees\//.test(key)) return { kind: "tool", tool: "Codex", folder: tail2 };
  if (/\/\.gemini\/antigravity\/worktrees\//.test(key)) return { kind: "tool", tool: "Gemini", folder: base };
  if (/\/\.claude\/worktrees\//.test(key)) return { kind: "tool", tool: "Claude", folder: base };
  if (/\/\.zcode\/worktrees\//.test(key)) return { kind: "tool", tool: "ZCode", folder: tail2 };
  if (/\/appdata\/local\/temp\/|^\/(?:private\/)?tmp\//.test(key)) return { kind: "tool", tool: "临时", folder: base };
  if (/-team-[a-z0-9]+$/i.test(base) || /\/\.nexbot-worktrees\/.*\/\.nexbot-worktrees\//.test(key)) {
    return { kind: "tool", tool: "协作", folder: base };
  }
  return { kind: "local", folder: base };
}

/** Suggests a concise editable display name when binding an existing worktree. */
export function suggestWorktreeAlias(tree: { path: string; branch?: string }): string {
  const { folder } = classifyWorktreePath(tree.path);
  const raw = (tree.branch?.split("/").pop() || folder || "").replace(/[-_]+/g, " ").trim();
  return (raw || folder).slice(0, CLI_WORKTREE_NAME_MAX);
}

/** Default display name for a newly created worktree when the user leaves the name blank. */
export function randomWorktreeName(): string {
  const alphabet = "abcdefghijklmnopqrstuvwxyz0123456789";
  const bytes = new Uint8Array(6);
  if (typeof globalThis.crypto?.getRandomValues === "function") {
    globalThis.crypto.getRandomValues(bytes);
  } else {
    for (let i = 0; i < bytes.length; i++) bytes[i] = Math.floor(Math.random() * 256);
  }
  return `工作树-${Array.from(bytes, (byte) => alphabet[byte % alphabet.length]).join("")}`;
}

export interface CliGitBranches {
  /** false when `cwd` is outside a Git repository */
  git: boolean;
  /** current local branch; absent on detached HEAD or outside Git */
  current?: string;
  /** true when the working tree has uncommitted changes */
  dirty?: boolean;
  /** local branches of the repository, current / main / master first */
  branches: string[];
  /** Existing checkouts on this device. Older executors omit this field. */
  worktrees?: CliGitWorktree[];
  /** True when the device saw more live worktrees than `CLI_WORKTREE_LIMIT` and truncated the list. */
  worktreesTruncated?: boolean;
  /** Main repository root derived from `worktrees[0]`. */
  repoRoot?: string;
  /** User-named favorite worktrees for this repository on this device. */
  namedWorktrees?: CliNamedWorktree[];
}

export interface CliOpResult {
  read: { items: CliItem[]; more: boolean; epoch?: number; view?: "conversation" | "detail"; activity?: CliSessionActivity };
  watch: Record<string, never>;
  unwatch: Record<string, never>;
  start: { ref: CliSessionRef; terminal?: string; cwd?: string; teamBindingId?: string };
  continue: { ref: CliSessionRef; terminal?: string };
  /** `held`: an idle Claude session outside nex_bot's terminals did not take the message in; Claude Code
   * holds it until someone allows it on that computer (with `unconfirmed`). */
  send: { turn: number; started: boolean; delivery?: CliDelivery; waiting?: boolean; nativeQueued?: boolean; held?: boolean };
  /** `skipped` means the device observed a compact boundary while the request was queued. */
  compact: { skipped: boolean };
  steer: { accepted: boolean; started?: boolean; delivery?: CliDelivery };
  interrupt: { outcome: string };
  answer: { outcome: string };
  dispatch_checks: { checks: DispatchCheck[] };
  git: CliGitInfo;
  search: { hits: CliSearchHit[] };
  history_image: { data: string };
  attach: { path: string };
  models: CliModelCatalog;
  skills: SkillCatalog;
  dirs: CliDirListing;
  branches: CliGitBranches;
  archive: Record<string, never>;
  delete: Record<string, never>;
  file: CliFileRead;
  /** what the computer found when it looked for its CLIs again */
  probe: { capability: CliAgentsCapability };
  account_upsert: { account: CliAccountView };
  account_remove: { ok: true };
  account_set_default: { ok: true };
  account_probe: { accounts: CliAccountView[] };
  account_shell_scan: { imports: CliShellImport[] };
  account_shell_import: { accounts: CliAccountView[] };
  account_pool_scan: CliAgyPoolLocalImport;
  auth_start: { flow: CliAuthFlowView };
  auth_submit: { flow: CliAuthFlowView };
  auth_cancel: { ok: true };
  stop_session: { stopped: boolean };
  harness_status: { harnesses: CliHarnessStatus[]; capability?: CliAgentsCapability };
  harness_install: { harness: CliHarnessStatus; capability: CliAgentsCapability };
  harness_upgrade: CliHarnessUpgradeResult;
}

/** A file the device read for `file`: its resolved absolute path, its full size and
 * modification time, and the first bytes (base64; `truncated` when there were more). */
export interface CliFileRead {
  path: string;
  size: number;
  mtime: number;
  data: string;
  truncated: boolean;
}

export const CLI_OP_TIMEOUT_MS: Record<CliOp, number> = {
  read: 15_000,
  watch: 5000,
  unwatch: 5000,
  start: 30_000,
  continue: 30_000,
  send: 70_000,
  compact: 300_000,
  steer: 70_000,
  interrupt: 10_000,
  answer: 10_000,
  dispatch_checks: 20_000,
  git: 20_000,
  // the device stops scanning well before this (its own budget is ~8 s)
  search: 10_000,
  history_image: 60_000,
  attach: 60_000,
  // zcode app-server cold-start allows 12 s; agy models cold-start + proxy fallback can take 15+ s
  models: 30_000,
  skills: 15_000,
  dirs: 8000,
  branches: 8000,
  archive: 20_000,
  delete: 20_000,
  file: 30_000,
  // each CLI answers `--version` within 3 s; Windows first reads the PATH from the registry
  probe: 20_000,
  account_upsert: 20_000,
  account_remove: 10_000,
  account_set_default: 10_000,
  account_probe: 30_000,
  account_shell_scan: 20_000,
  account_shell_import: 30_000,
  account_pool_scan: 10_000,
  auth_start: 20_000,
  auth_submit: 20_000,
  auth_cancel: 10_000,
  stop_session: 15_000,
  harness_status: 20_000,
  harness_install: 300_000,
  harness_upgrade: 300_000,
};

/** Operations that change state: never re-sent after a timeout or a drop.
 * `attach` is not one: each call writes a new uniquely named file and touches no
 * session, and keeping it out keeps the file bytes out of the op record and lets
 * several files of one session upload at once. */
export const CLI_OP_MUTATING: ReadonlySet<CliOp> = new Set<CliOp>([
  "start",
  "continue",
  "send",
  "compact",
  "steer",
  "interrupt",
  "answer",
  "archive",
  "delete",
  "account_upsert",
  "account_remove",
  "account_set_default",
  "account_shell_import",
  "auth_start",
  "auth_submit",
  "auth_cancel",
  "stop_session",
  "harness_install",
  "harness_upgrade",
]);

// ---------------------------------------------------------------------------
// Workbench sessions and the outbox queue (workbench plan sections 3 and 4)

/** A logical workbench session sits above the native session keys it has been
 * bound to over its life: it survives a resume that changed the key, carries
 * the user's display name and the tree relation. Old data has no row until the
 * workbench touches the session; such a session reads as a root `main`. */
export type CliWorkbenchKind = "main" | "fork" | "side" | "worker";

export interface CliWorkbenchSessionView {
  id: string;
  /** the native session key this row currently points at; null while detached */
  sessionKey: CliSessionKey | null;
  deviceId: string | null;
  engine: CliEngine | null;
  cwd: string;
  parentId: string | null;
  kind: CliWorkbenchKind;
  /** what the user named it; empty when the harness title is shown */
  title: string;
  archived: boolean;
  deleted: boolean;
  version: number;
  createdAt: number;
  updatedAt: number;
  /** Currently active account id on this logical session (may differ from current native segment while pending handoff). */
  activeAccountId?: string;
  /** Number of native session segments linked under this logical session. */
  segmentCount?: number;
  /** True when an account switch is queued to start a fresh native segment on the next user message. */
  hasPendingHandoff?: boolean;
}

/** One outbox entry as the browsers see it. Text is included: the queue list
 * shows what will be sent. Status follows the plan's pending → claimed →
 * sent/failed/withdrawn/uncertain flow; `confirmed` is the device's own receipt. */
export type CliQueueStatus = "pending" | "claimed" | "sent" | "confirmed" | "failed" | "withdrawn" | "uncertain";
export const CLI_QUEUE_STATUSES: readonly CliQueueStatus[] = [
  "pending", "claimed", "sent", "confirmed", "failed", "withdrawn", "uncertain",
];

export interface CliQueueEntryView {
  id: string;
  command?: "compact";
  clientMessageId?: string;
  delivery?: CliDeliveryAction;
  seq: number;
  text: string;
  pasteRanges?: CliPasteRange[];
  status: CliQueueStatus;
  version: number;
  createdAt: number;
  updatedAt: number;
  /** the transcript message this entry revises (edit-and-resend) */
  revisesMessageId?: string;
  errorCode?: CliErrorCode;
  errorMessage?: string;
}

export interface CliQueueView {
  workbenchId: string;
  /** the native key dispatches go to right now */
  sessionKey: CliSessionKey;
  paused: boolean;
  /** `stopped` after the user stopped the session, `uncertain` while an
   * unconfirmed dispatch blocks the head, `device_offline` while offline */
  pauseReason?: string;
  entries: CliQueueEntryView[];
}

// ---------------------------------------------------------------------------
// Device -> Core (DCP)

export const CLI_RECONCILE_UNKNOWN_REASONS = ["missing_local_record", "interrupted_local_record", "in_flight"] as const;
export type CliReconcileUnknownReason = (typeof CLI_RECONCILE_UNKNOWN_REASONS)[number];

export interface CliReconcileUnknown {
  opId: string;
  status: "unknown";
  reason: CliReconcileUnknownReason;
}

export type DeviceCliMessage =
  | { type: "cli.turns"; ref: CliSessionRef; turns: TurnDigest[]; deviceNow: number }
  | { type: "cli.sessions"; full: boolean; upserts: CliSessionWire[]; removes: CliSessionRef[]; seq: number }
  | { type: "cli.items"; ref: CliSessionRef; items: CliItem[]; view?: "conversation"; epoch?: number; removeIds?: string[]; reset?: boolean; more?: boolean; continues?: boolean }
  | { type: "cli.turn"; ref: CliSessionRef; turn: number; endedAt: number; reason: CliTurnReason; error?: string; teamBindingId?: string }
  | { type: "cli.suggestion"; ref: CliSessionRef; text: string; turnId?: string }
  | ({ type: "cli.request" } & CliRequestWire)
  | { type: "cli.request.resolved"; id: string; by: CliRequestResolvedBy }
  | { type: "cli.reply"; opId: string; ok: boolean; result?: Record<string, unknown>; error?: CliError }
  | { type: "cli.reconcile.page.done"; syncRoundId: string; batchId: string; missingOps?: CliReconcileUnknown[] }
  | { type: "cli.sync.done"; syncRoundId: string; missingOps?: CliReconcileUnknown[] }
  | { type: "cli.term.opened"; sid: number; cols: number; rows: number; observe: boolean }
  | { type: "cli.term.size"; sid: number; cols: number; rows: number }
  | { type: "cli.term.closed"; sid: number; reason: string; exitCode?: number }
  | { type: "cli.term.error"; sid: number; code: CliErrorCode }
  | { type: "cli.team.call"; callId: string; requestId?: string; ref: CliSessionRef; command: string; args: Record<string, unknown>; native?: true }
  /** Only accepted to return an explicit removal error to pre-collaboration native launchers. */
  | { type: "cli.team.call"; callId: string; requestId?: string; ref: null; command: "open"; args: Record<string, unknown> }
  | { type: "cli.secret.call"; callId: string; requestId?: string; ref: CliSessionRef; command: string; args: Record<string, unknown> }
  | { type: "cli.todo.call"; callId: string; requestId?: string; ref: CliSessionRef; command: string; args: Record<string, unknown> }
  | { type: "cli.memory.call"; callId: string; requestId?: string; ref: CliSessionRef; command: string; args: Record<string, unknown> }
  | { type: "cli.kb.call"; callId: string; requestId?: string; ref: CliSessionRef; command: string; args: Record<string, unknown> }
  | { type: "cli.accounts"; accounts: CliAccountView[] }
  | { type: "cli.auth"; flow: CliAuthFlowView };

/** Core -> device. `deadlineMs` is how long the device has, counted from receipt. */
export type CoreCliMessage =
  | { [K in CliOp]: { type: "cli.op"; opId: string; op: K; args: CliOpArgs[K]; deadlineMs: number } }[CliOp]
  | { type: "cli.term.open"; sid: number; ref: CliSessionRef; cols: number; rows: number; observe: boolean }
  | { type: "cli.term.resize"; sid: number; cols: number; rows: number }
  | { type: "cli.term.credit"; sid: number; bytes: number }
  | { type: "cli.term.close"; sid: number }
  | { type: "cli.resync"; turnLedger?: 1; reconcileOps?: string[]; syncRoundId?: string; batchId?: string; hasMore?: boolean }
  | { type: "cli.team.result"; callId: string; ok: boolean; text?: string; data?: Record<string, unknown>; error?: string; status?: "unknown"; uncertain?: boolean; requestId?: string }
  | { type: "cli.team.config"; config: CliTeamDeviceConfig }
  | { type: "cli.secret.result"; callId: string; ok: boolean; text?: string; data?: Record<string, unknown>; error?: string }
  | { type: "cli.todo.result"; callId: string; ok: boolean; text?: string; data?: Record<string, unknown>; error?: string }
  | { type: "cli.memory.result"; callId: string; ok: boolean; text?: string; data?: Record<string, unknown>; error?: string }
  | { type: "cli.kb.result"; callId: string; ok: boolean; text?: string; data?: Record<string, unknown>; error?: string };

// ---------------------------------------------------------------------------
// Browser <-> Core WebSocket (plan 5.5)

export type ClientMessage =
  | { type: "sub.list" }
  | { type: "sub.session"; key: CliSessionKey; known?: string[]; sync?: 2; view?: "conversation" }
  | { type: "unsub.session"; key: CliSessionKey }
  | { type: "term.open"; req: string; key: CliSessionKey; cols: number; rows: number; observe: boolean }
  | { type: "term.resize"; sid: number; cols: number; rows: number }
  | { type: "term.credit"; sid: number; bytes: number }
  | { type: "term.close"; sid: number }
  | { type: "ping" };

export type ServerMessage =
  | { type: "list"; devices: CliDeviceView[]; sessions: CliSessionView[]; continues?: boolean }
  | { type: "list.delta"; summarySettingsChanged?: boolean; upserts: CliSessionView[]; removes: CliSessionKey[]; devices?: CliDeviceView[]; continues?: boolean }
  | { type: "items"; key: CliSessionKey; items: CliItem[]; view?: "conversation"; epoch?: number; removeIds?: string[]; reset?: boolean; more?: boolean; nextBefore?: string; continues?: boolean; snapshot?: string[] }
  | { type: "term.opened"; req: string; sid: number; cols: number; rows: number; observe: boolean }
  | { type: "term.size"; sid: number; cols: number; rows: number }
  | { type: "term.closed"; sid: number; reason: string }
  | { type: "error"; code: CliErrorCode; req?: string; message?: string }
  | { type: "summary"; waiting: number; running: number; paused?: boolean }
  /** the full pending list of one session, sent on subscribe and on every change */
  | { type: "requests"; key: CliSessionKey; requests: CliRequestView[] }
  | { type: "request.resolved"; key: CliSessionKey; id: string; by: CliRequestResolvedBy }
  /** one logical session's outbox, sent on subscribe of its key and on every change */
  | { type: "queue"; queue: CliQueueView }
  /** the workbench tree; a full snapshot, rare enough not to need a delta */
  | { type: "workbench"; sessions: CliWorkbenchSessionView[] }
  /** collaboration runs snapshot (`runs`) or single-run update (`run`) */
  | { type: "cli.team"; runs?: CliTeamRunView[]; run?: CliTeamRunView }
  /** session-scoped live throughput / TTFT update (sent only to subscribers of `key`) */
  | { type: "telemetry"; key: CliSessionKey; telemetry?: CliSessionTelemetry }
  /** session-scoped next-step prompt suggestion (empty text clears it) */
  | { type: "suggestion"; key: CliSessionKey; text: string; id?: string; turnId?: string; source?: CliSuggestionSource }
  | { type: "attention"; sessions: CliAttentionView[]; needsYou: number; unread: number; mobileCompletions?: CliAttentionView[] }
  | { type: "cli.accounts"; deviceId: string; accounts: CliAccountView[] }
  | { type: "cli.auth"; flow: CliAuthFlowView }
  | { type: "pong" };

// ---------------------------------------------------------------------------
// Helpers

const textEncoder = new TextEncoder();

export function utf8ByteLength(text: string): number {
  return textEncoder.encode(text).length;
}

/** Cuts `text` to at most `maxBytes` of UTF-8 without splitting a code point
 * (a surrogate pair stays whole; a lone surrogate counts as the 3 bytes of
 * U+FFFD, what TextEncoder writes for it). Returns the input when it fits. */
export function truncateUtf8(text: string, maxBytes: number): string {
  if (!(maxBytes > 0)) return "";
  const limit = Math.floor(maxBytes);
  // a UTF-16 unit is at most 3 bytes, so a short string always fits
  if (text.length * 3 <= limit) return text;
  let bytes = 0;
  let index = 0;
  for (const char of text) {
    const code = char.codePointAt(0) ?? 0;
    const size = code < 0x80 ? 1 : code < 0x800 ? 2 : code < 0x10000 ? 3 : 4;
    if (bytes + size > limit) return text.slice(0, index);
    bytes += size;
    index += char.length;
  }
  return text;
}

/** Clamps a requested terminal size into TERM_LIMITS; a missing or
 * non-numeric value takes the default. */
export function clampTermSize(cols: unknown, rows: unknown): { cols: number; rows: number } {
  const pick = (value: unknown, fallback: number, min: number, max: number): number => {
    if (typeof value !== "number" || !Number.isFinite(value)) return fallback;
    return Math.min(max, Math.max(min, Math.round(value)));
  };
  return {
    cols: pick(cols, TERM_DEFAULT.cols, TERM_LIMITS.minCols, TERM_LIMITS.maxCols),
    rows: pick(rows, TERM_DEFAULT.rows, TERM_LIMITS.minRows, TERM_LIMITS.maxRows),
  };
}

const SAFE_CLI_ARG_RE = /^[A-Za-z0-9._:/=-]+$/;

/** An argument nex_bot may put on a CLI command line itself. */
export function isSafeCliArg(value: unknown): value is string {
  return typeof value === "string" && value.length > 0 && value.length <= 4096 && SAFE_CLI_ARG_RE.test(value);
}

const WINDOWS_DRIVE_RE = /^[A-Za-z]:[\\/]/;
const UNC_RE = /^[\\/]{2}([^\\/?.][^\\/]*)[\\/][^\\/]+/;

/** Syntax only: a Windows drive path, a UNC path or a POSIX absolute path.
 * It touches no file system; the device checks the directory exists. */
export function isAbsoluteCwd(value: unknown): value is string {
  if (typeof value !== "string" || value.length === 0 || value.length > CLI_LIMITS.cwd) return false;
  if (value.includes("\0")) return false;
  if (WINDOWS_DRIVE_RE.test(value)) return true;
  if (UNC_RE.test(value)) return true;
  // a leading single slash; `//` and `\\` that are not a share are not paths
  return value.startsWith("/") && !value.startsWith("//");
}

// ---------------------------------------------------------------------------
// Parsing internals. They throw this private error; the public parse*
// functions catch everything and return null.

class Invalid extends Error {}

type Rec = Record<string, unknown>;

function fail(): never {
  throw new Invalid();
}

function guard<T>(parse: () => T): T | null {
  try {
    return parse();
  } catch {
    return null;
  }
}

function rec(value: unknown): Rec {
  if (typeof value !== "object" || value === null || Array.isArray(value)) fail();
  return value as Rec;
}

function str(value: unknown, max: number, min = 0): string {
  if (typeof value !== "string" || value.length > max || value.length < min) fail();
  return value;
}

function int(value: unknown, min: number, max: number): number {
  if (typeof value !== "number" || !Number.isInteger(value) || value < min || value > max) fail();
  return value;
}

function bool(value: unknown): boolean {
  if (typeof value !== "boolean") fail();
  return value;
}

function oneOf<T extends string>(value: unknown, list: readonly T[]): T {
  if (typeof value !== "string" || !(list as readonly string[]).includes(value)) fail();
  return value as T;
}

function arr(value: unknown, max: number): unknown[] {
  if (!Array.isArray(value) || value.length > max) fail();
  return value;
}

function present(o: Rec, key: string): boolean {
  return Object.hasOwn(o, key) && o[key] !== undefined;
}

function optStr(o: Rec, key: string, max: number, min = 0): string | undefined {
  return present(o, key) ? str(o[key], max, min) : undefined;
}

function optTeamBindingId(o: Rec): string | undefined {
  if (!present(o, "teamBindingId")) return undefined;
  return isTeamBindingId(o.teamBindingId) ? o.teamBindingId : fail();
}

/** Validates an optional idempotency `requestId` on CLI call/result frames; drops invalid or oversized values. */
function optRequestId(o: Rec): string | undefined {
  if (!present(o, "requestId") || typeof o.requestId !== "string") return undefined;
  const trimmed = o.requestId.trim();
  return trimmed.length >= 1 && trimmed.length <= CLI_LIMITS.requestId ? trimmed : undefined;
}

function optInt(o: Rec, key: string, min: number, max: number): number | undefined {
  return present(o, key) ? int(o[key], min, max) : undefined;
}

function optBool(o: Rec, key: string): boolean | undefined {
  return present(o, key) ? bool(o[key]) : undefined;
}

/** Copies only the keys whose value is not undefined. */
function pick<T extends Rec>(o: T): T {
  const out: Rec = {};
  for (const key of Object.keys(o)) if (o[key] !== undefined) out[key] = o[key];
  return out as T;
}

const U32_MAX = 0xffff_ffff;
const COUNTER_MAX = Number.MAX_SAFE_INTEGER;

function sid(value: unknown): number {
  return int(value, 0, U32_MAX);
}

function cols(value: unknown): number {
  return int(value, TERM_LIMITS.minCols, TERM_LIMITS.maxCols);
}

function rows(value: unknown): number {
  return int(value, TERM_LIMITS.minRows, TERM_LIMITS.maxRows);
}

function ref(value: unknown): CliSessionRef {
  const parsed = parseCliRef(value);
  if (!parsed) fail();
  return `${parsed.engine}:${parsed.nativeId}`;
}

function key(value: unknown): CliSessionKey {
  const parsed = parseCliKey(value);
  if (!parsed) fail();
  return `${parsed.deviceId}:${parsed.ref}`;
}

function nativeIdOf(value: unknown): string {
  if (!isCliNativeId(value)) fail();
  return value;
}

function deviceIdOf(value: unknown): string {
  if (!isCliDeviceId(value)) fail();
  return value;
}

// ---------------------------------------------------------------------------
// Parsers: sessions, items, capability

function sessionWire(value: unknown): CliSessionWire {
  const o = rec(value);
  const fields = sessionFields(o);
  const teamBindingId = optTeamBindingId(o);
  return teamBindingId === undefined ? fields : { ...fields, teamBindingId };
}

function sessionFields(o: Rec): CliSessionFields {
  const lastActivityAt = int(o.lastActivityAt, 0, COUNTER_MAX);
  const engine = oneOf(o.engine, CLI_ENGINES);
  return pick({
    engine,
    effort: isCliEffort(engine, o.effort) ? o.effort : undefined,
    nativeId: nativeIdOf(o.nativeId),
    configDir: str(o.configDir, CLI_LIMITS.configDir),
    cwd: str(o.cwd, CLI_LIMITS.cwd),
    title: str(o.title, CLI_LIMITS.title),
    titleSource: present(o, "titleSource") ? guard(() => oneOf(o.titleSource, CLI_TITLE_SOURCES)) ?? undefined : undefined,
    gitBranch: optStr(o, "gitBranch", CLI_LIMITS.gitBranch),
    state: oneOf(o.state, CLI_SESSION_STATES),
    waitingFor: optStr(o, "waitingFor", CLI_LIMITS.waitingFor),
    liveIn: present(o, "liveIn") ? oneOf(o.liveIn, CLI_LIVE_IN) : undefined,
    terminal: optStr(o, "terminal", CLI_LIMITS.terminal, 1),
    sendVia: present(o, "sendVia") ? oneOf(o.sendVia, CLI_SEND_VIA) : undefined,
    repoRoot: optStr(o, "repoRoot", CLI_LIMITS.cwd, 1),
    forkOf: present(o, "forkOf") ? nativeIdOf(o.forkOf) : undefined,
    sideOf: present(o, "sideOf") ? nativeIdOf(o.sideOf) : undefined,
    model: optStr(o, "model", CLI_LIMITS.model),
    cliVersion: optStr(o, "cliVersion", CLI_LIMITS.cliVersion),
    // a usage this side cannot read is left out rather than dropping the row
    context: present(o, "context") ? guard(() => contextUsage(rec(o.context))) ?? undefined : undefined,
    telemetry: present(o, "telemetry") ? guard(() => sessionTelemetry(rec(o.telemetry))) ?? undefined : undefined,
    createdAt: optInt(o, "createdAt", 0, COUNTER_MAX),
    lastActivityAt,
    archived: optBool(o, "archived") === true ? true : undefined,
    workerSpace: optBool(o, "workerSpace") === true ? true as const : undefined,
    writerUnknown: optBool(o, "writerUnknown"),
    accountId: present(o, "accountId") && isCliAccountId(o.accountId) ? o.accountId : undefined,
  });
}

const TOKENS_MAX = 100_000_000;
function contextUsage(o: Rec): CliContextUsage {
  const total = o.totalTokens;
  return pick({
    used: int(o.used, 1, TOKENS_MAX),
    window: optInt(o, "window", 1, TOKENS_MAX),
    totalTokens: typeof total === "number" && Number.isSafeInteger(total) && total >= 0 ? total : undefined,
    cacheHitRate: guard(() => optFinite(o, "cacheHitRate", 0, 1)) ?? undefined,
  });
}

function optFinite(o: Rec, key: string, min: number, max: number): number | undefined {
  if (!present(o, key)) return undefined;
  const v = o[key];
  if (typeof v !== "number" || !Number.isFinite(v) || v < min || v > max) fail();
  return v;
}

function sessionTelemetry(o: Rec): CliSessionTelemetry {
  return pick({
    liveTps: optFinite(o, "liveTps", 0, 1000),
    medianTps: optFinite(o, "medianTps", 0, 1000),
    meanTps: optFinite(o, "meanTps", 0, 1000),
    p99Tps: optFinite(o, "p99Tps", 0, 1000),
    ttftMs: optFinite(o, "ttftMs", 0, 300_000),
    streaming: optBool(o, "streaming"),
    sampleCount: optInt(o, "sampleCount", 0, 1_000_000),
  });
}

function sessionView(value: unknown): CliSessionView {
  const o = rec(value);
  const wire = sessionFields(o);
  const deviceId = deviceIdOf(o.deviceId);
  const expected = `${deviceId}:${wire.engine}:${wire.nativeId}` as CliSessionKey;
  if (o.key !== expected) fail();
  const permissions = present(o, "permissions") ? guard(() => oneOf(o.permissions, CLI_PERMISSION_MODES)) ?? undefined : undefined;
  const commands = present(o, "commands") ? skillRows(o.commands) : undefined;
  const createdAt = optInt(o, "createdAt", 0, COUNTER_MAX);
  const sortOrder = optFinite(o, "sortOrder", -1e15, 1e15);
  const lastSummary = guard(() => optStr(o, "lastSummary", CLI_LIMITS.lastSummary, 1)) ?? undefined;
  const brief = guard(() => optStr(o, "brief", CLI_LIMITS.brief, 1)) ?? undefined;
  const briefKind = brief && present(o, "briefKind")
    ? guard(() => oneOf(o.briefKind, CLI_BRIEF_KINDS)) ?? undefined
    : undefined;
  const projectName = guard(() => optStr(o, "projectName", CLI_LIMITS.projectName, 1)) ?? undefined;
  return pick({ ...wire, key: expected, deviceId, hidden: bool(o.hidden), online: bool(o.online), mobileNotify: optBool(o, "mobileNotify"), createdAt, sortOrder, permissions, commands, lastSummary, brief, briefKind, projectName });
}

function sessionActivity(value: unknown): CliSessionActivity {
  const o = rec(value);
  const rows = (list: unknown) => arr(list, 64).map(value => {
    const entry = rec(value);
    return { title: str(entry.title, 200), state: str(entry.state, 32, 1) };
  });
  return { todos: rows(o.todos), agents: rows(o.agents), jobs: rows(o.jobs) };
}

export function parseCliSessionActivity(value: unknown): CliSessionActivity | null {
  return guard(() => sessionActivity(value));
}

function planRows(value: unknown, max: number): CliPlanRow[] {
  if (value === undefined) return [];
  return arr(value, max).map(entry => {
    const row = rec(entry);
    return { title: str(row.title, CLI_PLAN_LIMITS.title, 1), state: oneOf(row.state, CLI_PLAN_STATES) };
  });
}

function turnPlan(value: unknown): CliTurnPlan {
  const o = rec(value);
  return { steps: planRows(o.steps, CLI_PLAN_LIMITS.steps), agents: planRows(o.agents, CLI_PLAN_LIMITS.tasks), jobs: planRows(o.jobs, CLI_PLAN_LIMITS.tasks) };
}

function turnInfo(value: unknown): CliTurnInfo {
  const o = rec(value);
  return pick({
    state: oneOf(o.state, ["running", "ended", "aborted", "failed"] as const),
    startedAt: int(o.startedAt, 0, COUNTER_MAX),
    endedAt: optInt(o, "endedAt", 0, COUNTER_MAX),
    nativeComplete: optBool(o, "nativeComplete"),
    hasDetails: bool(o.hasDetails),
    revision: str(o.revision, 128, 1),
    preview: optStr(o, "preview", TURN_PREVIEW_MAX),
    activity: optStr(o, "activity", CLI_LIMITS.message),
    provisionalId: optStr(o, "provisionalId", CLI_LIMITS.itemId, 1),
    pages: present(o, "pages") ? arr(o.pages, 20).map(path => str(path, CLI_LIMITS.cwd, 1)) : undefined,
    files: present(o, "files") ? arr(o.files, 20).map(path => str(path, CLI_LIMITS.cwd, 1)) : undefined,
    // A malformed plan drops only the plan, never the item that carries it.
    plan: present(o, "plan") ? guard(() => turnPlan(o.plan)) ?? undefined : undefined,
  });
}

function item(value: unknown): CliItem {
  const o = rec(value);
  const parsed = itemBody(o);
  if (!present(o, "turnId")) return parsed;
  const turnId = str(o.turnId, CLI_LIMITS.itemId, 1);
  return { ...parsed, turnId, ...(present(o, "turnInfo") ? { turnInfo: turnInfo(o.turnInfo) } : {}) };
}

function itemBody(o: Rec): CliItem {
  const id = str(o.id, CLI_LIMITS.itemId, 1);
  const ts = int(o.ts, 0, COUNTER_MAX);
  const seq = optInt(o, "seq", 0, COUNTER_MAX);
  switch (o.kind) {
    case "user": {
      let images: string[] | undefined;
      if (present(o, "images")) {
        images = arr(o.images, CLI_LIMITS.images).map((path) => str(path, CLI_LIMITS.imagePath, 1));
      }
      return normalizeCliTaskItem(pick({
        kind: "user" as const,
        id,
        ts,
        seq,
        text: str(o.text, ITEM_TEXT_MAX),
        pasteRanges: parseCliPasteRanges(o.text, o.pasteRanges),
        images,
        queued: optBool(o, "queued"),
        queuedByUser: optBool(o, "queuedByUser"),
      }));
    }
    case "assistant":
      return pick({ kind: "assistant" as const, id, ts, seq, text: str(o.text, ITEM_TEXT_MAX),
        replyPhase: o.replyPhase == null ? undefined : oneOf(o.replyPhase, ["commentary", "final", "artifact"] as const) });
    case "thinking":
      return pick({ kind: "thinking" as const, id, ts, seq, text: str(o.text, SUMMARY_MAX) });
    case "tool":
      return pick({
        kind: "tool" as const,
        id,
        ts,
        seq,
        name: str(o.name, CLI_LIMITS.toolName),
        input: str(o.input, SUMMARY_MAX),
        status: oneOf(o.status, ["running", "ok", "error"] as const),
        output: optStr(o, "output", TOOL_OUTPUT_MAX),
        // a malformed edit list drops only the diff, never the item
        edits: present(o, "edits") ? guard(() => parseToolEdits(o.edits)) ?? undefined : undefined,
      });
    case "notice": {
      const info = present(o, "taskEnd") ? guard(() => rec(o.taskEnd)) : undefined;
      const taskEnd = info && cliTaskEnd(info.id, info.state);
      return normalizeCliTaskItem(pick({
        kind: "notice" as const,
        id,
        ts,
        seq,
        level: oneOf(o.level, ["info", "error"] as const),
        text: str(o.text, CLI_LIMITS.noticeText),
        taskEnd: taskEnd ?? undefined,
      }));
    }
    case "turn":
      return pick({ kind: "turn" as const, id, ts, seq, phase: oneOf(o.phase, ["started", "ended", "aborted"] as const) });
    default:
      return fail();
  }
}

function items(value: unknown): CliItem[] {
  return arr(value, MAX_ITEMS_PER_MESSAGE).map(item);
}

function capability(value: unknown): CliAgentsCapability {
  const o = rec(value);
  if (o.version !== CLI_AGENTS_PROTOCOL_VERSION) fail();
  const engines: CliEngine[] = [];
  for (const engine of arr(o.engines, CLI_ENGINES.length * 2)) {
    const parsed = oneOf(engine, CLI_ENGINES);
    if (!engines.includes(parsed)) engines.push(parsed);
  }
  const t = rec(o.terminal);
  if (t.name !== "herdr-core") fail();
  const terminal = pick({
    name: "herdr-core" as const,
    version: str(t.version, 64, 1),
    ready: bool(t.ready),
    error: optStr(t, "error", CLI_LIMITS.message),
  });
  let forkEngines: CliEngine[] | undefined;
  if (present(o, "forkEngines")) {
    forkEngines = [];
    for (const engine of arr(o.forkEngines, CLI_ENGINES.length * 2)) {
      const parsed = oneOf(engine, CLI_ENGINES);
      if (!forkEngines.includes(parsed)) forkEngines.push(parsed);
    }
  }
  // a newer executor may list features this side does not know yet: those are
  // dropped instead of failing the whole capability (and with it the device)
  let features: CliFeature[] | undefined;
  if (present(o, "features")) {
    features = [];
    for (const entry of arr(o.features, 32)) {
      const name = str(entry, 64);
      if ((CLI_FEATURES as readonly string[]).includes(name) && !features.includes(name as CliFeature)) features.push(name as CliFeature);
    }
  }
  const agyNeedsUpdate = optBool(o, "agyNeedsUpdate");
  return { version: 1, engines, terminal, ...(o.turnLedger === 1 ? { turnLedger: 1 } : {}), ...(forkEngines ? { forkEngines } : {}), ...(features ? { features } : {}), ...(agyNeedsUpdate ? { agyNeedsUpdate } : {}) };
}

function deviceView(value: unknown): CliDeviceView {
  const o = rec(value);
  const accounts = present(o, "accounts") ? (parseCliAccountViews(o.accounts) ?? undefined) : undefined;
  return pick({
    id: deviceIdOf(o.id),
    name: str(o.name, CLI_LIMITS.deviceName),
    online: bool(o.online),
    ...(present(o, "wakeable") ? { wakeable: bool(o.wakeable) } : {}),
    cliAgents: o.cliAgents === null ? null : capability(o.cliAgents),
    accounts,
  });
}

function cliError(value: unknown): CliError {
  const o = rec(value);
  return pick({ code: oneOf(o.code, CLI_ERROR_CODES), message: optStr(o, "message", CLI_LIMITS.message) });
}

export function parseCliSessionWire(value: unknown): CliSessionWire | null {
  return guard(() => sessionWire(value));
}

export function parseCliSessionView(value: unknown): CliSessionView | null {
  return guard(() => sessionView(value));
}

export function parseCliItem(value: unknown): CliItem | null {
  return guard(() => item(value));
}

/** At most MAX_ITEMS_PER_MESSAGE items; one invalid item rejects the list. */
export function parseCliItems(value: unknown): CliItem[] | null {
  return guard(() => items(value));
}

export function parseCliAgentsCapability(value: unknown): CliAgentsCapability | null {
  return guard(() => capability(value));
}

export function parseCliDeviceView(value: unknown): CliDeviceView | null {
  return guard(() => deviceView(value));
}

// ---------------------------------------------------------------------------
// Parsers: workbench sessions and the outbox queue

function workbenchSession(value: unknown): CliWorkbenchSessionView {
  const o = rec(value);
  return pick({
    id: str(o.id, 128, 1),
    sessionKey: present(o, "sessionKey") && o.sessionKey !== null ? key(o.sessionKey) : null,
    deviceId: present(o, "deviceId") && o.deviceId !== null ? deviceIdOf(o.deviceId) : null,
    engine: present(o, "engine") && o.engine !== null ? oneOf(o.engine, CLI_ENGINES) : null,
    cwd: str(o.cwd, CLI_LIMITS.cwd),
    parentId: present(o, "parentId") && o.parentId !== null ? str(o.parentId, 128, 1) : null,
    kind: oneOf(o.kind, ["main", "fork", "side", "worker"] as const),
    title: str(o.title, CLI_LIMITS.title),
    archived: bool(o.archived),
    deleted: bool(o.deleted),
    version: int(o.version, 0, COUNTER_MAX),
    createdAt: int(o.createdAt, 0, COUNTER_MAX),
    updatedAt: int(o.updatedAt, 0, COUNTER_MAX),
    activeAccountId: present(o, "activeAccountId") && isCliAccountId(o.activeAccountId) ? o.activeAccountId : undefined,
    segmentCount: optInt(o, "segmentCount", 1, 10_000),
    hasPendingHandoff: optBool(o, "hasPendingHandoff") === true ? true : undefined,
  });
}

function queueEntry(value: unknown): CliQueueEntryView {
  const o = rec(value);
  return pick({
    id: str(o.id, 128, 1),
    seq: int(o.seq, 0, COUNTER_MAX),
    text: str(o.text, MAX_SEND_TEXT),
    pasteRanges: parseCliPasteRanges(o.text, o.pasteRanges),
    clientMessageId: optStr(o, "clientMessageId", 128, 1),
    delivery: present(o, "delivery") ? oneOf(o.delivery, CLI_DELIVERY_ACTIONS) : undefined,
    command: present(o, "command") ? oneOf(o.command, ["compact"] as const) : undefined,
    status: oneOf(o.status, CLI_QUEUE_STATUSES),
    version: int(o.version, 0, COUNTER_MAX),
    createdAt: int(o.createdAt, 0, COUNTER_MAX),
    updatedAt: int(o.updatedAt, 0, COUNTER_MAX),
    revisesMessageId: optStr(o, "revisesMessageId", CLI_LIMITS.itemId, 1),
    errorCode: present(o, "errorCode") ? oneOf(o.errorCode, CLI_ERROR_CODES) : undefined,
    errorMessage: optStr(o, "errorMessage", CLI_LIMITS.message, 1),
  });
}

function queueView(value: unknown): CliQueueView {
  const o = rec(value);
  return pick({
    workbenchId: str(o.workbenchId, 128, 1),
    sessionKey: key(o.sessionKey),
    paused: bool(o.paused),
    pauseReason: optStr(o, "pauseReason", 40, 1),
    entries: arr(o.entries, 200).map(queueEntry),
  });
}

export function parseCliWorkbenchSession(value: unknown): CliWorkbenchSessionView | null {
  return guard(() => workbenchSession(value));
}

export function parseCliQueueView(value: unknown): CliQueueView | null {
  return guard(() => queueView(value));
}

// ---------------------------------------------------------------------------
// Parsers: operations

const CLI_ANSWER_DECISIONS: readonly CliDeviceDecision[] = ["allow", "deny"];

function answersMap(value: unknown): Record<string, string> {
  const o = rec(value);
  const keys = Object.keys(o);
  if (keys.length > CLI_LIMITS.requestQuestions) fail();
  const out: Record<string, string> = {};
  for (const k of keys) {
    if (k === "__proto__" || k.length > CLI_LIMITS.requestQuestion) fail();
    out[k] = str(o[k], CLI_LIMITS.requestAnswer);
  }
  return out;
}

function requestQuestions(value: unknown): CliRequestQuestion[] {
  return arr(value, CLI_LIMITS.requestQuestions).map((entry) => {
    const q = rec(entry);
    return pick({
      question: str(q.question, CLI_LIMITS.requestQuestion),
      header: optStr(q, "header", CLI_LIMITS.requestOption),
      options: arr(q.options, CLI_LIMITS.requestOptions).map((opt) => {
        const p = rec(opt);
        return pick({
          label: str(p.label, CLI_LIMITS.requestOption),
          description: optStr(p, "description", CLI_LIMITS.requestDescription),
        });
      }),
      multiSelect: optBool(q, "multiSelect"),
      optional: optBool(q, "optional") === true ? true : undefined,
      allowOther: optBool(q, "allowOther") === false ? false : undefined,
    });
  });
}

function requestOptions(value: unknown): string[] {
  return arr(value, CLI_LIMITS.requestOptions).map((entry) => str(entry, CLI_LIMITS.requestOption));
}

function requestFields(o: Rec) {
  let secret: SecretCardView | undefined;
  if (present(o, "secret")) {
    const parsed = parseSecretCardView(o.secret);
    if (!parsed) fail();
    secret = parsed;
  }
  return {
    id: str(o.id, CLI_LIMITS.requestId, 1),
    kind: oneOf(o.kind, CLI_REQUEST_KINDS),
    tool: str(o.tool, CLI_LIMITS.requestTool),
    summary: str(o.summary, SUMMARY_MAX),
    detail: optStr(o, "detail", CLI_LIMITS.requestDetail),
    options: present(o, "options") ? requestOptions(o.options) : undefined,
    questions: present(o, "questions") ? requestQuestions(o.questions) : undefined,
    always: optBool(o, "always") === true ? true : undefined,
    secret,
    expiresAt: int(o.expiresAt, 0, COUNTER_MAX),
  };
}

function requestView(value: unknown): CliRequestView {
  const o = rec(value);
  const fields = requestFields(o);
  return pick({
    id: fields.id,
    key: key(o.key),
    kind: fields.kind,
    tool: fields.tool,
    summary: fields.summary,
    reviewReason: optStr(o, "reviewReason", 500),
    mobileTitle: optStr(o, "mobileTitle", 120),
    mobileSubtitle: optStr(o, "mobileSubtitle", 64),
    mobilePreview: optStr(o, "mobilePreview", 280),
    detail: fields.detail,
    options: fields.options,
    questions: fields.questions,
    always: fields.always,
    secret: fields.secret,
    createdAt: int(o.createdAt, 0, COUNTER_MAX),
    expiresAt: fields.expiresAt,
  });
}

export function parseCliRequestView(value: unknown): CliRequestView | null {
  return guard(() => requestView(value));
}

function attentionDispatch(o: Rec, status: CliAttentionDispatchStatus): CliAttentionDispatch {
  return pick({
    id: str(o.id, 128, 1),
    botId: str(o.botId, 128, 1),
    title: str(o.title, CLI_LIMITS.title),
    status,
    reworkCount: int(o.reworkCount, 0, COUNTER_MAX),
    question: optStr(o, "question", CLI_LIMITS.requestQuestion),
    questionId: optStr(o, "questionId", 128),
    options: o.options === undefined ? undefined : arr(o.options, 4).map(entry => {
      const option = rec(entry);
      return pick({ label: str(option.label, 40, 1), detail: optStr(option, "detail", 160) });
    }),
    doneWhen: arr(o.doneWhen, 20).map((entry) => str(entry, 500)),
  });
}

function attentionView(value: unknown): CliAttentionView {
  const o = rec(value);
  const raw = present(o, "dispatch") ? rec(o.dispatch) : undefined;
  const reason = raw?.resultReason ?? raw?.result_reason ?? raw?.reason ?? o.turnReason;
  const status = raw ? parseDispatchStatus(raw.status, reason) ?? fail() : undefined;
  // A returned Bot turn is history. Keep independent session requests and unread results intact.
  let phase: CliAttentionPhase = o.phase === "reviewing" ? dispatchOutcome(reason)
    : o.phase === "accepted" ? "completed" : oneOf(o.phase, CLI_ATTENTION_PHASES);
  if (status && !isDispatchOpen(status) && (phase === "dispatched" || phase === "decide" || o.phase === "reviewing")) {
    phase = status;
  }
  const ended = phase === "completed" || phase === "failed" || phase === "cancelled";
  const rank = int(o.rank, 0, 1000);
  const counted = bool(o.counted);
  const error = optStr(o, "error", CLI_LIMITS.turnError);
  if (error !== undefined && phase !== "error" && phase !== "failed") fail();
  return pick({
    key: key(o.key),
    phase,
    rank: ended ? 40 : rank,
    counted: ended ? false : counted,
    since: int(o.since, 0, COUNTER_MAX),
    pendingResult: optBool(o, "pendingResult"),
    mobilePendingResult: optBool(o, "mobilePendingResult"),
    mobileTitle: optStr(o, "mobileTitle", 120),
    mobileSubtitle: optStr(o, "mobileSubtitle", 64),
    mobilePreview: optStr(o, "mobilePreview", 280),
    mobileTeam: present(o, "mobileTeam") ? { total: int(rec(o.mobileTeam).total, 1, 1000), done: int(rec(o.mobileTeam).done, 0, 1000) } : undefined,
    mobileSilent: optBool(o, "mobileSilent"),
    workerCards: present(o, "workerCards") ? arr(o.workerCards, MAX_SESSIONS).map(value => {
      const card = rec(value);
      return { id: str(card.id, CLI_LIMITS.requestId, 1), preview: str(card.preview, 280, 1) };
    }) : undefined,
    dispatch: !ended && raw && status && isDispatchOpen(status) ? attentionDispatch(raw, status) : undefined,
    error,
  });
}

/** `model` and `effort` of a start or continue; an effort the engine does not
 * have is invalid rather than dropped, so the user never gets a silent default. */
function launchOptions(o: Rec, engine: CliEngine): CliLaunchOptions {
  const out: CliLaunchOptions = {};
  if (present(o, "model")) {
    if (!isCliModel(o.model)) fail();
    out.model = o.model;
  }
  if (present(o, "effort")) {
    if (!isCliEffort(engine, o.effort)) fail();
    out.effort = o.effort;
  }
  if (present(o, "permissions")) out.permissions = oneOf(o.permissions, CLI_PERMISSION_MODES);
  return out;
}

const ARGS_PARSERS: { [K in CliOp]: (o: Rec) => CliOpArgs[K] } = {
  read: (o) => {
    const view = present(o, "view") ? oneOf(o.view, ["conversation", "detail"] as const) : undefined;
    if (o.activity === true && (view || present(o, "before") || present(o, "turnId"))) fail();
    return pick({
      ref: ref(o.ref),
      activity: o.activity === true ? true as const : undefined,
      before: optStr(o, "before", CLI_LIMITS.itemId, 1),
      limit: optInt(o, "limit", 1, MAX_ITEMS_PER_MESSAGE),
      epochFloor: optInt(o, "epochFloor", 1, COUNTER_MAX),
      view,
      turnId: view === "detail" ? str(o.turnId, CLI_LIMITS.itemId, 1) : undefined,
    });
  },
  watch: (o) => pick({
    ref: ref(o.ref), epochFloor: optInt(o, "epochFloor", 1, COUNTER_MAX),
    view: present(o, "view") ? oneOf(o.view, ["conversation", "both"] as const) : undefined,
  }),
  unwatch: (o) => ({ ref: ref(o.ref) }),
  start: (o) => {
    const cwd = o.cwd;
    if (!isAbsoluteCwd(cwd)) fail();
    let worktree: { branch: string; requestId: string; baseBranch?: string } | undefined;
    if (present(o, "worktree")) {
      const tree = rec(o.worktree);
      const branch = str(tree.branch, 120, 1);
      if (!isCliBranchName(branch)) fail();
      let baseBranch: string | undefined;
      if (present(tree, "baseBranch")) {
        const base = str(tree.baseBranch, 120, 1);
        if (!isCliBranchName(base)) fail();
        baseBranch = base;
      }
      worktree = pick({ branch, requestId: str(tree.requestId, 128, 1), baseBranch });
    }
    let branch: string | undefined;
    if (present(o, "branch")) {
      const target = str(o.branch, 120, 1);
      if (!isCliBranchName(target)) fail();
      branch = target;
    }
    const engine = oneOf(o.engine, CLI_ENGINES);
    let forkFrom: CliSessionRef | undefined;
    if (present(o, "forkFrom")) {
      forkFrom = ref(o.forkFrom);
      // a fork resumes a session of the engine being started, never another one
      if (!forkFrom.startsWith(`${engine}:`)) fail();
    }
    let forkAt: CliForkPoint | undefined;
    if (present(o, "forkAt")) {
      const point = parseCliForkPoint(o.forkAt);
      if (!point || !forkFrom) fail();
      forkAt = point;
    }
    const branchDirty = present(o, "branchDirty") ? oneOf(o.branchDirty, ["discard", "keep"] as const) : undefined;
    const branchCreate = present(o, "branchCreate") ? bool(o.branchCreate) || undefined : undefined;
    const createDir = present(o, "createDir") ? bool(o.createDir) || undefined : undefined;
    if (branch && (worktree || forkFrom || createDir)) fail();
    if ((branchDirty || branchCreate) && !branch) fail();
    let team: CliTeamStartMeta | undefined;
    if (present(o, "team")) {
      const parsed = parseTeamStartMeta(o.team);
      if (!parsed || forkFrom) fail();
      // Match Core's team_resume gate before dropping unknown launch fields.
      if (parsed.resume && (engine !== "codex" || worktree || branch || createDir ||
        ["ref", "parentId", "handoffContext", "prompt"].some(key => present(o, key)))) fail();
      team = parsed;
    }
    return pick({
      engine,
      cwd,
      cols: present(o, "cols") ? cols(o.cols) : undefined,
      rows: present(o, "rows") ? rows(o.rows) : undefined,
      worktree,
      branch,
      branchDirty,
      branchCreate,
      forkFrom,
      forkAt,
      createDir,
      team,
      accountId: present(o, "accountId") ? (isCliAccountId(o.accountId) ? o.accountId : fail()) : undefined,
      handoffContext: optStr(o, "handoffContext", CLI_ACCOUNT_LIMITS.handoffContext, 1),
      ...launchOptions(o, engine),
    });
  },
  continue: (o) => {
    const target = ref(o.ref);
    return pick({
      ref: target,
      cols: present(o, "cols") ? cols(o.cols) : undefined,
      rows: present(o, "rows") ? rows(o.rows) : undefined,
      accountId: present(o, "accountId") ? (isCliAccountId(o.accountId) ? o.accountId : fail()) : undefined,
      ...launchOptions(o, target.slice(0, target.indexOf(":")) as CliEngine),
    });
  },
  search: (o) => {
    const query = str(o.query, CLI_SEARCH.queryMax, 1);
    if (!query.trim()) fail();
    return pick({ query, limit: optInt(o, "limit", 1, CLI_SEARCH.maxLimit) });
  },
  models: (o) => pick({
    engine: oneOf(o.engine, CLI_ENGINES),
    accountId: present(o, "accountId") ? (isCliAccountId(o.accountId) ? o.accountId : fail()) : undefined,
  }),
  skills: (o) => {
    const engine = oneOf(o.engine, CLI_ENGINES);
    const cwd = str(o.cwd, CLI_LIMITS.cwd);
    const target = present(o, "ref") ? ref(o.ref) : undefined;
    if ((cwd && !isAbsoluteCwd(cwd)) || (target && !target.startsWith(engine + ":"))) fail();
    return pick({ engine, cwd, ref: target });
  },
  dirs: (o) => {
    const path = str(o.path, CLI_LIMITS.cwd);
    if (path && !isAbsoluteCwd(path)) fail();
    return { path };
  },
  branches: (o) => {
    const cwd = o.cwd;
    if (!isAbsoluteCwd(cwd)) fail();
    return { cwd };
  },
  archive: (o) => pick({
    ref: ref(o.ref), archived: bool(o.archived),
    workerHistoryAt: optInt(o, "workerHistoryAt", 0, COUNTER_MAX),
  }),
  delete: (o) => ({ ref: ref(o.ref) }),
  file: (o) => {
    const path = str(o.path, CLI_LIMITS.cwd, 1);
    const root = optStr(o, "root", CLI_LIMITS.cwd, 1);
    if (path.includes("\0") || (root !== undefined && !isAbsoluteCwd(root))) fail();
    return pick({ ref: ref(o.ref), path, root, maxBytes: int(o.maxBytes, 1, CLI_FILE_MAX_BYTES) });
  },
  probe: () => ({}),
  account_upsert: (o) => parseCliAccountUpsertInput(o) ?? fail(),
  account_remove: (o) => ({ id: isCliAccountId(o.id) ? o.id : fail() }),
  account_set_default: (o) => ({ id: isCliAccountId(o.id) ? o.id : fail() }),
  account_probe: (o) => pick({
    id: present(o, "id") ? (isCliAccountId(o.id) ? o.id : fail()) : undefined,
    includeQuota: optBool(o, "includeQuota"),
  }),
  auth_start: (o) => parseCliAuthStartInput(o) ?? fail(),
  auth_submit: (o) => parseCliAuthSubmitInput(o) ?? fail(),
  account_shell_scan: () => ({}),
  account_shell_import: (o) => ({ ids: parseCliShellImportIds(o.ids) ?? fail() }),
  account_pool_scan: () => ({}),
  auth_cancel: (o) => ({ flowId: str(o.flowId, CLI_ACCOUNT_LIMITS.flowId, 1) }),
  stop_session: (o) => pick({ ref: ref(o.ref), force: optBool(o, "force") }),
  harness_status: (o) => pick({ refresh: optBool(o, "refresh") }),
  harness_install: (o) => ({ engine: oneOf(o.engine, CLI_ENGINES) }),
  harness_upgrade: (o) => ({ engine: oneOf(o.engine, CLI_ENGINES) }),
  history_image: (o) => {
    const locator = str(o.locator, 90);
    if (!HISTORY_IMAGE_LOCATOR.test(locator)) fail();
    return { ref: ref(o.ref), itemId: str(o.itemId, CLI_LIMITS.itemId, 1), locator };
  },
  attach: (o) => {
    const name = str(o.name, CLI_ATTACH_NAME_MAX, 1);
    if (present(o, "download")) {
      const download = parseCliOssDownload(o.download, CLI_ATTACH_MAX_BYTES);
      if (!download || present(o, "data")) fail();
      return { ref: ref(o.ref), name, download };
    }
    const data = str(o.data, ATTACH_BASE64_MAX);
    if (base64DecodedLength(data) < 0) fail();
    return { ref: ref(o.ref), name, data };
  },
  send: (o) => {
    const text = str(o.text, MAX_SEND_TEXT, 1);
    if (utf8ByteLength(text) > MAX_SEND_TEXT) fail();
    const target = ref(o.ref);
    const claudeSettings = present(o, "claudeSettings") ? parseClaudeSettings(o.claudeSettings) : undefined;
    if (claudeSettings === null || (claudeSettings && (!target.startsWith("claude:") || present(o, "regenerateFrom")))) fail();
    return pick({ ref: target, text, clientMessageId: optStr(o, "clientMessageId", 128, 1), claudeSettings, regenerateFrom: optStr(o, "regenerateFrom", CLI_LIMITS.itemId, 1),
      recoverTerminal: optStr(o, "recoverTerminal", CLI_LIMITS.terminal, 1) });
  },
  compact: (o) => {
    const session = ref(o.ref);
    if (!session.startsWith("pi:") && !session.startsWith("claude:") && !session.startsWith("codex:")) fail();
    const instructions = optStr(o, "instructions", 4096, 1);
    if (instructions && (session.startsWith("codex:") || /[\p{Cc}\p{Zl}\p{Zp}]/u.test(instructions))) fail();
    return pick({ ref: session, requestedAt: int(o.requestedAt, 1, COUNTER_MAX), instructions });
  },
  steer: (o) => {
    const text = str(o.text, MAX_SEND_TEXT, 1);
    if (utf8ByteLength(text) > MAX_SEND_TEXT) fail();
    return { ref: ref(o.ref), text };
  },
  interrupt: (o) => ({ ref: ref(o.ref) }),
  dispatch_checks: (o) => {
    const items = arr(o.items, DISPATCH_DONE_WHEN_MAX);
    if (!items.length || Object.keys(o).some((key) => key !== "ref" && key !== "items")) fail();
    return { ref: ref(o.ref), items: items.map((item) => {
      if (typeof item !== "string" || !isDispatchCheckItem(item)) fail();
      return item;
    }) };
  },
  git: (o) => {
    const action = oneOf(o.action, ["info", "worktree"] as const);
    if (action === "info") {
      const base = optStr(o, "base", 64, 7);
      if (base !== undefined && !isGitObjectId(base)) fail();
      return pick({ ref: ref(o.ref), action, base, fingerprint: optBool(o, "fingerprint") });
    }
    const branch = str(o.branch, 120, 1);
    if (!/^[a-zA-Z0-9][a-zA-Z0-9._/-]*$/.test(branch)) fail();
    return { ref: ref(o.ref), action, branch, requestId: str(o.requestId, 128, 1) };
  },
  answer: (o) =>
    pick({
      id: str(o.id, CLI_LIMITS.requestId, 1),
      decision: oneOf(o.decision, CLI_ANSWER_DECISIONS),
      answers: present(o, "answers") ? answersMap(o.answers) : undefined,
      message: optStr(o, "message", CLI_LIMITS.answerMessage),
      always: optBool(o, "always") === true ? true : undefined,
    }),
};

const RESULT_PARSERS: { [K in CliOp]: (o: Rec) => CliOpResult[K] } = {
  read: (o) => pick({
    items: items(o.items), more: bool(o.more), epoch: optInt(o, "epoch", 1, COUNTER_MAX),
    view: present(o, "view") ? oneOf(o.view, ["conversation", "detail"] as const) : undefined,
    activity: present(o, "activity") ? sessionActivity(o.activity) : undefined,
  }),
  watch: () => ({}),
  unwatch: () => ({}),
  start: (o) => {
    const session = ref(o.ref);
    const protocol = session.startsWith("agy:") || session.startsWith("zcode:") || session.startsWith("pi:");
    return pick({
      ref: session,
      terminal: protocol ? optStr(o, "terminal", CLI_LIMITS.terminal, 1) : str(o.terminal, CLI_LIMITS.terminal, 1),
      cwd: optStr(o, "cwd", CLI_LIMITS.cwd, 1),
      teamBindingId: optTeamBindingId(o),
    });
  },
  continue: (o) => {
    const session = ref(o.ref);
    const protocol = session.startsWith("agy:") || session.startsWith("zcode:") || session.startsWith("pi:");
    return pick({
      ref: session,
      terminal: protocol ? optStr(o, "terminal", CLI_LIMITS.terminal, 1) : str(o.terminal, CLI_LIMITS.terminal, 1),
    });
  },
  send: (o) =>
    pick({
      turn: int(o.turn, 0, COUNTER_MAX),
      started: bool(o.started),
      delivery: present(o, "delivery") ? oneOf(o.delivery, CLI_DELIVERY) : undefined,
      waiting: optBool(o, "waiting"),
      nativeQueued: optBool(o, "nativeQueued"),
      held: optBool(o, "held"),
    }),
  compact: (o) => ({ skipped: bool(o.skipped) }),
  steer: (o) => pick({ accepted: bool(o.accepted), started: optBool(o, "started"), delivery: present(o, "delivery") ? oneOf(o.delivery, CLI_DELIVERY) : undefined }),
  interrupt: (o) => ({ outcome: str(o.outcome, CLI_LIMITS.reason) }),
  // a device that answers with an empty result still counts as delivered
  answer: (o) => ({ outcome: present(o, "outcome") ? str(o.outcome, CLI_LIMITS.reason) : "ok" }),
  dispatch_checks: (o) => ({
    checks: arr(o.checks, DISPATCH_DONE_WHEN_MAX).map((raw) => {
      const { item, ok, detail } = rec(raw);
      if (typeof item !== "string" || !isDispatchCheckItem(item) || (ok !== null && typeof ok !== "boolean")
        || typeof detail !== "string" || detail.length > CLI_LIMITS.reason || (!ok && !detail.trim())
        || /[\p{Cc}\p{Zl}\p{Zp}]/u.test(detail)) fail();
      return { item, ok, detail };
    }),
  }),
  git: (o) => {
    const source = oneOf(o.source, ["worktree", "folder", "none", "failed"] as const);
    const files = present(o, "files") ? arr(o.files, 500).map((entry) => str(entry, 1024, 1)) : undefined;
    const committed = present(o, "committed") ? rec(o.committed) : undefined;
    return pick({
      source,
      project: optStr(o, "project", CLI_LIMITS.cwd, 1),
      worktree: optStr(o, "worktree", CLI_LIMITS.cwd, 1),
      worktreeName: optStr(o, "worktreeName", CLI_WORKTREE_NAME_MAX, 1),
      branch: optStr(o, "branch", CLI_LIMITS.gitBranch, 1),
      head: optStr(o, "head", 64, 1),
      files,
      fingerprint: optStr(o, "fingerprint", 64, 64),
      fileCount: optInt(o, "fileCount", 0, 4_194_304),
      untracked: optInt(o, "untracked", 0, 4_194_304),
      incomplete: optBool(o, "incomplete"),
      committed: committed && {
        files: int(committed.files, 0, 4_194_304),
        added: int(committed.added, 0, 1_000_000),
        removed: int(committed.removed, 0, 1_000_000),
      },
      added: optInt(o, "added", 0, 1_000_000),
      removed: optInt(o, "removed", 0, 1_000_000),
      error: optStr(o, "error", CLI_LIMITS.message, 1),
    });
  },
  search: (o) => ({
    hits: arr(o.hits, CLI_SEARCH.maxLimit).map((entry) => {
      const hit = rec(entry);
      return { ref: ref(hit.ref), snippet: str(hit.snippet, CLI_SEARCH.snippetMax * 2) };
    }),
  }),
  history_image: (o) => {
    const data = str(o.data, Math.ceil(CLI_HISTORY_VIDEO_MAX / 3) * 4, 1);
    const size = base64DecodedLength(data);
    if (size < 1 || size > CLI_HISTORY_VIDEO_MAX) fail();
    return { data };
  },
  attach: (o) => {
    const path = str(o.path, CLI_LIMITS.imagePath, 1);
    if (!isAbsoluteCwd(path)) fail();
    return { path };
  },
  models: (o) => modelCatalog(o),
  skills: (o) => skillCatalog(o),
  dirs: (o) => dirListing(o),
  branches: (o) => gitBranches(o),
  archive: () => ({}),
  delete: () => ({}),
  file: (o) => {
    const path = str(o.path, CLI_LIMITS.cwd, 1);
    const data = str(o.data, FILE_BASE64_MAX);
    if (!isAbsoluteCwd(path) || base64DecodedLength(data) < 0) fail();
    return { path, size: int(o.size, 0, Number.MAX_SAFE_INTEGER), mtime: int(o.mtime, 0, Number.MAX_SAFE_INTEGER), data, truncated: bool(o.truncated) };
  },
  probe: (o) => ({ capability: capability(o.capability) }),
  account_upsert: (o) => ({ account: parseCliAccountView(o.account) ?? fail() }),
  account_remove: () => ({ ok: true as const }),
  account_set_default: () => ({ ok: true as const }),
  account_probe: (o) => ({ accounts: parseCliAccountViews(o.accounts) ?? fail() }),
  account_shell_scan: (o) => ({ imports: parseCliShellImports(o.imports) ?? fail() }),
  account_shell_import: (o) => ({ accounts: parseCliAccountViews(o.accounts) ?? fail() }),
  account_pool_scan: (o) => parseCliAgyPoolLocalImport(o) ?? fail(),
  auth_start: (o) => ({ flow: parseCliAuthFlowView(o.flow) ?? fail() }),
  auth_submit: (o) => ({ flow: parseCliAuthFlowView(o.flow) ?? fail() }),
  auth_cancel: () => ({ ok: true as const }),
  stop_session: (o) => ({ stopped: bool(o.stopped) }),
  harness_status: (o) => pick({ harnesses: harnessStatusList(o.harnesses), capability: present(o, "capability") ? capability(o.capability) : undefined }),
  harness_install: (o) => ({ harness: harnessStatusRow(o.harness), capability: capability(o.capability) }),
  harness_upgrade: (o) => harnessUpgradeResult(o),
};

function harnessStatusRow(value: unknown): CliHarnessStatus {
  const row = rec(value);
  return pick({
    engine: oneOf(row.engine, CLI_ENGINES),
    installed: bool(row.installed),
    version: optStr(row, "version", 128),
    canInstall: optBool(row, "canInstall"),
    canUpgrade: bool(row.canUpgrade),
    updateAvailable: optBool(row, "updateAvailable"),
    running: int(row.running, 0, MAX_SESSIONS),
  });
}

function harnessStatusList(value: unknown): CliHarnessStatus[] {
  return arr(value, CLI_ENGINES.length).map(harnessStatusRow);
}

function harnessUpgradeResult(o: Rec): CliHarnessUpgradeResult {
  return pick({
    engine: oneOf(o.engine, CLI_ENGINES),
    ok: bool(o.ok),
    upgraded: bool(o.upgraded),
    current: optBool(o, "current"),
    previousVersion: optStr(o, "previousVersion", 128),
    version: optStr(o, "version", 128),
    error: optStr(o, "error", 512),
    output: optStr(o, "output", 8192),
  });
}

export function parseCliHarnessStatus(value: unknown): CliHarnessStatus | null {
  return guard(() => harnessStatusRow(value));
}

export function parseCliHarnessStatuses(value: unknown): CliHarnessStatus[] | null {
  return guard(() => harnessStatusList(value));
}

export function parseCliHarnessUpgradeResult(value: unknown): CliHarnessUpgradeResult | null {
  return guard(() => harnessUpgradeResult(rec(value)));
}

export interface SkillOption { name: string; description: string }
/** Keep commands separate on the wire. Older clients would otherwise send them as skills. */
export interface SkillCatalog { skills: SkillOption[]; commands?: SkillOption[] }
export const SKILL_LIMIT = 512;
export const skillCommandName = /^[\p{L}\p{N}_][\p{L}\p{N}_.:-]{0,127}$/u;

function skillRows(value: unknown): SkillOption[] {
  return arr(value, SKILL_LIMIT).map(item => {
    const row = rec(item), name = str(row.name, 128, 1);
    if (!skillCommandName.test(name)) fail();
    return { name, description: str(row.description, 300) };
  });
}
function skillCatalog(o: Rec): SkillCatalog {
  return { skills: skillRows(o.skills), ...(present(o, "commands") && { commands: skillRows(o.commands) }) };
}
export function parseSkillCatalog(value: unknown): SkillCatalog | null {
  return guard(() => skillCatalog(rec(value)));
}

/** One folder's sub-folders on a computer. */
export interface CliDirListing {
  /** the folder listed; "" for the roots */
  path: string;
  /** one level up; absent at a drive, `/` and the roots */
  parent?: string;
  exists: boolean;
  /** the folder is a Git repository */
  git?: boolean;
  entries: Array<{ name: string; path: string; git?: boolean }>;
  /** more sub-folders than the computer sends */
  more?: boolean;
}

export const CLI_DIR_LIMIT = 500;

export function parseCliDirListing(value: unknown): CliDirListing | null {
  return guard(() => dirListing(rec(value)));
}

function namedWorktree(value: unknown): CliNamedWorktree {
  const o = rec(value);
  const repoRoot = o.repoRoot;
  const path = o.path;
  if (!isAbsoluteCwd(repoRoot) || !isAbsoluteCwd(path)) fail();
  const name = str(o.name, CLI_WORKTREE_NAME_MAX, 1).trim();
  if (!name) fail();
  return pick({
    id: str(o.id, 128, 1),
    deviceId: deviceIdOf(o.deviceId),
    repoRoot,
    path,
    name,
    branch: optStr(o, "branch", CLI_LIMITS.gitBranch, 1),
    stale: o.stale === true ? true : undefined,
    lastUsedAt: optInt(o, "lastUsedAt", 0, COUNTER_MAX),
    createdAt: int(o.createdAt, 0, COUNTER_MAX),
    updatedAt: int(o.updatedAt, 0, COUNTER_MAX),
  });
}

export function parseCliNamedWorktree(value: unknown): CliNamedWorktree | null {
  return guard(() => namedWorktree(value));
}

export function parseCliNamedWorktrees(value: unknown): CliNamedWorktree[] | null {
  return guard(() => arr(value, CLI_NAMED_WORKTREES_LIMIT).map(namedWorktree));
}

export function parseCliGitBranches(value: unknown): CliGitBranches | null {
  return guard(() => gitBranches(rec(value)));
}

function gitBranches(o: Rec): CliGitBranches {
  const git = bool(o.git);
  const branches: string[] = [];
  const seen = new Set<string>();
  for (const entry of arr(o.branches, CLI_BRANCH_LIMIT)) {
    if (typeof entry !== "string" || !isCliBranchName(entry) || seen.has(entry)) continue;
    seen.add(entry);
    branches.push(entry);
  }
  const current = present(o, "current") && isCliBranchName(o.current) ? o.current : undefined;
  const worktrees = Array.isArray(o.worktrees) ? arr(o.worktrees, CLI_WORKTREE_LIMIT).flatMap((entry) => {
    const tree = rec(entry);
    return isAbsoluteCwd(tree.path) ? [pick({ path: tree.path, branch: optStr(tree, "branch", CLI_LIMITS.gitBranch, 1) })] : [];
  }) : undefined;
  const worktreesTruncated = o.worktreesTruncated === true ? true : undefined;
  const repoRoot = present(o, "repoRoot") && isAbsoluteCwd(o.repoRoot) ? o.repoRoot : undefined;
  const namedWorktrees = Array.isArray(o.namedWorktrees)
    ? arr(o.namedWorktrees, CLI_NAMED_WORKTREES_LIMIT).flatMap((entry) => {
        const parsed = parseCliNamedWorktree(entry);
        return parsed ? [parsed] : [];
      })
    : undefined;
  return pick({
    git,
    current,
    dirty: o.dirty === true ? true : undefined,
    branches,
    worktrees,
    worktreesTruncated,
    repoRoot,
    namedWorktrees,
  });
}

function dirListing(o: Rec): CliDirListing {
  const path = str(o.path, CLI_LIMITS.cwd);
  const entries: CliDirListing["entries"] = [];
  for (const entry of arr(o.entries, CLI_DIR_LIMIT)) {
    const row = rec(entry);
    const childPath = str(row.path, CLI_LIMITS.cwd, 1);
    if (!isAbsoluteCwd(childPath)) continue;
    entries.push(pick({ name: str(row.name, 255, 1), path: childPath, git: row.git === true ? true : undefined }));
  }
  return pick({
    path,
    parent: optStr(o, "parent", CLI_LIMITS.cwd, 1),
    exists: bool(o.exists),
    git: o.git === true ? true : undefined,
    entries,
    more: o.more === true ? true : undefined,
  });
}

/** A catalog from the computer (or Core). A row that is no valid model name is left out rather than failing the list. */
export function parseCliModelCatalog(value: unknown): CliModelCatalog | null {
  return guard(() => modelCatalog(rec(value)));
}

function modelCatalog(o: Rec): CliModelCatalog {
  const models: CliModelOption[] = [];
  const seen = new Set<string>();
  for (const entry of arr(o.models, CLI_MODEL_LIMITS.models)) {
    const row = rec(entry);
    if (!isCliModel(row.id) || seen.has(row.id)) continue;
    seen.add(row.id);
    const label = typeof row.label === "string" && row.label.trim() ? row.label.trim().slice(0, CLI_MODEL_LIMITS.label) : row.id;
    const description = typeof row.description === "string" && row.description.trim() ? row.description.trim().slice(0, CLI_MODEL_LIMITS.description) : undefined;
    const efforts = Array.isArray(row.efforts) ? [...new Set(row.efforts.filter((level): level is string => typeof level === "string" && level.length <= 32))].slice(0, 16) : undefined;
    const provider = typeof row.provider === "string" && row.provider.trim() ? row.provider.trim().slice(0, CLI_MODEL_LIMITS.provider) : undefined;
    const providerLabel = typeof row.providerLabel === "string" && row.providerLabel.trim() ? row.providerLabel.trim().slice(0, CLI_MODEL_LIMITS.providerLabel) : undefined;
    const providerBadge = typeof row.providerBadge === "string" && row.providerBadge.trim() ? row.providerBadge.trim().slice(0, CLI_MODEL_LIMITS.providerBadge) : undefined;
    const providerKind: CliModelProviderKind | undefined = row.providerKind === "plan" || row.providerKind === "api" ? row.providerKind : undefined;
    models.push(pick({ id: row.id, label, description, efforts, provider, providerLabel, providerBadge, providerKind }));
  }
  return pick({
    models,
    current: isCliModel(o.current) ? o.current : undefined,
    currentEffort: typeof o.currentEffort === "string" && o.currentEffort.length <= 32 && o.currentEffort ? o.currentEffort : undefined,
  });
}

export function parseCliOpArgs<K extends CliOp>(op: K, value: unknown): CliOpArgs[K] | null {
  if (!isCliOp(op)) return null;
  return guard(() => (ARGS_PARSERS[op] as (o: Rec) => CliOpArgs[K])(rec(value)));
}

/** Validates the `result` of a successful cli.reply for the op it answers. */
export function parseCliOpResult<K extends CliOp>(op: K, value: unknown): CliOpResult[K] | null {
  if (!isCliOp(op)) return null;
  return guard(() => (RESULT_PARSERS[op] as (o: Rec) => CliOpResult[K])(rec(value)));
}

// A cli.reply result is typed per op by parseCliOpResult once Core knows which
// op the opId belongs to; here it only has to be bounded plain JSON.
const RESULT_MAX_DEPTH = 10;

function plainJson(value: unknown, depth: number): unknown {
  if (value === null || typeof value === "string" || typeof value === "boolean") return value;
  if (typeof value === "number") {
    if (!Number.isFinite(value)) fail();
    return value;
  }
  if (depth >= RESULT_MAX_DEPTH) fail();
  if (Array.isArray(value)) {
    if (value.length > 1000) fail();
    return value.map((entry) => plainJson(entry, depth + 1));
  }
  const o = rec(value);
  const keys = Object.keys(o);
  if (keys.length > 100) fail();
  const out: Rec = {};
  for (const k of keys) {
    if (k === "__proto__") fail();
    out[k] = plainJson(o[k], depth + 1);
  }
  return out;
}

// ---------------------------------------------------------------------------
// Parsers: messages

function turnDigest(value: unknown): TurnDigest {
  if (new TextEncoder().encode(JSON.stringify(value)).length > TURN_BYTES) fail();
  const o = rec(value), plan = rec(o.plan);
  const time = (v: unknown) => int(v, 0, Number.MAX_SAFE_INTEGER);
  const outcome = oneOf(o.outcome, ["open", "end", "error", "interrupted"] as const);
  const startedAt = time(o.startedAt), endedAt = o.endedAt === null ? null : time(o.endedAt);
  if ((outcome === "open") !== (endedAt === null) || (endedAt !== null && endedAt < startedAt)) fail();
  const replyLead = guard(() => optStr(o, "replyLead", CLI_LIMITS.lastSummary, 1)) ?? undefined;
  return {
    turnId: str(o.turnId, 256, 1), startedAt, endedAt, outcome,
    prompt: str(o.prompt, 400), reply: str(o.reply, 800),
    ...(replyLead !== undefined ? { replyLead } : {}),
    plan: { done: arr(plan.done, 128).map(v => str(v, 512)), doing: plan.doing === null ? null : str(plan.doing, 512),
      completed: int(plan.completed, 0, COUNTER_MAX), total: int(plan.total, 0, COUNTER_MAX) },
    events: arr(o.events, 64).map(v => {
      const e = rec(v);
      return { ts: time(e.ts), kind: oneOf(e.kind, ["commit", "push"] as const), label: str(e.label, 256) };
    }),
    tools: arr(o.tools, 5).map(v => {
      const [name, count] = arr(v, 2);
      return [str(name, 128, 1), int(count, 1, COUNTER_MAX)];
    }),
  };
}

export function parseDeviceCliMessage(value: unknown): DeviceCliMessage | null {
  return guard((): DeviceCliMessage => {
    const o = rec(value);
    switch (o.type) {
      case "cli.turns":
        return { type: "cli.turns", ref: ref(o.ref), deviceNow: int(o.deviceNow, 1, Number.MAX_SAFE_INTEGER),
          turns: arr(o.turns, 32).flatMap(value => { const digest = guard(() => turnDigest(value)); return digest ? [digest] : []; }) };
      case "cli.sessions":
        return {
          type: "cli.sessions",
          full: bool(o.full),
          upserts: arr(o.upserts, MAX_SESSIONS).map(sessionWire),
          removes: arr(o.removes, MAX_SESSIONS).map(ref),
          seq: int(o.seq, 0, COUNTER_MAX),
        };
      case "cli.items":
        return pick({
          type: "cli.items" as const,
          ref: ref(o.ref),
          items: items(o.items),
          view: present(o, "view") ? oneOf(o.view, ["conversation"] as const) : undefined,
          epoch: optInt(o, "epoch", 1, COUNTER_MAX),
          removeIds: present(o, "removeIds") ? arr(o.removeIds, MAX_ITEMS_PER_MESSAGE).map((entry) => str(entry, CLI_LIMITS.itemId, 1)) : undefined,
          reset: optBool(o, "reset"),
          more: optBool(o, "more"),
          continues: optBool(o, "continues"),
        });
      case "cli.turn":
        return pick({
          type: "cli.turn" as const,
          ref: ref(o.ref),
          turn: int(o.turn, 0, COUNTER_MAX),
          endedAt: int(o.endedAt, 0, COUNTER_MAX),
          reason: oneOf(o.reason, CLI_TURN_REASONS),
          error: optStr(o, "error", CLI_LIMITS.turnError),
          teamBindingId: optTeamBindingId(o),
        });
      case "cli.suggestion":
        return pick({
          type: "cli.suggestion" as const,
          ref: ref(o.ref),
          text: normalizeCliSuggestion(str(o.text, 4096)),
          turnId: optStr(o, "turnId", CLI_LIMITS.itemId, 1),
        });
      case "cli.request": {
        const fields = requestFields(o);
        return pick({ type: "cli.request" as const, ref: ref(o.ref), teamBindingId: optTeamBindingId(o), ...fields });
      }
      case "cli.request.resolved":
        return {
          type: "cli.request.resolved",
          id: str(o.id, CLI_LIMITS.requestId, 1),
          by: oneOf(o.by, CLI_REQUEST_RESOLVED_BY),
        };
      case "cli.reply": {
        const ok = bool(o.ok);
        const result = present(o, "result") ? (plainJson(rec(o.result), 0) as Record<string, unknown>) : undefined;
        const error = present(o, "error") ? cliError(o.error) : undefined;
        if (!ok && !error) fail();
        return pick({
          type: "cli.reply" as const,
          opId: str(o.opId, CLI_LIMITS.opId, 1),
          ok,
          result,
          error,
        });
      }
      case "cli.term.opened":
        return {
          type: "cli.term.opened",
          sid: sid(o.sid),
          cols: cols(o.cols),
          rows: rows(o.rows),
          observe: bool(o.observe),
        };
      case "cli.term.size":
        return { type: "cli.term.size", sid: sid(o.sid), cols: cols(o.cols), rows: rows(o.rows) };
      case "cli.term.closed":
        return pick({
          type: "cli.term.closed" as const,
          sid: sid(o.sid),
          reason: str(o.reason, CLI_LIMITS.reason),
          exitCode: optInt(o, "exitCode", -0x8000_0000, 0xffff_ffff),
        });
      case "cli.term.error":
        return { type: "cli.term.error", sid: sid(o.sid), code: oneOf(o.code, CLI_ERROR_CODES) };
      case "cli.team.call": {
        const callId = str(o.callId, CLI_LIMITS.opId, 1);
        const requestId = optRequestId(o);
        const args = plainJson(rec(o.args), 0) as Record<string, unknown>;
        if (o.command === "message") {
          if (!isAgentMessageRequestId(o.requestId) || nexMessageArgsError(args)) fail();
          if (Object.keys(o).some((key) => !["type", "callId", "requestId", "ref", "command", "args"].includes(key))) fail();
        }
        if (o.ref === null) {
          if (o.command !== "open" || present(o, "native")) fail();
          return pick({ type: "cli.team.call" as const, callId, requestId, ref: null, command: "open" as const, args });
        }
        const native = present(o, "native") ? (bool(o.native) ? (true as const) : undefined) : undefined;
        return pick({
          type: "cli.team.call" as const,
          callId,
          requestId,
          ref: ref(o.ref),
          command: str(o.command, 64, 1),
          args,
          native,
        });
      }
      case "cli.secret.call":
        return pick({
          type: "cli.secret.call" as const,
          callId: str(o.callId, CLI_LIMITS.opId, 1),
          requestId: optRequestId(o),
          ref: ref(o.ref),
          command: str(o.command, 64, 1),
          args: plainJson(rec(o.args), 0) as Record<string, unknown>,
        });
      case "cli.todo.call":
        return pick({
          type: "cli.todo.call" as const,
          callId: str(o.callId, CLI_LIMITS.opId, 1),
          requestId: optRequestId(o),
          ref: ref(o.ref),
          command: str(o.command, 64, 1),
          args: plainJson(rec(o.args), 0) as Record<string, unknown>,
        });
      case "cli.memory.call":
        return pick({
          type: "cli.memory.call" as const,
          callId: str(o.callId, CLI_LIMITS.opId, 1),
          requestId: optRequestId(o),
          ref: ref(o.ref),
          command: str(o.command, 64, 1),
          args: plainJson(rec(o.args), 0) as Record<string, unknown>,
        });
      case "cli.kb.call":
        return pick({
          type: "cli.kb.call" as const,
          callId: str(o.callId, CLI_LIMITS.opId, 1),
          requestId: optRequestId(o),
          ref: ref(o.ref),
          command: str(o.command, 64, 1),
          args: plainJson(rec(o.args), 0) as Record<string, unknown>,
        });
      case "cli.accounts":
        return { type: "cli.accounts", accounts: parseCliAccountViews(o.accounts) ?? fail() };
      case "cli.auth":
        return { type: "cli.auth", flow: parseCliAuthFlowView(o.flow) ?? fail() };
      case "cli.reconcile.page.done": {
        const missingOps = present(o, "missingOps")
          ? arr(o.missingOps, 50).map((entry): CliReconcileUnknown => {
              const item = rec(entry);
              if (item.status !== "unknown") fail();
              return {
                opId: str(item.opId, CLI_LIMITS.opId, 1),
                status: "unknown",
                reason: oneOf(item.reason, CLI_RECONCILE_UNKNOWN_REASONS),
              };
            })
          : undefined;
        return pick({
          type: "cli.reconcile.page.done" as const,
          syncRoundId: str(o.syncRoundId, CLI_LIMITS.opId, 1),
          batchId: str(o.batchId, CLI_LIMITS.opId, 1),
          missingOps,
        });
      }
      case "cli.sync.done": {
        const missingOps = present(o, "missingOps")
          ? arr(o.missingOps, 50).map((entry): CliReconcileUnknown => {
              const item = rec(entry);
              if (item.status !== "unknown") fail();
              return {
                opId: str(item.opId, CLI_LIMITS.opId, 1),
                status: "unknown",
                reason: oneOf(item.reason, CLI_RECONCILE_UNKNOWN_REASONS),
              };
            })
          : undefined;
        return pick({
          type: "cli.sync.done" as const,
          syncRoundId: str(o.syncRoundId, CLI_LIMITS.opId, 1),
          missingOps,
        });
      }
      default:
        return fail();
    }
  });
}

export function parseCoreCliMessage(value: unknown): CoreCliMessage | null {
  return guard((): CoreCliMessage => {
    const o = rec(value);
    switch (o.type) {
      case "cli.op": {
        const op = oneOf(o.op, CLI_OPS);
        const args = (ARGS_PARSERS[op] as (a: Rec) => unknown)(rec(o.args));
        return {
          type: "cli.op",
          opId: str(o.opId, CLI_LIMITS.opId, 1),
          op,
          args,
          deadlineMs: int(o.deadlineMs, 1, Math.max(CLI_LIMITS.deadlineMs, CLI_OP_TIMEOUT_MS[op])),
        } as CoreCliMessage;
      }
      case "cli.term.open":
        return {
          type: "cli.term.open",
          sid: sid(o.sid),
          ref: ref(o.ref),
          cols: cols(o.cols),
          rows: rows(o.rows),
          observe: bool(o.observe),
        };
      case "cli.term.resize":
        return { type: "cli.term.resize", sid: sid(o.sid), cols: cols(o.cols), rows: rows(o.rows) };
      case "cli.term.credit":
        return { type: "cli.term.credit", sid: sid(o.sid), bytes: int(o.bytes, 1, CORE_STREAM_BUFFER_MAX) };
      case "cli.term.close":
        return { type: "cli.term.close", sid: sid(o.sid) };
      case "cli.resync":
        return pick({
          type: "cli.resync" as const,
          turnLedger: o.turnLedger === 1 ? 1 as const : undefined,
          reconcileOps: present(o, "reconcileOps")
            ? arr(o.reconcileOps, 50).map((entry) => str(entry, CLI_LIMITS.opId, 1))
            : undefined,
          syncRoundId: optStr(o, "syncRoundId", CLI_LIMITS.opId, 1),
          batchId: optStr(o, "batchId", CLI_LIMITS.opId, 1),
          hasMore: optBool(o, "hasMore"),
        });
      case "cli.team.result": {
        const ok = bool(o.ok);
        const text = optStr(o, "text", ITEM_TEXT_MAX);
        const data = present(o, "data") ? (plainJson(rec(o.data), 0) as Record<string, unknown>) : undefined;
        const error = optStr(o, "error", CLI_LIMITS.message);
        const status = o.status === "unknown" ? ("unknown" as const) : undefined;
        const requestId = optRequestId(o);
        if (!ok && !error) fail();
        return pick({
          type: "cli.team.result" as const,
          callId: str(o.callId, CLI_LIMITS.opId, 1),
          ok,
          status,
          uncertain: optBool(o, "uncertain"),
          requestId,
          text,
          data,
          error,
        });
      }
      case "cli.team.config": {
        const config = parseTeamDeviceConfig(o.config);
        if (!config) fail();
        return { type: "cli.team.config", config };
      }
      case "cli.secret.result": {
        const ok = bool(o.ok);
        const text = optStr(o, "text", ITEM_TEXT_MAX);
        const data = present(o, "data") ? (plainJson(rec(o.data), 0) as Record<string, unknown>) : undefined;
        const error = optStr(o, "error", CLI_LIMITS.message);
        if (!ok && !error) fail();
        return pick({
          type: "cli.secret.result" as const,
          callId: str(o.callId, CLI_LIMITS.opId, 1),
          ok,
          text,
          data,
          error,
        });
      }
      case "cli.todo.result": {
        const ok = bool(o.ok);
        const text = optStr(o, "text", ITEM_TEXT_MAX);
        const data = present(o, "data") ? (plainJson(rec(o.data), 0) as Record<string, unknown>) : undefined;
        const error = optStr(o, "error", CLI_LIMITS.message);
        if (!ok && !error) fail();
        return pick({
          type: "cli.todo.result" as const,
          callId: str(o.callId, CLI_LIMITS.opId, 1),
          ok,
          text,
          data,
          error,
        });
      }
      case "cli.memory.result": {
        const ok = bool(o.ok);
        const text = optStr(o, "text", ITEM_TEXT_MAX);
        const data = present(o, "data") ? (plainJson(rec(o.data), 0) as Record<string, unknown>) : undefined;
        const error = optStr(o, "error", CLI_LIMITS.message);
        if (!ok && !error) fail();
        return pick({
          type: "cli.memory.result" as const,
          callId: str(o.callId, CLI_LIMITS.opId, 1),
          ok,
          text,
          data,
          error,
        });
      }
      case "cli.kb.result": {
        const ok = bool(o.ok);
        const text = optStr(o, "text", ITEM_TEXT_MAX);
        const data = present(o, "data") ? (plainJson(rec(o.data), 0) as Record<string, unknown>) : undefined;
        const error = optStr(o, "error", CLI_LIMITS.message);
        if (!ok && !error) fail();
        return pick({
          type: "cli.kb.result" as const,
          callId: str(o.callId, CLI_LIMITS.opId, 1),
          ok,
          text,
          data,
          error,
        });
      }
      default:
        return fail();
    }
  });
}

export function parseClientMessage(value: unknown): ClientMessage | null {
  return guard((): ClientMessage => {
    const o = rec(value);
    switch (o.type) {
      case "sub.list":
        return { type: "sub.list" };
      case "sub.session":
        return pick({
          type: "sub.session" as const,
          key: key(o.key),
          known: present(o, "known") ? arr(o.known, 200).map(v => str(v, 512, 66)) : undefined,
          sync: o.sync === 2 ? 2 as const : undefined,
          view: present(o, "view") ? oneOf(o.view, ["conversation"] as const) : undefined,
        });
      case "unsub.session":
        return { type: "unsub.session", key: key(o.key) };
      case "term.open":
        return {
          type: "term.open",
          req: str(o.req, CLI_LIMITS.req, 1),
          key: key(o.key),
          cols: cols(o.cols),
          rows: rows(o.rows),
          observe: bool(o.observe),
        };
      case "term.resize":
        return { type: "term.resize", sid: sid(o.sid), cols: cols(o.cols), rows: rows(o.rows) };
      case "term.credit":
        return { type: "term.credit", sid: sid(o.sid), bytes: int(o.bytes, 1, CORE_STREAM_BUFFER_MAX) };
      case "term.close":
        return { type: "term.close", sid: sid(o.sid) };
      case "ping":
        return { type: "ping" };
      default:
        return fail();
    }
  });
}

export function parseServerMessage(value: unknown): ServerMessage | null {
  return guard((): ServerMessage => {
    const o = rec(value);
    switch (o.type) {
      case "list":
        return pick({
          type: "list" as const,
          devices: arr(o.devices, CLI_LIMITS.devices).map(deviceView),
          sessions: arr(o.sessions, CLI_LIMITS.listSessions).map(sessionView),
          continues: optBool(o, "continues"),
        });
      case "list.delta":
        return pick({
          type: "list.delta" as const,
          continues: optBool(o, "continues"),
          summarySettingsChanged: optBool(o, "summarySettingsChanged"),
          upserts: arr(o.upserts, CLI_LIMITS.listSessions).map(sessionView),
          removes: arr(o.removes, CLI_LIMITS.listSessions).map(key),
          devices: present(o, "devices") ? arr(o.devices, CLI_LIMITS.devices).map(deviceView) : undefined,
        });
      case "items":
        return pick({
          type: "items" as const,
          key: key(o.key),
          items: items(o.items),
          view: present(o, "view") ? oneOf(o.view, ["conversation"] as const) : undefined,
          epoch: optInt(o, "epoch", 1, COUNTER_MAX),
          removeIds: present(o, "removeIds") ? arr(o.removeIds, MAX_ITEMS_PER_MESSAGE).map((entry) => str(entry, CLI_LIMITS.itemId, 1)) : undefined,
          reset: optBool(o, "reset"),
          more: optBool(o, "more"),
          nextBefore: optStr(o, "nextBefore", CLI_LIMITS.itemId + 32, 1),
          continues: optBool(o, "continues"),
          snapshot: present(o, "snapshot") ? arr(o.snapshot, 200).map(v => str(v, 512, 66)) : undefined,
        });
      case "telemetry":
        return pick({
          type: "telemetry" as const,
          key: key(o.key),
          telemetry: present(o, "telemetry") ? guard(() => sessionTelemetry(rec(o.telemetry))) ?? undefined : undefined,
        });
      case "suggestion":
        return pick({
          type: "suggestion" as const,
          key: key(o.key),
          text: normalizeCliSuggestion(str(o.text, 4096)),
          id: optStr(o, "id", CLI_LIMITS.itemId, 1),
          turnId: optStr(o, "turnId", CLI_LIMITS.itemId, 1),
          source: present(o, "source") ? oneOf(o.source, CLI_SUGGESTION_SOURCES) : undefined,
        });
      case "term.opened":
        return {
          type: "term.opened",
          req: str(o.req, CLI_LIMITS.req, 1),
          sid: sid(o.sid),
          cols: cols(o.cols),
          rows: rows(o.rows),
          observe: bool(o.observe),
        };
      case "term.size":
        return { type: "term.size", sid: sid(o.sid), cols: cols(o.cols), rows: rows(o.rows) };
      case "term.closed":
        return { type: "term.closed", sid: sid(o.sid), reason: str(o.reason, CLI_LIMITS.reason) };
      case "error":
        return pick({
          type: "error" as const,
          code: oneOf(o.code, CLI_ERROR_CODES),
          req: optStr(o, "req", CLI_LIMITS.req, 1),
          message: optStr(o, "message", CLI_LIMITS.message),
        });
      case "summary":
        return pick({
          type: "summary" as const,
          waiting: int(o.waiting, 0, 1_000_000),
          running: int(o.running, 0, 1_000_000),
          paused: present(o, "paused") ? bool(o.paused) : undefined,
        });
      case "requests": {
        const sessionKey = key(o.key);
        const requests = arr(o.requests, CLI_LIMITS.requestsPerSession).map(requestView);
        // a requests message is one session's list
        if (requests.some((request) => request.key !== sessionKey)) fail();
        return { type: "requests", key: sessionKey, requests };
      }
      case "request.resolved":
        return {
          type: "request.resolved",
          key: key(o.key),
          id: str(o.id, CLI_LIMITS.requestId, 1),
          by: oneOf(o.by, CLI_REQUEST_RESOLVED_BY),
        };
      case "queue":
        return { type: "queue", queue: queueView(o.queue) };
      case "workbench":
        return { type: "workbench", sessions: arr(o.sessions, CLI_LIMITS.listSessions).map(workbenchSession) };
      case "cli.team": {
        if (present(o, "runs")) {
          return { type: "cli.team", runs: parseTeamRuns(o.runs) };
        }
        if (present(o, "run")) {
          const run = parseTeamRun(o.run);
          if (!run) fail();
          return { type: "cli.team", run };
        }
        fail();
      }
      case "attention":
        return {
          type: "attention",
          sessions: arr(o.sessions, CLI_LIMITS.listSessions).map(attentionView),
          needsYou: int(o.needsYou, 0, 1_000_000),
          unread: int(o.unread, 0, 1_000_000),
          ...(present(o, "mobileCompletions")
            ? { mobileCompletions: arr(o.mobileCompletions, CLI_LIMITS.listSessions).map(attentionView) }
            : {}),
        };
      case "cli.accounts":
        return { type: "cli.accounts", deviceId: deviceIdOf(o.deviceId), accounts: parseCliAccountViews(o.accounts) ?? fail() };
      case "cli.auth":
        return { type: "cli.auth", flow: parseCliAuthFlowView(o.flow) ?? fail() };
      case "pong":
        return { type: "pong" };
      default:
        return fail();
    }
  });
}

/** A user record that is only a CLI command's bookkeeping (`/model`, `/compact`…): the command
 * line, its arguments, its local output or the caveat Claude Code writes before them. */
const CLI_COMMAND_RECORD = /^\s*(?:<(command-name|command-message|command-args|local-command-stdout|local-command-stderr|local-command-caveat)>[\s\S]*?<\/\1>\s*)+$/;
export function isCliCommandRecord(text: string): boolean {
  return CLI_COMMAND_RECORD.test(text) || /^\/compact(?:[ \t][^\r\n]*)?$/i.test(text.trim());
}

/** Internal slash commands sent alongside a message (`/model`, `/effort`) that
 * update CLI settings without producing a visible user turn in the transcript. */
const HIDDEN_QUEUE_COMMAND = /^\/(?:model|effort)[ \t]+\S[^\r\n]*$/i;
export function isHiddenQueueCommand(text: string): boolean {
  return HIDDEN_QUEUE_COMMAND.test(text.trim());
}

export const CLI_COMPACT_TEXT = "上下文已压缩";
export function isCliCompactNotice(text: string): boolean {
  return text === CLI_COMPACT_TEXT || text.startsWith(`${CLI_COMPACT_TEXT} · `);
}

/** The line Claude Code records when the user stops a turn ("[Request interrupted by user]", or "… for tool use"
 * when it was stopped at a tool). It is not the user's words. */
const INTERRUPT_RECORD = /^\[Request interrupted by user(?: for tool use)?\]$/;
export function isInterruptRecord(text: string): boolean {
  return INTERRUPT_RECORD.test(text.trim());
}

/** Claude Code records text that reached it as a paste inside `<pasted_content id="…">` tags
 * (the closing tag repeats the id). The tags are not the user's words. */
const PASTED_CONTENT_TAG = /<\/?pasted_content(?:\s+id="[^"<>\n]*")?\s*>/g;
export function unwrapPastedContent(text: string): string {
  if (!text.includes("pasted_content")) return text;
  const unwrapped = text.replace(PASTED_CONTENT_TAG, "");
  return unwrapped === text ? text : unwrapped.trim();
}

/** UTF-16 offsets into the unmodified message, before parsing media or annotations. */
export interface CliPasteRange { start: number; length: number }

export function parseCliPasteRanges(text: unknown, value: unknown): CliPasteRange[] | undefined {
  if (typeof text !== "string" || !Array.isArray(value) || !value.length || value.length > 200) return;
  const ranges: CliPasteRange[] = [];
  let end = 0;
  const splitsPair = (at: number) => at > 0 && at < text.length &&
    text.charCodeAt(at - 1) >= 0xd800 && text.charCodeAt(at - 1) <= 0xdbff &&
    text.charCodeAt(at) >= 0xdc00 && text.charCodeAt(at) <= 0xdfff;
  for (const row of value) {
    if (!row || !Number.isSafeInteger(row.start) || !Number.isSafeInteger(row.length)) return;
    const { start, length } = row as CliPasteRange;
    if (start < end || length < 1 || start + length > text.length || splitsPair(start) || splitsPair(start + length)) return;
    ranges.push({ start, length });
    end = start + length;
  }
  return ranges;
}

export function splitCliPastes(text: string, ranges?: CliPasteRange[]): { text: string; pastes: string[] } {
  const valid = parseCliPasteRanges(text, ranges);
  if (!valid) return { text, pastes: [] };
  const pastes: string[] = [];
  const parts: string[] = [];
  let end = 0;
  for (const { start, length } of valid) {
    const part = text.slice(end, start).trim();
    if (part) parts.push(part);
    end = start + length;
    pastes.push(text.slice(start, end));
  }
  const rest = text.slice(end).trim();
  if (rest) parts.push(rest);
  return { text: parts.join("\n\n"), pastes };
}

export type CliUserInlineSegment =
  | { kind: "text"; text: string }
  | { kind: "quoteChip" };

export type CliUserMessagePart =
  | { kind: "quote"; text: string }
  | { kind: "text"; segments: CliUserInlineSegment[] };

const USER_REPLY_COMMENT_LINE = /^[ \t]*<!--\s*reply(?:\s+\d+)?\s*-->[ \t]*$/i;
const USER_REPLY_COMMENT_LINE_ANY = /(?:^|\r?\n)[ \t]*<!--\s*reply(?:\s+\d+)?\s*-->[ \t]*(?:\r?\n|$)/i;
const USER_BLOCKQUOTE_LINE = /^[ \t]*>[ \t]?(.*)$/;
const AGY_INLINE_QUOTE = /@\[Quote(?::\s*([^\]]+))?\]/gi;
const AGY_INLINE_QUOTE_ANY = /@\[Quote(?::|\])/i;

export function hasUserQuoteMarkup(text: string): boolean {
  return USER_REPLY_COMMENT_LINE_ANY.test(text) || AGY_INLINE_QUOTE_ANY.test(text);
}

function appendUserTextChunk(parts: CliUserMessagePart[], rawChunk: string): void {
  if (!rawChunk) return;
  if (!AGY_INLINE_QUOTE_ANY.test(rawChunk)) {
    if (rawChunk.trim()) parts.push({ kind: "text", segments: [{ kind: "text", text: rawChunk }] });
    return;
  }
  let segments: CliUserInlineSegment[] = [];
  const flushSegments = () => {
    while (segments.length) {
      const first = segments[0];
      if (first.kind === "text" && first.text === "") segments.shift();
      else break;
    }
    while (segments.length) {
      const last = segments[segments.length - 1];
      if (last.kind === "text" && last.text === "") segments.pop();
      else break;
    }
    if (segments.length) parts.push({ kind: "text", segments });
    segments = [];
  };
  let cursor = 0;
  let afterChip = false;
  for (const match of rawChunk.matchAll(AGY_INLINE_QUOTE)) {
    const index = match.index ?? 0;
    let before = rawChunk.slice(cursor, index);
    if (afterChip) before = before.replace(/^[ \t]+/, "");
    const excerpt = match[1]?.trim();
    if (excerpt) {
      before = before.replace(/[ \t]+$/, "").replace(/\n+$/, "");
      if (before) segments.push({ kind: "text", text: before });
      flushSegments();
      parts.push({ kind: "quote", text: excerpt });
      afterChip = true;
    } else {
      before = before.replace(/[ \t]+$/, "");
      if (before) segments.push({ kind: "text", text: before });
      segments.push({ kind: "quoteChip" });
      afterChip = true;
    }
    cursor = index + match[0].length;
  }
  let tail = rawChunk.slice(cursor);
  if (afterChip) tail = tail.replace(/^[ \t]+/, "");
  if (tail) segments.push({ kind: "text", text: tail });
  flushSegments();
}

/** Parses Claude Code `<!-- reply N -->` quote-replies and Antigravity `@[Quote]` markers
 * into structured quote blocks and text segments. Plain messages pass through untouched. */
export function parseUserMessageParts(text: string): CliUserMessagePart[] {
  if (!hasUserQuoteMarkup(text)) {
    return text ? [{ kind: "text", segments: [{ kind: "text", text }] }] : [];
  }
  const normalized = text.replace(/\r\n?/g, "\n");
  if (!USER_REPLY_COMMENT_LINE_ANY.test(normalized)) {
    const parts: CliUserMessagePart[] = [];
    appendUserTextChunk(parts, normalized);
    return parts;
  }
  const lines = normalized.split("\n");
  const parts: CliUserMessagePart[] = [];
  let textLines: string[] = [];
  const flushText = () => {
    while (textLines.length && textLines[0].trim() === "") textLines.shift();
    while (textLines.length && textLines[textLines.length - 1].trim() === "") textLines.pop();
    if (textLines.length) appendUserTextChunk(parts, textLines.join("\n"));
    textLines = [];
  };
  let i = 0;
  while (i < lines.length) {
    if (USER_REPLY_COMMENT_LINE.test(lines[i])) {
      flushText();
      i++;
      while (i < lines.length && lines[i].trim() === "") i++;
      const quoteLines: string[] = [];
      while (i < lines.length) {
        const quoted = USER_BLOCKQUOTE_LINE.exec(lines[i]);
        if (!quoted) break;
        quoteLines.push(quoted[1]);
        i++;
      }
      while (quoteLines.length && quoteLines[quoteLines.length - 1].trim() === "") quoteLines.pop();
      const quoteText = quoteLines.join("\n").trim();
      if (quoteText) parts.push({ kind: "quote", text: quoteText });
      while (i < lines.length && lines[i].trim() === "") i++;
      continue;
    }
    textLines.push(lines[i]);
    i++;
  }
  flushText();
  return parts;
}

export function isPlainUserMessageParts(parts: readonly CliUserMessagePart[]): boolean {
  return parts.length === 1 && parts[0].kind === "text" && parts[0].segments.length === 1 && parts[0].segments[0].kind === "text";
}

export const CLI_NOTE_CONTEXT = 32;
export interface CliNoteContext {
  prefix: string;
  suffix: string;
}

export function parseCliNoteContext(value: unknown): CliNoteContext | undefined {
  if (value === undefined) return;
  return guard(() => {
    const o = rec(value);
    return { prefix: str(o.prefix, CLI_NOTE_CONTEXT), suffix: str(o.suffix, CLI_NOTE_CONTEXT) };
  }) ?? undefined;
}

export interface CliSentAnnotation {
  quote: string;
  body: string;
}

const ANNOTATION_OPEN = "引用「";
const ANNOTATION_MID = "」\n注释：";
const ANNOTATION_ATTACHMENT_BREAK = /\n\n(?=(?:附件|文件|图片|视频)：)/;

function findNextAnnotationOpen(text: string, from: number): number {
  let searchFrom = from;
  while (searchFrom < text.length) {
    const idx = text.indexOf(ANNOTATION_OPEN, searchFrom);
    if (idx === -1) return -1;
    const atBoundary = idx === 0 || (idx >= 2 && text.slice(idx - 2, idx) === "\n\n");
    if (atBoundary) {
      const midAt = text.indexOf(ANNOTATION_MID, idx + ANNOTATION_OPEN.length);
      if (midAt !== -1) {
        const between = text.slice(idx + ANNOTATION_OPEN.length, midAt);
        if (!between.includes("\n\n" + ANNOTATION_OPEN)) return idx;
      }
    }
    searchFrom = idx + ANNOTATION_OPEN.length;
  }
  return -1;
}

/** Splits serialized inline annotations (`引用「...」\n注释：...`) out of a sent user message
 * while leaving side-chat quotes (`引用「...」\n\n...`) and plain text untouched. */
export function parseSentAnnotations(raw: string): { text: string; annotations: CliSentAnnotation[] } {
  const normalized = raw.replace(/\r\n?/g, "\n");
  if (!normalized.includes(ANNOTATION_OPEN) || !normalized.includes(ANNOTATION_MID)) {
    return { text: raw, annotations: [] };
  }
  const annotations: CliSentAnnotation[] = [];
  const textChunks: string[] = [];
  let cursor = 0;

  while (cursor < normalized.length) {
    const openAt = findNextAnnotationOpen(normalized, cursor);
    if (openAt === -1) {
      const rest = normalized.slice(cursor).trim();
      if (rest) textChunks.push(rest);
      break;
    }

    const before = normalized.slice(cursor, openAt).trim();
    if (before) textChunks.push(before);

    const quoteStart = openAt + ANNOTATION_OPEN.length;
    const midAt = normalized.indexOf(ANNOTATION_MID, quoteStart);
    const quote = normalized.slice(quoteStart, midAt);
    const bodyStart = midAt + ANNOTATION_MID.length;

    let bodyEnd = normalized.length;
    const nextOpen = findNextAnnotationOpen(normalized, bodyStart);
    if (nextOpen !== -1) bodyEnd = Math.min(bodyEnd, nextOpen - 2);
    const attachMatch = ANNOTATION_ATTACHMENT_BREAK.exec(normalized.slice(bodyStart));
    if (attachMatch) bodyEnd = Math.min(bodyEnd, bodyStart + attachMatch.index);

    const body = normalized.slice(bodyStart, bodyEnd).trim();
    if (body) {
      annotations.push({ quote, body });
    } else {
      const verbatim = normalized.slice(openAt, bodyEnd).trim();
      if (verbatim) textChunks.push(verbatim);
    }

    cursor = bodyEnd;
    while (cursor < normalized.length && normalized[cursor] === "\n") cursor++;
  }

  if (!annotations.length) return { text: raw, annotations: [] };
  return { text: textChunks.join("\n\n"), annotations };
}

export type CliRecalledMemoryKind = "decision" | "rule" | "lesson" | "fact" | "observation" | "kb";

export interface CliRecalledMemoryItem {
  kind: CliRecalledMemoryKind;
  kindLabel: string;
  kbSlug?: string;
  title: string;
  snippet: string;
}

export interface CliRecalledMemoryContext {
  mode: "recall" | "index";
  heading: string;
  project?: string;
  items: CliRecalledMemoryItem[];
  raw: string;
}

const LEADING_MEMORY_CONTEXT_CAPTURE = /^\s*<nexbot-memory-context\b[^>]*>([\s\S]*?)(?:<\/nexbot-memory-context>\s*|$)/;
const MEMORY_CONTEXT_HEADING = /^#{1,3}\s*NexBot\s+(自动召回记忆|项目记忆摘要)(?:[（(]([^）)]+)[）)])?\s*$/;
const MEMORY_CONTEXT_BULLET = /^-\s*\[([^\]]+)\]\s*(.+)$/;
const MEMORY_KIND_LABELS: Record<Exclude<CliRecalledMemoryKind, "kb">, string> = {
  decision: "决策",
  rule: "规范",
  lesson: "经验",
  fact: "事实",
  observation: "观察",
};

function comparableMemoryText(text: string): string {
  return text.replace(/\s+/g, " ").replace(/[。！!.?？]+$/, "").trim();
}

/** Extracts an automatically prepended `<nexbot-memory-context>` envelope from a user prompt so UI
 * bubbles, copy/edit actions, titles, and timelines show only the user's own words while the recalled
 * memories can be displayed in their dedicated disclosure row. */
export function parseLeadingMemoryContext(raw: string): { text: string; memory: CliRecalledMemoryContext | null } {
  if (!raw || !raw.includes("<nexbot-memory-context")) return { text: raw, memory: null };
  const base = unwrapPastedContent(raw);
  const normalized = base.includes("\r") ? base.replace(/\r\n?/g, "\n") : base;
  const match = LEADING_MEMORY_CONTEXT_CAPTURE.exec(normalized);
  if (!match) return { text: raw, memory: null };

  const rawBlock = match[0].trim();
  const inner = match[1].replace(/<\\\/nexbot-memory-context/gi, "</nexbot-memory-context").trim();
  const text = normalized.slice(match[0].length).replace(/^\n+/, "");
  if (!inner) return { text, memory: null };

  let mode: "recall" | "index" = "recall";
  let heading = "自动召回记忆";
  let project = "";
  const items: CliRecalledMemoryItem[] = [];

  for (const rawLine of inner.split("\n")) {
    const line = rawLine.trim();
    if (!line) continue;
    const headMatch = MEMORY_CONTEXT_HEADING.exec(line);
    if (headMatch) {
      heading = headMatch[1];
      mode = heading.includes("摘要") ? "index" : "recall";
      project = (headMatch[2] ?? "").trim();
      continue;
    }
    const bullet = MEMORY_CONTEXT_BULLET.exec(line);
    if (bullet) {
      const rawTag = bullet[1].trim();
      const body = bullet[2].trim();
      let kind: CliRecalledMemoryKind = "fact";
      let kindLabel = rawTag;
      let kbSlug: string | undefined;
      if (rawTag.startsWith("知识库:")) {
        kind = "kb";
        kindLabel = "知识库";
        kbSlug = rawTag.slice("知识库:".length).trim() || undefined;
      } else {
        const lower = rawTag.toLowerCase();
        if (lower in MEMORY_KIND_LABELS) {
          kind = lower as Exclude<CliRecalledMemoryKind, "kb">;
          kindLabel = MEMORY_KIND_LABELS[kind];
        }
      }
      let title = body;
      let snippet = "";
      const mid = Math.floor(body.length / 2);
      if (body.length >= 3 && body[mid] === "：" && body.slice(0, mid).trim() === body.slice(mid + 1).trim()) {
        title = body.slice(0, mid).trim();
      } else {
        const sep = body.indexOf("：");
        if (sep > 0) {
          title = body.slice(0, sep).trim();
          snippet = body.slice(sep + 1).trim();
        }
      }
      if (snippet && comparableMemoryText(snippet) === comparableMemoryText(title)) {
        snippet = "";
      }
      items.push({ kind, kindLabel, ...(kbSlug ? { kbSlug } : {}), title, snippet });
    } else if (!/^#{1,3}\s*/.test(line)) {
      items.push({ kind: "fact", kindLabel: "记忆", title: line, snippet: "" });
    }
  }

  if (!items.length) return { text, memory: null };
  return {
    text,
    memory: {
      mode,
      heading,
      ...(project ? { project } : {}),
      items,
      raw: rawBlock,
    },
  };
}

/** Removes any leading `<nexbot-memory-context>` block from a user message. */
export function stripLeadingMemoryContext(raw: string): string {
  return parseLeadingMemoryContext(raw).text;
}

/** Clean preview of a user message for session titles and timelines:
 * unwraps `<pasted_content>`, strips `<nexbot-memory-context>`, and prefers the user's own reply over reply/quote markup. */
export function summarizeUserMessage(text: string): string {
  const unwrapped = stripLeadingMemoryContext(unwrapPastedContent(text));
  const parsedAnn = parseSentAnnotations(unwrapped);
  const source = parsedAnn.annotations.length ? parsedAnn.text : unwrapped;
  if (!source) return parsedAnn.annotations.length ? `${parsedAnn.annotations.length} 条注释` : "";
  if (!hasUserQuoteMarkup(source)) {
    return parsedAnn.annotations.length ? `${source} · ${parsedAnn.annotations.length} 条注释` : source;
  }
  const parts = parseUserMessageParts(source);
  const textChunks: string[] = [];
  let firstQuote = "";
  let sawChip = false;
  for (const part of parts) {
    if (part.kind === "quote") {
      if (!firstQuote && part.text.trim()) firstQuote = part.text.replace(/\s+/g, " ").trim();
      continue;
    }
    const pieceParts: string[] = [];
    for (const seg of part.segments) {
      if (seg.kind === "quoteChip") {
        sawChip = true;
      } else {
        const cleaned = seg.text.replace(/\s+/g, " ").trim();
        if (cleaned) pieceParts.push(cleaned);
      }
    }
    if (pieceParts.length) textChunks.push(pieceParts.join(" "));
  }
  const summary = textChunks.length ? textChunks.join(" ") : firstQuote || (sawChip ? "引用消息" : "");
  if (!summary && parsedAnn.annotations.length) return `${parsedAnn.annotations.length} 条注释`;
  return parsedAnn.annotations.length ? `${summary} · ${parsedAnn.annotations.length} 条注释` : summary;
}

/** Why a model call failed, in a few words, for an error the CLI recorded ("API Error: …").
 * Null for any other notice. The provider's raw wording is never shown. */
export function modelFailureReason(text: string): string | null {
  const raw = text.trim();
  if (!raw) return null;
  const apiPrefixed = /^(api error|api_error)\b|request rejected|overloaded_error|rate_limit_error|authentication_error|invalid_request_error|\bHTTP (4|5)\d\d\b/i.test(raw);
  const bareTransportOrServer = !raw.startsWith("{") && /\b(?:connection (?:error|reset|closed|lost|refused|timed out)|fetch failed|premature close|stream disconnected|socket hang up|terminated|internal server error|bad gateway|service unavailable|gateway timeout|too many requests|rate[\s_-]?limit(?:ed| exceeded)?|request timed out|timed out|overloaded|ECONNRESET|ECONNREFUSED|ECONNABORTED|ETIMEDOUT|ENOTFOUND|EAI_AGAIN|EPIPE)\b/i.test(raw);
  if (!apiPrefixed && !bareTransportOrServer) return null;
  const status = Number(/\((\d{3})\)|HTTP (\d{3})|\b(\d{3})\b/.exec(raw)?.slice(1).find(Boolean) ?? 0);
  if (/credit|quota|usage limit|billing|balance|insufficient|余额|额度/i.test(raw)) return "模型服务的额度已用完";
  if (status === 429 || /rate.?limit|too many requests/i.test(raw)) return "模型服务请求太频繁，被限流了";
  // Anthropic's answer to an address it does not serve, before it looks at any key.
  if (status === 403 && /request not allowed/i.test(raw)) return "模型服务拒绝了当前网络，请检查代理";
  if (status === 401 || status === 403 || /authentication|api key|unauthori[sz]ed|forbidden|permission/i.test(raw)) return "模型服务的密钥无效或没有权限";
  if (/context|too long|maximum.*tokens|prompt is too long/i.test(raw)) return "对话内容超出了模型的上下文长度";
  if (status === 404 || /model.*not.*(found|exist|available)/i.test(raw)) return "找不到这个模型，请换一个模型";
  if (status === 408 || status === 504 || /gateway timeout|request timed out|timed out|ETIMEDOUT/i.test(raw)) return "模型服务响应超时";
  if (status === 529 || status >= 500 || /overloaded|unavailable|internal server|bad gateway/i.test(raw)) return "模型服务暂时不可用";
  if (/timeout|ECONN|ENOTFOUND|EAI_AGAIN|EPIPE|network|fetch failed|socket|connection (?:error|reset|closed|lost|refused)|premature close|stream disconnected|\bterminated\b/i.test(raw)) return "连接不上模型服务";
  return "模型服务返回了错误";
}

export interface CliSessionSortUpdate {
  key: CliSessionKey;
  sortOrder: number | null;
}

export interface SortableCliSession {
  key: CliSessionKey;
  createdAt?: number;
  lastActivityAt: number;
  sortOrder?: number;
}

/** Effective sort score (higher = earlier): user-defined sortOrder first, else real createdAt, else lastActivityAt. */
export function sessionSortScore(session: Pick<SortableCliSession, "createdAt" | "lastActivityAt" | "sortOrder">): number {
  return session.sortOrder ?? session.createdAt ?? session.lastActivityAt;
}

/** User-defined sortOrder descending (when set), falling back to createdAt descending, then lastActivityAt descending, then key. */
export function compareSessionsByOrder(a: SortableCliSession, b: SortableCliSession): number {
  const scoreDiff = sessionSortScore(b) - sessionSortScore(a);
  if (scoreDiff !== 0) return scoreDiff;
  const createdA = a.createdAt ?? a.lastActivityAt;
  const createdB = b.createdAt ?? b.lastActivityAt;
  return createdB - createdA || b.lastActivityAt - a.lastActivityAt || a.key.localeCompare(b.key);
}

/** Computes the minimal `sortOrder` updates to place `movingKey` before or after `targetKey` among `siblings`. */
export function computeSessionSortUpdates(
  siblings: readonly SortableCliSession[],
  movingKey: CliSessionKey,
  targetKey: CliSessionKey,
  after: boolean,
): CliSessionSortUpdate[] {
  if (movingKey === targetKey) return [];
  const ordered = [...siblings].sort(compareSessionsByOrder);
  const from = ordered.findIndex((s) => s.key === movingKey);
  if (from < 0) return [];
  const [moving] = ordered.splice(from, 1);
  const targetIdx = ordered.findIndex((s) => s.key === targetKey);
  if (targetIdx < 0) return [];
  const insertAt = targetIdx + (after ? 1 : 0);
  if (insertAt === from) return [];
  ordered.splice(insertAt, 0, moving);

  const above = insertAt > 0 ? sessionSortScore(ordered[insertAt - 1]) : undefined;
  const below = insertAt + 1 < ordered.length ? sessionSortScore(ordered[insertAt + 1]) : undefined;

  if (above === undefined && below !== undefined) {
    return [{ key: movingKey, sortOrder: below + 1 }];
  }
  if (below === undefined && above !== undefined) {
    return [{ key: movingKey, sortOrder: above - 1 }];
  }
  if (above !== undefined && below !== undefined) {
    const mid = (above + below) / 2;
    if (mid < above && mid > below) {
      return [{ key: movingKey, sortOrder: mid }];
    }
    let start = insertAt - 1;
    const end = insertAt + 1;
    const anchor = sessionSortScore(ordered[end]);
    while (start > 0 && sessionSortScore(ordered[start - 1]) <= anchor + (end - start + 1)) {
      start -= 1;
    }
    const updates: CliSessionSortUpdate[] = [];
    for (let i = start; i <= end - 1; i += 1) {
      const nextScore = anchor + (end - i);
      if (ordered[i].sortOrder !== nextScore) {
        updates.push({ key: ordered[i].key, sortOrder: nextScore });
      }
    }
    return updates;
  }
  return [];
}
