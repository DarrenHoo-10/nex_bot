// Agent mode supervisor (design section 9, plan 7.3): reacts to the end of a
// turn on a device and, only where the user turned it on for that workspace,
// sends one fixed message, "继续", to the session. Three cases are handled:
//   retry        a transient error (overload, rate limit, network): backoff
//                15 s doubling, at most 3 in a row, rate limits wait 4x as
//                long, never longer than 30 minutes. On by default.
//   usage_limit  the error names a reset time: continue shortly after it. Off.
//   wakeup       the assistant's last text explicitly says it is waiting for a
//                stated time ("等待 10 分钟"): continue then. Off.
// The text is a constant, so nothing a session says can steer what is sent.
//
// Safety: nothing is sent when the last assistant text, the wait or the error
// mentions pushing, deploying, merging, messaging people, deleting or paying.
// Immediately before every action the session is read again: it must still be
// at the same turn, not running or waiting, have no pending request and no
// recent input from the user, and live in a nex_bot terminal or none. Anything
// else records a skip. Each turn gets at most one action row, so a repeated
// cli.turn or a restart cannot send twice.
//
// Model triage (triage.ts) is a second, separate layer, off by default because
// every call spends the user's tokens. With `triage` and one of `decide` /
// `wake` on, a turn that ended normally is classified once by a small model
// call as working / blocked / done. Blocked on a decision of the user's becomes
// a question card (`decide`; the answer goes back to the session as a message
// the user chose, "关于你上面的问题：<问题> → <回答>"). Blocked on CI, a deploy,
// another agent or something external becomes a wakeup (`wake`) that asks only
// whether it is ready: first after 10 minutes (the model may suggest 2 minutes
// to 4 hours), doubling each time, at most 6, then a card asks the user. The
// model never writes text that is sent, and the same rules apply as above: the
// boundary words block every automatic send, the session is read again before
// the action, and a card is only raised while nothing else is pending.
import { randomUUID } from "node:crypto";
import type { CliItem, CliRequestQuestion, CliRequestView } from "../../../shared/cli-agents.ts";
import type { CoreStore, Row } from "../store.ts";
import { isHumanSendActor } from "./attention.ts";
import { AUTOMATION_PAUSE_SCOPE, CliOpError, type CliAgentHub, type CliTurnEvent } from "./hub.ts";
import { prependSupervisorSenderHeader } from "./sender-label.ts";
import { WAKE_MAX_COUNT, answerText, isBlockerKind, wakeDelayMs, wakeText, type TriageHook } from "./triage.ts";

export type { TriageHook } from "./triage.ts";

export const CONTINUE_TEXT = "继续";
export const SUPERVISOR_ACTOR = "supervisor";

export interface SupervisionSettings {
  transientRetry: boolean;
  usageLimit: boolean;
  wakeup: boolean;
  /** model triage of finished turns; nothing below runs without it */
  triage: boolean;
  /** triage may raise a question card for a decision of the user's */
  decide: boolean;
  /** triage may schedule a wakeup that asks whether an awaited thing is ready */
  wake: boolean;
}

export const DEFAULT_SUPERVISION: Readonly<SupervisionSettings> = { transientRetry: true, usageLimit: false, wakeup: false, triage: false, decide: false, wake: false };
export const SUPERVISION_KEYS = ["transientRetry", "usageLimit", "wakeup", "triage", "decide", "wake"] as const;

export const RETRY_BASE_MS = 15_000;
export const RETRY_MAX = 3;
export const RATE_LIMIT_FACTOR = 4;
export const RETRY_CAP_MS = 30 * 60_000;
/** After a usage-limit reset, wait this long before continuing. */
export const RESET_SETTLE_MS = 60_000;
export const USAGE_LIMIT_MAX_MS = 24 * 3_600_000;
export const WAKEUP_MIN_MS = 30_000;
export const WAKEUP_MAX_MS = 6 * 3_600_000;
/** How long after the turn the cache gets to receive the last assistant text before a wakeup is decided. */
export const WAKEUP_SETTLE_MS = 2000;
/** A user message this recent means someone is at the keyboard. */
export const LOCAL_INPUT_MS = 120_000;
/** Pending actions older than this when Core starts are dropped instead of run. */
export const STALE_MS = 10 * 60_000;

export interface SupervisorClock {
  now(): number;
  setTimeout(callback: () => void, ms: number): unknown;
  clearTimeout(handle: unknown): void;
}

const systemClock: SupervisorClock = {
  now: () => Date.now(),
  setTimeout: (callback, ms) => {
    const handle = setTimeout(callback, ms);
    handle.unref?.();
    return handle;
  },
  clearTimeout: (handle) => clearTimeout(handle as NodeJS.Timeout),
};

export type ActionKind = "retry" | "usage_limit" | "wakeup";
export type ActionStatus = "pending" | "sent" | "recovered" | "skipped" | "failed" | "cancelled";

export interface SupervisionAction {
  id: string;
  key: string;
  turn: number;
  endedAt: number;
  kind: ActionKind;
  attempt: number;
  dueAt: number;
  status: ActionStatus;
  reason?: string;
  createdAt: number;
  finishedAt?: number;
}

/** Reasons of rows triage owns start with this. */
export const TRIAGE_REASON = "triage:";
/** A card nobody answers goes away after this. */
export const CARD_TTL_MS = 24 * 3_600_000;
/** The tool name of the requests triage raises (the web shows them as questions). */
export const TRIAGE_TOOL = "nexbot:triage";
/** Wakeups of a chain older than this no longer count. */
const CHAIN_WINDOW_MS = 24 * 3_600_000;
const TRIAGE_ITEMS_SEEN = 20;

// ---------------------------------------------------------------------------
// Rules

/** Anything here in the last assistant text, the wait or the error ends automation for the turn. */
export const BOUNDARY_RE =
  /push|deploy|部署|发布|上线|merge|合并|发消息|回复|评论|发送|删除|购买|付费|续费|充值|生产|production|publish|release|delete|purchase|payment|\bprod\b/i;

const NON_TRANSIENT_RE =
  /unauthori[sz]ed|\b40[01234]\b|invalid[\s_-]?api[\s_-]?key|invalid[\s_-]?request(?:_error)?|bad request|model[\s_-]?not[\s_-]?found|authentication|credit balance|billing|insufficient|prompt is too long|context (?:length|window)|content policy|permission denied|拒绝了当前网络|检查代理|余额|欠费|鉴权|认证|无效|上下文/i;
const TRANSIENT_RE =
  /overloaded|rate[\s_-]?limit|too many requests|\b429\b|\b5\d\d\b|timeout|timed out|ETIMEDOUT|ECONNRESET|ECONNREFUSED|ECONNABORTED|EPIPE|EAI_AGAIN|network|socket|fetch failed|premature close|stream disconnected|\bterminated\b|connection (?:error|reset|closed|lost)|temporar|unavailable|bad gateway|gateway timeout|service error|internal server error|server error|限流|频率|超时|网络|连接|暂时|繁忙|过载/i;
const RATE_LIMIT_RE = /rate[\s_-]?limit|too many requests|\b429\b|限流|频率/i;
const USAGE_LIMIT_RE =
  /usage limit|limit reached|(?:reached|hit) your .{0,30}limit|quota|(?:5|five)[\s-]hour limit|weekly limit|额度|用量|使用上限|次数上限/i;

export type ErrorClass = "usage_limit" | "rate_limit" | "transient" | "other";

export function classifyError(error: string | undefined): ErrorClass {
  if (!error) return "other";
  if (USAGE_LIMIT_RE.test(error)) return "usage_limit";
  if (NON_TRANSIENT_RE.test(error)) return "other";
  if (RATE_LIMIT_RE.test(error)) return "rate_limit";
  return TRANSIENT_RE.test(error) ? "transient" : "other";
}

/** Delay before retry number `attempt` (1 based). */
export function retryDelayMs(attempt: number, rateLimited: boolean): number {
  return Math.min(RETRY_CAP_MS, RETRY_BASE_MS * 2 ** (Math.max(1, attempt) - 1) * (rateLimited ? RATE_LIMIT_FACTOR : 1));
}

function zoneOffsetMs(ts: number, timeZone: string): number {
  const parts = new Intl.DateTimeFormat("en-US", {
    timeZone, hourCycle: "h23", year: "numeric", month: "numeric", day: "numeric", hour: "numeric", minute: "numeric", second: "numeric",
  }).formatToParts(new Date(ts));
  const get = (type: string) => Number(parts.find((part) => part.type === type)?.value);
  return Date.UTC(get("year"), get("month") - 1, get("day"), get("hour"), get("minute"), get("second")) - Math.floor(ts / 1000) * 1000;
}

/** Epoch ms of a wall clock time in an IANA zone, or null for an unknown zone. */
function zonedEpoch(year: number, month: number, day: number, hour: number, minute: number, timeZone: string): number | null {
  try {
    const guess = Date.UTC(year, month - 1, day, hour, minute);
    const first = guess - zoneOffsetMs(guess, timeZone);
    return guess - zoneOffsetMs(first, timeZone);
  } catch { return null; }
}

/** When an error text says its limit resets, as epoch ms; null when it names no usable time. */
export function parseResetTime(text: string, at: number): number | null {
  const stamp = /\|\s*(\d{10}|\d{13})(?!\d)/.exec(text);
  if (stamp) return stamp[1].length === 10 ? Number(stamp[1]) * 1000 : Number(stamp[1]);
  const iso = /\d{4}-\d{2}-\d{2}[T ]\d{2}:\d{2}(?::\d{2})?(?:\.\d+)?(?:Z|[+-]\d{2}:?\d{2})?/.exec(text);
  if (iso) {
    const parsed = Date.parse(iso[0].replace(" ", "T"));
    if (Number.isFinite(parsed)) return parsed;
  }
  const relative = /(?:\bin\b|\bafter\b)\s*(?:(\d+)\s*(?:hours?|hrs?|h)\b)?\s*(?:and\s*)?(?:(\d+)\s*(?:minutes?|mins?|m)\b)?/i.exec(text)
    ?? /(?:(\d+)\s*小时)?\s*(?:(\d+)\s*分钟?)?\s*后/.exec(text);
  if (relative && (relative[1] || relative[2])) return at + (Number(relative[1] ?? 0) * 60 + Number(relative[2] ?? 0)) * 60_000;
  const clock = /(?:reset|resets|resetting|重置|恢复)[^\d]{0,20}?(\d{1,2})(?::(\d{2}))?\s*(am|pm)?(?:\s*\(([A-Za-z_+-]+(?:\/[A-Za-z_+-]+)*)\))?/i.exec(text);
  if (clock && (clock[2] !== undefined || clock[3] !== undefined)) {
    let hour = Number(clock[1]);
    const minute = Number(clock[2] ?? 0);
    const meridiem = clock[3]?.toLowerCase();
    if (meridiem) {
      if (hour < 1 || hour > 12) return null;
      hour = (hour % 12) + (meridiem === "pm" ? 12 : 0);
    }
    if (hour > 23 || minute > 59) return null;
    const zone = clock[4];
    const today = new Date(at);
    const build = (dayOffset: number): number | null => {
      if (zone) {
        const shifted = new Date(at + dayOffset * 86_400_000);
        let parts: Intl.DateTimeFormatPart[];
        try {
          parts = new Intl.DateTimeFormat("en-US", { timeZone: zone, year: "numeric", month: "numeric", day: "numeric" }).formatToParts(shifted);
        } catch { return null; }
        const get = (type: string) => Number(parts.find((part) => part.type === type)?.value);
        return zonedEpoch(get("year"), get("month"), get("day"), hour, minute, zone);
      }
      return new Date(today.getFullYear(), today.getMonth(), today.getDate() + dayOffset, hour, minute).getTime();
    };
    const first = build(0);
    if (first === null) return null;
    if (first > at) return first;
    return build(1);
  }
  return null;
}

const WAIT_RE =
  /(?:等待|等(?:一下|一会|上)?|稍后|过|隔|wait(?:ing)?(?:\s+for)?|check(?:ing)?\s+back\s+in|sleep(?:ing)?(?:\s+for)?|resume\s+in|try\s+again\s+in)\s*(\d+(?:\.\d+)?)\s*(秒钟?|分钟|分|小时|seconds?|secs?|minutes?|mins?|hours?|hrs?)/i;

/** An explicit "waiting N minutes" in the closing text of a turn, as ms. A
 * question to the user is a decision for the user, not a wait. */
export function detectWait(text: string): number | null {
  const tail = text.slice(-400);
  if (/[?？]/.test(tail)) return null;
  const match = WAIT_RE.exec(tail);
  if (!match) return null;
  const amount = Number(match[1]);
  const unit = match[2].toLowerCase();
  const ms = /^(秒|sec)/.test(unit) ? amount * 1000 : /^(分|min)/.test(unit) ? amount * 60_000 : amount * 3_600_000;
  if (!Number.isFinite(ms) || ms < WAKEUP_MIN_MS || ms > WAKEUP_MAX_MS) return null;
  return Math.round(ms);
}

/** Folder identity for settings: separators folded, trailing slash dropped, Windows paths case folded. */
export function workspaceScope(cwd: string): string {
  let value = cwd.replace(/\\/g, "/");
  if (value.length > 1 && value.endsWith("/")) value = value.replace(/\/+$/, "") || "/";
  return /^[A-Za-z]:/.test(value) || value.startsWith("//") ? value.toLowerCase() : value;
}

export function parseSettings(value: unknown): Partial<SupervisionSettings> | null {
  if (typeof value !== "object" || value === null || Array.isArray(value)) return null;
  const record = value as Record<string, unknown>;
  const out: Partial<SupervisionSettings> = {};
  for (const key of Object.keys(record)) {
    if (!(SUPERVISION_KEYS as readonly string[]).includes(key) || typeof record[key] !== "boolean") return null;
    out[key as keyof SupervisionSettings] = record[key] as boolean;
  }
  return out;
}

const GLOBAL_SCOPE = "*";

// ---------------------------------------------------------------------------

export class CliAgentSupervisor {
  private readonly timers = new Map<string, unknown>();
  private readonly settling = new Map<string, unknown>();
  private readonly running = new Set<string>();
  private readonly off: () => void;
  private readonly offAnswer: () => void;
  private closed = false;
  /** The model classifier (triage.ts); without one triage does nothing. */
  triage: TriageHook | null = null;
  /** Scheduled retries and wakeups can start or stop without a session event. */
  onActionChange?: () => void;

  constructor(
    private readonly hub: CliAgentHub,
    private readonly store: CoreStore,
    private readonly clock: SupervisorClock = systemClock,
  ) {
    this.off = hub.onTurnEnd((event) => this.onTurn(event));
    this.offAnswer = hub.onCoreAnswer((request, decision, answers, actor) => this.onCardAnswer(request, decision, answers, actor));
    this.rearm();
  }

  close() {
    this.closed = true;
    this.off();
    this.offAnswer();
    for (const handle of this.timers.values()) this.clock.clearTimeout(handle);
    for (const handle of this.settling.values()) this.clock.clearTimeout(handle);
    this.timers.clear();
    this.settling.clear();
  }

  // -------------------------------------------------------------------------
  // Settings

  /** The effective switches for a workspace folder. */
  settings(cwd?: string): SupervisionSettings {
    const merged: SupervisionSettings = { ...DEFAULT_SUPERVISION, ...this.stored(GLOBAL_SCOPE) };
    if (cwd) Object.assign(merged, this.stored(workspaceScope(cwd)));
    return merged;
  }

  private stored(scope: string): Partial<SupervisionSettings> {
    const row = this.store.get("SELECT settings_json FROM cli_agent_supervision WHERE scope=?", scope);
    if (!row) return {};
    return parseSettings((JSON.parse(String(row.settings_json)) as { settings?: unknown }).settings) ?? {};
  }

  /** Overrides for one workspace folder (or all, without `cwd`); `null` removes a workspace override. */
  put(cwd: string | undefined, settings: Partial<SupervisionSettings> | null, actor?: string) {
    if (actor !== undefined && !isHumanSendActor(actor)) {
      throw new CliOpError("invalid", "只有用户本人可以修改自动监督设置");
    }
    const scope = cwd ? workspaceScope(cwd) : GLOBAL_SCOPE;
    if (scope === AUTOMATION_PAUSE_SCOPE) {
      throw new CliOpError("invalid");
    }
    if (settings === null) {
      if (scope !== GLOBAL_SCOPE) this.store.run("DELETE FROM cli_agent_supervision WHERE scope=?", scope);
      else this.store.run("DELETE FROM cli_agent_supervision WHERE scope=?", GLOBAL_SCOPE);
    } else {
      const next = { ...this.stored(scope), ...settings };
      this.store.run(
        "INSERT INTO cli_agent_supervision(scope,settings_json,updated_at) VALUES(?,?,?) ON CONFLICT(scope) DO UPDATE SET settings_json=excluded.settings_json,updated_at=excluded.updated_at",
        scope, JSON.stringify({ ...(cwd ? { cwd } : {}), settings: next }), this.clock.now(),
      );
    }
    this.store.audit("cli.supervision", "cli_supervision", scope, { settings, ...(actor ? { sessionId: actor } : {}) });
    // a switch that was turned off stops what is waiting for it
    for (const row of this.store.all("SELECT id,session_key,kind,reason FROM cli_agent_supervision_actions WHERE status='pending'")) {
      const session = this.hub.session(String(row.session_key));
      if (!session) continue;
      if (!this.rowEnabled(row, this.settings(session.cwd))) this.finish(String(row.id), "cancelled", "disabled");
    }
  }

  overview(): { defaults: SupervisionSettings; global: Partial<SupervisionSettings>; workspaces: Array<{ cwd: string; settings: Partial<SupervisionSettings> }>; actions: SupervisionAction[] } {
    const workspaces: Array<{ cwd: string; settings: Partial<SupervisionSettings> }> = [];
    for (const row of this.store.all("SELECT scope,settings_json FROM cli_agent_supervision WHERE scope NOT IN (?,?) ORDER BY scope", GLOBAL_SCOPE, AUTOMATION_PAUSE_SCOPE)) {
      const parsed = JSON.parse(String(row.settings_json)) as { cwd?: string; settings?: unknown };
      workspaces.push({ cwd: parsed.cwd ?? String(row.scope), settings: parseSettings(parsed.settings) ?? {} });
    }
    return { defaults: { ...DEFAULT_SUPERVISION }, global: this.stored(GLOBAL_SCOPE), workspaces, actions: this.actions(20) };
  }

  actions(limit = 50, key?: string): SupervisionAction[] {
    const rows = key
      ? this.store.all("SELECT * FROM cli_agent_supervision_actions WHERE session_key=? ORDER BY created_at DESC,rowid DESC LIMIT ?", key, limit)
      : this.store.all("SELECT * FROM cli_agent_supervision_actions ORDER BY created_at DESC,rowid DESC LIMIT ?", limit);
    return rows.map((row) => this.action(row));
  }

  private action(row: Row): SupervisionAction {
    return {
      id: String(row.id), key: String(row.session_key), turn: Number(row.turn), endedAt: Number(row.ended_at), kind: row.kind as ActionKind,
      attempt: Number(row.attempt), dueAt: Number(row.due_at), status: row.status as ActionStatus,
      ...(row.reason !== null ? { reason: String(row.reason) } : {}), createdAt: Number(row.created_at),
      ...(row.finished_at !== null ? { finishedAt: Number(row.finished_at) } : {}),
    };
  }

  private enabled(kind: ActionKind, settings: SupervisionSettings): boolean {
    return kind === "retry" ? settings.transientRetry : kind === "usage_limit" ? settings.usageLimit : settings.wakeup;
  }

  private isTriageRow(row: Row): boolean {
    return typeof row.reason === "string" && row.reason.startsWith(TRIAGE_REASON);
  }

  /** Whether the switches still allow this pending action. A triage wakeup needs triage and wake, not the rule based wakeup. */
  private rowEnabled(row: Row, settings: SupervisionSettings): boolean {
    return this.isTriageRow(row) ? settings.triage && settings.wake : this.enabled(String(row.kind) as ActionKind, settings);
  }

  /** Triage has a classifier and something it may do with a verdict. */
  private triageOn(settings: SupervisionSettings): boolean {
    return this.triage !== null && settings.triage && (settings.decide || settings.wake);
  }

  // -------------------------------------------------------------------------
  // Turn ends

  private onTurn(event: CliTurnEvent) {
    if (this.closed) return;
    // A question card raised for an earlier turn is stale: the session moved on.
    // Scope to supervisor triage cards so other Core requests survive turn end.
    this.hub.closeCoreRequests(event.key, "terminal", TRIAGE_TOOL);
    // A different turn than the one an action waits for means someone or something moved on.
    for (const row of this.store.all("SELECT id,turn,ended_at FROM cli_agent_supervision_actions WHERE session_key=? AND status='pending'", event.key)) {
      if (Number(row.turn) !== event.turn || Number(row.ended_at) !== event.endedAt) this.finish(String(row.id), "cancelled", "newer_turn");
    }
    const handle = this.settling.get(event.key);
    if (handle !== undefined) { this.clock.clearTimeout(handle); this.settling.delete(event.key); }
    if (event.reason === "end" || event.reason === "interrupted") {
      // the turn our earlier "继续" started ended without an error: the run of retries is over
      this.store.run("UPDATE cli_agent_supervision_actions SET status='recovered',finished_at=? WHERE session_key=? AND status='sent'", this.clock.now(), event.key);
    }
    if (this.hub.automationPaused?.()) return;
    const session = this.hub.session(event.key);
    if (!session) return;
    const settings = this.settings(session.cwd);
    if (event.reason === "error") this.onError(event, settings);
    else if (event.reason === "end" && (settings.wakeup || this.triageOn(settings))) {
      // the cache needs a moment to receive the closing text
      this.settling.set(event.key, this.clock.setTimeout(() => {
        this.settling.delete(event.key);
        void this.onEnd(event).catch(() => undefined);
      }, WAKEUP_SETTLE_MS));
    }
  }

  private onError(event: CliTurnEvent, settings: SupervisionSettings) {
    const kind = classifyError(event.error);
    if (kind === "usage_limit") {
      if (!settings.usageLimit) return;
      const reset = parseResetTime(event.error ?? "", this.clock.now());
      if (reset === null) { this.record(event, "usage_limit", 1, this.clock.now(), "skipped", "no_reset_time"); return; }
      if (reset - this.clock.now() > USAGE_LIMIT_MAX_MS) { this.record(event, "usage_limit", 1, this.clock.now(), "skipped", "reset_too_far"); return; }
      this.schedule(event, "usage_limit", Math.max(this.clock.now(), reset) + RESET_SETTLE_MS);
      return;
    }
    if (!settings.transientRetry) return;
    if (kind === "other") { this.record(event, "retry", 1, this.clock.now(), "skipped", "not_transient"); return; }
    this.schedule(event, "retry", null, kind === "rate_limit");
  }

  private async onEnd(event: CliTurnEvent) {
    if (this.closed || this.hub.automationPaused?.()) return;
    const session = this.hub.session(event.key);
    if (!session) return;
    const settings = this.settings(session.cwd);
    const items = this.hub.recentItems(event.key, TRIAGE_ITEMS_SEEN);
    const text = this.lastAssistantText(items);
    if (!text) return;
    if (settings.wakeup) {
      // an explicit wait the session announced costs no model call
      const waitMs = detectWait(text);
      if (waitMs !== null) { this.schedule(event, "wakeup", Math.max(this.clock.now(), event.endedAt + waitMs)); return; }
    }
    if (this.triageOn(settings)) await this.runTriage(event, session.cwd, text, items);
  }

  // -------------------------------------------------------------------------
  // Triage

  /** Why a turn is not worth acting on, from what Core already has (no device read); null when it is. */
  private quickGate(key: string, turn: number, endedAt: number): string | null {
    const session = this.hub.session(key);
    if (!session) return "gone";
    if (!session.online) return "offline";
    const last = this.hub.lastTurn(key);
    if (last && (last.turn !== turn || last.endedAt !== endedAt)) return "newer_turn";
    if (session.state === "stopped") return "stopped";
    if (session.state === "running") return "running";
    if (session.state === "waiting") return "waiting";
    if (session.liveIn === "terminal" || session.liveIn === "desktop") return "local_session";
    if (this.hub.requests(key, { includeHidden: true }).length) return "pending_request";
    return null;
  }

  /** The unbroken run of wakeups triage already sent for this session, not counting row `except`. */
  private triageChain(key: string, except: string): number {
    const rows = this.store.all(
      "SELECT kind,reason,status,created_at FROM cli_agent_supervision_actions WHERE session_key=? AND id!=? ORDER BY created_at DESC,rowid DESC LIMIT ?",
      key, except, WAKE_MAX_COUNT + 1,
    );
    let count = 0;
    for (const row of rows) {
      const kind = typeof row.reason === "string" && row.reason.startsWith(TRIAGE_REASON) ? row.reason.slice(TRIAGE_REASON.length) : "";
      const sent = row.status === "sent" || row.status === "recovered";
      if (row.kind !== "wakeup" || !isBlockerKind(kind) || !sent || this.clock.now() - Number(row.created_at) > CHAIN_WINDOW_MS) break;
      count += 1;
    }
    return count;
  }

  /** Ends the claim row of a turn. The row stays: it is what keeps a turn the device reports twice from being classified twice. */
  private conclude(id: string, reason: string) {
    this.finishClaim(id, reason);
  }

  private finishClaim(id: string, reason: string) {
    this.store.run("UPDATE cli_agent_supervision_actions SET status='skipped',reason=?,finished_at=? WHERE id=? AND status='skipped'", TRIAGE_REASON + reason, this.clock.now(), id);
  }

  private async runTriage(event: CliTurnEvent, cwd: string, text: string, items: CliItem[]) {
    const triage = this.triage;
    if (!triage || this.hub.automationPaused?.() || this.quickGate(event.key, event.turn, event.endedAt)) return;
    // the row of this turn is claimed first: a repeated turn or a restart cannot classify or act twice
    const claim = this.record(event, "wakeup", 1, this.clock.now(), "skipped", TRIAGE_REASON + "classifying");
    if (!claim) return;
    const chain = this.triageChain(event.key, claim);
    const user = items.find((item) => item.kind === "user");
    const tools: string[] = [];
    for (const item of items) if (item.kind === "tool") tools.push(item.name);
    let verdict: Awaited<ReturnType<TriageHook>> = null;
    try {
      verdict = await triage({ key: event.key, cwd, lastAssistantText: text, ...(user && user.kind === "user" ? { lastUserText: user.text } : {}), tools });
    } catch { /* a failed call decides nothing */ }
    if (this.closed) return;
    this.store.audit("cli.triage", "cli_session", event.key, { turn: event.turn, state: verdict ? verdict.state : "none", ...(verdict?.state === "blocked" ? { on: verdict.on } : {}) });
    const settings = this.settings(this.hub.session(event.key)?.cwd ?? cwd);
    if (this.hub.automationPaused?.()) { this.conclude(claim, "paused"); return; }
    if (!verdict) { this.conclude(claim, "none"); return; }
    if (!this.triageOn(settings)) { this.conclude(claim, "disabled"); return; }
    if (verdict.state !== "blocked") { this.conclude(claim, verdict.state); return; }
    if (verdict.on === "user") {
      if (!settings.decide) { this.conclude(claim, "decide_off"); return; }
      await this.card(event, claim, "Agent 在等你做决定", verdict.questions);
      return;
    }
    if (!settings.wake) { this.conclude(claim, "wake_off"); return; }
    if (chain >= WAKE_MAX_COUNT) {
      if (!settings.decide) { this.finishClaim(claim, "max_wakeups"); return; }
      await this.card(event, claim, "已多次检查，仍未就绪", [{
        question: `已经检查了 ${chain} 次，仍在等：${verdict.what}。接下来怎么办？`,
        options: [{ label: "继续等待" }, { label: "先停下来，由我处理" }],
      }]);
      return;
    }
    // the session may have moved on while the model was thinking
    const why = this.quickGate(event.key, event.turn, event.endedAt);
    if (why) { this.finishClaim(claim, why); return; }
    const due = Math.max(this.clock.now(), event.endedAt + wakeDelayMs(chain, verdict.checkMs));
    const changed = this.store.run(
      "UPDATE cli_agent_supervision_actions SET status='pending',attempt=?,due_at=?,reason=?,finished_at=NULL WHERE id=? AND status='skipped'",
      chain + 1, due, TRIAGE_REASON + verdict.on, claim,
    );
    if (Number(changed.changes)) this.arm(claim, due);
  }

  /** Raises a question card for the session after reading it again; the claim row keeps the outcome. */
  private async card(event: CliTurnEvent, claim: string, summary: string, questions: CliRequestQuestion[]) {
    const why = await this.reread({ session_key: event.key, turn: event.turn, ended_at: event.endedAt }, false);
    if (this.closed) return;
    if (why) { this.finishClaim(claim, why); return; }
    const settings = this.settings(this.hub.session(event.key)?.cwd ?? "");
    if (!(this.triageOn(settings) && settings.decide)) { this.finishClaim(claim, "disabled"); return; }
    const requestId = this.hub.addCoreRequest(event.key, { tool: TRIAGE_TOOL, summary, questions, expiresAt: this.clock.now() + CARD_TTL_MS });
    if (!requestId) { this.finishClaim(claim, "no_card"); return; }
    this.store.audit("cli.triage_card", "cli_session", event.key, { turn: event.turn, requestId, questions: questions.length });
    this.finishClaim(claim, "card");
  }

  /** The user's answer to a card: sent to the session as one line, in the user's words. Dismissing sends nothing. */
  private async onCardAnswer(request: CliRequestView, decision: "allow" | "deny", answers: Record<string, string> | undefined, actor: string): Promise<{ outcome: string }> {
    if (decision === "deny") return { outcome: "dismissed" };
    const text = answerText(request.questions ?? [], answers ?? {});
    if (!text) throw new CliOpError("invalid");
    // length only, like every other send
    this.store.audit("cli.send", "cli_session", request.key, { actor, length: text.length, card: request.id });
    await this.hub.send(actor, request.key, text);
    return { outcome: "sent" };
  }

  /** Inserts the action row for this turn (once) and arms its timer. */
  private schedule(event: CliTurnEvent, kind: ActionKind, dueAt: number | null, rateLimited = false) {
    const attempt = this.nextAttempt(event.key);
    if (attempt > RETRY_MAX) { this.record(event, kind, attempt, this.clock.now(), "skipped", "max_attempts"); return; }
    const due = dueAt ?? this.clock.now() + retryDelayMs(attempt, rateLimited);
    const id = this.record(event, kind, attempt, due, "pending");
    if (id) this.arm(id, due);
  }

  /** 1, or one more than the unbroken run of continues already sent for this session. */
  private nextAttempt(key: string): number {
    // only an unbroken run counts: the latest row must itself be a sent continue, and not one of triage's wakeups
    const latest = this.store.get("SELECT attempt,status,reason FROM cli_agent_supervision_actions WHERE session_key=? ORDER BY created_at DESC,rowid DESC LIMIT 1", key);
    if (!latest || this.isTriageRow(latest)) return 1;
    if (latest.status === "sent") return Number(latest.attempt) + 1;
    if (latest.status === "skipped" && latest.reason === "max_attempts") {
      // Keep the circuit open until a turn ends cleanly (which turns the preceding sent rows into recovered).
      const prior = this.store.get(
        "SELECT status,reason FROM cli_agent_supervision_actions WHERE session_key=? AND NOT (status='skipped' AND reason='max_attempts') ORDER BY created_at DESC,rowid DESC LIMIT 1",
        key,
      );
      if (prior && prior.status === "sent" && !this.isTriageRow(prior)) return RETRY_MAX + 1;
    }
    return 1;
  }

  private record(event: CliTurnEvent, kind: ActionKind, attempt: number, dueAt: number, status: ActionStatus, reason?: string): string | null {
    const id = randomUUID();
    const at = this.clock.now();
    const inserted = this.store.run(
      "INSERT OR IGNORE INTO cli_agent_supervision_actions(id,session_key,turn,ended_at,kind,attempt,due_at,status,reason,created_at,finished_at) VALUES(?,?,?,?,?,?,?,?,?,?,?)",
      id, event.key, event.turn, event.endedAt, kind, attempt, dueAt, status, reason ?? null, at, status === "pending" ? null : at,
    );
    return Number(inserted.changes) ? id : null;
  }

  private arm(id: string, dueAt: number) {
    const old = this.timers.get(id);
    if (old !== undefined) this.clock.clearTimeout(old);
    this.timers.set(id, this.clock.setTimeout(() => {
      this.timers.delete(id);
      void this.run(id).catch(() => undefined);
    }, Math.max(0, dueAt - this.clock.now())));
    this.onActionChange?.();
  }

  private rearm() {
    for (const row of this.store.all("SELECT id,due_at FROM cli_agent_supervision_actions WHERE status='pending'")) {
      if (this.clock.now() - Number(row.due_at) > STALE_MS) this.finish(String(row.id), "cancelled", "stale");
      else this.arm(String(row.id), Number(row.due_at));
    }
  }

  private finish(id: string, status: ActionStatus, reason?: string) {
    const timer = this.timers.get(id);
    if (timer !== undefined) { this.clock.clearTimeout(timer); this.timers.delete(id); }
    const changed = this.store.run("UPDATE cli_agent_supervision_actions SET status=?,reason=?,finished_at=? WHERE id=? AND status IN ('pending','sent')", status, reason ?? null, this.clock.now(), id);
    if (changed.changes) this.onActionChange?.();
  }

  // -------------------------------------------------------------------------
  // Running an action

  private lastAssistantText(newestFirst: CliItem[]): string {
    for (const item of newestFirst) if (item.kind === "assistant" && item.text.trim()) return item.text;
    return "";
  }

  /** Why this action must not run, or null. Reads the session fresh from the device. */
  private async reread(row: Row, boundary = true): Promise<string | null> {
    const key = String(row.session_key);
    const session = this.hub.session(key);
    const gate = this.quickGate(key, Number(row.turn), Number(row.ended_at));
    if (gate || !session) return gate ?? "gone";
    let page: { items: CliItem[] };
    try { page = await this.hub.items(SUPERVISOR_ACTOR, key); } catch { return "read_failed"; }
    const newestFirst = [...page.items].reverse();
    const endedAt = Number(row.ended_at);
    const at = this.clock.now();
    for (const item of newestFirst) {
      if (item.kind === "user" && at - item.ts < LOCAL_INPUT_MS) return "recent_input";
      if (item.ts <= endedAt + 1000) continue;
      if (item.kind === "user" || item.kind === "tool" || item.kind === "assistant" || (item.kind === "turn" && item.phase === "started")) return "activity_after_turn";
    }
    const text = this.lastAssistantText(newestFirst) || this.lastAssistantText(this.hub.recentItems(key, 20));
    const turnError = this.hub.lastTurn(key)?.error ?? "";
    // a card only asks the user, so it may mention anything; a message to the session may not
    if (boundary && BOUNDARY_RE.test(`${text}\n${session.waitingFor ?? ""}\n${turnError}`)) return "boundary";
    return null;
  }

  private async run(id: string) {
    if (this.closed || this.running.has(id)) return;
    const row = this.store.get("SELECT * FROM cli_agent_supervision_actions WHERE id=? AND status='pending'", id);
    if (!row) return;
    this.running.add(id);
    try {
      const key = String(row.session_key);
      if (this.hub.automationPaused?.()) { this.finish(id, "skipped", "paused"); return; }
      const session = this.hub.session(key);
      if (!session) { this.finish(id, "skipped", "gone"); return; }
      if (!this.rowEnabled(row, this.settings(session.cwd))) { this.finish(id, "cancelled", "disabled"); return; }
      const reason = await this.reread(row);
      if (this.closed) return;
      if (this.hub.automationPaused?.()) { this.finish(id, "skipped", "paused"); return; }
      // the row may have been cancelled while the device was being read
      if (!this.store.get("SELECT id FROM cli_agent_supervision_actions WHERE id=? AND status='pending'", id)) return;
      if (reason) { this.finish(id, "skipped", reason); return; }
      // claim before sending: a second run of this row finds it no longer pending
      this.store.run("UPDATE cli_agent_supervision_actions SET status='sent',finished_at=? WHERE id=? AND status='pending'", this.clock.now(), id);
      this.store.audit("cli.supervise", "cli_session", key, { kind: row.kind, turn: Number(row.turn), attempt: Number(row.attempt) });
      try {
        // a triage wakeup asks whether the awaited thing is ready; everything else is the fixed continue
        const blocker = this.isTriageRow(row) ? String(row.reason).slice(TRIAGE_REASON.length) : "";
        const rawText = isBlockerKind(blocker) ? wakeText(blocker) : CONTINUE_TEXT;
        await this.hub.send(SUPERVISOR_ACTOR, key, prependSupervisorSenderHeader(rawText));
      } catch (error) {
        if (error instanceof CliOpError && error.code !== "unknown") {
          this.finish(id, "failed", error.code);
        } else {
          // the device may have acted: stays `sent`, and is never repeated
          this.store.run("UPDATE cli_agent_supervision_actions SET reason=CASE WHEN reason LIKE 'triage:%' THEN reason ELSE 'unknown' END WHERE id=?", id);
        }
      }
    } finally {
      this.running.delete(id);
    }
  }
}
