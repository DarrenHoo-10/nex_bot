// Shared contract for NexAgent multi-agent collaboration ("协作", code name `team`).
// Pure TypeScript with no Node or DOM APIs so Core, device executor, and Web UI share
// the same types, strict wire parsers, and pure-`nex` command validator.
import { modelFailureReason, type CliContextUsage, type CliGitCounts, type CliEngine, type CliPermissionMode, type CliRequestView, type CliSessionKey, type CliSessionRef } from "./cli-agents.ts";
import { formatCompactTokens } from "./token-count.ts";
import { parseNexFindingsArg } from "./cli-findings-arg.mjs";
import { nexMessageArgsError, parseNexMessageArgs } from "./cli-message-args.mjs";
import { parseNexSecretArgs } from "./cli-secret-args.mjs";
import { parseNexTodoArgs } from "./cli-todo-args.mjs";
import { parseNexMemoryArgs } from "./cli-memory-args.mjs";
import { parseNexKbArgs } from "./cli-kb-args.mjs";
import { parseNexBoardArgs } from "./cli-board-args.mjs";
import { nexPoolArgsError, parseNexPoolArgs } from "./cli-pool-args.mjs";

export type CliTeamRunStatus = "active" | "paused" | "finished" | "cancelled";
export type CliTeamWorkerStatus = "starting" | "running" | "waiting" | "reported" | "stopped" | "failed";
export type CliTeamDispatchMode = "prompt" | "auto" | "off";
export type CliTeamStopKind = "quota" | "auth" | "network" | "crashed" | "no_report";

export interface CliTeamStopReason {
  kind: CliTeamStopKind;
  /** Redacted, user-facing Chinese text, at most 120 UTF-16 code units. */
  text: string;
  resetsAt?: number;
}

const TEAM_STOP_TEXT: Record<CliTeamStopKind, string> = {
  quota: "额度用完", auth: "登录失效", network: "网络连接中断", crashed: "会话异常退出", no_report: "停下后没有汇报",
};

const REPORTING_TIME_ZONE = "Asia/Shanghai";
const MAX_RESET_WINDOW_MS = 7 * 24 * 3600 * 1000;

function zoneOffsetMs(ts: number, timeZone: string): number {
  const parts = new Intl.DateTimeFormat("en-US", {
    timeZone, hourCycle: "h23", year: "numeric", month: "numeric", day: "numeric", hour: "numeric", minute: "numeric", second: "numeric",
  }).formatToParts(new Date(ts));
  const get = (type: string) => Number(parts.find((part) => part.type === type)?.value);
  return Date.UTC(get("year"), get("month") - 1, get("day"), get("hour"), get("minute"), get("second")) - Math.floor(ts / 1000) * 1000;
}

function zonedEpochMs(year: number, month: number, day: number, hour: number, minute: number, timeZone: string): number | undefined {
  try {
    const guess = Date.UTC(year, month - 1, day, hour, minute);
    const first = guess - zoneOffsetMs(guess, timeZone);
    const resolved = guess - zoneOffsetMs(first, timeZone);
    return Number.isFinite(resolved) ? resolved : undefined;
  } catch {
    return undefined;
  }
}

function reportingClock(at: number): string {
  const parts = new Intl.DateTimeFormat("en-US", {
    timeZone: REPORTING_TIME_ZONE, hourCycle: "h23", hour: "2-digit", minute: "2-digit",
  }).formatToParts(new Date(at));
  const hour = parts.find((p) => p.type === "hour")?.value ?? "00";
  const minute = parts.find((p) => p.type === "minute")?.value ?? "00";
  return `${hour}:${minute}`;
}

function teamResetTime(raw: string, now: number): number | undefined {
  let candidate: number | undefined;
  const stamp = /\|\s*(\d{13}|\d{10})(?!\d)/.exec(raw);
  if (stamp) {
    const value = Number(stamp[1]);
    candidate = stamp[1]!.length === 10 ? value * 1000 : value;
  }
  if (candidate === undefined) {
    const iso = /(\d{4})-(\d{2})-(\d{2})[T ](\d{2}):(\d{2})(?::(\d{2}))?(?:\.(\d+))?(Z|[+-]\d{2}:?\d{2})?/.exec(raw);
    if (iso) {
      if (iso[8]) {
        const parsed = Date.parse(iso[0].replace(" ", "T"));
        if (Number.isFinite(parsed)) candidate = parsed;
      } else {
        const base = zonedEpochMs(Number(iso[1]), Number(iso[2]), Number(iso[3]), Number(iso[4]), Number(iso[5]), REPORTING_TIME_ZONE);
        if (base !== undefined) {
          const sec = Number(iso[6] ?? 0) * 1000;
          const ms = iso[7] ? Number(iso[7].slice(0, 3).padEnd(3, "0")) : 0;
          candidate = base + sec + ms;
        }
      }
    }
  }
  if (candidate === undefined) {
    const compactRel = /\b(?:[rR][eE][sS][eE][tT][sS]?|[rR][eE][sS][eE][tT][tT][iI][nN][gG])\s+(?:[iI][nN]|[aA][fF][tT][eE][rR])\s+(?:(\d+)\s*h)?\s*(?:(\d+)\s*m)?\s*(?:(\d+)\s*s)?(?:[^a-zA-Z]|$)/.exec(raw);
    if (compactRel && (compactRel[1] || compactRel[2] || compactRel[3])) {
      const secs = Number(compactRel[1] ?? 0) * 3600 + Number(compactRel[2] ?? 0) * 60 + Number(compactRel[3] ?? 0);
      if (secs > 0) candidate = now + secs * 1000;
    }
  }
  if (candidate === undefined) {
    const rel = /\b(?:[iI][nN]|[aA][fF][tT][eE][rR])\b\s*(?:(\d+)\s*(?:[hH](?:[oO][uU][rR]|[rR])[sS]?|h)\b)?\s*(?:[aA][nN][dD]\s*)?(?:(\d+)\s*(?:[mM][iI][nN](?:[uU][tT][eE])?[sS]?|m)\b)?/.exec(raw)
      ?? /(?:(\d+)\s*小时)?\s*(?:(\d+)\s*分钟?)?\s*后/.exec(raw);
    if (rel && (rel[1] || rel[2])) {
      const mins = Number(rel[1] ?? 0) * 60 + Number(rel[2] ?? 0);
      if (mins > 0) candidate = now + mins * 60_000;
    }
  }
  if (candidate === undefined) {
    const clock = /(?:reset|resets|resetting|重置|恢复)[^\d]{0,20}?(\d{1,2})(?::(\d{2}))?\s*(am|pm)?(?:\s*\(([A-Za-z_+-]+(?:\/[A-Za-z_+-]+)*)\))?/i.exec(raw);
    if (clock && (clock[2] !== undefined || clock[3] !== undefined)) {
      let hour = Number(clock[1]);
      const minute = Number(clock[2] ?? 0);
      const meridiem = clock[3]?.toLowerCase();
      if (meridiem) {
        if (hour < 1 || hour > 12) return undefined;
        hour = (hour % 12) + (meridiem === "pm" ? 12 : 0);
      }
      if (hour <= 23 && minute <= 59) {
        const zone = clock[4] || REPORTING_TIME_ZONE;
        try {
          const parts = new Intl.DateTimeFormat("en-US", {
            timeZone: zone, hourCycle: "h23", year: "numeric", month: "numeric", day: "numeric",
          }).formatToParts(new Date(now));
          const get = (type: string) => Number(parts.find((part) => part.type === type)?.value);
          const year = get("year");
          const month = get("month");
          const day = get("day");
          const first = zonedEpochMs(year, month, day, hour, minute, zone);
          if (first !== undefined) {
            if (first > now) {
              candidate = first;
            } else {
              const tomorrow = new Date(Date.UTC(year, month - 1, day + 1));
              candidate = zonedEpochMs(tomorrow.getUTCFullYear(), tomorrow.getUTCMonth() + 1, tomorrow.getUTCDate(), hour, minute, zone);
            }
          }
        } catch {
          candidate = undefined;
        }
      }
    }
  }
  if (candidate === undefined || !Number.isFinite(candidate)) return undefined;
  const delta = candidate - now;
  return delta > 0 && delta <= MAX_RESET_WINDOW_MS ? candidate : undefined;
}

function stopHttpStatus(raw: string): number {
  const m = /\((\d{3})\)|HTTP\s+(\d{3})|\bstatus[:\s]+(\d{3})\b/i.exec(raw);
  return Number(m?.slice(1).find(Boolean) ?? 0);
}

/** Redacts provider text and returns the shared team stop classification. */
export function cliTeamStopReason(raw: unknown, now = Date.now(), crashed = false, noReport = false): CliTeamStopReason | undefined {
  if (noReport) return { kind: "no_report", text: TEAM_STOP_TEXT.no_report };
  const text = typeof raw === "string" ? raw.trim() : "";
  if (!text) return crashed ? { kind: "crashed", text: TEAM_STOP_TEXT.crashed } : undefined;
  const reason = modelFailureReason(text);
  if (
    reason?.includes("额度")
    || /usage limit|limit reached|(?:reached|hit) your .{0,30}limit|quota|(?:5|five)[\s-]hour limit|weekly limit|\b(?:resource_exhausted|credit|credits|billing|balance|insufficient[\s_-]?(?:quota|balance|credit|funds))\b|额度|用量|余额|使用上限|次数上限/i.test(text)
  ) {
    const resetsAt = teamResetTime(text, now);
    const display = resetsAt ? `${TEAM_STOP_TEXT.quota}，约 ${reportingClock(resetsAt)} 恢复` : TEAM_STOP_TEXT.quota;
    return { kind: "quota", text: display, ...(resetsAt ? { resetsAt } : {}) };
  }
  const status = stopHttpStatus(text);
  const proxy403 = status === 403 && /request not allowed/i.test(text);
  if (
    !proxy403
    && (
      reason?.includes("密钥")
      || reason?.includes("权限")
      || status === 401
      || status === 403
      || /\b(?:authentication(?:_error)?|unauthenticated|unauthori[sz]ed|invalid_grant|invalid[\s_-]?api[\s_-]?key|api[\s_-]?key|forbidden|access[\s_-]?denied|token[\s_-]?expired|oauth|sign[\s-]?in|not logged in)\b|登录失效|未登录|重新登录|登录\s*Google|密钥无效|密钥错误|没有权限|权限不足|认证失败/i.test(text)
    )
  ) {
    return { kind: "auth", text: TEAM_STOP_TEXT.auth };
  }
  if (
    proxy403
    || reason?.includes("连接")
    || reason?.includes("超时")
    || reason?.includes("限流")
    || reason?.includes("网络")
    || reason?.includes("暂时不可用")
    || [408, 429, 500, 502, 503, 504, 529].includes(status)
    || /\b(?:rate[\s_-]?limit(?:ed|_error| exceeded)?|too many requests|overloaded(?:_error)?|service unavailable|temporarily unavailable|bad gateway|gateway timeout|internal server error|request timed out|timed out|timeout|connection (?:error|reset|closed|lost|refused|timed out)|fetch failed|premature close|stream disconnected|socket hang up|network(?: error)?|econnreset|econnrefused|econnaborted|etimedout|enotfound|eai_again|epipe)\b|连接不上|网络错误|网络连接|响应超时|请求超时|请求太频繁|限流|暂时不可用/i.test(text)
  ) {
    return { kind: "network", text: TEAM_STOP_TEXT.network };
  }
  if (crashed || reason !== null) return { kind: "crashed", text: TEAM_STOP_TEXT.crashed };
  return undefined;
}

function validStopText(value: unknown): value is string {
  return typeof value === "string" && value.length > 0 && value.length <= 120 && !/[\p{Cc}\p{Zl}\p{Zp}]/u.test(value);
}

function parseStopReason(value: unknown): CliTeamStopReason | undefined {
  const row = asRecord(value);
  if (!row || !["quota", "auth", "network", "crashed", "no_report"].includes(String(row.kind)) || !validStopText(row.text)) return undefined;
  if (row.resetsAt !== undefined && (typeof row.resetsAt !== "number" || !Number.isSafeInteger(row.resetsAt) || row.resetsAt <= 0)) return undefined;
  return { kind: row.kind as CliTeamStopKind, text: row.text, ...(typeof row.resetsAt === "number" ? { resetsAt: row.resetsAt } : {}) };
}

function localDateParts(at: number, timeZone?: string): { year: number; month: number; day: number; hour: string; minute: string } {
  const parts = new Intl.DateTimeFormat("en-US", {
    ...(timeZone ? { timeZone } : {}),
    hourCycle: "h23",
    year: "numeric",
    month: "numeric",
    day: "numeric",
    hour: "2-digit",
    minute: "2-digit",
  }).formatToParts(new Date(at));
  const val = (type: string) => parts.find((p) => p.type === type)?.value ?? "";
  return {
    year: Number(val("year")),
    month: Number(val("month")),
    day: Number(val("day")),
    hour: val("hour").padStart(2, "0"),
    minute: val("minute").padStart(2, "0"),
  };
}

/** Formats a team stop reason for UI display. For `quota` with `resetsAt`, always formats
 * in the viewer's local timezone (ignoring Core's reporting-zone wording in `reason.text`). */
export function formatCliTeamStopReason(reason: CliTeamStopReason, now = Date.now(), timeZone?: string): string {
  if (reason.kind === "quota" && typeof reason.resetsAt === "number" && Number.isFinite(reason.resetsAt)) {
    if (reason.resetsAt <= now) return `${TEAM_STOP_TEXT.quota} · 应已恢复`;
    const target = localDateParts(reason.resetsAt, timeZone);
    const current = localDateParts(now, timeZone);
    const dayDiff = Math.round(
      (Date.UTC(target.year, target.month - 1, target.day) - Date.UTC(current.year, current.month - 1, current.day)) / 86_400_000,
    );
    const clock = `${target.hour}:${target.minute}`;
    if (dayDiff <= 0) return `${TEAM_STOP_TEXT.quota} · 约 ${clock} 恢复`;
    if (dayDiff === 1) return `${TEAM_STOP_TEXT.quota} · 约明天 ${clock} 恢复`;
    return `${TEAM_STOP_TEXT.quota} · 约 ${target.month}月${target.day}日 ${clock} 恢复`;
  }
  return reason.text;
}

export const CLI_TEAM_RUN_STATUSES: readonly CliTeamRunStatus[] = ["active", "paused", "finished", "cancelled"];
export const CLI_TEAM_WORKER_STATUSES: readonly CliTeamWorkerStatus[] = ["starting", "running", "waiting", "reported", "stopped", "failed"];
export const CLI_TEAM_DISPATCH_MODES: readonly CliTeamDispatchMode[] = ["prompt", "auto", "off"];

export const CLI_TEAM_COMMANDS = [
  "devices",
  "wake",
  "agents",
  "models",
  "start",
  "status",
  "pool",
  "park",
  "inbox",
  "message",
  "send",
  "reply",
  "approve",
  "read",
  "stop",
  "decide",
  "done",
  "guide",
  "task",
  "ask",
  "report",
  "escalate",
  "note",
  "handoff",
  "board",
] as const;
export type CliTeamCommand = (typeof CLI_TEAM_COMMANDS)[number];

export const SHARED_BOARD_ACTIONS = ["read", "post", "update", "claim", "renew", "resolve", "delete"] as const;
export type SharedBoardAction = (typeof SHARED_BOARD_ACTIONS)[number];

export const SHARED_BOARD_WRITE_ACTIONS = ["post", "update", "claim", "renew", "resolve", "delete"] as const;
export type SharedBoardWriteAction = (typeof SHARED_BOARD_WRITE_ACTIONS)[number];

export const SHARED_BOARD_KINDS = ["decision", "finding", "task", "blocker"] as const;
export type SharedBoardKind = (typeof SHARED_BOARD_KINDS)[number];

export const SHARED_BOARD_STATUSES = ["open", "claimed", "done", "dismissed", "superseded"] as const;
export type SharedBoardStatus = (typeof SHARED_BOARD_STATUSES)[number];

export const SHARED_BOARD_RESOLVE_STATUSES = ["done", "dismissed"] as const;
export type SharedBoardResolveStatus = (typeof SHARED_BOARD_RESOLVE_STATUSES)[number];

export const SHARED_BOARD_REF_KINDS = ["message", "entry", "url"] as const;
export type SharedBoardRefKind = (typeof SHARED_BOARD_REF_KINDS)[number];

export const TEAM_BOARD_REF_KINDS = ["entry", "url"] as const;
export type TeamBoardRefKind = (typeof TEAM_BOARD_REF_KINDS)[number];

export const SHARED_BOARD_MAX_SUMMARY_CHARS = 300;
export const SHARED_BOARD_MIN_LEASE_MINUTES = 1;
export const SHARED_BOARD_MAX_LEASE_MINUTES = 30;

export interface SharedBoardRef<K extends string = SharedBoardRefKind> {
  kind: K;
  id: string;
}

export interface SharedBoardEntry {
  id: string;
  kind: SharedBoardKind;
  summary: string;
  status: SharedBoardStatus;
  authorId: string;
  assigneeId?: string | null;
  version: number;
  updatedSeq: number;
  updatedAt: number;
  leaseUntil?: number | null;
  refs?: SharedBoardRef[];
}

export interface CliTeamBoardReadArgs {
  action: "read";
  afterSeq?: number;
  includeClosed?: boolean;
}

export interface CliTeamBoardWriteArgs {
  action: SharedBoardWriteAction;
  kind?: SharedBoardKind;
  entryId?: string;
  summary?: string;
  expectedVersion?: number;
  supersedesId?: string;
  leaseMinutes?: number;
  status?: SharedBoardResolveStatus;
  refs?: SharedBoardRef<TeamBoardRefKind>[];
}

export type CliTeamBoardArgs = CliTeamBoardReadArgs | CliTeamBoardWriteArgs;

export interface CliTeamBoardReadResult {
  boardSeq: number;
  entries: SharedBoardEntry[];
  deletedIds?: string[];
  reset?: boolean;
}

export interface CliTeamBoardWriteResult {
  boardSeq: number;
  entry?: SharedBoardEntry;
}

export function isTeamBoardWriteAction(value: unknown): value is SharedBoardWriteAction {
  return typeof value === "string" && (SHARED_BOARD_WRITE_ACTIONS as readonly string[]).includes(value);
}

export interface CliTeamFinding {
  severity: "high" | "medium" | "low" | string;
  file: string;
  line?: number;
  issue: string;
}

/** Only explicit dispatch links are safe to use as identity. Legacy rows omit them. */
export interface CliDispatchLink {
  dispatchId?: string;
}

interface CliTeamTaskLink extends CliDispatchLink {
  /** Survives worker launch retries and follow-ups. */
  taskId?: string;
}

export interface CliTeamPendingRequest extends Pick<CliRequestView, "id" | "kind" | "tool" | "summary"> {
  trust?: boolean;
}

export interface CliTeamRetryOptions {
  engine?: CliEngine;
  model?: string;
  effort?: string;
}

export interface CliTeamWorkerStats {
  elapsedMs?: number;
  tokens?: number;
  gitUnavailable?: boolean;
  changes?: CliGitCounts & { committed?: CliGitCounts; untracked?: number; incomplete?: boolean };
}

export function formatGitChanges(changes: NonNullable<CliTeamWorkerStats["changes"]>): string {
  const parts: string[] = [];
  const { committed, untracked, files, added, removed } = changes;
  if (committed) parts.push(`已提交 ${committed.files} 文件 +${committed.added}/-${committed.removed}`);
  parts.push(`未提交 ${Math.max(0, files - (untracked ?? 0))} 文件 +${added}/-${removed}`);
  if (untracked) parts.push(`未跟踪 ${untracked} 文件（不计行数）`);
  if (changes.incomplete) parts.push("统计不完整");
  return parts.join(" · ");
}

export function formatWorkerStats(stats?: CliTeamWorkerStats): string {
  if (!stats) return "";
  const { elapsedMs, tokens, changes } = stats;
  const parts: string[] = [];
  if (elapsedMs !== undefined) {
    const minutes = Math.floor(elapsedMs / 60_000);
    parts.push(minutes ? `用时 ${minutes} 分` : `用时 ${Math.floor(elapsedMs / 1000)} 秒`);
  }
  if (tokens !== undefined) parts.push(`${formatCompactTokens(tokens)} token`);
  if (changes) parts.push(formatGitChanges(changes));
  else if (stats.gitUnavailable) parts.push("Git 统计不可用");
  return parts.join(" · ");
}

export const TEAM_PHASES = ["waiting", "implementing", "reviewing", "fixing", "accepted", "needs_decision", "failed", "cancelled"] as const;
export type CliTeamPhase = (typeof TEAM_PHASES)[number];

export interface CliTeamReviewView {
  phase?: CliTeamPhase;
  reviewRound?: number;
  reviewRounds?: number;
  reviewIssues?: Array<Pick<CliTeamFinding, "severity" | "issue">>;
}

export function teamReviewView(row: Record<string, unknown>): CliTeamReviewView {
  if (!TEAM_PHASES.includes(row.phase as CliTeamPhase)) return {};
  const issues = Array.isArray(row.reviewIssues) ? row.reviewIssues.slice(0, 5).flatMap(value => {
    const item = asRecord(value);
    if (!item || typeof item.issue !== "string") return [];
    const severity = typeof item.severity === "string" && /^(?:p[0-3]|critical|high|medium|low)$/i.test(item.severity)
      ? item.severity.toLowerCase() : "medium";
    const issue = item.issue.replace(/!?\[([^\]]*)\]\([^)]*\)/g, "$1")
      .replace(/`[^`]*`|<[^>]*>/g, " ")
      .replace(/[^\s，。；、！？（）【】"'<>]+/g, word => /[\\/]/.test(word) ? " " : word)
      .replace(/[\w.-]+\.[a-z0-9]{1,12}\b(?::\d+)*/gi, " ")
      .replace(/[*_~#`>|[\]]/g, "").replace(/[\s\p{C}]+/gu, " ").trim().slice(0, 200);
    return [{ severity, issue: issue || "需核对审查意见" }];
  }) : undefined;
  return {
    phase: row.phase as CliTeamPhase,
    ...(typeof row.reviewRound === "number" && Number.isSafeInteger(row.reviewRound) && row.reviewRound >= 0 && { reviewRound: row.reviewRound }),
    ...(typeof row.reviewRounds === "number" && Number.isSafeInteger(row.reviewRounds) && row.reviewRounds > 0 && { reviewRounds: row.reviewRounds }),
    ...(issues && { reviewIssues: issues }),
  };
}

export interface CliTeamWorkerView extends CliTeamTaskLink, CliTeamReviewView {
  id: string;
  runId: string;
  name: string;
  engine: CliEngine;
  deviceId?: string;
  sessionKey: CliSessionKey | null;
  cwd: string;
  role?: string;
  title: string;
  permissions: CliPermissionMode;
  model?: string;
  status: CliTeamWorkerStatus;
  /** Oldest request visible to the user, excluding approvals held for the lead. */
  pendingRequest?: CliTeamPendingRequest;
  /** Ended without ever receiving its task or reporting (e.g. a held-then-cancelled start, a session lost before
   * delivery). This controls history visibility independently of slot accounting. */
  unused?: boolean;
  summary?: string;
  findingsCount?: number;
  unreadCount?: number;
  context?: CliContextUsage;
  stats?: CliTeamWorkerStats;
  stop?: CliTeamStopReason;
  handedTo?: string;
  takenFrom?: string;
  canHandoff?: boolean;
  createdAt: number;
  updatedAt: number;
}

export interface CliTeamRunView extends CliDispatchLink {
  id: string;
  leadKey: CliSessionKey;
  title: string;
  status: CliTeamRunStatus;
  limit: number;
  limitHit?: string;
  heldCount?: number;
  summary?: string;
  workers: CliTeamWorkerView[];
  createdAt: number;
  updatedAt: number;
  finishedAt?: number;
}

/** How NexAgent sessions reach the network: follow the computer's system proxy (default), or leave each CLI's own
 * environment and settings untouched. */
export type CliNetworkProxyMode = "system" | "off";
export const CLI_NETWORK_PROXY_MODES: readonly CliNetworkProxyMode[] = ["system", "off"];
export const CLI_NETWORK_PROXY_LABEL: Record<CliNetworkProxyMode, string> = { system: "跟随系统代理", off: "不干预" };

export const MAX_TEAM_SCRIPT_CHARS = 16_000;
export const MAX_TEAM_WORKERS = 20;

export function teamWorkerLimit(value: unknown): number {
  return typeof value === "number" && Number.isFinite(value)
    ? Math.max(1, Math.min(MAX_TEAM_WORKERS, Math.round(value)))
    : DEFAULT_TEAM_SETTINGS.maxWorkers;
}

export interface CliTeamSettings {
  dispatchMode: CliTeamDispatchMode;
  maxWorkers: number;
  allowNexInAsk: boolean;
  networkProxy: CliNetworkProxyMode;
  enabledEngines: CliEngine[];
  installedEngines: CliEngine[];
  defaultPermissions: Partial<Record<CliEngine, CliPermissionMode | "default">>;
  /** Optional natural-language collaboration script injected when the lead enters collaboration mode. */
  script: string;
  limits: {
    mailPerHour: number;
    idlePauseHours: number;
    circuitBreakerFailures: number;
  };
}

/** Subset pushed to online device executors so lead prompts, ask-mode allowlists,
 * and active lead edit-guards reflect Core state without querying Core on every hook call. */
export interface CliTeamDeviceConfig {
  dispatchMode: CliTeamDispatchMode;
  allowNexInAsk: boolean;
  /** Absent from older Cores: treated as "system". */
  networkProxy?: CliNetworkProxyMode;
  /** Lead session refs currently owning an active or paused collaboration run on this device. */
  activeLeadRefs?: CliSessionRef[];
  /** Worker session refs currently participating in an active or paused collaboration run on this device. */
  activeWorkerRefs?: CliSessionRef[];
  /** Collaboration runs on this device that are still active or paused. Absent from older Cores:
   * the device then keeps every worker terminal it launched instead of retiring finished ones. */
  activeTeamRuns?: string[];
  /** True when Core supports cross-device `--device` on `start` / `agents` / `models`. Absent on older Cores. */
  crossDevice?: boolean;
}

/** Metadata sent with `cli.op start` when Core launches a team worker. */
export interface CliTeamStartMeta extends CliTeamTaskLink {
  runId: string;
  workerName: string;
  role?: string;
  title?: string;
  leadRef?: CliSessionRef;
  /** Only sent to executors advertising teamResumeV1. A failed resume must fail the start. */
  resume?: {
    ref: CliSessionRef;
    sourceRunId: string;
    bindingId: string;
    checkpointAt: number;
  };
}

export const DEFAULT_TEAM_SETTINGS: CliTeamSettings = {
  dispatchMode: "prompt",
  maxWorkers: 5,
  allowNexInAsk: true,
  networkProxy: "system",
  enabledEngines: ["claude", "codex", "agy", "pi"],
  installedEngines: ["claude", "codex", "agy", "pi"],
  defaultPermissions: { claude: "default", codex: "default", agy: "default", pi: "full" },
  script: "",
  limits: {
    mailPerHour: 1000,
    idlePauseHours: 24,
    circuitBreakerFailures: 3,
  },
};

export const DEFAULT_TEAM_DEVICE_CONFIG: CliTeamDeviceConfig = {
  dispatchMode: DEFAULT_TEAM_SETTINGS.dispatchMode,
  allowNexInAsk: DEFAULT_TEAM_SETTINGS.allowNexInAsk,
  networkProxy: DEFAULT_TEAM_SETTINGS.networkProxy,
};

export const TEAM_RUN_STATUS_LABEL: Record<CliTeamRunStatus, string> = {
  active: "进行中",
  paused: "已暂停",
  finished: "已完成",
  cancelled: "已结束",
};

export const TEAM_WORKER_STATUS_LABEL: Record<CliTeamWorkerStatus, string> = {
  starting: "启动中",
  running: "工作中",
  waiting: "等你处理",
  reported: "已汇报",
  stopped: "已停止",
  failed: "失败",
};

export const TEAM_DISPATCH_MODE_LABEL: Record<CliTeamDispatchMode, string> = {
  prompt: "用户提出时",
  auto: "Agent 可自行派活",
  off: "关闭",
};

export const TEAM_FINDING_SEVERITY_LABEL: Record<string, string> = {
  p0: "P0",
  p1: "P1",
  p2: "P2",
  p3: "P3",
  critical: "P0",
  high: "高",
  medium: "中",
  low: "低",
};

export interface CliTeamFindingCount {
  severity: string;
  label: string;
  count: number;
}

export type CliTeamCardKind =
  | "task"
  | "report"
  | "review"
  | "followup"
  | "question"
  | "answer"
  | "nudge"
  | "escalation"
  | "done";

export const CLI_TEAM_CARD_KINDS: readonly CliTeamCardKind[] = [
  "task",
  "report",
  "review",
  "followup",
  "question",
  "answer",
  "nudge",
  "escalation",
  "done",
];

export interface CliTeamCard {
  kind: CliTeamCardKind;
  heading: string;
  /** Core-derived membership. Legacy mail has neither identifier. */
  runId?: string;
  workerId?: string;
  subtitle?: string;
  actorEngine?: CliEngine;
  actorLabel?: string;
  targetEngine?: CliEngine;
  targetLabel?: string;
  targetSessionKey?: CliSessionKey;
  sourceSessionKey?: CliSessionKey;
  role?: string;
  /** Assigned worker name on dispatch / follow-up cards (e.g. "agy-1"). */
  assignee?: string;
  /** Reporting or escalating worker name (e.g. "codex-1"). */
  workerName?: string;
  /** Corresponding task title for both dispatch and report cards. */
  taskTitle?: string;
  /** Concise task goal for dispatch cards. */
  goal?: string;
  outcome?: "succeeded" | "failed";
  /** Concise summary ("摘要" / "简报") rendered directly on dispatch, report, review, and escalation cards. */
  brief?: string;
  /** Blocker or failure reason highlighted on failed/blocked/escalation cards. */
  blocker?: string;
  /** Assistance or decision needed from the lead/user when blocked or escalated. */
  needsHelp?: string;
  /** Severity breakdown for review cards (e.g., 2 P1, 1 P2). */
  findingCounts?: CliTeamFindingCount[];
  body?: string;
  files?: string[];
  findings?: CliTeamFinding[];
}

export interface CliTeamTaskBrief {
  goal?: string;
  brief: string;
}

export interface CliTeamBlockerInfo {
  blocker?: string;
  needsHelp?: string;
}

export function isRunLive(status: CliTeamRunStatus): boolean {
  return status === "active" || status === "paused";
}

export function isWorkerLive(status: CliTeamWorkerStatus): boolean {
  return status === "starting" || status === "running" || status === "waiting";
}

export function isWorkerWorking(status: CliTeamWorkerStatus): boolean {
  return status === "starting" || status === "running";
}

/** Failed collaborators are hidden from UI lists/panels while kept in the ledger for auditing. */
export function isWorkerVisible(worker: Pick<CliTeamWorkerView, "status"> & { unused?: boolean }): boolean {
  return worker.status !== "failed" && worker.unused !== true;
}

export function visibleTeamWorkers<T extends Pick<CliTeamWorkerView, "status"> & { unused?: boolean }>(workers: readonly T[]): T[] {
  return workers.filter(isWorkerVisible);
}

// ---------------------------------------------------------------------------
// Concise report/review briefing extraction (shared by Core & Web UI)

const TEAM_HEADER_LINE_RE = /^\s*(?:\[NexAgent team\]\s+From\s+[^\n]+|\[来自协作 Team，不是用户本人\])(?:\r?\n)*/;
const TEAM_WORKER_RULES_RE = /^\s*协作规则\s*[:：]\s*(?:\r?\n-\s[^\n]*)+(?:\r?\n)*/;
const TEAM_POINTER_LINE_RE = /^\s*\[NexAgent\]\s+(?:The lead assigned you a task\.[\s\S]*|You have \d+ new team messages?\.[\s\S]*)$/;
const TEAM_FOOTER_LINE_RE = /(?:\r?\n)+(?:如需跟进请运行|如果修改请运行|主控提示（|答复方式：|完成后请(?:再次)?运行|全部完成后运行)[^\n]*\s*$/;
const REVIEW_STOP_HEADING_RE = /^(?:#{1,6}\s*|\*\*)?(?:验证范围|测试范围|测试情况|测试结果|复现环境|环境说明|验证记录|检查范围|详细过程|详细日志|verification(?:\s+scope)?|test(?:ing)?(?:\s+scope|\s+plan)?|environment)\b/i;
const REPORT_STOP_HEADING_RE = /^(?:#{1,6}\s*|\*\*)?(?:验证范围|详细日志|完整输出|修改细节|verification(?:\s+scope)?|detailed\s+logs?|raw\s+output)\b/i;
const TASK_META_LINE_RE = /^(?:任务|目录|工作目录|基线提交(?:（[^）]*）)?|工人代号|角色)\s*[:：]\s*[^\n]*$/;
const TASK_SPEC_HEADING_RE = /^#{1,6}\s*(?:当前任务\s*[:：].*|任务说明|任务详情)\s*$/;
const TASK_GOAL_LINE_RE = /^(?:[-*•]\s*|\d+[.)、]\s*)?(?:\*\*)?(?:任务目标|目标|目的|goal|objective)\s*[:：]\s*(.+)$/i;
const TASK_GOAL_HEADING_RE = /^#{1,6}\s*(?:任务目标|目标|目的|goal|objective)\b/i;
const TASK_ACTION_PREFIX_RE = /^(?:\*\*)?(?:任务内容|要做什么|工作内容|执行内容|具体任务|修改要求|要求|摘要|简报|说明|scope|summary|tasks?)\s*[:：]\s*(.+)$/i;
const TASK_STOP_HEADING_RE = /^(?:#{1,6}\s*|\*\*)?(?:约束|限制|注意事项|输出要求|汇报要求|验证范围|验收标准|参考资料|背景细节|constraints?|notes?|references?)\b/i;
const BLOCKER_LINE_RE = /^(?:[-*•]\s*|\d+[.)、]\s*)?(?:\*\*)?(?:阻塞原因|失败原因|异常原因|报错原因|卡点|阻塞|blocker|blocked(?:\s+by)?|failure(?:\s+reason)?)\s*[:：]\s*(.+)$/i;
const BLOCKER_HEADING_RE = /^#{1,6}\s*(?:阻塞原因|失败原因|异常原因|阻塞|卡点|blocker|blocked(?:\s+by)?)\b/i;
const NEEDS_HELP_LINE_RE = /^(?:[-*•]\s*|\d+[.)、]\s*)?(?:\*\*)?(?:需要协助|需协助|需要支持|需要确认|需要决策|需要主控|待确认|协助需求|请求协助|needs?(?:\s+help|\s+assistance|\s+input|\s+decision)?|help\s+needed|action\s+needed)\s*[:：]\s*(.+)$/i;
const NEEDS_HELP_HEADING_RE = /^#{1,6}\s*(?:需要协助|需协助|需要支持|需要确认|需要决策|协助需求|needs?\s+help|help\s+needed|action\s+needed)\b/i;
const BLOCKER_HINT_RE = /(?:阻塞|失败|无法|未能|超时|缺少|缺失|拒绝|不可达|报错|错误|异常|未通过|中断|停止|未汇报|待确认|blocked|failed|error|timeout|missing|denied|cannot)/i;
const NEEDS_HELP_HINT_RE = /(?:需要[^。！？\n]{0,16}(?:协助|确认|支持|决策|提供|授权)|请(?:确认|协助|提供|决定|处理)|等待[^。！？\n]{0,16}(?:确认|处理|回复)|needs?\s+(?:help|input|decision|approval)|please\s+(?:confirm|provide|approve))/i;
const FINDING_LINE_RE = /^\s*(?:\d+[.)、]|[-*•])\s*(?:\*\*)?(?:\[(P[0-3]|critical|high|medium|low|阻塞|严重|高|中|低)\]|(P[0-3]|critical|high|medium|low)(?=(?:\*\*)?[\s:：\-–—）)\u4e00-\u9fff])|(阻塞|严重|高|中|低)(?=优先级|(?:\*\*)?[\s:：\-–—）)]))/i;
const CONCLUSION_LINE_RE = /^(?:\*\*)?(?:交付结论|审查结论|复审结论|总体结论|结论|摘要|简报|总结|summary|verdict|conclusion)\s*[:：]\s*(.+)$/i;

const SEVERITY_ORDER: Record<string, number> = {
  p0: 0,
  p1: 1,
  p2: 2,
  p3: 3,
  high: 4,
  medium: 5,
  low: 6,
};

export function normalizeFindingSeverity(raw: string): { severity: string; label: string } {
  const clean = raw.trim().toLowerCase();
  if (clean === "p0" || clean === "critical" || clean === "blocker" || clean === "阻塞") return { severity: "p0", label: "P0" };
  if (clean === "p1" || clean === "严重") return { severity: "p1", label: "P1" };
  if (clean === "p2") return { severity: "p2", label: "P2" };
  if (clean === "p3") return { severity: "p3", label: "P3" };
  if (clean === "high" || clean === "高") return { severity: "high", label: "高" };
  if (clean === "medium" || clean === "中") return { severity: "medium", label: "中" };
  if (clean === "low" || clean === "低") return { severity: "low", label: "低" };
  return { severity: clean || "medium", label: TEAM_FINDING_SEVERITY_LABEL[clean] ?? raw.trim().toUpperCase() };
}

/** Returns true when `text` is only a machine-directed pointer line (`Run nex task` / `Run nex inbox`). */
export function isTeamPointerLine(text: string): boolean {
  return TEAM_POINTER_LINE_RE.test(text.trim());
}

/** Strips machine-directed `[NexAgent team] From ...` headers, worker-rules preambles, and command hint footers. */
export function stripTeamMessageFraming(text: string): string {
  let out = text.trim();
  out = out.replace(TEAM_HEADER_LINE_RE, "");
  out = out.replace(TEAM_WORKER_RULES_RE, "");
  // Strip one or more trailing command-hint lines added for the receiving LLM.
  for (let i = 0; i < 3; i++) {
    const next = out.replace(TEAM_FOOTER_LINE_RE, "");
    if (next === out) break;
    out = next;
  }
  return out.trim();
}

function stripMarkdownLine(line: string): string {
  return line
    .replace(/^\s*#{1,6}\s+/, "")
    .replace(/\*\*([^*]+)\*\*/g, "$1")
    .replace(/__([^_]+)__/g, "$1")
    .replace(/`([^`]+)`/g, "$1")
    .replace(/\s+/g, " ")
    .trim();
}

function clipBriefText(text: string, max: number): string {
  const clean = text.trim();
  if (clean.length <= max) return clean;
  return `${clean.slice(0, max - 1).trimEnd()}…`;
}

/** Counts review issues grouped by normalized severity from structured findings or bulleted text. */
export function summarizeFindingCounts(
  findings?: readonly CliTeamFinding[],
  fallbackText?: string,
): CliTeamFindingCount[] {
  const counts = new Map<string, CliTeamFindingCount>();
  const add = (rawSeverity: string) => {
    const { severity, label } = normalizeFindingSeverity(rawSeverity);
    const entry = counts.get(severity);
    if (entry) entry.count += 1;
    else counts.set(severity, { severity, label, count: 1 });
  };

  if (findings?.length) {
    for (const finding of findings) add(finding.severity || "medium");
  } else if (fallbackText) {
    const cleaned = stripTeamMessageFraming(fallbackText);
    let inCode = false;
    for (const line of cleaned.split(/\r?\n/)) {
      const trimmed = line.trim();
      if (trimmed.startsWith("```")) {
        inCode = !inCode;
        continue;
      }
      if (inCode) continue;
      if (REVIEW_STOP_HEADING_RE.test(trimmed)) break;
      const match = FINDING_LINE_RE.exec(line);
      const severity = match?.[1] ?? match?.[2] ?? match?.[3];
      if (severity) add(severity);
    }
  }

  return [...counts.values()].sort(
    (a, b) => (SEVERITY_ORDER[a.severity] ?? 99) - (SEVERITY_ORDER[b.severity] ?? 99) || a.label.localeCompare(b.label),
  );
}

export function formatFindingCountsSummary(counts: readonly CliTeamFindingCount[]): string {
  if (!counts.length) return "未发现问题";
  const parts = counts.map((entry) => {
    const isP = /^P\d$/i.test(entry.label);
    return isP ? `${entry.count} 个 ${entry.label}` : `${entry.count} 个${entry.label}优先级`;
  });
  return `发现 ${parts.join("、")}问题`;
}

/** Builds a short user-facing briefing ("简报") for collaborator reports and reviews. */
export function buildTeamReportBrief(input: {
  brief?: string;
  body?: string;
  findings?: readonly CliTeamFinding[];
  isReview?: boolean;
  outcome?: "succeeded" | "failed";
}): { brief: string; findingCounts: CliTeamFindingCount[] } {
  const cleanedBody = input.body ? stripTeamMessageFraming(input.body) : "";
  const findingCounts = summarizeFindingCounts(input.findings, input.isReview ? cleanedBody : undefined);

  const explicit = input.brief ? stripTeamMessageFraming(input.brief) : "";
  if (explicit) {
    const lines = explicit
      .split(/\r?\n/)
      .map((line) => line.trim())
      .filter(Boolean)
      .slice(0, 4);
    return {
      brief: clipBriefText(lines.join("\n"), 320),
      findingCounts,
    };
  }

  const rawLines = cleanedBody.split(/\r?\n/);
  const contentLines: string[] = [];
  let inCode = false;
  for (const raw of rawLines) {
    const trimmed = raw.trim();
    if (trimmed.startsWith("```")) {
      inCode = !inCode;
      continue;
    }
    if (inCode || !trimmed) continue;
    if (input.isReview ? REVIEW_STOP_HEADING_RE.test(trimmed) : REPORT_STOP_HEADING_RE.test(trimmed)) break;
    contentLines.push(trimmed);
  }

  if (input.isReview) {
    // Prefer an explicit verdict/conclusion line; otherwise first concise non-heading sentence.
    for (const line of contentLines) {
      const clean = stripMarkdownLine(line);
      const match = CONCLUSION_LINE_RE.exec(clean);
      if (match?.[1]) {
        return { brief: clipBriefText(match[1].trim(), 160), findingCounts };
      }
    }
    const prose = contentLines.find((line) => !/^#{1,6}\s/.test(line) && !FINDING_LINE_RE.test(line));
    if (prose) {
      const clean = stripMarkdownLine(prose);
      // Skip bare title-only first lines when a better next line exists.
      const nextProse = contentLines.find((line) => line !== prose && !/^#{1,6}\s/.test(line) && !FINDING_LINE_RE.test(line));
      const chosen = clean.length <= 24 && !/[。！？.!?]/.test(clean) && nextProse ? stripMarkdownLine(nextProse) : clean;
      if (chosen) return { brief: clipBriefText(chosen, 160), findingCounts };
    }
    if (findingCounts.length) {
      return { brief: `${formatFindingCountsSummary(findingCounts)}，详情可点进会话查看。`, findingCounts };
    }
    const fallback = contentLines[0] ? stripMarkdownLine(contentLines[0]) : "";
    return {
      brief: clipBriefText(fallback || (input.outcome === "failed" ? "审查未能完成" : "审查完成，未发现阻塞问题。"), 160),
      findingCounts,
    };
  }

  // Implementer / general collaborator report: keep concise summary + up to 3 short bullet points.
  const picked: string[] = [];
  for (let i = 0; i < contentLines.length; i++) {
    const line = contentLines[i]!;
    const isHeading = /^#{1,6}\s/.test(line);
    const clean = stripMarkdownLine(line);
    if (!clean) continue;
    if (isHeading && i === 0 && contentLines.length > 1) continue;
    if (isHeading) {
      if (picked.length > 0) break;
      continue;
    }
    const isBullet = /^\s*(?:[-*•]|\d+[.)、])\s+/.test(line);
    if (isBullet) {
      const bulletBody = stripMarkdownLine(line.replace(/^\s*(?:[-*•]|\d+[.)、])\s+/, ""));
      if (!bulletBody) continue;
      // Keep only the first concise sentence of each bullet to avoid essays.
      const firstSentence = bulletBody.split(/(?<=[。！？；])\s*|(?<=[.!?])\s+/)[0] ?? bulletBody;
      picked.push(`- ${clipBriefText(firstSentence, 90)}`);
    } else {
      const match = CONCLUSION_LINE_RE.exec(clean);
      const sentence = match?.[1]?.trim() || clean;
      picked.push(clipBriefText(sentence, 140));
    }
    if (picked.length >= 3) break;
  }

  return {
    brief: clipBriefText(picked.join("\n") || (input.outcome === "failed" ? "任务执行失败" : "任务已完成。"), 280),
    findingCounts,
  };
}

function normalizeComparable(text: string): string {
  return stripMarkdownLine(text).replace(/[。！？.!?；;：:]+$/g, "").toLowerCase();
}

/** Builds a concise task goal & action summary ("目标" + "要做什么") for dispatch and follow-up cards. */
export function buildTeamTaskBrief(input: {
  title?: string;
  goal?: string;
  brief?: string;
  body?: string;
}): CliTeamTaskBrief {
  const cleanTitle = input.title ? stripMarkdownLine(input.title) : "";
  const cleanedBody = input.body && !isTeamPointerLine(input.body) ? stripTeamMessageFraming(input.body) : "";
  const explicitGoal = input.goal ? clipBriefText(stripMarkdownLine(stripTeamMessageFraming(input.goal)), 140) : "";
  const explicitBrief = input.brief ? stripTeamMessageFraming(input.brief) : "";

  const contentLines: string[] = [];
  let inCode = false;
  let pastLeadingMeta = false;
  for (const raw of cleanedBody.split(/\r?\n/)) {
    const trimmed = raw.trim();
    if (trimmed.startsWith("```")) {
      inCode = !inCode;
      continue;
    }
    if (inCode || !trimmed) continue;
    if (!pastLeadingMeta && (TASK_META_LINE_RE.test(trimmed) || TASK_SPEC_HEADING_RE.test(trimmed))) {
      continue;
    }
    pastLeadingMeta = true;
    contentLines.push(trimmed);
  }

  let goal = explicitGoal;
  let goalLineIndex = -1;
  if (!goal) {
    for (let i = 0; i < contentLines.length; i++) {
      const line = contentLines[i]!;
      const inline = TASK_GOAL_LINE_RE.exec(line);
      if (inline?.[1]) {
        const extracted = stripMarkdownLine(inline[1]);
        if (extracted) {
          goal = clipBriefText(extracted, 140);
          goalLineIndex = i;
          break;
        }
      }
      if (TASK_GOAL_HEADING_RE.test(line)) {
        for (let j = i + 1; j < contentLines.length; j++) {
          const candidate = contentLines[j]!;
          if (/^#{1,6}\s/.test(candidate)) break;
          const clean = stripMarkdownLine(candidate.replace(/^\s*(?:[-*•]|\d+[.)、])\s+/, ""));
          if (clean) {
            goal = clipBriefText(clean, 140);
            goalLineIndex = j;
            break;
          }
        }
        if (goal) break;
      }
    }
  }
  if (!goal && cleanTitle) {
    goal = clipBriefText(cleanTitle, 120);
  }

  if (explicitBrief) {
    const lines = explicitBrief
      .split(/\r?\n/)
      .map((line) => line.trim())
      .filter(Boolean)
      .slice(0, 4);
    return {
      ...(goal ? { goal } : {}),
      brief: clipBriefText(lines.join("\n"), 320),
    };
  }

  const comparableGoal = goal ? normalizeComparable(goal) : "";
  const comparableTitle = cleanTitle ? normalizeComparable(cleanTitle) : "";
  const picked: string[] = [];
  let inGoalSection = false;
  for (let i = 0; i < contentLines.length; i++) {
    const line = contentLines[i]!;
    const isHeading = /^#{1,6}\s/.test(line);
    if (isHeading) {
      if (TASK_GOAL_HEADING_RE.test(line)) {
        inGoalSection = true;
        continue;
      }
      inGoalSection = false;
      if (TASK_STOP_HEADING_RE.test(line)) {
        if (picked.length > 0) break;
        continue;
      }
      if (picked.length > 0) break;
      continue;
    }
    if (i === goalLineIndex || inGoalSection) continue;
    if (TASK_STOP_HEADING_RE.test(line)) {
      if (picked.length > 0) break;
      continue;
    }
    const clean = stripMarkdownLine(line);
    if (!clean) continue;
    const comparable = normalizeComparable(clean);
    if (comparable && (comparable === comparableGoal || comparable === comparableTitle)) continue;

    const isBullet = /^\s*(?:[-*•]|\d+[.)、])\s+/.test(line);
    if (isBullet) {
      const bulletBody = stripMarkdownLine(line.replace(/^\s*(?:[-*•]|\d+[.)、])\s+/, ""));
      if (!bulletBody) continue;
      const firstSentence = bulletBody.split(/(?<=[。！？；])\s*|(?<=[.!?])\s+/)[0] ?? bulletBody;
      picked.push(`- ${clipBriefText(firstSentence, 95)}`);
    } else {
      const prefix = TASK_ACTION_PREFIX_RE.exec(clean);
      const sentence = prefix?.[1]?.trim() || clean;
      picked.push(clipBriefText(sentence, 140));
    }
    if (picked.length >= 3) break;
  }

  if (!picked.length && contentLines.length > 0) {
    const fallbackLine = contentLines.find((line, idx) => {
      if (idx === goalLineIndex || /^#{1,6}\s/.test(line)) return false;
      const clean = stripMarkdownLine(line);
      return Boolean(clean) && normalizeComparable(clean) !== comparableGoal;
    });
    if (fallbackLine) {
      picked.push(clipBriefText(stripMarkdownLine(fallbackLine.replace(/^\s*(?:[-*•]|\d+[.)、])\s+/, "")), 160));
    }
  }

  return {
    ...(goal ? { goal } : {}),
    brief: clipBriefText(picked.join("\n"), 280),
  };
}

/** Extracts concise blocker reason ("阻塞原因") and assistance needed ("需要协助") for report/escalation cards. */
export function extractTeamBlockerInfo(input: {
  blocker?: string;
  needsHelp?: string;
  body?: string;
  brief?: string;
  kind?: CliTeamCardKind;
  outcome?: "succeeded" | "failed";
}): CliTeamBlockerInfo {
  let blocker = input.blocker ? clipBriefText(stripMarkdownLine(stripTeamMessageFraming(input.blocker)), 180) : undefined;
  let needsHelp = input.needsHelp ? clipBriefText(stripMarkdownLine(stripTeamMessageFraming(input.needsHelp)), 180) : undefined;

  const sources = [input.body, input.brief]
    .filter((entry): entry is string => typeof entry === "string" && entry.trim().length > 0 && !isTeamPointerLine(entry))
    .map((entry) => stripTeamMessageFraming(entry));

  const scanExplicit = (text: string) => {
    const lines: string[] = [];
    let inCode = false;
    for (const raw of text.split(/\r?\n/)) {
      const trimmed = raw.trim();
      if (trimmed.startsWith("```")) {
        inCode = !inCode;
        continue;
      }
      if (!inCode && trimmed) lines.push(trimmed);
    }
    for (let i = 0; i < lines.length; i++) {
      const line = lines[i]!;
      if (!blocker) {
        const inline = BLOCKER_LINE_RE.exec(line);
        if (inline?.[1]) {
          const clean = stripMarkdownLine(inline[1]);
          if (clean) blocker = clipBriefText(clean, 180);
        } else if (BLOCKER_HEADING_RE.test(line)) {
          for (let j = i + 1; j < lines.length; j++) {
            const candidate = lines[j]!;
            if (/^#{1,6}\s/.test(candidate)) break;
            const clean = stripMarkdownLine(candidate.replace(/^\s*(?:[-*•]|\d+[.)、])\s+/, ""));
            if (clean) {
              blocker = clipBriefText(clean, 180);
              break;
            }
          }
        }
      }
      if (!needsHelp) {
        const inline = NEEDS_HELP_LINE_RE.exec(line);
        if (inline?.[1]) {
          const clean = stripMarkdownLine(inline[1]);
          if (clean) needsHelp = clipBriefText(clean, 180);
        } else if (NEEDS_HELP_HEADING_RE.test(line)) {
          for (let j = i + 1; j < lines.length; j++) {
            const candidate = lines[j]!;
            if (/^#{1,6}\s/.test(candidate)) break;
            const clean = stripMarkdownLine(candidate.replace(/^\s*(?:[-*•]|\d+[.)、])\s+/, ""));
            if (clean) {
              needsHelp = clipBriefText(clean, 180);
              break;
            }
          }
        }
      }
      if (blocker && needsHelp) break;
    }
  };

  for (const src of sources) {
    scanExplicit(src);
    if (blocker && needsHelp) break;
  }

  const isBlockedOrFailed = input.outcome === "failed" || input.kind === "escalation";
  if (isBlockedOrFailed && (!blocker || !needsHelp)) {
    const candidateLines: string[] = [];
    for (const src of sources) {
      let inCode = false;
      for (const raw of src.split(/\r?\n/)) {
        const trimmed = raw.trim();
        if (trimmed.startsWith("```")) {
          inCode = !inCode;
          continue;
        }
        if (inCode || !trimmed || /^#{1,6}\s/.test(trimmed)) continue;
        candidateLines.push(trimmed);
      }
    }
    if (!blocker) {
      const hint = candidateLines.find((line) => !NEEDS_HELP_LINE_RE.test(line) && !FINDING_LINE_RE.test(line) && BLOCKER_HINT_RE.test(line));
      const fallback = hint ?? candidateLines.find((line) => !NEEDS_HELP_LINE_RE.test(line));
      if (fallback) {
        const clean = stripMarkdownLine(fallback.replace(/^\s*(?:[-*•]|\d+[.)、])\s+/, ""));
        if (clean) blocker = clipBriefText(clean, 160);
      }
    }
    if (!needsHelp) {
      const comparableBlocker = blocker ? normalizeComparable(blocker) : "";
      const helpLine = candidateLines.find((line) => {
        if (!NEEDS_HELP_HINT_RE.test(line)) return false;
        const clean = stripMarkdownLine(line.replace(/^\s*(?:[-*•]|\d+[.)、])\s+/, ""));
        return Boolean(clean) && normalizeComparable(clean) !== comparableBlocker;
      });
      if (helpLine) {
        const clean = stripMarkdownLine(helpLine.replace(/^\s*(?:[-*•]|\d+[.)、])\s+/, ""));
        if (clean) needsHelp = clipBriefText(clean, 160);
      }
    }
  }

  return {
    ...(blocker ? { blocker } : {}),
    ...(needsHelp ? { needsHelp } : {}),
  };
}

export function isCliTeamCommand(value: unknown): value is CliTeamCommand {
  return typeof value === "string" && (CLI_TEAM_COMMANDS as readonly string[]).includes(value);
}

// ---------------------------------------------------------------------------
// Strict pure-`nex` command validator (design section 10, phase 0 verified)

// Disallow shell chaining, pipes, redirection, subexpressions `(…)`, variable
// expansion (`$`, `%`, `!`), cmd/PowerShell escape chars (`^`, `` ` ``), newlines,
// NULs, and Unicode line separators or curly quotes anywhere in auto-approved text.
const SHELL_META_RE = /[\r\n\0;&|<>`()$%^!\u0085\u2028\u2029\u2018-\u201f]/;
const ESCAPED_QUOTE_RE = /\\['"]/;
const PURE_NEX_BIN_RE = /^(?:nex|nex\.cmd|nex\.exe)$/i;
/** `nex secret` subcommands safe to auto-approve in ask mode. `run` is deliberately excluded because it executes an arbitrary child command. */
export const CLI_SECRET_AUTO_APPROVE_SUBCOMMANDS = ["list", "show", "request", "reveal", "put", "rename", "delete"] as const;
/** `nex todo` subcommands safe to auto-approve in ask mode (`delete` still prompts a Core approval card). */
export const CLI_TODO_AUTO_APPROVE_SUBCOMMANDS = ["list", "show", "create", "update", "done", "delete"] as const;

export interface ParsedPureNexCommand {
  bin: string;
  subcommand: string | null;
  tokens: string[];
  fileArgs: string[];
  /** Explicit `--cwd` target passed to `nex start`, checked separately against workspace scope. */
  cwdArg?: string;
  /** Explicit `--device` target passed to `nex start` / `agents` / `models`. */
  deviceArg?: string;
  /** Explicit `--in` target passed to `nex start` (`here` / `worktree` / `<worker>`). */
  inArg?: string;
}

const TEAM_PURE_BOOL_FLAGS = new Set(["json", "help", "deny", "escalate", "always"]);
const TEAM_PURE_VALUE_FLAGS = new Set([
  "file",
  "findings",
  "title",
  "role",
  "in",
  "after",
  "model",
  "effort",
  "permissions",
  "outcome",
  "files",
  "text",
  "brief",
  "options",
  "reason",
  "limit",
  "to",
  "account",
  "note",
]);

/** Parses a strictly standalone `nex <subcommand> [args...]` invocation with
 * balanced quotes and zero shell/PowerShell/cmd.exe metacharacters, or null. */
export function parsePureNexCommand(command: unknown): ParsedPureNexCommand | null {
  if (typeof command !== "string") return null;
  const trimmed = command.trim();
  if (!trimmed || trimmed.length > 2000) return null;
  if (SHELL_META_RE.test(trimmed) || ESCAPED_QUOTE_RE.test(trimmed)) return null;

  const tokens: string[] = [];
  const rawTokens: string[] = [];
  const unquotedBackslash: boolean[] = [];
  let tokenStart = 0;
  let current = "";
  let inToken = false;
  let currentHasUnquotedBackslash = false;
  let quote: "'" | '"' | null = null;
  for (let i = 0; i < trimmed.length; i++) {
    const ch = trimmed[i]!;
    if (quote) {
      if (ch === quote) quote = null;
      else current += ch;
      continue;
    }
    if (ch === "'" || ch === '"') {
      if (!inToken) tokenStart = i;
      inToken = true;
      quote = ch;
      continue;
    }
    if (/\s/.test(ch)) {
      if (inToken) {
        tokens.push(current);
        rawTokens.push(trimmed.slice(tokenStart, i));
        unquotedBackslash.push(currentHasUnquotedBackslash);
        current = "";
        inToken = false;
        currentHasUnquotedBackslash = false;
      }
      tokenStart = i + 1;
      continue;
    }
    if (!inToken) tokenStart = i;
    inToken = true;
    if (ch === "\\") currentHasUnquotedBackslash = true;
    current += ch;
  }
  if (quote !== null) return null;
  if (inToken) {
    tokens.push(current);
    rawTokens.push(trimmed.slice(tokenStart));
    unquotedBackslash.push(currentHasUnquotedBackslash);
  }
  if (tokens.length === 0) return null;

  // Reject unquoted backslashes conservatively (POSIX shells interpret them as escapes that could
  // hide a `--file` option outside `fileArgs`), permitting only unambiguous Windows paths already
  // bound to `--file` / `--findings` / `--cwd`.
  const SAFE_WIN_PATH_RE = /^(?:[A-Za-z]:\\|\.\\|\.\.\\)[^\s]+$/;
  for (let i = 0; i < tokens.length; i++) {
    if (!unquotedBackslash[i]) continue;
    const tok = tokens[i]!;
    const prev = i > 0 ? tokens[i - 1] : undefined;
    const isFileFlagVal = (prev === "--file" || prev === "--findings" || prev === "--cwd") && SAFE_WIN_PATH_RE.test(tok) && !tok.includes("\\-");
    const isEqFileFlagVal =
      (tok.startsWith("--file=") && SAFE_WIN_PATH_RE.test(tok.slice("--file=".length)) && !tok.includes("\\-")) ||
      (tok.startsWith("--findings=") && SAFE_WIN_PATH_RE.test(tok.slice("--findings=".length)) && !tok.includes("\\-")) ||
      (tok.startsWith("--cwd=") && SAFE_WIN_PATH_RE.test(tok.slice("--cwd=".length)) && !tok.includes("\\-"));
    if (!isFileFlagVal && !isEqFileFlagVal) return null;
  }

  const bin = tokens[0]!;
  if (!PURE_NEX_BIN_RE.test(bin)) return null;
  if (tokens.length === 1) return { bin, subcommand: null, tokens, fileArgs: [] };
  const sub = tokens[1]!;
  if (sub === "pool" || sub === "park" || sub === "status") {
    const args = parseNexPoolArgs(sub, tokens.slice(2));
    if (!args || nexPoolArgsError(sub, args)) return null;
    return { bin, subcommand: sub, tokens, fileArgs: [] };
  }
  if (sub === "secret") {
    const parsedSecret = parseNexSecretArgs(tokens.slice(2));
    if (!parsedSecret.ok) return null;
    return {
      bin,
      subcommand: parsedSecret.sub ? `secret ${parsedSecret.sub}` : "secret",
      tokens,
      fileArgs: parsedSecret.fileArgs,
    };
  }
  if (sub === "todo") {
    const parsedTodo = parseNexTodoArgs(tokens.slice(2));
    if (!parsedTodo.ok) return null;
    return {
      bin,
      subcommand: parsedTodo.sub ? `todo ${parsedTodo.sub}` : "todo",
      tokens,
      fileArgs: parsedTodo.fileArgs,
    };
  }
  if (sub === "find") {
    const args = tokens.slice(2);
    if (args[0] === "--open" || args[0] === "--source") args.shift();
    if (args.some(arg => arg.startsWith("-") && !["--json", "--help", "-h"].includes(arg))) return null;
    return { bin, subcommand: "find", tokens, fileArgs: [] };
  }
  if (sub === "memory") {
    const parsedMemory = parseNexMemoryArgs(tokens.slice(2));
    if (!parsedMemory.ok) return null;
    return {
      bin,
      subcommand: parsedMemory.sub ? `memory ${parsedMemory.sub}` : "memory",
      tokens,
      fileArgs: parsedMemory.fileArgs,
    };
  }
  if (sub === "kb") {
    const parsedKb = parseNexKbArgs(tokens.slice(2));
    if (!parsedKb.ok) return null;
    return {
      bin,
      subcommand: parsedKb.sub ? `kb ${parsedKb.sub}` : "kb",
      tokens,
      fileArgs: parsedKb.fileArgs,
    };
  }
  if (sub === "message") {
    const parsed = parseNexMessageArgs(tokens.slice(2));
    if (!parsed) return null;
    // Only the CLI reads the file. Ask mode still checks its resolved workspace path.
    if ("text" in parsed && nexMessageArgsError({ target: parsed.target, text: parsed.text })) return null;
    return { bin, subcommand: sub, tokens, fileArgs: "file" in parsed ? [parsed.file] : [] };
  }
  if (sub === "board") {
    const parsedBoard = parseNexBoardArgs(tokens.slice(2));
    if (!parsedBoard.ok) return null;
    // Bare `[...]` brackets can expand as a shell glob before reaching the CLI.
    for (let i = 2; i < tokens.length; i++) {
      const tok = tokens[i]!;
      if (tok === "--refs") {
        const val = tokens[i + 1];
        const raw = rawTokens[i + 1];
        if (val === undefined || (raw !== `'${val}'` && raw !== `"${val}"`)) return null;
        i++;
      } else if (tok.startsWith("--refs=")) {
        const val = tok.slice("--refs=".length);
        const raw = rawTokens[i];
        if (raw !== `--refs='${val}'` && raw !== `--refs="${val}"`) return null;
      }
    }
    return {
      bin,
      subcommand: parsedBoard.sub ? `board ${parsedBoard.sub}` : "board",
      tokens,
      fileArgs: parsedBoard.fileArgs,
    };
  }
  if (sub !== "--help" && sub !== "-h" && !isCliTeamCommand(sub)) {
    return null;
  }

  const fileArgs: string[] = [];
  let cwdArg: string | undefined;
  let deviceArg: string | undefined;
  let accountArg: string | undefined;
  let inArg: string | undefined;
  let sendMode: "steer" | "queue" | undefined;
  const scopedFlags = new Set<string>();
  for (let i = 2; i < tokens.length; i++) {
    const tok = tokens[i]!;
    if (tok === "-h") continue;
    if (tok.startsWith("--")) {
      const eq = tok.indexOf("=");
      const name = eq > 2 ? tok.slice(2, eq) : tok.slice(2);
      if (!name) return null;
      if (eq < 0 && TEAM_PURE_BOOL_FLAGS.has(name)) continue;
      if (name === "steer" || name === "queue") {
        if (sub !== "send" || eq >= 0 || sendMode !== undefined) return null;
        sendMode = name;
        continue;
      }
      if (name === "file") {
        const value = eq > 2 ? tok.slice(eq + 1) : tokens[++i];
        if (!value || (eq < 0 && value.startsWith("--"))) return null;
        fileArgs.push(value);
      } else if (name === "cwd") {
        if (sub !== "start" || cwdArg !== undefined) return null;
        const value = eq > 2 ? tok.slice(eq + 1) : tokens[++i];
        if (!value || value !== value.trim() || (eq < 0 && value.startsWith("--"))) return null;
        cwdArg = value;
      } else if (name === "device") {
        if ((sub !== "start" && sub !== "agents" && sub !== "models" && sub !== "wake") || deviceArg !== undefined) return null;
        const value = eq > 2 ? tok.slice(eq + 1) : tokens[++i];
        if (!value || !value.trim() || (eq < 0 && value.startsWith("--"))) return null;
        deviceArg = value;
      } else if (name === "account") {
        if ((sub !== "start" && sub !== "models") || accountArg !== undefined) return null;
        const value = eq > 2 ? tok.slice(eq + 1) : tokens[++i];
        if (!value || !value.trim() || (eq < 0 && value.startsWith("--"))) return null;
        accountArg = value;
      } else if (name === "in") {
        if (sub !== "start" || inArg !== undefined) return null;
        const value = eq > 2 ? tok.slice(eq + 1) : tokens[++i];
        if (!value || value !== value.trim() || (eq < 0 && value.startsWith("--"))) return null;
        inArg = value;
      } else if (name === "area" || name === "reuse") {
        if (sub !== "start" || scopedFlags.has(name)) return null;
        scopedFlags.add(name);
        const value = eq > 2 ? tok.slice(eq + 1) : tokens[++i];
        if (!value || value.startsWith("--") || nexPoolArgsError(sub, { [name]: value })) return null;
      } else if (["run-title", "review", "review-model", "review-effort", "review-rounds", "assignment", "verdict"].includes(name)) {
        if (scopedFlags.has(name)) return null;
        scopedFlags.add(name);
        const allowed = name === "assignment" ? ["report", "decide"] : name === "verdict" ? ["report"]
          : name === "review-rounds" || name === "run-title" ? ["start"] : ["start", "decide"];
        if (!allowed.includes(sub)) return null;
        const value = eq > 2 ? tok.slice(eq + 1) : tokens[++i];
        if (!value?.trim() || value.startsWith("--") || (name === "review-rounds" && !/^[1-5]$/.test(value))) return null;
        if (name === "verdict" && !["pass", "fail"].includes(value)) return null;
      } else if (name === "findings") {
        if (sub !== "report") return null;
        const prefix = eq > 2 ? "--findings=" : "";
        const value = prefix ? tok.slice(prefix.length) : tokens[++i];
        if (!value) return null;
        const parsed = parseNexFindingsArg(value);
        if (parsed === null) return null;
        if (typeof parsed === "string") {
          fileArgs.push(parsed);
        } else {
          // Bare brackets can expand as a shell glob instead of reaching the CLI as an array.
          const raw = rawTokens[i];
          if (raw !== `${prefix}'${value}'` && raw !== `${prefix}"${value}"`) return null;
        }
      } else if (TEAM_PURE_VALUE_FLAGS.has(name)) {
        if (eq < 0) {
          const value = tokens[++i];
          if (value === undefined) return null;
        }
      } else {
        return null;
      }
    } else if (tok.startsWith("-")) {
      return null;
    }
  }
  return {
    bin,
    subcommand: sub,
    tokens,
    fileArgs,
    ...(cwdArg !== undefined ? { cwdArg } : {}),
    ...(deviceArg !== undefined ? { deviceArg } : {}),
    ...(inArg !== undefined ? { inArg } : {}),
  };
}

/** Returns true ONLY for a single standalone `nex <subcommand> [args...]` invocation
 * with balanced quotes and zero shell metacharacters. Never approves chained commands. */
export function isPureNexCommand(command: unknown): boolean {
  return parsePureNexCommand(command) !== null;
}

// ---------------------------------------------------------------------------
// Direct agent-CLI bypass detector (shared by Claude PreToolUse & PATH guard shims)

export type GuardedTeamEngine = "claude" | "codex" | "agy";
export const GUARDED_TEAM_ENGINES: readonly GuardedTeamEngine[] = ["claude", "codex", "agy"];

const SAFE_DIRECT_COMMON_FIRST = new Set(["--version", "-V", "--help", "-h", "help", "version"]);
const SAFE_DIRECT_SUBCOMMANDS: Record<GuardedTeamEngine, ReadonlySet<string>> = {
  claude: new Set(["-v", "mcp", "plugin", "plugins", "doctor", "config", "update", "install", "setup-token", "auth", "login", "logout", "migrate-installer"]),
  codex: new Set(["login", "logout", "auth", "mcp", "mcp-server", "app-server", "completion", "features", "debug"]),
  agy: new Set(["-v", "acp", "auth", "login", "logout", "account", "accounts", "models", "config", "doctor", "mcp", "update", "version"]),
};

/** Returns true ONLY when invoking a guarded agent CLI with non-delegation
 * inspection/protocol/admin arguments (never a prompt, exec, resume, or piped run). */
export function isSafeDirectAgentCliArgs(engine: GuardedTeamEngine, args: readonly string[]): boolean {
  if (args.length === 0) return false;
  const first = args[0]!;
  if (SAFE_DIRECT_COMMON_FIRST.has(first)) return true;
  if (SAFE_DIRECT_SUBCOMMANDS[engine].has(first.toLowerCase())) return true;
  return false;
}

export function directAgentCliBypassError(engine: GuardedTeamEngine, isWorker = false): string {
  if (isWorker) {
    return `[NexBot] 当前会话是协作工人，禁止在终端直接调用 ${engine} CLI。请只完成分配给你的任务；如需主会话协助，请运行 \`nex ask\` 或 \`nex escalate\`。`;
  }
  return `[NexBot] 当前在 NexBot 托管会话中，禁止绕过协作模式直接调用 ${engine} CLI（直接调用不会建立父子关联，也不会自动回传结果）。请先运行 \`nex guide\`，再使用 \`nex start ${engine}\`（或 MCP 工具 \`nex_start\`）派发协作工人；跨仓库或已有工作树可用 \`--cwd <绝对路径>\`，多轮评审请用 \`nex send <工人名>\` 复用已有工人。`;
}

function splitCommandSegments(input: string): string[][] {
  const segments: string[][] = [];
  let tokens: string[] = [];
  let current = "";
  let quote: "'" | '"' | null = null;
  const pushToken = () => {
    if (current) {
      tokens.push(current);
      current = "";
    }
  };
  const pushSegment = () => {
    pushToken();
    if (tokens.length > 0) {
      segments.push(tokens);
      tokens = [];
    }
  };
  for (let i = 0; i < input.length; i++) {
    const ch = input[i]!;
    if (quote) {
      if (ch === "\\" && quote === '"' && i + 1 < input.length) {
        const next = input[i + 1]!;
        if (next === '"' || next === "\\") {
          current += next;
          i++;
          continue;
        }
      }
      if (ch === quote) quote = null;
      else current += ch;
      continue;
    }
    if (ch === "'" || ch === '"') {
      quote = ch;
      continue;
    }
    if (ch === ";" || ch === "\n" || ch === "\r") {
      pushSegment();
      continue;
    }
    if (ch === "|") {
      if (input[i + 1] === "|") i++;
      pushSegment();
      continue;
    }
    if (ch === "&") {
      if (input[i + 1] === "&") {
        i++;
        pushSegment();
        continue;
      }
      // Preserve shell redirections (`2>&1`, `<&0`, `&>file`), while splitting on Bash/cmd `&`
      // command separators and PowerShell's call operator `&`.
      const prev = i > 0 ? input[i - 1] : "";
      const next = i + 1 < input.length ? input[i + 1] : "";
      if (prev === ">" || prev === "<" || next === ">") {
        current += ch;
        continue;
      }
      pushSegment();
      continue;
    }
    if (ch === "$" && input[i + 1] === "(") {
      pushSegment();
      i++;
      continue;
    }
    if (ch === "(" || ch === ")" || ch === "`") {
      pushSegment();
      continue;
    }
    if (/\s/.test(ch)) {
      pushToken();
      continue;
    }
    current += ch;
  }
  // Flush even if a long command was truncated mid-quote before reaching the hook.
  pushSegment();
  return segments;
}

/** Extracts `$(...)` and backtick command substitutions embedded inside double-quoted strings. */
function extractDoubleQuotedSubstitutions(input: string): string[] {
  const found: string[] = [];
  let quote: "'" | '"' | null = null;
  for (let i = 0; i < input.length; i++) {
    const ch = input[i]!;
    if (quote === "'") {
      if (ch === "'") quote = null;
      continue;
    }
    if (quote === '"') {
      if (ch === "\\" && i + 1 < input.length) {
        i++;
        continue;
      }
      if (ch === '"') {
        quote = null;
        continue;
      }
      if (ch === "$" && input[i + 1] === "(") {
        const start = i + 2;
        let depth = 1;
        let j = start;
        let innerQuote: "'" | '"' | null = null;
        while (j < input.length && depth > 0) {
          const c = input[j]!;
          if (innerQuote) {
            if (c === "\\" && innerQuote === '"' && j + 1 < input.length) {
              j += 2;
              continue;
            }
            if (c === innerQuote) innerQuote = null;
          } else if (c === "'" || c === '"') {
            innerQuote = c;
          } else if (c === "(") {
            depth++;
          } else if (c === ")") {
            depth--;
          }
          j++;
        }
        const inner = depth === 0 ? input.slice(start, j - 1) : input.slice(start);
        if (inner.trim()) found.push(inner);
        i = j - 1;
        continue;
      }
      if (ch === "`") {
        const start = i + 1;
        let j = start;
        while (j < input.length) {
          if (input[j] === "\\" && j + 1 < input.length) {
            j += 2;
            continue;
          }
          if (input[j] === "`") break;
          j++;
        }
        const inner = input.slice(start, j);
        if (inner.trim()) found.push(inner);
        i = j;
        continue;
      }
      continue;
    }
    if (ch === "'" || ch === '"') quote = ch;
  }
  return found;
}

function commandBasename(token: string): string {
  const normalized = token.replace(/\\/g, "/");
  const idx = normalized.lastIndexOf("/");
  const base = (idx >= 0 ? normalized.slice(idx + 1) : normalized).toLowerCase();
  return base.replace(/\.(?:exe|cmd|bat|ps1)$/i, "");
}

const ENV_ASSIGN_RE = /^[A-Za-z_][A-Za-z0-9_]*=/;
const SHELL_WRAPPER_BINS = new Set(["bash", "sh", "zsh", "dash", "pwsh", "powershell", "cmd"]);
const SHELL_PREFIX_KEYWORDS = new Set(["if", "then", "elif", "else", "do", "while", "until", "!", "{", "}"]);
const SIMPLE_PREFIX_WRAPPERS = new Set(["&", ".", "command", "exec", "nohup", "call", "time"]);
const STANDALONE_REDIR_RE = /^(?:\d?[<>]|>>|\d?>>|&>|&>>|>\| |<>)$/.source.replace(" ", "");
const STANDALONE_REDIR_TOKEN_RE = new RegExp(STANDALONE_REDIR_RE);
const ATTACHED_REDIR_TOKEN_RE = /^(?:\d?>[>&]?|\d?>>|&>>?|\d?<).+/;
const SUDO_VALUE_FLAGS = new Set(["-u", "--user", "-g", "--group", "-h", "--host", "-p", "--prompt", "-r", "--role", "-t", "--type", "-C", "--close-from", "-T", "--command-timeout"]);

function detectShellWrapperBypass(bin: string, rest: readonly string[], depth: number): { engine: GuardedTeamEngine } | null {
  if (depth >= 2 || !SHELL_WRAPPER_BINS.has(bin)) return null;
  const joinsRemaining = bin === "cmd" || bin === "pwsh" || bin === "powershell";
  for (let j = 0; j < rest.length - 1; j++) {
    const flag = rest[j]!.toLowerCase();
    if (flag === "-c" || flag === "/c" || flag === "/k" || flag === "-command" || flag === "-lc" || flag === "-ic") {
      const innerText = joinsRemaining ? rest.slice(j + 1).join(" ") : rest[j + 1]!;
      const inner = detectDirectAgentCliBypass(innerText, depth + 1);
      if (inner) return inner;
      break;
    }
  }
  return null;
}

function detectStartProcessBypass(rest: readonly string[], depth: number): { engine: GuardedTeamEngine } | null {
  let filePath: string | null = null;
  const procArgs: string[] = [];
  const startProcValueFlags = new Set([
    "-workingdirectory",
    "-verb",
    "-windowstyle",
    "-redirectstandardoutput",
    "-redirectstandarderror",
    "-redirectstandardinput",
    "-credential",
  ]);
  const startProcBoolFlags = new Set(["-wait", "-nonewwindow", "-passthru", "-loaduserprofile", "-usenewwindow"]);
  const stripArgCommas = (tok: string): string => tok.replace(/^,+|,+$/g, "");
  for (let i = 0; i < rest.length; i++) {
    const tok = rest[i]!;
    const lower = tok.toLowerCase();
    if ((lower === "-filepath" || lower === "-f") && i + 1 < rest.length) {
      filePath = rest[++i]!;
      continue;
    }
    if (lower === "-argumentlist" || lower === "-args") {
      // PowerShell `-ArgumentList` accepts comma-separated string arrays like `'-Command', 'C:\path\agy.exe review'`.
      while (i + 1 < rest.length) {
        const next = rest[i + 1]!;
        const nextLower = next.toLowerCase();
        if (nextLower === "-filepath" || nextLower === "-f" || startProcValueFlags.has(nextLower) || startProcBoolFlags.has(nextLower)) {
          break;
        }
        i++;
        const cleaned = stripArgCommas(next).trim();
        if (cleaned) procArgs.push(cleaned);
      }
      continue;
    }
    if (lower.startsWith("-")) {
      if (startProcValueFlags.has(lower) && i + 1 < rest.length) i++;
      continue;
    }
    const cleaned = stripArgCommas(tok).trim();
    if (!cleaned) continue;
    if (!filePath) filePath = cleaned;
    else procArgs.push(cleaned);
  }
  if (!filePath) return null;
  const bin = commandBasename(filePath);
  if (bin === "claude" || bin === "codex" || bin === "agy") {
    const flatArgs = procArgs.flatMap((entry) => entry.split(/\s+/).filter(Boolean));
    return isSafeDirectAgentCliArgs(bin, flatArgs) ? null : { engine: bin };
  }
  if (depth < 2 && SHELL_WRAPPER_BINS.has(bin)) {
    const wrapped = detectShellWrapperBypass(bin, procArgs, depth);
    if (wrapped) return wrapped;
    // Also inspect `-ArgumentList` passed as a single combined string (e.g. `"-Command C:\path\agy.exe review"`).
    if (procArgs.length > 0) {
      const reparsed = splitCommandSegments(procArgs.join(" "))[0] ?? [];
      const fromCombined = detectShellWrapperBypass(bin, reparsed, depth);
      if (fromCombined) return fromCombined;
    }
  }
  return null;
}

function detectBypassInTokens(tokens: readonly string[], depth: number): { engine: GuardedTeamEngine } | null {
  let i = 0;
  while (i < tokens.length) {
    const tok = tokens[i]!;
    const lower = tok.toLowerCase();
    if (SIMPLE_PREFIX_WRAPPERS.has(lower) || SHELL_PREFIX_KEYWORDS.has(lower)) {
      i++;
      continue;
    }
    if (STANDALONE_REDIR_TOKEN_RE.test(tok)) {
      i += 2;
      continue;
    }
    if (ATTACHED_REDIR_TOKEN_RE.test(tok)) {
      i++;
      continue;
    }
    if (ENV_ASSIGN_RE.test(tok)) {
      i++;
      continue;
    }
    if (lower === "env") {
      i++;
      while (i < tokens.length) {
        const next = tokens[i]!;
        if (next === "-u" || next === "--unset" || next === "-C" || next === "--chdir") {
          i += 2;
          continue;
        }
        if (next.startsWith("-") || ENV_ASSIGN_RE.test(next)) {
          i++;
          continue;
        }
        break;
      }
      continue;
    }
    if (lower === "sudo" || lower === "doas") {
      i++;
      while (i < tokens.length) {
        const next = tokens[i]!;
        if (next === "--") {
          i++;
          break;
        }
        if (SUDO_VALUE_FLAGS.has(next)) {
          i += 2;
          continue;
        }
        if (next.startsWith("-") || ENV_ASSIGN_RE.test(next)) {
          i++;
          continue;
        }
        break;
      }
      continue;
    }
    if (lower === "nice") {
      i++;
      while (i < tokens.length) {
        const next = tokens[i]!;
        if (next === "-n" || next === "--adjustment") {
          i += 2;
          continue;
        }
        if (next.startsWith("-")) {
          i++;
          continue;
        }
        break;
      }
      continue;
    }
    if (lower === "stdbuf") {
      i++;
      while (i < tokens.length) {
        const next = tokens[i]!;
        if (next === "-i" || next === "-o" || next === "-e") {
          i += 2;
          continue;
        }
        if (next.startsWith("-")) {
          i++;
          continue;
        }
        break;
      }
      continue;
    }
    if (lower === "start") {
      i++;
      while (i < tokens.length && tokens[i]!.startsWith("/")) {
        i++;
      }
      continue;
    }
    if (lower === "timeout") {
      i++;
      while (i < tokens.length) {
        const next = tokens[i]!;
        if (next === "-k" || next === "-s" || next === "--kill-after" || next === "--signal") {
          i += 2;
          continue;
        }
        if (next.startsWith("-")) {
          i++;
          continue;
        }
        if (/^\d+(?:\.\d+)?[smhd]?$/i.test(next)) {
          i++;
          break;
        }
        break;
      }
      continue;
    }
    break;
  }
  if (i >= tokens.length) return null;
  const bin = commandBasename(tokens[i]!);
  const rest = tokens.slice(i + 1);
  if (bin === "claude" || bin === "codex" || bin === "agy") {
    return isSafeDirectAgentCliArgs(bin, rest) ? null : { engine: bin };
  }
  if (bin === "start-process" || bin === "saps") {
    return detectStartProcessBypass(rest, depth);
  }
  if (depth < 2 && (bin === "eval" || bin === "iex" || bin === "invoke-expression") && rest.length > 0) {
    return detectDirectAgentCliBypass(rest.join(" "), depth + 1);
  }
  if (depth < 2 && SHELL_WRAPPER_BINS.has(bin)) {
    const inner = detectShellWrapperBypass(bin, rest, depth);
    if (inner) return inner;
  }
  return null;
}

/** Detects a shell command attempting to directly invoke `claude`, `codex`, or `agy`
 * for prompting/review/delegation instead of going through `nex start`. Safe for
 * long or truncated commands. */
export function detectDirectAgentCliBypass(command: unknown, depth = 0): { engine: GuardedTeamEngine } | null {
  if (typeof command !== "string" || !command.trim() || depth > 2) return null;
  for (const segment of splitCommandSegments(command)) {
    const hit = detectBypassInTokens(segment, depth);
    if (hit) return hit;
  }
  if (depth < 2) {
    for (const sub of extractDoubleQuotedSubstitutions(command)) {
      const hit = detectDirectAgentCliBypass(sub, depth + 1);
      if (hit) return hit;
    }
  }
  return null;
}

// ---------------------------------------------------------------------------
// Wire parsers (no runtime import from cli-agents.ts to avoid circular deps)

const ENGINES: readonly CliEngine[] = ["claude", "codex", "zcode", "agy", "pi"];
const PERMISSION_MODES: readonly CliPermissionMode[] = ["full", "ask", "edits", "plan", "auto", "readonly"];
const DEVICE_ID_RE = /^[A-Za-z0-9][A-Za-z0-9._-]{0,127}$/;
const NATIVE_ID_RE = /^[A-Za-z0-9][A-Za-z0-9._=-]{0,199}$/;
const WORKER_NAME_RE = /^[a-z0-9][a-z0-9._-]{0,63}$/;
const RUN_ID_RE = /^[A-Za-z0-9][A-Za-z0-9._-]{0,127}$/;

function asRecord(value: unknown): Record<string, unknown> | null {
  return value && typeof value === "object" && !Array.isArray(value) ? value as Record<string, unknown> : null;
}

function isEngine(value: unknown): value is CliEngine {
  return typeof value === "string" && (ENGINES as readonly string[]).includes(value);
}

function isKey(value: unknown): value is CliSessionKey {
  if (typeof value !== "string") return false;
  const first = value.indexOf(":");
  if (first < 1) return false;
  const second = value.indexOf(":", first + 1);
  if (second <= first + 1) return false;
  const deviceId = value.slice(0, first);
  const engine = value.slice(first + 1, second);
  const nativeId = value.slice(second + 1);
  return DEVICE_ID_RE.test(deviceId) && isEngine(engine) && NATIVE_ID_RE.test(nativeId);
}

function isRef(value: unknown): value is CliSessionRef {
  if (typeof value !== "string") return false;
  const colon = value.indexOf(":");
  if (colon < 1) return false;
  const engine = value.slice(0, colon);
  const nativeId = value.slice(colon + 1);
  return isEngine(engine) && NATIVE_ID_RE.test(nativeId);
}

function parseContext(value: unknown): CliContextUsage | undefined {
  const row = asRecord(value);
  if (!row || typeof row.used !== "number" || !Number.isFinite(row.used) || row.used <= 0) return undefined;
  const window = typeof row.window === "number" && Number.isFinite(row.window) && row.window > 0 ? row.window : undefined;
  return { used: row.used, ...(window ? { window } : {}) };
}

function validLinkId(value: unknown): value is string {
  return typeof value === "string" && value.length > 0 && value.length <= 128 && value.trim() === value;
}

function parseWorkerStats(value: unknown): CliTeamWorkerStats | undefined {
  const row = asRecord(value);
  if (!row) return undefined;
  const count = (n: unknown): n is number => typeof n === "number" && Number.isSafeInteger(n) && n >= 0;
  const stats: CliTeamWorkerStats = {};
  if (count(row.elapsedMs)) stats.elapsedMs = row.elapsedMs;
  if (count(row.tokens)) stats.tokens = row.tokens;
  if (row.gitUnavailable === true) stats.gitUnavailable = true;
  const changes = asRecord(row.changes);
  if (changes && count(changes.files) && count(changes.added) && count(changes.removed)) {
    const committed = asRecord(changes.committed);
    stats.changes = {
      files: changes.files, added: changes.added, removed: changes.removed,
      ...(count(changes.untracked) && { untracked: changes.untracked }),
      ...(changes.incomplete === true && { incomplete: true }),
      ...(committed && count(committed.files) && count(committed.added) && count(committed.removed)
        && { committed: { files: committed.files, added: committed.added, removed: committed.removed } }),
    };
  }
  return Object.keys(stats).length ? stats : undefined;
}

function parsePendingRequest(value: unknown): CliTeamPendingRequest | undefined {
  const row = asRecord(value);
  if (!row || typeof row.id !== "string" || !row.id || row.id.length > 128 ||
    typeof row.tool !== "string" || typeof row.summary !== "string" ||
    (row.kind !== "permission" && row.kind !== "question" && row.kind !== "secret-fill" && row.kind !== "secret-reveal")) return undefined;
  return {
    id: row.id,
    kind: row.kind,
    tool: row.tool.slice(0, 200),
    summary: row.summary.slice(0, 2048),
    ...(row.kind === "question" && row.trust === true ? { trust: true } : {}),
  };
}

export function parseTeamWorker(value: unknown): CliTeamWorkerView | null {
  const row = asRecord(value);
  if (!row || typeof row.id !== "string" || typeof row.runId !== "string" || typeof row.name !== "string" || !isEngine(row.engine)) {
    return null;
  }
  const status = typeof row.status === "string" && (CLI_TEAM_WORKER_STATUSES as readonly string[]).includes(row.status)
    ? row.status as CliTeamWorkerStatus
    : "stopped";
  const permissions = typeof row.permissions === "string" && (PERMISSION_MODES as readonly string[]).includes(row.permissions)
    ? row.permissions as CliPermissionMode
    : "full";
  const context = parseContext(row.context);
  const stats = parseWorkerStats(row.stats);
  const pendingRequest = parsePendingRequest(row.pendingRequest);
  const stop = parseStopReason(row.stop);
  const workerName = (candidate: unknown): string | undefined =>
    typeof candidate === "string" && candidate.length > 0 && candidate.length <= 64 && candidate.trim() === candidate && !/[\p{Cc}\p{Zl}\p{Zp}]/u.test(candidate)
      ? candidate : undefined;
  const handedTo = workerName(row.handedTo);
  const takenFrom = workerName(row.takenFrom);
  const canHandoff = typeof row.canHandoff === "boolean" ? row.canHandoff : undefined;
  return {
    ...teamReviewView(row),
    id: row.id.slice(0, 128),
    runId: row.runId.slice(0, 128),
    ...(validLinkId(row.taskId) ? { taskId: row.taskId } : {}),
    ...(validLinkId(row.dispatchId) ? { dispatchId: row.dispatchId } : {}),
    name: row.name.slice(0, 64),
    engine: row.engine,
    ...(typeof row.deviceId === "string" && row.deviceId.trim() && !/\p{Cc}/u.test(row.deviceId) ? { deviceId: row.deviceId.trim().slice(0, 128) } : {}),
    sessionKey: isKey(row.sessionKey) ? row.sessionKey : null,
    cwd: typeof row.cwd === "string" ? row.cwd.slice(0, 4096) : "",
    ...(typeof row.role === "string" && row.role.trim() ? { role: row.role.trim().slice(0, 40) } : {}),
    title: typeof row.title === "string" && row.title.trim() ? row.title.trim().slice(0, 200) : row.name.slice(0, 64),
    permissions,
    ...(typeof row.model === "string" && row.model.trim() ? { model: row.model.trim().slice(0, 200) } : {}),
    status,
    ...(stop ? { stop } : {}),
    ...(handedTo ? { handedTo } : {}),
    ...(takenFrom ? { takenFrom } : {}),
    ...(canHandoff !== undefined ? { canHandoff } : {}),
    ...(pendingRequest ? { pendingRequest } : {}),
    ...(row.unused === true ? { unused: true } : {}),
    ...(typeof row.summary === "string" && row.summary.trim() ? { summary: row.summary.trim().slice(0, 2000) } : {}),
    ...(typeof row.findingsCount === "number" && Number.isFinite(row.findingsCount) && row.findingsCount >= 0 ? { findingsCount: Math.round(row.findingsCount) } : {}),
    ...(typeof row.unreadCount === "number" && Number.isFinite(row.unreadCount) && row.unreadCount >= 0 ? { unreadCount: Math.round(row.unreadCount) } : {}),
    ...(context ? { context } : {}),
    ...(stats ? { stats } : {}),
    ...(stop ? { stop } : {}),
    ...(workerName(row.handedTo) ? { handedTo: workerName(row.handedTo) } : {}),
    ...(workerName(row.takenFrom) ? { takenFrom: workerName(row.takenFrom) } : {}),
    ...(typeof row.canHandoff === "boolean" ? { canHandoff: row.canHandoff } : {}),
    createdAt: typeof row.createdAt === "number" && Number.isFinite(row.createdAt) ? row.createdAt : 0,
    updatedAt: typeof row.updatedAt === "number" && Number.isFinite(row.updatedAt) ? row.updatedAt : 0,
  };
}

export function parseTeamRun(value: unknown): CliTeamRunView | null {
  const row = asRecord(value);
  if (!row || typeof row.id !== "string" || !isKey(row.leadKey)) return null;
  const status = typeof row.status === "string" && (CLI_TEAM_RUN_STATUSES as readonly string[]).includes(row.status)
    ? row.status as CliTeamRunStatus
    : "finished";
  const workers = Array.isArray(row.workers)
    ? row.workers.map(parseTeamWorker).filter((entry): entry is CliTeamWorkerView => entry !== null)
    : [];
  if (row.dispatchId !== undefined && !validLinkId(row.dispatchId)) return null;
  for (const worker of workers) {
    if ((worker.taskId || row.dispatchId) && worker.runId !== row.id) return null;
    if (worker.dispatchId && worker.dispatchId !== row.dispatchId) return null;
    if (row.dispatchId) worker.dispatchId = row.dispatchId;
  }
  return {
    id: row.id.slice(0, 128),
    ...(validLinkId(row.dispatchId) ? { dispatchId: row.dispatchId } : {}),
    leadKey: row.leadKey,
    title: typeof row.title === "string" && row.title.trim() ? row.title.trim().slice(0, 200) : "协作",
    status,
    limit: teamWorkerLimit(row.limit),
    ...(typeof row.limitHit === "string" && row.limitHit.trim() ? { limitHit: row.limitHit.trim().slice(0, 300) } : {}),
    ...(typeof row.heldCount === "number" && Number.isFinite(row.heldCount) && row.heldCount > 0 ? { heldCount: Math.round(row.heldCount) } : {}),
    ...(typeof row.summary === "string" && row.summary.trim() ? { summary: row.summary.trim().slice(0, 4000) } : {}),
    workers,
    createdAt: typeof row.createdAt === "number" && Number.isFinite(row.createdAt) ? row.createdAt : 0,
    updatedAt: typeof row.updatedAt === "number" && Number.isFinite(row.updatedAt) ? row.updatedAt : 0,
    ...(typeof row.finishedAt === "number" && Number.isFinite(row.finishedAt) ? { finishedAt: row.finishedAt } : {}),
  };
}

export function parseTeamRuns(value: unknown): CliTeamRunView[] {
  return Array.isArray(value) ? value.slice(0, 500).map(parseTeamRun).filter((entry): entry is CliTeamRunView => entry !== null) : [];
}

export function parseTeamSettings(value: unknown): CliTeamSettings {
  const row = asRecord(value);
  if (!row) return { ...DEFAULT_TEAM_SETTINGS, defaultPermissions: { ...DEFAULT_TEAM_SETTINGS.defaultPermissions }, limits: { ...DEFAULT_TEAM_SETTINGS.limits } };
  const dispatchMode = typeof row.dispatchMode === "string" && (CLI_TEAM_DISPATCH_MODES as readonly string[]).includes(row.dispatchMode)
    ? row.dispatchMode as CliTeamDispatchMode
    : DEFAULT_TEAM_SETTINGS.dispatchMode;
  const maxWorkers = teamWorkerLimit(row.maxWorkers);
  const allowNexInAsk = typeof row.allowNexInAsk === "boolean"
    ? row.allowNexInAsk
    : typeof row.allowNexagentInAsk === "boolean"
      ? row.allowNexagentInAsk
      : DEFAULT_TEAM_SETTINGS.allowNexInAsk;
  const networkProxy = typeof row.networkProxy === "string" && (CLI_NETWORK_PROXY_MODES as readonly string[]).includes(row.networkProxy)
    ? row.networkProxy as CliNetworkProxyMode
    : DEFAULT_TEAM_SETTINGS.networkProxy;
  const parseEngineList = (input: unknown, fallback: CliEngine[]) =>
    Array.isArray(input) ? [...new Set(input.filter((item): item is CliEngine => isEngine(item)))] : [...fallback];
  const installedEngines = parseEngineList(row.installedEngines, DEFAULT_TEAM_SETTINGS.installedEngines);
  const enabledEngines = parseEngineList(row.enabledEngines, installedEngines);
  const permsInput = asRecord(row.defaultPermissions);
  const defaultPermissions: Partial<Record<CliEngine, CliPermissionMode | "default">> = {};
  for (const engine of ENGINES) {
    const raw = permsInput?.[engine];
    if (raw === "default" || (typeof raw === "string" && (PERMISSION_MODES as readonly string[]).includes(raw))) {
      defaultPermissions[engine] = raw === "auto" ? "ask" : raw as CliPermissionMode | "default";
    }
  }
  const script = typeof row.script === "string"
    ? row.script.replace(/\r\n?/g, "\n").slice(0, MAX_TEAM_SCRIPT_CHARS)
    : DEFAULT_TEAM_SETTINGS.script;
  const limitsRow = asRecord(row.limits);
  return {
    dispatchMode,
    maxWorkers,
    allowNexInAsk,
    networkProxy,
    enabledEngines,
    installedEngines,
    defaultPermissions,
    script,
    limits: {
      mailPerHour: typeof limitsRow?.mailPerHour === "number" && Number.isFinite(limitsRow.mailPerHour) ? Math.max(1, Math.round(limitsRow.mailPerHour)) : DEFAULT_TEAM_SETTINGS.limits.mailPerHour,
      idlePauseHours: typeof limitsRow?.idlePauseHours === "number" && Number.isFinite(limitsRow.idlePauseHours) ? Math.max(1, Math.round(limitsRow.idlePauseHours)) : DEFAULT_TEAM_SETTINGS.limits.idlePauseHours,
      circuitBreakerFailures: typeof limitsRow?.circuitBreakerFailures === "number" && Number.isFinite(limitsRow.circuitBreakerFailures) ? Math.max(1, Math.round(limitsRow.circuitBreakerFailures)) : DEFAULT_TEAM_SETTINGS.limits.circuitBreakerFailures,
    },
  };
}

export function isTeamBindingId(value: unknown): value is string {
  return validLinkId(value) && !/[\s\p{Cc}]/u.test(value);
}

export function parseTeamStartMeta(value: unknown): CliTeamStartMeta | null {
  const row = asRecord(value);
  if (!row || typeof row.runId !== "string" || !RUN_ID_RE.test(row.runId)) return null;
  if (typeof row.workerName !== "string" || !WORKER_NAME_RE.test(row.workerName)) return null;
  const role = typeof row.role === "string" && row.role.trim() ? row.role.trim().slice(0, 40) : undefined;
  const title = typeof row.title === "string" && row.title.trim() ? row.title.trim().slice(0, 200) : undefined;
  const leadRef = row.leadRef !== undefined ? (isRef(row.leadRef) ? row.leadRef : null) : undefined;
  if (leadRef === null) return null;
  if (row.dispatchId !== undefined && !validLinkId(row.dispatchId)) return null;
  if (row.taskId !== undefined && !validLinkId(row.taskId)) return null;
  let resume: CliTeamStartMeta["resume"];
  if (row.resume !== undefined) {
    const source = asRecord(row.resume);
    if (!source) return null;
    const { ref, sourceRunId, bindingId, checkpointAt } = source;
    // A pending launch alias cannot identify an existing native Codex thread.
    if (!isRef(ref) || !ref.startsWith("codex:") || ref.startsWith("codex:pending-")) return null;
    if (typeof sourceRunId !== "string" || !RUN_ID_RE.test(sourceRunId) || sourceRunId === row.runId) return null;
    if (!isTeamBindingId(bindingId)) return null;
    if (typeof checkpointAt !== "number" || !Number.isSafeInteger(checkpointAt) || checkpointAt < 0) return null;
    resume = { ref, sourceRunId, bindingId, checkpointAt };
  }
  return {
    runId: row.runId,
    ...(row.dispatchId ? { dispatchId: row.dispatchId } : {}),
    ...(row.taskId ? { taskId: row.taskId } : {}),
    workerName: row.workerName,
    ...(role ? { role } : {}),
    ...(title ? { title } : {}),
    ...(leadRef ? { leadRef } : {}),
    ...(resume ? { resume } : {}),
  };
}

export function parseTeamDeviceConfig(value: unknown): CliTeamDeviceConfig | null {
  const row = asRecord(value);
  if (!row) return null;
  if (typeof row.dispatchMode !== "string" || !(CLI_TEAM_DISPATCH_MODES as readonly string[]).includes(row.dispatchMode)) return null;
  if (typeof row.allowNexInAsk !== "boolean") return null;
  const activeLeadRefs = Array.isArray(row.activeLeadRefs)
    ? [...new Set(row.activeLeadRefs.slice(0, 100).filter(isRef))]
    : undefined;
  const activeWorkerRefs = Array.isArray(row.activeWorkerRefs)
    ? [...new Set(row.activeWorkerRefs.slice(0, 200).filter(isRef))]
    : undefined;
  const activeTeamRuns = Array.isArray(row.activeTeamRuns)
    ? [...new Set(row.activeTeamRuns.slice(0, 200).filter((id): id is string => typeof id === "string" && RUN_ID_RE.test(id)))]
    : undefined;
  const networkProxy = typeof row.networkProxy === "string" && (CLI_NETWORK_PROXY_MODES as readonly string[]).includes(row.networkProxy)
    ? row.networkProxy as CliNetworkProxyMode
    : undefined;
  const crossDevice = row.crossDevice === true ? true : undefined;
  return {
    dispatchMode: row.dispatchMode as CliTeamDispatchMode,
    allowNexInAsk: row.allowNexInAsk,
    ...(networkProxy ? { networkProxy } : {}),
    ...(activeLeadRefs !== undefined ? { activeLeadRefs } : {}),
    ...(activeWorkerRefs !== undefined ? { activeWorkerRefs } : {}),
    ...(activeTeamRuns !== undefined ? { activeTeamRuns } : {}),
    ...(crossDevice ? { crossDevice } : {}),
  };
}

export function parseSharedBoardEntry(value: unknown): SharedBoardEntry | null {
  const row = asRecord(value);
  if (!row || typeof row.id !== "string" || !row.id.trim()) return null;
  if (typeof row.kind !== "string" || !(SHARED_BOARD_KINDS as readonly string[]).includes(row.kind)) return null;
  if (typeof row.summary !== "string") return null;
  if (typeof row.status !== "string" || !(SHARED_BOARD_STATUSES as readonly string[]).includes(row.status)) return null;
  if (typeof row.authorId !== "string" || !row.authorId.trim()) return null;
  if (typeof row.version !== "number" || !Number.isSafeInteger(row.version) || row.version < 0) return null;
  if (typeof row.updatedSeq !== "number" || !Number.isSafeInteger(row.updatedSeq) || row.updatedSeq < 0) return null;
  if (typeof row.updatedAt !== "number" || !Number.isFinite(row.updatedAt)) return null;

  let assigneeId: string | null | undefined;
  if (row.assigneeId === null) assigneeId = null;
  else if (typeof row.assigneeId === "string" && row.assigneeId.trim()) assigneeId = row.assigneeId;
  else if (row.assigneeId !== undefined) return null;

  let leaseUntil: number | null | undefined;
  if (row.leaseUntil === null) leaseUntil = null;
  else if (typeof row.leaseUntil === "number" && Number.isFinite(row.leaseUntil)) leaseUntil = row.leaseUntil;
  else if (row.leaseUntil !== undefined) return null;

  let refs: SharedBoardRef[] | undefined;
  if (row.refs !== undefined) {
    if (!Array.isArray(row.refs)) return null;
    refs = [];
    for (const item of row.refs) {
      const rec = asRecord(item);
      if (!rec) return null;
      if (typeof rec.kind !== "string" || !(SHARED_BOARD_REF_KINDS as readonly string[]).includes(rec.kind)) return null;
      if (typeof rec.id !== "string" || !rec.id.trim()) return null;
      refs.push({ kind: rec.kind as SharedBoardRefKind, id: rec.id });
    }
  }

  return {
    id: row.id,
    kind: row.kind as SharedBoardKind,
    summary: row.summary,
    status: row.status as SharedBoardStatus,
    authorId: row.authorId,
    ...(assigneeId !== undefined ? { assigneeId } : {}),
    version: row.version,
    updatedSeq: row.updatedSeq,
    updatedAt: row.updatedAt,
    ...(leaseUntil !== undefined ? { leaseUntil } : {}),
    ...(refs !== undefined ? { refs } : {}),
  };
}

export function parseCliTeamBoardReadResult(value: unknown): CliTeamBoardReadResult | null {
  const row = asRecord(value);
  if (!row || typeof row.boardSeq !== "number" || !Number.isSafeInteger(row.boardSeq) || row.boardSeq < 0) return null;
  if (!Array.isArray(row.entries)) return null;
  const entries: SharedBoardEntry[] = [];
  for (const item of row.entries) {
    const parsed = parseSharedBoardEntry(item);
    if (!parsed) return null;
    entries.push(parsed);
  }
  let deletedIds: string[] | undefined;
  if (row.deletedIds !== undefined) {
    if (!Array.isArray(row.deletedIds) || !row.deletedIds.every((id) => typeof id === "string" && id.length > 0)) return null;
    deletedIds = row.deletedIds;
  }
  let reset: boolean | undefined;
  if (row.reset !== undefined) {
    if (typeof row.reset !== "boolean") return null;
    reset = row.reset;
  }
  return {
    boardSeq: row.boardSeq,
    entries,
    ...(deletedIds !== undefined ? { deletedIds } : {}),
    ...(reset !== undefined ? { reset } : {}),
  };
}

export function parseCliTeamBoardWriteResult(value: unknown): CliTeamBoardWriteResult | null {
  const row = asRecord(value);
  if (!row || typeof row.boardSeq !== "number" || !Number.isSafeInteger(row.boardSeq) || row.boardSeq < 0) return null;
  let entry: SharedBoardEntry | undefined;
  if (row.entry !== undefined && row.entry !== null) {
    const parsed = parseSharedBoardEntry(row.entry);
    if (!parsed) return null;
    entry = parsed;
  }
  return {
    boardSeq: row.boardSeq,
    ...(entry !== undefined ? { entry } : {}),
  };
}
