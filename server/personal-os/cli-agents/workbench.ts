// Workbench sessions and the outbox queue (workbench plan sections 3 and 4).
// A logical session (`cli_agent_workbench`) sits above the native session keys
// a conversation has been bound to, so a resume that changed the key keeps the
// tree row, the display title and the queue. Messages the user composes while
// a turn runs go into `cli_agent_outbox`; the consumer dispatches the head
// when the session is free, pauses when the user stops the session or a
// dispatch ends uncertain, and never re-sends an entry whose outcome nobody
// can confirm. Core owns the queue: the device only ever sees one send, steer
// or interrupt at a time, through the hub.
import { createHash } from "node:crypto";
import {
  isClaudeSettingHint,
  CLI_COMPACT_BUSY_HINTS,
  CLI_LIMITS,
  MAX_SEND_TEXT,
  cliQuestionToSteer,
  isExternalCliSession,
  isHiddenQueueCommand,
  parseClaudeSettings,
  parseCliPasteRanges,
  type CliPasteRange,
  type ClaudeSessionSettings,
  parseCliOpArgs,
  type CliDelivery,
  type CliDeliveryAction,
  type CliErrorCode,
  type CliItem,
  type CliLaunchOptions,
  type CliNoteContext,
  parseCliNoteContext,
  type CliQueueEntryView,
  type CliQueueStatus,
  type CliQueueView,
  type CliSessionKey,
  type CliSessionView,
  type CliWorkbenchKind,
  type CliWorkbenchSessionView,
  parseCliKey,
} from "../../../shared/cli-agents.ts";
import { isCodexInputHint } from "../codex-delivery.ts";
import { id, now, type CoreStore, type Row } from "../store.ts";
import { isHumanSendActor } from "./attention.ts";
import { summarizeForTopic } from "./fork.ts";
import { CliOpError, DISPATCH_PERMISSIONS, TrackedOpError, isTeamAssignment, type CliAgentHub, type CliOpSettledEvent, type CliTurnEvent } from "./hub.ts";
import { editedPastes, recordPastes } from "./pastes.ts";
import type { CliImages } from "./images.ts";

const CLAUDE_COMPACT_HINTS = new Set([
  "请确认 Claude 输入框为空",
  "无法读取会话记录，请稍后重试",
  "无法核对压缩记录，请稍后重试",
]);

const ALLOWED_FAILED_SEND_HINTS = new Set([
  "图片不可用，请重新上传",
  "最多添加 5 张图片",
  "Antigravity CLI 无法读取媒体文件，请重新上传",
  "当前 Antigravity CLI 模型不支持图片",
  "请先在该电脑登录该 Antigravity 账号",
  "请先退出电脑上打开此会话的 Antigravity CLI",
  "请先在 Antigravity 桌面端结束并关闭此会话",
  "消息过长，无法附带跨账号上下文交接摘要，请先缩短首条消息",
]);

function isAllowedReadOnlyHint(message: unknown): message is string {
  return typeof message === "string" && (isCodexInputHint(message) || isClaudeSettingHint(message) || CLAUDE_COMPACT_HINTS.has(message));
}

function isAllowedFailedSendHint(message: unknown): message is string {
  return typeof message === "string" && ALLOWED_FAILED_SEND_HINTS.has(message);
}

function isCompactBusyHint(message: unknown): message is string {
  return Object.values(CLI_COMPACT_BUSY_HINTS).some(hint => hint === message);
}

/** The mode a handed-off session starts in when the previous one had none recorded: full access for the user, as in
 * every session opened here; automation cannot take it on its own. */
function unrecordedPermission(actor: string): NonNullable<CliLaunchOptions["permissions"]> {
  return isHumanSendActor(actor) ? DISPATCH_PERMISSIONS : "ask";
}

export interface WaitingSteer {
  questionId?: string;
  interruptWaiting?: boolean;
}

export interface WorkbenchSubmitInput extends WaitingSteer {
  pasteRanges?: CliPasteRange[];
  claudeSettings?: ClaudeSessionSettings;
  text: string;
  delivery: CliDeliveryAction;
  /** the composer's id for this message; unique per logical session */
  clientMessageId: string;
  /** unique per account: a retry with the same id and the same parameters
   * returns the first result, different parameters are a conflict */
  requestId: string;
  /** the transcript message this entry revises (edit-and-resend) */
  revisesMessageId?: string;
  /** Never fall back to queueing an expired turn as an ordinary send. */
  regenerate?: boolean;
  /** Never silently fall back to queueing when immediate delivery cannot run or fails. */
  noQueueFallback?: boolean;
  /** attachment references recorded with the entry; delivery stays text-only */
  attachments?: string[];
}

export interface WorkbenchSubmitResult {
  messageId: string;
  operationId: string | null;
  status: CliQueueStatus;
  version: number;
  /** true when the entry waits in the outbox instead of having been dispatched */
  queued: boolean;
  /** The native CLI accepted the message into its queue; this is not a transcript or turn-start receipt. */
  nativeQueued?: boolean;
  delivery?: CliDelivery;
  /** a session outside nex_bot's terminals that was waiting on a question when the message went */
  waiting?: boolean;
  /** an idle Claude session outside nex_bot's terminals did not take it in: Claude holds it for approval on that computer */
  held?: boolean;
  errorCode?: CliErrorCode;
  errorMessage?: string;
}

export interface WorkbenchEntryInput {
  entryId: string;
  expectedVersion: number;
}

/** What the page sends to create a note. `start`/`end` are the selection
 * offsets inside the message text, kept so the mark can be painted again. */
export interface CliNoteInput {
  id?: string;
  message: string;
  quote: string;
  context?: CliNoteContext;
  body: string;
  num?: number;
  start?: number;
  end?: number;
}

export interface CliNoteView {
  id: string;
  sessionKey: CliSessionKey | null;
  message: string;
  num: number;
  start: number | null;
  end: number | null;
  quote: string;
  context?: CliNoteContext;
  body: string;
  version: number;
  createdAt: number;
  updatedAt: number;
}

const MAX_NOTES_PER_SESSION = 500;

// Ordinary messages are numbered from 1. Slot 0 runs once, before pending messages, never as guidance.
const COMPACT_SEQ = 0;
const isCompact = (row: Row): boolean => row.seq === COMPACT_SEQ;
// A rejected maintenance command remains visible for manual retry, but cannot
// hold messages. An unknown delivery still needs reconciliation before moving on.
const BLOCKING_ISSUE = `(status='uncertain' OR (status='failed' AND seq<>${COMPACT_SEQ}))`;

/** An op that reached the device: the id survives a rejection, so an uncertain
 * outcome can be reconciled against the op row later. */
class DispatchFailure extends Error {
  constructor(
    readonly opId: string | null,
    readonly code: CliErrorCode,
    readonly hint?: string,
  ) {
    super(code);
  }
}

/** What a successful send to a session outside nex_bot's terminals reported back. */
interface DispatchOutcome { started?: boolean; turn?: number; delivery?: CliDelivery; waiting?: boolean; nativeQueued?: boolean; held?: boolean; actualKey?: string }

interface PendingHandoffPayload {
  handoffGen?: string;
  sourceAccountId?: string;
  sourceSessionKey?: string;
  targetAccountId: string;
  targetAccountName: string;
  handoffContext: string;
  cwd: string;
  engine: CliWorkbenchSessionView["engine"];
  model?: string;
  effort?: string;
  permissions?: CliSessionView["permissions"];
  launchDirty?: boolean;
  launchVersion?: number;
  startedLaunchVersion?: number;
  startOpId?: string;
  startedKey?: string;
  startedAt?: number;
  waitingEntryId?: string;
  firstEntryId?: string;
  firstSendOpId?: string;
}

function truncateUtf8(value: string, maxBytes: number): string {
  if (maxBytes <= 0) return "";
  if (Buffer.byteLength(value, "utf8") <= maxBytes) return value;
  let lo = 0;
  let hi = value.length;
  while (lo < hi) {
    const mid = (lo + hi + 1) >> 1;
    if (Buffer.byteLength(value.slice(0, mid), "utf8") <= maxBytes) lo = mid;
    else hi = mid - 1;
  }
  let end = lo;
  if (end > 0) {
    const code = value.charCodeAt(end - 1);
    if (code >= 0xd800 && code <= 0xdbff) end -= 1;
  }
  return value.slice(0, end);
}

/** Outbox statuses a browser is shown, oldest queue position first. */
const LIVE_STATUSES: readonly CliQueueStatus[] = ["pending", "claimed", "sent", "uncertain", "failed"];

/** Harnesses whose sessions take a new message while a turn runs (their inbox,
 * daemon, or an external desktop ZCode host accepts it); their send results
 * report started=false, so the queue advances right after the dispatch instead
 * of waiting for a turn end nobody reports. */
const OUTSIDE_VIA = new Set(["inbox", "daemon"]);
const isManagedProtocol = (session: CliSessionView): boolean =>
  session.sendVia === "rpc" || session.sendVia === "acp" || (session.sendVia === "host" && session.liveIn === "background");
const isOutsideChannel = (session: CliSessionView): boolean =>
  OUTSIDE_VIA.has(session.sendVia ?? "") || (session.sendVia === "host" && session.liveIn !== "background");

const fingerprintOf = (input: Pick<WorkbenchSubmitInput, "text" | "pasteRanges" | "claudeSettings" | "revisesMessageId" | "regenerate" | "questionId" | "interruptWaiting"> & { key: string; delivery: string }): string =>
  JSON.stringify({ key: input.key, delivery: input.delivery, text: input.text, pasteRanges: input.pasteRanges, claudeSettings: input.claudeSettings, ...(input.regenerate ? { regenerate: true } : {}), ...(input.revisesMessageId ? { revises: input.revisesMessageId } : {}), ...(input.questionId ? { questionId: input.questionId } : {}), ...(input.interruptWaiting ? { interruptWaiting: true } : {}) });

const questionGuidance = (text: string): string => "用户取消了当前提问，改为以下指示：\n" + text;
const normalizeReconcileText = (text: string): string => text.replace(/\r\n/g, "\n").trim();
/** A busy terminal can drop a line break out of a paste; the message is still the one that was sent. */
const withoutLineBreaks = (text: string): string => normalizeReconcileText(text).replace(/\n/g, "");

export class CliAgentWorkbench {
  /** Single-flight per logical session: a re-entrant pump sets this and runs once more. */
  private readonly pumping = new Set<string>();
  private readonly repump = new Set<string>();
  private readonly waitingForInput = new Set<string>();
  private readonly replacingTurn = new Set<string>();
  private readonly stopping = new Set<string>();
  private readonly switching = new Set<string>();
  private readonly stoppingAbandoned = new Set<string>();
  private readonly abandonRetryTimers = new Map<string, ReturnType<typeof setTimeout>>();
  private readonly preSendRetries = new Map<string, { entryId: string; count: number }>();
  private readonly preSendRetryTimers = new Map<string, ReturnType<typeof setTimeout>>();
  private readonly busyRetries = new Map<string, { entryId: string; count: number }>();
  private readonly busyRetryTimers = new Map<string, ReturnType<typeof setTimeout>>();
  /** Existing user transcript IDs recorded before an op leaves Core, so uncertain entries
   * can reconcile against newly arriving transcript items without matching older duplicates. */
  private readonly dispatchBaselines = new Map<string, { dispatchAt: number; knownUserIds: Set<string> }>();
  private readonly reconciledTranscriptItems = new Set<string>();
  private closed = false;
  /** Queues whose dispatched message started a turn: the next entry waits for
   * that turn's end, whatever stale idle session rows arrive before the turn starts. */
  private readonly awaitingTurnEnd = new Map<string, { turn: number | null; sawActive: boolean }>();
  /** Turn-end events received while a syncProtocol=2 device is still syncing; preserved across mid-sync disconnects
   * until that device completes `synced`, bound to `(workbenchId, sessionKey, deviceId)` so switched/deleted
   * sessions are never polluted (S1.04). */
  private readonly deferredTurnEnds = new Map<string, Array<{ event: CliTurnEvent; workbenchId: string; sessionKey: string; deviceId: string }>>();
  private readonly accountLocks = new Map<string, Promise<unknown>>();
  private readonly detach = new Set<() => void>();

  constructor(
    private readonly hub: CliAgentHub,
    private readonly store: CoreStore,
    private readonly images?: CliImages,
  ) {
    hub.workbench = {
      queueBotDispatch: (actor, key, text, dispatchId, requestId) => {
        const wb = this.ensureSession(key, true);
        if (wb.session_key !== key || wb.pending_handoff_json) throw new CliOpError("turn_changed");
        const workbenchId = String(wb.id);
        const count = this.store.get("SELECT count(*) n FROM cli_agent_outbox WHERE workbench_id=? AND status='pending'", workbenchId);
        if (Number(count?.n) >= CLI_LIMITS.requestsPerSession) throw new CliOpError("busy");
        this.clearStaleStoppedPause(workbenchId);
        this.images?.publish(text, String(wb.device_id));
        this.insertEntry(workbenchId, key, { text, delivery: "queue", requestId: "bot-trust:" + dispatchId, clientMessageId: dispatchId },
          { status: "pending", actor, trustRequestId: requestId });
        this.pushQueue(workbenchId);
      },
      withdrawEntry: input => this.withdrawEntry(input),
      queueForSessionKey: (key) => this.queueForSessionKey(key),
      autoSendingKeys: (keys) => this.autoSendingKeys(keys),
      list: () => this.list(),
      foldedSessionKeys: () => this.foldedSessionKeys(),
      deletedKeys: () => this.deletedKeys(),
      hasOlderSegments: (key) => this.hasOlderSegments(key),
      initialNextBefore: (key, page) => this.initialNextBefore(key, page),
      decorateInitialPage: (key, page) => this.decorateInitialPage(key, page),
    };
    // Older versions paused the queue for a rejected /compact. Clear that
    // stale pause only for an otherwise empty queue, never replay old messages
    // at startup. Nonempty legacy queues still offer an explicit resume.
    this.store.run(
      `UPDATE cli_agent_queue_state SET paused=0,pause_reason=NULL,updated_at=?
       WHERE paused=1 AND (pause_reason='stopped' OR (pause_reason='failed' AND EXISTS (
         SELECT 1 FROM cli_agent_outbox WHERE workbench_id=cli_agent_queue_state.workbench_id
           AND seq=${COMPACT_SEQ} AND status='failed'
       )))
         AND NOT EXISTS (
           SELECT 1 FROM cli_agent_outbox
           WHERE workbench_id=cli_agent_queue_state.workbench_id
             AND (status IN ('pending','claimed') OR ${BLOCKING_ISSUE})
         )`,
      now(),
    );
    // Clear any stale `switching` barrier left by a prior process crash (in-memory `this.switching` is empty at boot).
    this.store.run(
      "UPDATE cli_agent_queue_state SET paused=0,pause_reason=NULL,updated_at=? WHERE paused=1 AND pause_reason='switching'",
      now(),
    );
    // The terminal may already have received the command when Core stopped.
    // Only return ordinary `send`/`queue` rows with no `op_id` to `pending`; `steer` (e.g. questionId answers
    // sent without an outbox `op_id`), revisions (`revises_message_id`), and `compact` must move to `uncertain`
    // so they are never re-sent as plain text. Strict no-fallback team steers (`team-steer:`) are never queued
    // on restart: without `op_id` they never left Core (`withdrawn`), with `op_id` they stay `uncertain`.
    const retiredStrictWorkbenches = new Set<string>();
    for (const row of store.all(
      `SELECT id,workbench_id,seq,op_id,delivery,revises_message_id,request_id,body FROM cli_agent_outbox
       WHERE status='claimed'
         AND (
           seq=? OR revises_message_id IS NOT NULL OR op_id IS NOT NULL
           OR delivery NOT IN ('send','queue')
           OR request_id LIKE 'team-steer:%'
           OR EXISTS (SELECT 1 FROM cli_agent_workbench w WHERE w.id=cli_agent_outbox.workbench_id AND w.pending_handoff_json IS NOT NULL)
         )`,
      COMPACT_SEQ,
    )) {
      const wbId = String(row.workbench_id);
      if (this.isStrictTeamSteer(row)) {
        if (row.op_id !== null) {
          store.run("UPDATE cli_agent_outbox SET status='uncertain',version=version+1,updated_at=? WHERE id=?", now(), row.id);
          if (row.delivery !== "steer" || this.headEntry(wbId)) this.pause(wbId, "uncertain");
          this.reconcileUncertain(wbId);
        } else {
          store.run("UPDATE cli_agent_outbox SET status='withdrawn',version=version+1,updated_at=? WHERE id=?", now(), row.id);
          retiredStrictWorkbenches.add(wbId);
        }
        continue;
      }
      if (row.seq === COMPACT_SEQ || row.revises_message_id !== null || row.op_id !== null || (row.delivery !== "send" && row.delivery !== "queue")) {
        store.run("UPDATE cli_agent_outbox SET status='uncertain',version=version+1,updated_at=? WHERE id=?", now(), row.id);
        if (!isCompact(row) || !this.queueState(wbId).paused) this.pause(wbId, "uncertain");
        this.reconcileUncertain(wbId);
      } else {
        // Never left Core (ordinary send/queue with no op_id recorded): return safely to pending.
        store.run("UPDATE cli_agent_outbox SET status='pending',version=version+1,updated_at=? WHERE id=?", now(), row.id);
      }
    }
    for (const row of store.all("SELECT id,workbench_id,op_id,delivery,version,request_id,body FROM cli_agent_outbox WHERE status='pending' AND request_id LIKE 'team-steer:%'")) {
      if (!this.isStrictTeamSteer(row)) continue;
      const wbId = String(row.workbench_id);
      if (row.op_id !== null) {
        store.run("UPDATE cli_agent_outbox SET status='uncertain',version=version+1,updated_at=? WHERE id=? AND status='pending' AND version=?", now(), row.id, row.version);
        if (row.delivery !== "steer" || this.headEntry(wbId)) this.pause(wbId, "uncertain");
        this.reconcileUncertain(wbId);
      } else {
        const ch = Number(store.run(
          "UPDATE cli_agent_outbox SET status='withdrawn',version=version+1,updated_at=? WHERE id=? AND status='pending' AND version=?",
          now(), row.id, row.version,
        ).changes);
        if (ch > 0) retiredStrictWorkbenches.add(wbId);
      }
    }
    for (const wbId of retiredStrictWorkbenches) {
      this.clearStaleStoppedPause(wbId);
    }
    // Safely withdraw any pre-upgrade pending `nex open` first-prompt entries (`actor === "team:open"`).
    // Pre-filter by the legacy `nex-open:%` request_id prefix to avoid decrypting unrelated pending user entries at boot,
    // then strictly verify `actor === "team:open"` so user-crafted request IDs are never withdrawn.
    const retiredOpenWorkbenches = new Set<string>();
    for (const row of store.all("SELECT id,workbench_id,request_id,body,version FROM cli_agent_outbox WHERE status='pending' AND request_id LIKE 'nex-open:%'")) {
      if (!this.isLegacyOpenEntry(row)) continue;
      const ch = Number(store.run(
        "UPDATE cli_agent_outbox SET status='withdrawn',version=version+1,updated_at=? WHERE id=? AND status='pending' AND version=?",
        now(), row.id, row.version,
      ).changes);
      if (ch > 0) retiredOpenWorkbenches.add(String(row.workbench_id));
    }
    for (const wbId of retiredOpenWorkbenches) {
      this.clearStaleStoppedPause(wbId);
    }
    this.reconcileAllPendingStarts();
    this.detach.add(hub.onRequests(message => {
      if (message.type !== "request.resolved") return;
      const row = this.find(message.key);
      if (!row) return;
      const id = String(row.id);
      const head = this.headEntry(id);
      if (parseCliKey(message.key)?.engine === "codex" || (head && this.entryBody(head).claudeSettings) || this.isBotDispatch(head)) {
        // A skip/discuss answer can synchronously start its own follow-up after this notification.
        setImmediate(() => { if (!this.closed && this.headEntry(id)) this.pump(id); });
      } else if (this.compactEntry(id)?.status === "pending") this.pump(id);
    }));
    this.detach.add(hub.onAutomationPauseChange(paused => {
      if (paused) return;
      for (const entry of this.store.all("SELECT * FROM cli_agent_outbox WHERE status='pending' AND request_id LIKE 'bot-trust:%'")) {
        if (this.isBotDispatch(entry)) this.pump(String(entry.workbench_id));
      }
    }));
    this.detach.add(hub.onTurnEnd((event) => this.onTurnEnd(event)));
    this.detach.add(hub.onDeviceOnline((deviceId) => this.onDeviceOnline(deviceId)));
    this.detach.add(hub.onOpSettled((event) => this.onOpSettled(event)));
    this.detach.add(hub.onList((delta) => this.onListDelta(delta)));
    this.detach.add(hub.onTranscriptItems((key, items) => this.reconcileUncertainFromTranscript(key, items)));
  }

  close(): void {
    this.closed = true;
    for (const timer of this.abandonRetryTimers.values()) clearTimeout(timer);
    this.abandonRetryTimers.clear();
    for (const timer of this.preSendRetryTimers.values()) clearTimeout(timer);
    this.preSendRetryTimers.clear();
    this.preSendRetries.clear();
    for (const timer of this.busyRetryTimers.values()) clearTimeout(timer);
    this.busyRetryTimers.clear();
    this.busyRetries.clear();
    this.dispatchBaselines.clear();
    this.reconciledTranscriptItems.clear();
    this.deferredTurnEnds.clear();
    for (const off of this.detach) off();
    this.detach.clear();
    this.hub.workbench = null;
  }

  // -------------------------------------------------------------------------
  // Logical sessions

  private rowOf(logicalId: string): Row | undefined {
    return this.store.get("SELECT * FROM cli_agent_workbench WHERE id=? AND deleted_at IS NULL", logicalId);
  }

  /** The logical session bound to a native key, created as a root `main` when
   * the workbench touches the session for the first time. Old data keeps
   * working this way; nothing guesses a parent from the folder. */
  ensureSession(key: string, starting = false): Row {
    const parsed = parseCliKey(key);
    if (!parsed) throw new CliOpError("invalid");
    const existing = this.findBySessionKey(key);
    if (existing) return existing;
    const session = this.hub.session(key) ?? (starting ? this.hub.startingSession(key) : undefined);
    if (!session) throw new CliOpError("not_found");
    if (this.hub.isDeviceSyncing(session.deviceId)) throw new CliOpError("busy", "设备正在同步状态，请稍后重试");
    const at = now();
    this.store.insert("cli_agent_workbench", {
      id: id(), session_key: key, device_id: session.deviceId, engine: session.engine, cwd: session.cwd,
      parent_id: null, kind: "main", title: "", archived: 0, deleted_at: null,
      version: 1, created_at: at, updated_at: at,
    });
    const row = this.store.get("SELECT * FROM cli_agent_workbench WHERE session_key=? AND deleted_at IS NULL", key) as Row;
    this.pushWorkbench();
    return row;
  }

  /** Looks up an existing logical session by logical id or native session key (including folded segments). */
  find(ref: string): Row | undefined {
    const byId = this.rowOf(ref);
    if (byId) return byId;
    if (!parseCliKey(ref)) return undefined;
    return this.findBySessionKey(ref);
  }

  private findBySessionKey(key: string): Row | undefined {
    const direct = this.store.get("SELECT * FROM cli_agent_workbench WHERE session_key=? AND deleted_at IS NULL", key);
    if (direct) return direct;
    return this.store.get(
      `SELECT w.* FROM cli_agent_workbench w
       JOIN cli_agent_workbench_segments s ON s.workbench_id = w.id
       WHERE s.session_key=? AND w.deleted_at IS NULL LIMIT 1`,
      key,
    );
  }

  /** By logical id, or the logical session of a native key; both work so the
   * routes can accept either shape. */
  resolve(ref: string): Row {
    const row = this.rowOf(ref);
    if (row) return row;
    return this.ensureSession(ref);
  }

  /** Creates a fork (or side-chat) row under `parentId`. Retrying the same
   * requestId returns the same child; a different shape is a conflict. The
   * child binds to a native key later, when the device created the session. */
  branch(parentId: string, requestId: string, input: { kind?: CliWorkbenchKind; title?: string } = {}): Row {
    const parent = this.rowOf(parentId);
    if (!parent) throw new CliOpError("not_found");
    const kind = input.kind ?? "fork";
    if (kind === "fork") {
      const grand = parent.parent_id === null ? null : this.rowOf(String(parent.parent_id));
      if (grand && grand.parent_id !== null) throw new CliOpError("invalid", "已达到分支层级上限");
    }
    const shape = fingerprintOf({ key: String(parent.id), delivery: `branch:${kind}`, text: input.title ?? "" });
    const existing = this.store.get("SELECT * FROM cli_agent_send_requests WHERE request_id=?", requestId);
    if (existing) {
      if (String(existing.fingerprint) !== shape) throw new CliOpError("conflict");
      const row = existing.outbox_id === null ? undefined : this.rowOf(String(existing.outbox_id));
      if (!row) throw new CliOpError("not_found");
      return row;
    }
    const at = now();
    const childId = id();
    this.store.transaction(() => {
      this.store.insert("cli_agent_workbench", {
        id: childId, session_key: null, device_id: parent.device_id, engine: parent.engine, cwd: String(parent.cwd),
        parent_id: parent.id, kind, title: input.title ?? "", archived: 0, deleted_at: null,
        version: 1, created_at: at, updated_at: at,
      });
      this.store.insert("cli_agent_send_requests", { request_id: requestId, fingerprint: shape, outbox_id: childId, created_at: at });
    });
    this.pushWorkbench();
    return this.rowOf(childId) as Row;
  }

  /** Binds a logical session to the native key its device session now has; the
   * pending queue follows the new key. */
  bind(logicalId: string, key: string): Row {
    const row = this.rowOf(logicalId);
    if (!row) throw new CliOpError("not_found");
    // The device may answer a start before its session row reaches the hub; the
    // key itself names the device and engine, so the binding does not wait
    // (otherwise the first send would create a root row for the new session).
    const session = this.hub.session(key);
    const parsed = parseCliKey(key);
    if (!session && !parsed) throw new CliOpError("not_found");
    this.store.transaction(() => {
      this.store.run(
        "UPDATE cli_agent_workbench SET session_key=?,device_id=?,engine=?,cwd=?,version=version+1,updated_at=? WHERE id=?",
        key, session?.deviceId ?? parsed!.deviceId, session?.engine ?? parsed!.engine, session?.cwd ?? String(row.cwd), now(), logicalId,
      );
      this.store.run(
        `INSERT INTO cli_agent_queue_state(workbench_id,session_key,paused,pause_reason,next_seq,updated_at)
         VALUES(?,?,0,NULL,1,?)
         ON CONFLICT(workbench_id) DO UPDATE SET session_key=excluded.session_key,pause_reason=NULL,updated_at=excluded.updated_at`,
        logicalId, key, now(),
      );
      this.store.run("UPDATE cli_agent_outbox SET session_key=? WHERE workbench_id=? AND status IN ('pending','claimed')", key, logicalId);
    });
    this.pushWorkbench();
    return this.rowOf(logicalId) as Row;
  }

  rename(logicalId: string, title: string, expectedVersion: number): Row {
    const changes = Number(this.store.run(
      "UPDATE cli_agent_workbench SET title=?,version=version+1,updated_at=? WHERE id=? AND deleted_at IS NULL AND version=?",
      title, now(), logicalId, expectedVersion,
    ).changes);
    if (!changes) throw this.staleOrMissing(logicalId);
    this.pushWorkbench();
    return this.rowOf(logicalId) as Row;
  }

  setArchived(logicalId: string, archived: boolean, expectedVersion: number): Row {
    const changes = Number(this.store.run(
      "UPDATE cli_agent_workbench SET archived=?,version=version+1,updated_at=? WHERE id=? AND deleted_at IS NULL AND version=?",
      archived ? 1 : 0, now(), logicalId, expectedVersion,
    ).changes);
    if (!changes) throw this.staleOrMissing(logicalId);
    this.pushWorkbench();
    return this.rowOf(logicalId) as Row;
  }

  /** Called under the lead's workbench lock. Only the scheduler's recorded
   * workers and explicit worker branches belong to this deletion. In particular
   * a shared cwd, a native fork or a side chat never establishes ownership. */
  async deleteWithWorkers(actor: string, lead: Row | undefined, leadKeys: string[], workerKeys: string[]) {
    const leadId = lead ? String(lead.id) : null;
    const roots = new Set(leadKeys);
    const workers = new Map<string, { id: string | null; keys: string[] }>();
    const addWorker = (row: Row | undefined, key: string | null) => {
      const workerId = row ? String(row.id) : null;
      if (workerId && workerId === leadId) return;
      const identity = workerId ?? key;
      if (!identity || workers.has(identity)) return;
      const keys = workerId ? this.allSessionKeysFor(workerId) : key ? [key] : [];
      if (row?.kind === "fork" || row?.kind === "side" || keys.some(k => roots.has(k))) {
        throw new CliOpError("conflict", "协作会话归属已变更，请刷新后重试");
      }
      // Do not delete a key also claimed by another lead, even with stale tree metadata.
      for (const k of keys) {
        const owners = this.store.all(
          `SELECT DISTINCT r.lead_key FROM cli_team_workers w JOIN cli_team_runs r ON r.id=w.run_id
           WHERE w.session_key=?`, k,
        );
        if (owners.some(owner => !roots.has(String(owner.lead_key))) ||
            this.store.get("SELECT 1 FROM cli_team_runs WHERE lead_key=? LIMIT 1", k)) {
          throw new CliOpError("conflict", "协作会话归属已变更，请刷新后重试");
        }
      }
      workers.set(identity, { id: workerId, keys });
    };
    const previouslyDeleted = workerKeys.length ? new Set<string>(this.deletedKeys()) : new Set<string>();
    for (const key of new Set(workerKeys)) {
      if (roots.has(key)) continue;
      const row = this.findBySessionKey(key);
      if (!row && !this.hub.session(key) && previouslyDeleted.has(key)) continue;
      addWorker(row, key);
    }
    if (leadId) {
      for (const row of this.store.all(
        "SELECT * FROM cli_agent_workbench WHERE parent_id=? AND kind='worker' AND deleted_at IS NULL", leadId,
      )) addWorker(row, null);
    }

    // Check the whole group before sending the first irreversible operation.
    const targets = [...workers.values(), { id: leadId, keys: leadKeys }];
    for (const { keys } of targets) {
      for (const key of keys) {
        const parsed = parseCliKey(key);
        if (!parsed) throw new CliOpError("invalid");
        if (!this.hub.isDeviceOnline(parsed.deviceId)) throw new CliOpError("device_offline");
        this.hub.requireFeature(parsed.deviceId, "sessionManage");
        const session = this.hub.session(key);
        if (session?.state === "running" || session?.state === "waiting") {
          throw new CliOpError("busy", "会话正在运行，请先停止后再删除");
        }
      }
    }

    const deletedKeys = new Set<string>();
    const removeOne = async (logicalId: string | null, keys: string[], worker: boolean) => {
      if (logicalId) {
        if (!this.rowOf(logicalId)) return null;
        const current = this.allSessionKeysFor(logicalId);
        if (current.length !== keys.length || current.some((key, i) => key !== keys[i])) throw new CliOpError("conflict");
      } else if (keys.some(key => this.findBySessionKey(key))) {
        throw new CliOpError("conflict");
      }
      // The representative key comes first in allSessionKeysFor. Keep it
      // available until the historical segments have all succeeded.
      for (const key of [...keys].reverse()) {
        if (deletedKeys.has(key)) continue;
        this.store.audit("cli.delete", "cli_session", key, { sessionId: actor, ...(worker ? { leadKey: leadKeys[0] } : {}) });
        try {
          await this.hub.deleteSession(actor, key);
        } catch (err) {
          if (!(err instanceof CliOpError && err.code === "not_found" && (logicalId || worker))) throw err;
          this.hub.purgeSessionCache(key);
        }
        deletedKeys.add(key);
      }
      const latest = logicalId ? this.rowOf(logicalId) : undefined;
      return latest ? this.remove(String(latest.id), Number(latest.version)) : null;
    };
    for (const worker of workers.values()) {
      const remove = () => removeOne(worker.id, worker.keys, true);
      if (worker.id) await this.withLock(worker.id, remove);
      else await remove();
    }
    const removed = await removeOne(leadId, leadKeys, false);
    return { session: removed ? this.viewOf(removed) : null, deleted: true, deletedKeys: [...deletedKeys] };
  }

  /** Deletes a logical row after native deletion. Remaining children (forks
   * and side chats) move up to their grandparent. */
  remove(logicalId: string, expectedVersion: number): Row {
    const parent = this.store.get("SELECT parent_id FROM cli_agent_workbench WHERE id=? AND deleted_at IS NULL", logicalId);
    if (!parent) throw new CliOpError("not_found");
    const changes = Number(this.store.run(
      "UPDATE cli_agent_workbench SET deleted_at=?,version=version+1,updated_at=? WHERE id=? AND deleted_at IS NULL AND version=?",
      now(), now(), logicalId, expectedVersion,
    ).changes);
    if (!changes) throw this.staleOrMissing(logicalId);
    this.store.run(
      "UPDATE cli_agent_workbench SET parent_id=?,kind=CASE WHEN ? IS NULL AND kind='side' THEN 'main' ELSE kind END,version=version+1,updated_at=? WHERE parent_id=? AND deleted_at IS NULL",
      parent.parent_id, parent.parent_id, now(), logicalId,
    );
    this.store.run("UPDATE cli_agent_outbox SET status='withdrawn',version=version+1,updated_at=? WHERE workbench_id=? AND status='pending'", now(), logicalId);
    this.pushWorkbench();
    return this.store.get("SELECT * FROM cli_agent_workbench WHERE id=?", logicalId) as Row;
  }

  /** Non-deleted rows, parents before children. Batch-loads segment counts to avoid N+1 queries. */
  list(): CliWorkbenchSessionView[] {
    const counts = new Map<string, number>();
    for (const r of this.store.all("SELECT workbench_id, COUNT(*) AS n FROM cli_agent_workbench_segments GROUP BY workbench_id")) {
      counts.set(String(r.workbench_id), Number(r.n));
    }
    return this.store.all("SELECT * FROM cli_agent_workbench WHERE deleted_at IS NULL ORDER BY created_at,id")
      .map((row) => this.workbenchView(row, counts.get(String(row.id)) ?? 0));
  }

  /** Native session keys that have been soft-deleted in the workbench, so clients hide them across restarts. */
  deletedKeys(): CliSessionKey[] {
    return this.store
      .all(`SELECT session_key FROM cli_agent_workbench WHERE deleted_at IS NOT NULL AND session_key IS NOT NULL
            UNION SELECT s.session_key FROM cli_agent_workbench_segments s
            JOIN cli_agent_workbench w ON w.id=s.workbench_id WHERE w.deleted_at IS NOT NULL`)
      .map((row) => String(row.session_key) as CliSessionKey);
  }

  /** One row as the wire sees it, for the mutation answers. */
  viewOf(row: Row): CliWorkbenchSessionView {
    return this.workbenchView(row);
  }

  private workbenchView(row: Row, preloadedSegmentCount?: number): CliWorkbenchSessionView {
    const sessionKey = row.session_key === null ? null : (String(row.session_key) as CliSessionKey);
    const wbId = String(row.id);
    const segmentCount = preloadedSegmentCount ?? Number(
      this.store.get("SELECT COUNT(*) AS n FROM cli_agent_workbench_segments WHERE workbench_id=?", wbId)?.n ?? 0,
    );
    const activeAccountId = typeof row.active_account_id === "string" && row.active_account_id ? row.active_account_id : undefined;
    const hasPendingHandoff = typeof row.pending_handoff_json === "string" && row.pending_handoff_json.length > 0;
    return {
      id: wbId,
      cwd: String(row.cwd),
      parentId: row.parent_id === null ? null : String(row.parent_id),
      kind: String(row.kind) as CliWorkbenchKind,
      title: String(row.title),
      archived: row.archived === 1,
      deleted: row.deleted_at !== null,
      version: Number(row.version),
      createdAt: Number(row.created_at),
      updatedAt: Number(row.updated_at),
      sessionKey,
      deviceId: row.device_id === null ? null : String(row.device_id),
      engine: row.engine === null ? null : (String(row.engine) as CliWorkbenchSessionView["engine"]),
      ...(activeAccountId ? { activeAccountId } : {}),
      ...(segmentCount > 1 ? { segmentCount } : {}),
      ...(hasPendingHandoff ? { hasPendingHandoff: true } : {}),
    };
  }

  // -------------------------------------------------------------------------
  // Multi-account switching & logical segments (Scheme C)

  segmentsOf(workbenchId: string): Array<{ seq: number; sessionKey: string; accountId: string | null; accountName: string; transition: string; createdAt: number }> {
    return this.store.all(
      "SELECT * FROM cli_agent_workbench_segments WHERE workbench_id=? ORDER BY seq ASC",
      workbenchId,
    ).map((r) => ({
      seq: Number(r.seq),
      sessionKey: String(r.session_key),
      accountId: r.account_id === null ? null : String(r.account_id),
      accountName: String(r.account_name ?? ""),
      transition: String(r.transition ?? "initial"),
      createdAt: Number(r.created_at),
    }));
  }

  eventsOf(workbenchId: string): Array<{ id: string; afterSessionKey: string; afterTurnId: string | null; accountId: string | null; accountName: string; transition: "native" | "handoff"; pending: boolean; createdAt: number }> {
    return this.store.all(
      "SELECT * FROM cli_agent_workbench_events WHERE workbench_id=? ORDER BY created_at ASC, id ASC",
      workbenchId,
    ).map((r) => ({
      id: String(r.id),
      afterSessionKey: String(r.after_session_key),
      afterTurnId: typeof r.after_turn_id === "string" && r.after_turn_id ? r.after_turn_id : null,
      accountId: r.account_id === null ? null : String(r.account_id),
      accountName: String(r.account_name ?? ""),
      transition: r.transition === "handoff" ? "handoff" : "native",
      pending: r.pending === 1,
      createdAt: Number(r.created_at),
    }));
  }

  foldedSessionKeys(): Set<string> {
    const rows = this.store.all(
      `SELECT s.session_key FROM cli_agent_workbench_segments s
       JOIN cli_agent_workbench w ON w.id = s.workbench_id
       WHERE w.deleted_at IS NULL AND w.session_key IS NOT NULL AND s.session_key != w.session_key
       UNION
       SELECT session_key FROM cli_agent_abandoned_starts WHERE session_key IS NOT NULL`,
    );
    return new Set(rows.map((r) => String(r.session_key)));
  }

  allSessionKeysFor(workbenchId: string): string[] {
    const keys = new Set<string>();
    const wb = this.store.get("SELECT session_key FROM cli_agent_workbench WHERE id=?", workbenchId);
    if (wb && typeof wb.session_key === "string" && wb.session_key) keys.add(wb.session_key);
    for (const seg of this.segmentsOf(workbenchId)) keys.add(seg.sessionKey);
    return [...keys];
  }

  activeSessionKeyFor(key: string): CliSessionKey {
    const row = this.find(key);
    return (typeof row?.session_key === "string" && row.session_key ? row.session_key : key) as CliSessionKey;
  }

  activeAccountIdFor(key: string): string | undefined {
    const row = this.find(key);
    return typeof row?.active_account_id === "string" && row.active_account_id ? row.active_account_id : undefined;
  }

  hasPendingHandoff(key: string): boolean {
    const row = this.find(key);
    return typeof row?.pending_handoff_json === "string" && row.pending_handoff_json.length > 0;
  }

  hasOlderSegments(key: string): boolean {
    const row = this.find(key);
    if (!row) return false;
    const count = Number(this.store.get("SELECT COUNT(*) AS n FROM cli_agent_workbench_segments WHERE workbench_id=?", String(row.id))?.n ?? 0);
    return count > 1;
  }

  initialNextBefore(key: string, page: { items: readonly CliItem[]; more?: boolean; view?: "conversation" | "detail" }): string | undefined {
    const row = this.find(key);
    if (!row) return undefined;
    const segments = this.segmentsOf(String(row.id));
    if (segments.length <= 1) return undefined;
    // While paging within the latest segment, return undefined so clients use raw cursors
    // with full view/epoch/advance checks. Only emit `seg:<prevSeq>:` when crossing segments.
    const prev = segments[segments.length - 2];
    if (!page.more && prev) return `seg:${prev.seq}:`;
    return undefined;
  }

  decorateInitialPage(
    key: string,
    page: { items: CliItem[]; more?: boolean; view?: "conversation" | "detail" },
  ): { items: CliItem[]; more: boolean; nextBefore?: string } | null {
    const row = this.find(key);
    if (!row) return null;
    const wbId = String(row.id);
    const segments = this.segmentsOf(wbId);
    const events = this.eventsOf(wbId);
    if (segments.length <= 1 && events.length === 0) return null;
    const rawItems = page.items;
    let items = [...rawItems];
    let more = Boolean(page.more);
    const seen = new Set<string>();
    const take = (list: typeof events) => list.filter((e) => {
      if (seen.has(e.id)) return false;
      seen.add(e.id);
      return true;
    });
    const toNotice = (ev: (typeof events)[number]): CliItem => ({
      kind: "notice",
      id: `evt:${ev.id}`,
      turnId: `evt:${ev.id}`,
      ts: ev.createdAt,
      level: "info",
      text: ev.transition === "handoff"
        ? (ev.pending ? `将在下一条消息切换至「${ev.accountName}」· 待交接上下文` : `已切换至「${ev.accountName}」· 已交接上下文`)
        : `已切换至「${ev.accountName}」`,
    });
    const latestKey = segments.length > 0 ? segments[segments.length - 1].sessionKey : String(row.session_key ?? key);
    if (segments.length > 1) {
      const prevSeg = segments[segments.length - 2];
      if (!page.more) {
        const boundary = take(events.filter((e) => e.afterSessionKey === prevSeg.sessionKey && e.transition === "handoff")).map(toNotice);
        if (boundary.length) items = [...boundary, ...items];
        more = true;
      }
    }
    const segEvents = take(events.filter((e) => e.afterSessionKey === latestKey));
    const tail: CliItem[] = [];
    for (const ev of segEvents) {
      if (ev.afterTurnId && rawItems.length) {
        let lastIdx = -1;
        for (let i = rawItems.length - 1; i >= 0; i -= 1) {
          if (rawItems[i].turnId === ev.afterTurnId || rawItems[i].id === ev.afterTurnId) { lastIdx = i; break; }
        }
        if (lastIdx >= 0) {
          const anchorId = rawItems[lastIdx].id;
          const insertAt = items.findIndex((it) => it.id === anchorId);
          if (insertAt >= 0) { items.splice(insertAt + 1, 0, toNotice(ev)); continue; }
        }
        if (ev.pending) tail.push(toNotice(ev));
      } else {
        tail.push(toNotice(ev));
      }
    }
    if (tail.length) items = [...items, ...tail];
    if (segments.length > 1 && page.more) {
      const pendingNotices = take(events.filter((e) => e.pending && e.transition === "handoff")).map(toNotice);
      if (pendingNotices.length) items = [...items, ...pendingNotices];
    }
    const nextBefore = this.initialNextBefore(key, page);
    return { items, more, ...(nextBefore ? { nextBefore } : {}) };
  }

  isAccountReferenced(deviceId: string, accountId: string): boolean {
    const direct = this.store.get(
      "SELECT 1 FROM cli_agent_workbench WHERE deleted_at IS NULL AND device_id=? AND active_account_id=? LIMIT 1",
      deviceId, accountId,
    );
    if (direct) return true;
    const segment = this.store.get(
      `SELECT 1 FROM cli_agent_workbench_segments s
       JOIN cli_agent_workbench w ON w.id = s.workbench_id
       WHERE w.deleted_at IS NULL AND w.device_id=? AND s.account_id=? LIMIT 1`,
      deviceId, accountId,
    );
    if (segment) return true;
    const session = this.store.get(
      `SELECT 1 FROM cli_agent_sessions s
       WHERE s.device_id=? AND s.account_id=?
         AND NOT EXISTS (SELECT 1 FROM cli_agent_workbench w WHERE w.session_key = s.key AND w.deleted_at IS NOT NULL)
       LIMIT 1`,
      deviceId, accountId,
    );
    if (session) return true;
    for (const row of this.store.all(
      "SELECT pending_handoff_json FROM cli_agent_workbench WHERE deleted_at IS NULL AND device_id=? AND pending_handoff_json IS NOT NULL",
      deviceId,
    )) {
      try {
        const parsed = JSON.parse(this.store.decrypt(String(row.pending_handoff_json))) as PendingHandoffPayload;
        if (parsed.targetAccountId === accountId || parsed.sourceAccountId === accountId) return true;
      } catch { /* ignore */ }
    }
    return false;
  }

  withLock<T>(workbenchId: string, fn: () => Promise<T>): Promise<T> {
    return this.withWorkbenchLock(workbenchId, fn);
  }

  private withWorkbenchLock<T>(workbenchId: string, fn: () => Promise<T>): Promise<T> {
    const prev = this.accountLocks.get(workbenchId) ?? Promise.resolve();
    const next = prev.catch(() => undefined).then(fn);
    this.accountLocks.set(workbenchId, next);
    const cleanup = () => {
      if (this.accountLocks.get(workbenchId) === next) this.accountLocks.delete(workbenchId);
    };
    void next.then(cleanup, cleanup);
    return next;
  }

  private decodePendingHandoff(raw: unknown): PendingHandoffPayload | null {
    if (typeof raw !== "string" || !raw) return null;
    try {
      return JSON.parse(this.store.decrypt(raw)) as PendingHandoffPayload;
    } catch {
      throw new CliOpError("conflict", "待交接上下文已损坏，请重新切换账号");
    }
  }

  private isInActiveTeam(sessionKey: string): boolean {
    try {
      const lead = this.store.get(
        "SELECT 1 FROM cli_team_runs WHERE lead_key=? AND status IN ('active','paused') LIMIT 1",
        sessionKey,
      );
      if (lead) return true;
      const worker = this.store.get(
        `SELECT 1 FROM cli_team_workers w
         JOIN cli_team_runs r ON r.id = w.run_id
         WHERE w.session_key=? AND r.status IN ('active','paused') AND w.status IN ('starting','active') LIMIT 1`,
        sessionKey,
      );
      return Boolean(worker);
    } catch {
      throw new CliOpError("unknown", "无法核对协作状态，请稍后重试");
    }
  }

  private latestTurnId(sessionKey: string): string | null {
    const conv = this.store.get(
      "SELECT turn_id FROM cli_agent_conversation WHERE session_key=? ORDER BY seq DESC, ts DESC LIMIT 1",
      sessionKey,
    );
    if (typeof conv?.turn_id === "string" && conv.turn_id) return conv.turn_id;
    const item = this.store.get(
      "SELECT item_id FROM cli_agent_items WHERE session_key=? ORDER BY seq DESC, ts DESC LIMIT 1",
      sessionKey,
    );
    return typeof item?.item_id === "string" && item.item_id ? item.item_id : null;
  }

  private savePendingPayload(workbenchId: string, payload: PendingHandoffPayload): void {
    this.store.run(
      "UPDATE cli_agent_workbench SET pending_handoff_json=?, version=version+1, updated_at=? WHERE id=?",
      this.store.encrypt(JSON.stringify(payload)), now(), workbenchId,
    );
  }

  private rebindPendingStartedKey(workbenchId: string, parsed: PendingHandoffPayload, oldStartedKey: string, newKey: string): PendingHandoffPayload {
    const updated: PendingHandoffPayload = { ...parsed, startedKey: newKey };
    const at = now();
    const encrypted = this.store.encrypt(JSON.stringify(updated));
    this.store.transaction(() => {
      this.store.run("UPDATE cli_agent_workbench_segments SET session_key=? WHERE workbench_id=? AND session_key=?", newKey, workbenchId, oldStartedKey);
      this.store.run("UPDATE cli_agent_workbench SET session_key=?, pending_handoff_json=?, version=version+1, updated_at=? WHERE id=?", newKey, encrypted, at, workbenchId);
      this.store.run("UPDATE cli_agent_queue_state SET session_key=?, updated_at=? WHERE workbench_id=?", newKey, at, workbenchId);
      this.store.run("UPDATE cli_agent_outbox SET session_key=? WHERE workbench_id=? AND status IN ('pending','claimed')", newKey, workbenchId);
    });
    this.pushWorkbench();
    return updated;
  }

  private isSyncingStartedKey(parsed: PendingHandoffPayload): boolean {
    return Boolean(parsed.startedKey && parsed.startedAt !== undefined && now() - parsed.startedAt < 15_000);
  }

  private adoptStartedHandoffInTx(workbenchId: string, parsed: PendingHandoffPayload, oldKey: string, newKey: string): PendingHandoffPayload {
    const at = now();
    const launchMatches = (parsed.launchVersion ?? 0) === (parsed.startedLaunchVersion ?? parsed.launchVersion ?? 0);
    const updatedPayload: PendingHandoffPayload = {
      ...parsed,
      startedKey: newKey,
      startedAt: at,
      launchDirty: launchMatches ? undefined : true,
    };
    const encrypted = this.store.encrypt(JSON.stringify(updatedPayload));
    const wb = this.rowOf(workbenchId);
    const newSession = this.hub.session(newKey);
    const parsedNew = parseCliKey(newKey);
    const deviceId = newSession?.deviceId ?? parsedNew?.deviceId ?? String(wb?.device_id ?? "");
    const engine = newSession?.engine ?? parsedNew?.engine ?? parsed.engine ?? (typeof wb?.engine === "string" ? wb.engine : null);
    if (oldKey && oldKey !== newKey) {
      this.ensureInitialSegment(workbenchId, oldKey, parsed.sourceAccountId ?? null, "");
    }
    const alreadySeg = this.store.get(
      "SELECT 1 FROM cli_agent_workbench_segments WHERE workbench_id=? AND session_key=? LIMIT 1",
      workbenchId, newKey,
    );
    if (!alreadySeg) {
      const maxSeqRow = this.store.get("SELECT COALESCE(MAX(seq), 0) AS m FROM cli_agent_workbench_segments WHERE workbench_id=?", workbenchId);
      const nextSeq = Number(maxSeqRow?.m ?? 0) + 1;
      this.store.insert("cli_agent_workbench_segments", {
        workbench_id: workbenchId,
        seq: nextSeq,
        session_key: newKey,
        account_id: parsed.targetAccountId,
        account_name: parsed.targetAccountName,
        transition: "handoff",
        created_at: at,
      });
    }
    this.store.run(
      "UPDATE cli_agent_workbench SET session_key=?, device_id=?, engine=?, cwd=?, active_account_id=?, pending_handoff_json=?, version=version+1, updated_at=? WHERE id=?",
      newKey,
      deviceId,
      engine,
      newSession?.cwd ?? parsed.cwd,
      parsed.targetAccountId,
      encrypted,
      at,
      workbenchId,
    );
    this.store.run(
      `INSERT INTO cli_agent_queue_state(workbench_id,session_key,paused,pause_reason,next_seq,updated_at)
       VALUES(?,?,0,NULL,1,?)
       ON CONFLICT(workbench_id) DO UPDATE SET session_key=excluded.session_key,updated_at=excluded.updated_at`,
      workbenchId, newKey, at,
    );
    this.store.run("UPDATE cli_agent_outbox SET session_key=? WHERE workbench_id=? AND status IN ('pending','claimed')", newKey, workbenchId);
    return updatedPayload;
  }

  private adoptStartedHandoff(workbenchId: string, parsed: PendingHandoffPayload, oldKey: string, newKey: string): PendingHandoffPayload {
    let updated!: PendingHandoffPayload;
    this.store.transaction(() => {
      updated = this.adoptStartedHandoffInTx(workbenchId, parsed, oldKey, newKey);
    });
    this.pushWorkbench();
    return updated;
  }

  private adoptAndRestoreWaiting(workbenchId: string, parsed: PendingHandoffPayload, oldKey: string, settledKey: string): void {
    const waitingId = parsed.waitingEntryId;
    this.store.transaction(() => {
      this.adoptStartedHandoffInTx(workbenchId, { ...parsed, waitingEntryId: undefined }, oldKey, settledKey);
      if (waitingId) {
        this.store.run(
          "UPDATE cli_agent_outbox SET status='pending', op_id=NULL, session_key=?, version=version+1, updated_at=? WHERE id=? AND status='uncertain' AND op_id IS NULL",
          settledKey, now(), waitingId,
        );
        this.clearResolvedPause(workbenchId);
      }
    });
    this.pushWorkbench();
    this.hub.emitSessionDelta([settledKey], oldKey && oldKey !== settledKey ? [oldKey] : []);
    this.pushQueue(workbenchId);
  }

  private failPendingStart(workbenchId: string, parsed: PendingHandoffPayload, errorCode: CliErrorCode): void {
    const candidateIds = new Set<string>();
    if (parsed.waitingEntryId) candidateIds.add(parsed.waitingEntryId);
    if (parsed.firstEntryId) candidateIds.add(parsed.firstEntryId);
    this.store.transaction(() => {
      this.savePendingPayload(workbenchId, { ...parsed, startOpId: undefined, waitingEntryId: undefined });
      let failedAny = false;
      for (const entryId of candidateIds) {
        const ch = Number(this.store.run(
          "UPDATE cli_agent_outbox SET status='failed', error_code=?, version=version+1, updated_at=? WHERE id=? AND status IN ('pending','claimed','uncertain') AND op_id IS NULL",
          errorCode, now(), entryId,
        ).changes);
        if (ch > 0) failedAny = true;
      }
      if (failedAny) this.pause(workbenchId, "failed");
    });
    this.pushWorkbench();
    this.pushQueue(workbenchId);
  }

  private clearPreSendRetry(workbenchId: string): void {
    this.preSendRetries.delete(workbenchId);
    const existing = this.preSendRetryTimers.get(workbenchId);
    if (existing) {
      clearTimeout(existing);
      this.preSendRetryTimers.delete(workbenchId);
    }
  }

  private hasCommittedOrInFlightFirstSend(parsed: PendingHandoffPayload): boolean {
    if (!parsed.firstEntryId) return false;
    const row = this.store.get("SELECT status, op_id FROM cli_agent_outbox WHERE id=?", parsed.firstEntryId);
    if (!row) return false;
    return row.op_id !== null && row.status !== "failed" && row.status !== "withdrawn";
  }

  private revertUncommittedHandoffSegmentInTx(workbenchId: string, startedKey: string, fallbackKey: string): void {
    const at = now();
    const fallbackSession = this.hub.session(fallbackKey);
    const parsedFallback = parseCliKey(fallbackKey);
    this.store.run("DELETE FROM cli_agent_workbench_segments WHERE workbench_id=? AND session_key=?", workbenchId, startedKey);
    this.store.run(
      "UPDATE cli_agent_workbench SET session_key=?, device_id=COALESCE(?,device_id), engine=COALESCE(?,engine), version=version+1, updated_at=? WHERE id=?",
      fallbackKey,
      fallbackSession?.deviceId ?? parsedFallback?.deviceId ?? null,
      fallbackSession?.engine ?? parsedFallback?.engine ?? null,
      at,
      workbenchId,
    );
    this.store.run("UPDATE cli_agent_queue_state SET session_key=?, updated_at=? WHERE workbench_id=?", fallbackKey, at, workbenchId);
    this.store.run("UPDATE cli_agent_outbox SET session_key=? WHERE workbench_id=? AND status IN ('pending','claimed')", fallbackKey, workbenchId);
  }

  async updatePendingLaunch(
    actor: string,
    key: string,
    launch: CliLaunchOptions,
    bodyAccountId?: string,
  ): Promise<{ key: string; pendingHandoff: boolean }> {
    const wb = this.find(key);
    if (!wb) return { key, pendingHandoff: false };
    const wbId = String(wb.id);
    const fresh = this.rowOf(wbId);
    if (!fresh || typeof fresh.pending_handoff_json !== "string" || !fresh.pending_handoff_json) {
      return { key: String(fresh?.session_key ?? key), pendingHandoff: false };
    }
    const pendingAcc = typeof fresh.active_account_id === "string" && fresh.active_account_id ? fresh.active_account_id : undefined;
    if (bodyAccountId && pendingAcc && bodyAccountId !== pendingAcc) {
      throw new CliOpError("conflict", "当前会话有待交接账号，请先完成发送或切换账号");
    }
    const parsed = this.decodePendingHandoff(fresh.pending_handoff_json);
    if (!parsed) return { key: String(fresh.session_key ?? key), pendingHandoff: false };
    const updated: PendingHandoffPayload = {
      ...parsed,
      ...(launch.model !== undefined ? { model: launch.model || undefined } : {}),
      ...(launch.effort !== undefined ? { effort: launch.effort || undefined } : {}),
      ...(launch.permissions !== undefined ? { permissions: launch.permissions } : {}),
    };
    const changed = updated.model !== parsed.model || updated.effort !== parsed.effort || updated.permissions !== parsed.permissions;
    const updatedDirty: PendingHandoffPayload = changed
      ? { ...updated, launchDirty: true, launchVersion: (parsed.launchVersion ?? 0) + 1 }
      : updated;
    if (!parsed.startedKey || (!changed && !parsed.launchDirty)) {
      if (changed) this.savePendingPayload(wbId, updatedDirty);
      return { key: parsed.startedKey ?? String(fresh.session_key ?? key), pendingHandoff: true };
    }
    const startedSession = this.hub.session(parsed.startedKey);
    if (!startedSession) {
      if (this.isSyncingStartedKey(parsed)) {
        throw new CliOpError("busy", "新会话正在同步列表，请稍候");
      }
      if (this.hasCommittedOrInFlightFirstSend(parsed)) {
        throw new CliOpError("busy", "首条交接消息正在等待确认，请稍后再试");
      }
      // Verify with the node before dropping the segment so a delayed-sync live process is never orphaned.
      const stopped = await this.hub.stopSession(actor, parsed.startedKey, false).catch((err) => {
        if (err instanceof CliOpError && err.code === "not_found") return { stopped: true };
        throw err;
      });
      if (!stopped.stopped) throw new CliOpError("busy", "无法确认待交接终端状态，请稍后重试");
      // Confirmed absent or stopped on node: drop the dead segment row so history & switchAccount stay anchored on sourceSessionKey.
      const fallbackKey = parsed.sourceSessionKey ?? this.segmentsOf(wbId).find((s) => s.sessionKey !== parsed.startedKey)?.sessionKey ?? String(fresh.session_key ?? key);
      this.store.transaction(() => {
        const latestRow = this.rowOf(wbId);
        const latestParsed = latestRow ? this.decodePendingHandoff(latestRow.pending_handoff_json) : null;
        if (!latestParsed || latestParsed.startedKey !== parsed.startedKey) return;
        if (this.hasCommittedOrInFlightFirstSend(latestParsed)) {
          throw new CliOpError("busy", "首条交接消息正在等待确认，请稍后再试");
        }
        const cleared: PendingHandoffPayload = {
          ...updated,
          startedKey: undefined,
          startOpId: undefined,
          firstEntryId: undefined,
          firstSendOpId: undefined,
          waitingEntryId: undefined,
        };
        if (parsed.startedKey && fallbackKey !== parsed.startedKey) {
          this.revertUncommittedHandoffSegmentInTx(wbId, parsed.startedKey, fallbackKey);
        }
        this.savePendingPayload(wbId, cleared);
      });
      this.pushWorkbench();
      return { key: fallbackKey, pendingHandoff: true };
    }
    if (startedSession.state === "running" || startedSession.state === "waiting") {
      throw new CliOpError("busy", "新会话正在运行，请等待结束后再更改设置");
    }
    const supportsLaunchOptions = this.hub.hasFeature(startedSession.deviceId, "launchOptions");
    const effectiveLaunch: CliLaunchOptions = {
      ...(updated.model && (supportsLaunchOptions || launch.model !== undefined) ? { model: updated.model } : {}),
      ...(updated.effort && (supportsLaunchOptions || launch.effort !== undefined) ? { effort: updated.effort } : {}),
      permissions: updated.permissions ?? unrecordedPermission(actor),
    };
    if (effectiveLaunch.permissions && !this.hub.supportsPermission(startedSession.deviceId, effectiveLaunch.permissions)) {
      throw new CliOpError("invalid", "目标设备不支持所选权限模式");
    }
    if (startedSession.state === "stopped") {
      // Persist updated launch; the next materialize/send will resume with these options.
      this.savePendingPayload(wbId, updated);
      return { key: parsed.startedKey, pendingHandoff: true };
    }
    if (!isManagedProtocol(startedSession)) {
      const stopped = await this.hub.stopSession(actor, parsed.startedKey, false).catch((err) => {
        if (err instanceof CliOpError && err.code === "not_found") return { stopped: true };
        throw err;
      });
      if (!stopped.stopped) {
        throw new CliOpError("conflict", "无法重启已启动的待交接会话以应用新权限");
      }
    }
    // Persist the updated launch (with launchDirty=true) immediately after stopping so a failed restart retries cleanly.
    this.savePendingPayload(wbId, updatedDirty);
    const continued = await this.hub.continueSession(actor, parsed.startedKey, effectiveLaunch, updatedDirty.targetAccountId);
    const updatedClean: PendingHandoffPayload = { ...updatedDirty, launchDirty: undefined };
    let finalKey = parsed.startedKey;
    if (continued.key !== parsed.startedKey) {
      this.rebindPendingStartedKey(wbId, updatedClean, parsed.startedKey, continued.key);
      finalKey = continued.key;
    } else {
      this.savePendingPayload(wbId, updatedClean);
    }
    return { key: finalKey, pendingHandoff: false };
  }

  async materializeForTerminal(
    actor: string,
    key: string,
    launch?: CliLaunchOptions,
  ): Promise<{ key: string; permissions?: CliSessionView["permissions"]; applied?: boolean }> {
    const wb = this.find(key);
    if (!wb) return { key };
    const engine = wb.engine ?? parseCliKey(key)?.engine;
    if (engine === "agy" || engine === "zcode" || engine === "pi") {
      throw new CliOpError("conflict", "该引擎不支持远程终端");
    }
    const res = await this.materializePendingHandoff(actor, String(wb.id), undefined, launch);
    const finalKey = res?.newKey ?? String(wb.session_key ?? key);
    const live = this.hub.session(finalKey);
    // Only return permissions confirmed by the hub/executor (never echo requested `parsed.permissions`).
    return {
      key: finalKey,
      ...(live?.permissions ? { permissions: live.permissions } : {}),
      ...(res?.applied !== undefined ? { applied: res.applied } : {}),
    };
  }

  private ensureInitialSegment(workbenchId: string, sessionKey: string, accountId: string | null, accountName: string) {
    const existing = this.store.get("SELECT 1 FROM cli_agent_workbench_segments WHERE workbench_id=? LIMIT 1", workbenchId);
    if (existing) return;
    this.store.insert("cli_agent_workbench_segments", {
      workbench_id: workbenchId,
      seq: 1,
      session_key: sessionKey,
      account_id: accountId,
      account_name: accountName,
      transition: "initial",
      created_at: now(),
    });
  }

  private syntheticStoppedSession(wb: Row, key: string): CliSessionView | null {
    const deviceId = typeof wb.device_id === "string" && wb.device_id ? wb.device_id : parseCliKey(key)?.deviceId;
    const engine = typeof wb.engine === "string" && wb.engine ? wb.engine : parseCliKey(key)?.engine;
    const parsed = parseCliKey(key);
    if (!deviceId || !engine || !parsed) return null;
    const colon = parsed.ref.indexOf(":");
    const nativeId = colon >= 0 ? parsed.ref.slice(colon + 1) : parsed.ref;
    return {
      key: key as CliSessionKey,
      deviceId,
      engine: engine as CliSessionView["engine"],
      nativeId,
      configDir: "",
      cwd: String(wb.cwd ?? ""),
      title: String(wb.title ?? ""),
      state: "stopped",
      online: this.hub.isDeviceOnline(deviceId),
      hidden: false,
      lastActivityAt: Number(wb.updated_at ?? now()),
    };
  }

  async switchAccount(
    actor: string,
    key: string,
    targetAccountId: string,
    forceStop = false,
    expectedStartOpId?: string,
  ): Promise<{ mode: "noop" | "native" | "handoff"; session: CliWorkbenchSessionView }> {
    const initialWb = this.find(key) ?? this.ensureSession(key);
    const wbId = String(initialWb.id);
    return this.withWorkbenchLock(wbId, async () => {
      const wb = this.rowOf(wbId);
      if (!wb || !wb.session_key) throw new CliOpError("not_found");
      const currentKey = String(wb.session_key);
      const existingPending = this.decodePendingHandoff(wb.pending_handoff_json);
      let session = this.hub.session(currentKey);
      let pendingRevert: { startedKey: string; fallbackKey: string } | null = null;
      let effectiveCurrentKey = currentKey;

      if (existingPending && (!session || existingPending.startedKey === currentKey)) {
        const segs = this.segmentsOf(wbId);
        const fallback = existingPending.sourceSessionKey
          ?? (segs.length >= 2 && segs[segs.length - 1].sessionKey === currentKey ? segs[segs.length - 2].sessionKey : undefined);
        if (!session && fallback && fallback !== currentKey) {
          session = this.hub.session(fallback) ?? this.syntheticStoppedSession(wb, fallback);
          effectiveCurrentKey = fallback;
          if (existingPending.startedKey === currentKey) {
            pendingRevert = { startedKey: currentKey, fallbackKey: fallback };
          }
        }
      }
      if (!session) throw new CliOpError("not_found");
    if (this.hub.isDeviceSyncing(session.deviceId)) throw new CliOpError("busy", "设备正在同步状态，请稍后重试");
      if (!this.hub.isDeviceOnline(session.deviceId)) throw new CliOpError("device_offline");
      this.hub.requireFeature(session.deviceId, "accounts");
      const accounts = this.hub.accounts(session.deviceId);
      const target = accounts.find((a) => a.id === targetAccountId);
      if (!target || target.engine !== session.engine) throw new CliOpError("not_found", "账号不存在");
      // An API account's check only warns; its endpoint may refuse the model list and still answer messages.
      if (target.status !== "ok" && !(target.api && target.status === "unknown")) throw new CliOpError("conflict", target.statusDetail || "目标账号尚未登录或不可用");
      if (isExternalCliSession(session)) throw new CliOpError("conflict", "该会话正在外部终端运行，请先在外部结束");

      const baseAccountId = (pendingRevert ? existingPending?.sourceAccountId : undefined)
        ?? session.accountId
        ?? accounts.find((a) => a.engine === session.engine && a.builtIn)?.id
        ?? null;
      const baseAccount = accounts.find((a) => a.id === baseAccountId) ?? null;
      const explicitAccountId = (typeof wb.active_account_id === "string" && wb.active_account_id)
        ? wb.active_account_id
        : null;

      let effectiveSession = session;
      let effectiveBaseAccountId = baseAccountId;
      let effectiveBaseAccount = baseAccount;
      let abandonStartOpId: string | null = null;
      if (expectedStartOpId !== undefined) {
        // An abandon confirmation is strictly scoped to that exact unknown start op — never let a stale
        // confirmation silently force-stop a started/running session or a newer handoff.
        const pendingStartOp = existingPending && !existingPending.startedKey && existingPending.startOpId
          ? this.store.get("SELECT status, finished_at FROM cli_agent_ops WHERE id=?", existingPending.startOpId)
          : undefined;
        const canRecover = pendingStartOp?.status === "unknown" && pendingStartOp.finished_at !== null;
        if (!existingPending || existingPending.startedKey || !canRecover) {
          throw new CliOpError("conflict", "启动状态已变化，请刷新后重试");
        }
        if (existingPending.startOpId !== expectedStartOpId) {
          throw new CliOpError("busy", `handoff_start_unknown:${existingPending.startOpId}`);
        }
      }
      if (existingPending) {
        const pendingStartOp = existingPending.startOpId && !existingPending.startedKey
          ? this.store.get("SELECT status, finished_at FROM cli_agent_ops WHERE id=?", existingPending.startOpId)
          : undefined;
        const canRecoverUnknownStart = pendingStartOp?.status === "unknown" && pendingStartOp.finished_at !== null;
        if (existingPending.targetAccountId === target.id && !canRecoverUnknownStart) {
          return { mode: "noop", session: this.workbenchView(wb) };
        }
        if (existingPending.firstEntryId) {
          const firstRow = this.store.get("SELECT status, op_id FROM cli_agent_outbox WHERE id=?", existingPending.firstEntryId);
          const st = typeof firstRow?.status === "string" ? firstRow.status : "";
          const waitingUnstarted = canRecoverUnknownStart && firstRow?.op_id === null;
          if ((st === "claimed" || st === "uncertain") && !waitingUnstarted) {
            throw new CliOpError("busy", "首条交接消息正在等待确认，请稍后再切换");
          }
        }
        if (existingPending.startedKey) {
          const startedKey = existingPending.startedKey;
          const startedSession = this.hub.session(startedKey);
          if (!startedSession && this.isSyncingStartedKey(existingPending)) {
            throw new CliOpError("busy", "新会话正在同步列表，请稍候");
          }
          if (startedSession && (startedSession.state === "running" || startedSession.state === "waiting") && !forceStop) {
            throw new CliOpError("busy", "session_busy");
          }
          if (!pendingRevert) {
            const segs = this.segmentsOf(wbId);
            const prevSeg = segs.length >= 2 && segs[segs.length - 1].sessionKey === startedKey ? segs[segs.length - 2] : null;
            if (prevSeg) {
              const prevSession = this.hub.session(prevSeg.sessionKey) ?? this.syntheticStoppedSession(wb, prevSeg.sessionKey);
              if (!prevSession) throw new CliOpError("conflict", "无法恢复切换前的原会话，请重试发送");
              effectiveCurrentKey = prevSeg.sessionKey;
              effectiveSession = prevSession;
              effectiveBaseAccountId = existingPending.sourceAccountId ?? prevSeg.accountId ?? prevSession.accountId ?? accounts.find((a) => a.engine === prevSession.engine && a.builtIn)?.id ?? null;
              effectiveBaseAccount = accounts.find((a) => a.id === effectiveBaseAccountId) ?? null;
              pendingRevert = { startedKey, fallbackKey: prevSeg.sessionKey };
            }
          }
        } else if (existingPending.startOpId) {
          if (pendingStartOp?.status === "sent" || (pendingStartOp?.status === "unknown" && pendingStartOp.finished_at === null)) {
            throw new CliOpError("busy", "上次切换的新会话仍在启动中，请等待结果返回后再切换");
          }
          if (canRecoverUnknownStart) {
            if (!forceStop || expectedStartOpId !== existingPending.startOpId) {
              throw new CliOpError("busy", `handoff_start_unknown:${existingPending.startOpId}`);
            }
            abandonStartOpId = existingPending.startOpId ?? null;
          }
        }
      } else if (explicitAccountId === target.id) {
        return { mode: "noop", session: this.workbenchView(wb) };
      } else if (!explicitAccountId && baseAccountId === target.id) {
        // Persist explicit account confirmation so unbound shared-dir sessions pass strict resolution on continue/fork.
        const at = now();
        this.store.transaction(() => {
          this.ensureInitialSegment(wbId, effectiveCurrentKey, target.id, target.name);
          this.store.run("UPDATE cli_agent_workbench SET active_account_id=?, version=version+1, updated_at=? WHERE id=?", target.id, at, wbId);
        });
        this.pushWorkbench();
        return { mode: "native", session: this.workbenchView(this.rowOf(wbId) as Row) };
      }

      // Validate the new target BEFORE mutating or reverting any uncommitted handoff segment.
      const cancellingBack = Boolean(existingPending && effectiveBaseAccountId === target.id);
      if (!cancellingBack) {
        if ((effectiveSession.state === "running" || effectiveSession.state === "waiting") && !forceStop) {
          throw new CliOpError("busy", "session_busy");
        }
        const sameHomeCheck = Boolean(effectiveBaseAccount && effectiveBaseAccount.continuationKey && effectiveBaseAccount.continuationKey === target.continuationKey);
        if (!sameHomeCheck && this.isInActiveTeam(effectiveCurrentKey)) {
          throw new CliOpError("conflict", "活跃协作中的会话暂不支持跨目录切换账号");
        }
      }

      // Pause queue with dedicated `switching` barrier only if not already paused by user/stop/error.
      this.clearPreSendRetry(wbId);
      const prevPause = this.queueState(wbId);
      this.switching.add(wbId);
      if (!prevPause.paused) {
        this.pause(wbId, "switching");
      }
      let abandonedCommitted = false;
      let abandonedKnownKey: string | null = null;
      try {
        // Stop any live uncommitted startedKey only after all target validations have passed.
        // Also attempt stop when `startedSession` is missing from Core cache (e.g. not synced yet past grace).
        if (existingPending?.startedKey) {
          const startedSession = this.hub.session(existingPending.startedKey);
          if (!startedSession || startedSession.state === "running" || startedSession.state === "waiting" || startedSession.state === "idle") {
            const stopped = await this.hub.stopSession(actor, existingPending.startedKey, forceStop).catch((err) => {
              if (err instanceof CliOpError && err.code === "not_found") return { stopped: true };
              throw err;
            });
            if (!stopped.stopped) {
              throw new CliOpError("busy", "上次切换的新会话仍在运行，请先停止后再切换");
            }
          }
        }

        const settleAbandonedWaitingInTx = () => {
          if (!abandonStartOpId) return;
          // Fail ALL non-compact `pending` rows (matching pumpOnce, including edited/idle-queued `steer` rows
          // and entries carrying a stale op_id from a prior `busy` reply), plus in-flight `claimed` ordinary
          // send/queue rows with op_id IS NULL, plus any `uncertain` row explicitly bound to this abandoned start.
          // Never touch `claimed` steer/question-feedback rows, compact rows, or unrelated `uncertain` rows.
          let ch = Number(this.store.run(
            `UPDATE cli_agent_outbox SET status='failed', error_code='unknown', op_id=NULL, version=version+1, updated_at=?
             WHERE workbench_id=? AND seq != ? AND (
               status='pending'
               OR (delivery IN ('send','queue') AND status='claimed' AND op_id IS NULL)
             )`,
            now(), wbId, COMPACT_SEQ,
          ).changes);
          const boundIds = new Set<string>();
          if (existingPending?.waitingEntryId) boundIds.add(existingPending.waitingEntryId);
          if (existingPending?.firstEntryId) boundIds.add(existingPending.firstEntryId);
          for (const eid of boundIds) {
            ch += Number(this.store.run(
              "UPDATE cli_agent_outbox SET status='failed', error_code='unknown', version=version+1, updated_at=? WHERE id=? AND status='uncertain' AND op_id IS NULL",
              now(), eid,
            ).changes);
          }
          if (ch > 0) this.pause(wbId, "failed");
          const opNow = this.store.get("SELECT status, session_key, error_code FROM cli_agent_ops WHERE id=?", abandonStartOpId);
          if (opNow?.status === "failed" && opNow.error_code && opNow.error_code !== "unknown") {
            return;
          }
          const knownKey = opNow?.status === "succeeded" && typeof opNow.session_key === "string" && opNow.session_key
            ? opNow.session_key
            : null;
          this.store.run(
            "INSERT OR IGNORE INTO cli_agent_abandoned_starts(op_id, workbench_id, session_key, device_id, stopped, created_at) VALUES(?, ?, ?, ?, 0, ?)",
            abandonStartOpId, wbId, knownKey, session.deviceId, now(),
          );
          if (knownKey) {
            this.store.run("UPDATE cli_agent_abandoned_starts SET session_key=? WHERE op_id=? AND session_key IS NULL", knownKey, abandonStartOpId);
            abandonedKnownKey = knownKey;
          }
          abandonedCommitted = true;
        };

        if (cancellingBack) {
          this.store.transaction(() => {
            settleAbandonedWaitingInTx();
            if (pendingRevert) this.revertUncommittedHandoffSegmentInTx(wbId, pendingRevert.startedKey, pendingRevert.fallbackKey);
            this.store.run("UPDATE cli_agent_workbench SET active_account_id=?, pending_handoff_json=NULL, version=version+1, updated_at=? WHERE id=?", target.id, now(), wbId);
            this.store.run("DELETE FROM cli_agent_workbench_events WHERE workbench_id=? AND pending=1", wbId);
          });
          this.pushWorkbench();
          if (pendingRevert) {
            this.hub.hide(pendingRevert.startedKey, true);
            this.hub.emitSessionDelta([pendingRevert.fallbackKey], [pendingRevert.startedKey]);
          }
          return { mode: "noop", session: this.workbenchView(this.rowOf(wbId) as Row) };
        }

        const sameHome = Boolean(effectiveBaseAccount && effectiveBaseAccount.continuationKey && effectiveBaseAccount.continuationKey === target.continuationKey);
        // Capture handoff context BEFORE stopping the session so AGY's live in-memory tail is preserved.
        let handoffContext = existingPending?.handoffContext ?? "";
        if (!sameHome && !handoffContext) {
          handoffContext = await this.buildHandoffForSession(actor, wbId, effectiveCurrentKey, effectiveSession.title || effectiveSession.cwd);
        }

        if (effectiveSession.state === "running" || effectiveSession.state === "waiting" || effectiveSession.state === "idle") {
          const stopped = await this.hub.stopSession(actor, effectiveCurrentKey, forceStop).catch((err) => {
            if (err instanceof CliOpError && err.code === "not_found") return { stopped: true };
            throw err;
          });
          if (!stopped.stopped) {
            throw new CliOpError("unknown", "无法停止旧会话进程");
          }
        }

        const at = now();
        const afterTurnId = this.latestTurnId(effectiveCurrentKey);
        if (sameHome) {
          this.store.transaction(() => {
            settleAbandonedWaitingInTx();
            if (pendingRevert) this.revertUncommittedHandoffSegmentInTx(wbId, pendingRevert.startedKey, pendingRevert.fallbackKey);
            this.ensureInitialSegment(wbId, effectiveCurrentKey, effectiveBaseAccountId, effectiveBaseAccount?.name ?? "");
            this.store.run(
              "UPDATE cli_agent_workbench SET active_account_id=?, pending_handoff_json=NULL, version=version+1, updated_at=? WHERE id=?",
              target.id, at, wbId,
            );
            this.store.run("DELETE FROM cli_agent_workbench_events WHERE workbench_id=? AND pending=1", wbId);
            this.store.insert("cli_agent_workbench_events", {
              id: id(), workbench_id: wbId, after_session_key: effectiveCurrentKey, after_turn_id: afterTurnId,
              account_id: target.id, account_name: target.name, transition: "native", pending: 0, created_at: at,
            });
          });
          this.pushWorkbench();
          if (pendingRevert) {
            this.hub.hide(pendingRevert.startedKey, true);
            this.hub.emitSessionDelta([pendingRevert.fallbackKey], [pendingRevert.startedKey]);
          }
          return { mode: "native", session: this.workbenchView(this.rowOf(wbId) as Row) };
        }

        const supportsLaunchOptions = this.hub.hasFeature(effectiveSession.deviceId, "launchOptions");
        const payload: PendingHandoffPayload = {
          handoffGen: id(),
          ...(effectiveBaseAccountId ? { sourceAccountId: effectiveBaseAccountId } : {}),
          sourceSessionKey: effectiveCurrentKey,
          targetAccountId: target.id,
          targetAccountName: target.name,
          handoffContext,
          cwd: effectiveSession.cwd,
          engine: effectiveSession.engine,
          model: existingPending?.model ?? (supportsLaunchOptions ? effectiveSession.model : undefined) ?? undefined,
          effort: existingPending?.effort ?? (supportsLaunchOptions ? effectiveSession.effort : undefined),
          permissions: existingPending?.permissions ?? effectiveSession.permissions ?? unrecordedPermission(actor),
        };
        const encrypted = this.store.encrypt(JSON.stringify(payload));
        this.store.transaction(() => {
          settleAbandonedWaitingInTx();
          if (pendingRevert) this.revertUncommittedHandoffSegmentInTx(wbId, pendingRevert.startedKey, pendingRevert.fallbackKey);
          this.ensureInitialSegment(wbId, effectiveCurrentKey, effectiveBaseAccountId, effectiveBaseAccount?.name ?? "");
          this.store.run(
            "UPDATE cli_agent_workbench SET active_account_id=?, pending_handoff_json=?, version=version+1, updated_at=? WHERE id=?",
            target.id, encrypted, at, wbId,
          );
          this.store.run("DELETE FROM cli_agent_workbench_events WHERE workbench_id=? AND pending=1", wbId);
          this.store.insert("cli_agent_workbench_events", {
            id: id(), workbench_id: wbId, after_session_key: effectiveCurrentKey, after_turn_id: afterTurnId,
            account_id: target.id, account_name: target.name, transition: "handoff", pending: 1, created_at: at,
          });
        });
        this.pushWorkbench();
        if (pendingRevert) {
          this.hub.hide(pendingRevert.startedKey, true);
          this.hub.emitSessionDelta([pendingRevert.fallbackKey], [pendingRevert.startedKey]);
        }
        return { mode: "handoff", session: this.workbenchView(this.rowOf(wbId) as Row) };
      } finally {
        this.switching.delete(wbId);
        // Only lift our own `switching` barrier; preserve any concurrent stop/fail/uncertain pause.
        if (this.queueState(wbId).pauseReason === "switching") {
          this.store.run(
            "UPDATE cli_agent_queue_state SET paused=0, pause_reason=NULL, updated_at=? WHERE workbench_id=? AND pause_reason='switching'",
            now(), wbId,
          );
        }
        this.pushQueue(wbId);
        if (abandonedCommitted) {
          if (abandonedKnownKey && abandonStartOpId && this.store.get("SELECT 1 FROM cli_agent_abandoned_starts WHERE op_id=?", abandonStartOpId)) {
            this.hub.hide(abandonedKnownKey, true);
            this.hub.emitSessionDelta([], [abandonedKnownKey]);
          }
          this.reconcileAbandonedStarts(session.deviceId);
        }
        if (!this.queueState(wbId).paused) this.pump(wbId);
      }
    });
  }

  private async buildHandoffForSession(actor: string, workbenchId: string, key: string, title: string): Promise<string> {
    let items: CliItem[] = [];
    let before: string | undefined;
    let fetchError: unknown = null;
    let reachedStart = false;
    for (let page = 0; page < 3; page += 1) {
      try {
        const res = await this.hub.items(actor, key, before);
        items = [...res.items, ...items];
        if (!res.more) { reachedStart = true; break; }
        if (!res.items.length || items.length >= 120) break;
        before = res.items[0].id;
      } catch (err) {
        fetchError = err;
        break;
      }
    }
    if (!items.length && fetchError) {
      throw new CliOpError("unknown", "读取历史记录失败，请重试切换");
    }
    // Walk backward across the earliest segment to preserve the original task only when the true start is reached.
    let firstUser = items.find((i) => i.kind === "user" && i.text.trim());
    const segments = this.segmentsOf(workbenchId);
    if (segments.length > 0 && segments[0].sessionKey !== key) {
      reachedStart = false;
      let oldestBefore: string | undefined;
      let earliestUser: CliItem | undefined;
      for (let p = 0; p < 5; p += 1) {
        const oldest = await this.hub.items(actor, segments[0].sessionKey, oldestBefore).catch(() => null);
        if (!oldest) break;
        if (oldest.items.length) {
          const found = oldest.items.find((i) => i.kind === "user" && i.text.trim());
          if (found) earliestUser = found;
        }
        if (!oldest.more) { reachedStart = true; break; }
        if (!oldest.items.length) break;
        oldestBefore = oldest.items[0].id;
      }
      if (earliestUser) firstUser = earliestUser;
    }
    const recent = summarizeForTopic(items, 12_000);
    if ((!reachedStart || !firstUser) && !recent) {
      return "";
    }
    const parts: string[] = [
      `[上下文交接] 以下为切换账号前同一会话「${title.slice(0, 120)}」的摘要，请基于此继续：`,
    ];
    if (reachedStart && firstUser && firstUser.kind === "user") {
      parts.push(`初始任务：${firstUser.text.trim().slice(0, 1200)}`);
    }
    if (recent) {
      parts.push(`最近对话（最新在前）：\n${recent}`);
    }
    return parts.join("\n\n");
  }

  private claimFirstHandoffEntry(workbenchId: string, parsed: PendingHandoffPayload, entryId?: string): string {
    if (!entryId) return "";
    if (!parsed.firstEntryId) {
      this.savePendingPayload(workbenchId, { ...parsed, firstEntryId: entryId, firstSendOpId: undefined });
      return parsed.handoffContext;
    }
    if (parsed.firstEntryId === entryId) {
      return parsed.handoffContext;
    }
    const prior = this.store.get("SELECT status FROM cli_agent_outbox WHERE id=?", parsed.firstEntryId);
    const status = typeof prior?.status === "string" ? prior.status : "";
    if (status === "pending" || status === "uncertain" || status === "claimed") {
      throw new CliOpError("busy", "上一条交接消息正在等待发送或确认，请稍后再发");
    }
    if (status === "sent" || status === "confirmed") {
      this.commitPendingHandoff(workbenchId);
      return "";
    }
    // Prior first entry failed, was withdrawn, or is gone: hand off ownership to this entry.
    this.savePendingPayload(workbenchId, { ...parsed, firstEntryId: entryId, firstSendOpId: undefined });
    return parsed.handoffContext;
  }

  private recordHandoffSendOpInTx(workbenchId: string, entryId: string, opId: string): void {
    const wb = this.rowOf(workbenchId);
    if (!wb || typeof wb.pending_handoff_json !== "string" || !wb.pending_handoff_json) return;
    const parsed = this.decodePendingHandoff(wb.pending_handoff_json);
    if (!parsed || parsed.firstEntryId !== entryId) {
      throw new CliOpError("conflict", "交接首发认领已失效，请重试发送");
    }
    if (parsed.firstSendOpId !== opId) {
      this.savePendingPayload(workbenchId, { ...parsed, firstSendOpId: opId });
    }
  }

  private async materializePendingHandoff(
    actor: string,
    workbenchId: string,
    entryId?: string,
    overrideLaunch?: CliLaunchOptions,
  ): Promise<{ newKey: string; handoffContext: string; handoffGen?: string; permissions?: CliSessionView["permissions"]; applied: boolean } | null> {
    return this.withWorkbenchLock(workbenchId, async () => {
      if (entryId) {
        const entryRow = this.store.get("SELECT status FROM cli_agent_outbox WHERE id=?", entryId);
        if (!entryRow || (entryRow.status !== "claimed" && entryRow.status !== "pending")) {
          throw new CliOpError("conflict", "entry_aborted");
        }
      }
      const wb = this.rowOf(workbenchId);
      if (!wb || typeof wb.pending_handoff_json !== "string" || !wb.pending_handoff_json) return null;
      const handoffDeviceId = typeof wb.device_id === "string" ? wb.device_id : "";
      if (handoffDeviceId && this.hub.isDeviceSyncing(handoffDeviceId)) {
        throw new CliOpError("busy", "设备正在同步状态，请稍后重试");
      }
      let parsed = this.decodePendingHandoff(wb.pending_handoff_json);
      if (!parsed) return null;
      let launchChanged = false;
      if (overrideLaunch && Object.keys(overrideLaunch).length > 0) {
        const merged: PendingHandoffPayload = {
          ...parsed,
          ...(overrideLaunch.model !== undefined ? { model: overrideLaunch.model || undefined } : {}),
          ...(overrideLaunch.effort !== undefined ? { effort: overrideLaunch.effort || undefined } : {}),
          ...(overrideLaunch.permissions !== undefined ? { permissions: overrideLaunch.permissions } : {}),
        };
        if (merged.model !== parsed.model || merged.effort !== parsed.effort || merged.permissions !== parsed.permissions) {
          launchChanged = true;
          parsed = { ...merged, launchDirty: true, launchVersion: (parsed.launchVersion ?? 0) + 1 };
          this.savePendingPayload(workbenchId, parsed);
        }
      }
      const deviceSupportsLaunchOptions = !handoffDeviceId || this.hub.hasFeature(handoffDeviceId, "launchOptions");
      const allowInheritedLaunch = deviceSupportsLaunchOptions || parsed.launchDirty === true;
      const launch: CliLaunchOptions = {
        ...(parsed.model && (allowInheritedLaunch || overrideLaunch?.model !== undefined) ? { model: parsed.model } : {}),
        ...(parsed.effort && (allowInheritedLaunch || overrideLaunch?.effort !== undefined) ? { effort: parsed.effort } : {}),
        permissions: parsed.permissions ?? unrecordedPermission(actor),
      };

      const mapPreSendUnknown = (err: unknown): never => {
        const activeRetry = entryId ? this.preSendRetries.get(workbenchId) : undefined;
        const isTransient = err instanceof CliOpError && (
          err.code === "unknown"
          || err.code === "hc_unavailable"
          || (err.code === "busy" && Boolean(activeRetry && activeRetry.entryId === entryId))
        );
        if (isTransient) {
          // Only maintain queue retry/pause state for an actual outbox send (never for terminal-only open).
          if (entryId) {
            const retries = activeRetry && activeRetry.entryId === entryId ? activeRetry.count : 0;
            if (retries < 2 && !this.closed) {
              this.preSendRetries.set(workbenchId, { entryId, count: retries + 1 });
              const prevTimer = this.preSendRetryTimers.get(workbenchId);
              if (prevTimer) clearTimeout(prevTimer);
              const timer = setTimeout(() => {
                this.preSendRetryTimers.delete(workbenchId);
                if (!this.closed) this.pump(workbenchId);
              }, 4000);
              timer.unref?.();
              this.preSendRetryTimers.set(workbenchId, timer);
            } else {
              this.clearPreSendRetry(workbenchId);
              // After bounded retries, pause with `failed` (only if not already paused for another reason)
              // so the UI offers a manual "继续队列" action while keeping the unsent entry `pending`.
              if (!this.queueState(workbenchId).paused) this.pause(workbenchId, "failed");
            }
          }
          throw new CliOpError("busy", "无法确认待交接终端状态，请稍后重试");
        }
        throw err;
      };

      const ensureLiveAndConfigured = async (startedKey: string): Promise<{ newKey: string; handoffContext: string; handoffGen?: string; permissions?: CliSessionView["permissions"]; applied: boolean } | null> => {
        const startedSession = this.hub.session(startedKey);
        if (!startedSession) return null;
        let finalKey = startedKey;
        let applied = false;
        const permMismatch = Boolean(parsed!.permissions && startedSession.permissions !== parsed!.permissions);
        if (startedSession.state === "stopped") {
          if (launch.permissions && !this.hub.supportsPermission(startedSession.deviceId, launch.permissions)) {
            throw new CliOpError("invalid", "目标设备不支持所选权限模式");
          }
          const continued = await this.hub.continueSession(actor, startedKey, launch, parsed!.targetAccountId).catch(mapPreSendUnknown);
          applied = true;
          parsed = { ...parsed!, launchDirty: undefined };
          if (continued.key !== startedKey) {
            parsed = this.rebindPendingStartedKey(workbenchId, parsed, startedKey, continued.key);
            finalKey = continued.key;
          } else {
            this.savePendingPayload(workbenchId, parsed);
          }
        } else if (permMismatch || launchChanged || parsed!.launchDirty === true) {
          if (launch.permissions && !this.hub.supportsPermission(startedSession.deviceId, launch.permissions)) {
            throw new CliOpError("invalid", "目标设备不支持所选权限模式");
          }
          if (isManagedProtocol(startedSession)) {
            await this.hub.continueSession(actor, startedKey, launch, parsed!.targetAccountId).catch(mapPreSendUnknown);
            applied = true;
            parsed = { ...parsed!, launchDirty: undefined };
            this.savePendingPayload(workbenchId, parsed);
          } else {
            const stopped = await this.hub.stopSession(actor, startedKey, false).catch(mapPreSendUnknown);
            if (!stopped.stopped) throw new CliOpError("conflict", "无法应用新配置，请先结束当前待交接会话");
            const continued = await this.hub.continueSession(actor, startedKey, launch, parsed!.targetAccountId).catch(mapPreSendUnknown);
            applied = true;
            parsed = { ...parsed!, launchDirty: undefined };
            if (continued.key !== startedKey) {
              parsed = this.rebindPendingStartedKey(workbenchId, parsed, startedKey, continued.key);
              finalKey = continued.key;
            } else {
              this.savePendingPayload(workbenchId, parsed);
            }
          }
        }
        if (entryId) this.clearPreSendRetry(workbenchId);
        const ctx = this.claimFirstHandoffEntry(workbenchId, parsed!, entryId);
        return { newKey: finalKey, handoffContext: ctx, handoffGen: parsed!.handoffGen, permissions: this.hub.session(finalKey)?.permissions, applied };
      };

      if (parsed.startedKey) {
        const reused = await ensureLiveAndConfigured(parsed.startedKey);
        if (reused) return reused;
        // Wait briefly for a freshly-started session's list row before treating it as lost and re-starting.
        if (this.isSyncingStartedKey(parsed)) {
          setTimeout(() => this.pump(workbenchId), 2000).unref?.();
          throw new CliOpError("busy", "新会话正在同步列表，请稍候");
        }
        // Past sync grace: check/stop on the node before dropping the segment so a live process is never duplicated.
        // Map unknown/hc_unavailable to `busy` because NO send has left Core yet (never mark unsent entry `uncertain` with op_id=NULL).
        if (this.hasCommittedOrInFlightFirstSend(parsed)) {
          throw new CliOpError("busy", "首条交接消息正在等待确认，请稍后再试");
        }
        const stopped = await this.hub.stopSession(actor, parsed.startedKey, false).catch((err) => {
          if (err instanceof CliOpError && err.code === "not_found") return { stopped: true };
          return mapPreSendUnknown(err);
        });
        if (!stopped.stopped) throw new CliOpError("busy", "无法确认待交接终端状态，请稍后重试");
        if (entryId) this.clearPreSendRetry(workbenchId);
        // Confirmed absent or stopped on node: drop the dead segment row and clear startedKey + prior first-send claim before re-starting.
        const fallbackKey = parsed.sourceSessionKey ?? this.segmentsOf(workbenchId).find((s) => s.sessionKey !== parsed!.startedKey)?.sessionKey ?? String(wb.session_key ?? "");
        const deadKey = parsed.startedKey;
        const nextCleared: PendingHandoffPayload = {
          ...parsed,
          startedKey: undefined,
          startOpId: undefined,
          firstEntryId: undefined,
          firstSendOpId: undefined,
          waitingEntryId: undefined,
        };
        this.store.transaction(() => {
          const latestRow = this.rowOf(workbenchId);
          const latestParsed = latestRow ? this.decodePendingHandoff(latestRow.pending_handoff_json) : null;
          if (!latestParsed || latestParsed.startedKey !== deadKey) {
            throw new CliOpError("busy", "交接状态已变化，请稍后重试");
          }
          if (this.hasCommittedOrInFlightFirstSend(latestParsed)) {
            throw new CliOpError("busy", "首条交接消息正在等待确认，请稍后再试");
          }
          if (fallbackKey && fallbackKey !== deadKey) {
            this.revertUncommittedHandoffSegmentInTx(workbenchId, deadKey, fallbackKey);
          }
          this.savePendingPayload(workbenchId, nextCleared);
        });
        parsed = nextCleared;
        this.pushWorkbench();
      }

      if (parsed.startOpId) {
        const op = this.store.get("SELECT status, session_key FROM cli_agent_ops WHERE id=?", parsed.startOpId);
        if (op?.status === "succeeded" && typeof op.session_key === "string" && op.session_key) {
          const oldKey = parsed.sourceSessionKey ?? String(this.rowOf(workbenchId)?.session_key ?? "");
          this.adoptAndRestoreWaiting(workbenchId, parsed, oldKey, op.session_key);
          const reloaded = this.rowOf(workbenchId);
          parsed = reloaded ? (this.decodePendingHandoff(reloaded.pending_handoff_json) ?? parsed) : parsed;
          const reused = await ensureLiveAndConfigured(op.session_key);
          if (reused) return reused;
          if (this.isSyncingStartedKey(parsed)) {
            setTimeout(() => this.pump(workbenchId), 2000).unref?.();
            throw new CliOpError("busy", "新会话正在同步列表，请稍候");
          }
        } else if (op?.status === "sent") {
          throw new CliOpError("busy", "新会话正在启动中，请稍候");
        } else if (op?.status === "unknown") {
          // Record the waiting entry unless an active (non-withdrawn/non-failed) waitingEntryId is already bound.
          const existingWaiting = parsed.waitingEntryId
            ? this.store.get("SELECT status FROM cli_agent_outbox WHERE id=?", parsed.waitingEntryId)
            : undefined;
          const waitingActive = existingWaiting && existingWaiting.status !== "withdrawn" && existingWaiting.status !== "failed";
          if (entryId && !waitingActive) {
            parsed = { ...parsed, waitingEntryId: entryId };
            this.savePendingPayload(workbenchId, parsed);
          }
          throw new CliOpError("busy", "上次启动结果尚未确认，请稍后重试或重新切换账号");
        }
      }

      const oldKey = parsed.sourceSessionKey ?? String(this.rowOf(workbenchId)?.session_key ?? "");
      const deviceId = String(wb.device_id);
      if (launch.permissions && !this.hub.supportsPermission(deviceId, launch.permissions)) {
        throw new CliOpError("invalid", "目标设备不支持所选权限模式");
      }
      const engine = (parsed.engine ?? wb.engine) as NonNullable<CliWorkbenchSessionView["engine"]>;
      const hold = this.hub.holdHandoffStart(deviceId, engine, parsed.cwd);
      let newKey: string;
      let committedKey: string | undefined;
      let startedFromHub = false;
      try {
        const started = await this.hub.start(
          actor, deviceId, engine, parsed.cwd, undefined, launch,
          false, undefined, undefined,
          (opId) => {
            // New start op: bind this attempt's entryId and current launchVersion so a late reply never clears newer edits.
            parsed = { ...parsed!, startOpId: opId, waitingEntryId: entryId, startedLaunchVersion: parsed!.launchVersion ?? 0 };
            this.savePendingPayload(workbenchId, parsed);
          },
          undefined, false,
          parsed.targetAccountId,
        );
        newKey = started.key;
        startedFromHub = true;
        parsed = this.adoptStartedHandoff(workbenchId, { ...parsed, waitingEntryId: undefined }, oldKey, newKey);
        committedKey = newKey;
      } catch (err) {
        if (err instanceof CliOpError && err.code === "unknown") {
          if (entryId && !parsed.waitingEntryId) {
            parsed = { ...parsed, waitingEntryId: entryId };
            this.savePendingPayload(workbenchId, parsed);
          }
        } else if (!startedFromHub && (parsed.startOpId || parsed.waitingEntryId)) {
          // Definite hub.start failure (NOT a local adoption error): clear startOpId/waitingEntryId so a later retry starts cleanly.
          parsed = { ...parsed, startOpId: undefined, waitingEntryId: undefined };
          this.savePendingPayload(workbenchId, parsed);
        }
        throw err;
      } finally {
        hold.release(committedKey);
      }
      // Release hold BEFORE emitting replacement delta so `newKey` is never re-buffered and dropped.
      this.hub.emitSessionDelta([newKey], oldKey && oldKey !== newKey ? [oldKey] : []);
      const ctx = this.claimFirstHandoffEntry(workbenchId, parsed, entryId);
      return { newKey, handoffContext: ctx, handoffGen: parsed.handoffGen, permissions: this.hub.session(newKey)?.permissions, applied: true };
    });
  }

  private commitPendingHandoffInTx(
    workbenchId: string,
    match?: { handoffGen?: string; targetKey?: string; entryId?: string; opId?: string },
  ): boolean {
    const wb = this.rowOf(workbenchId);
    if (!wb || typeof wb.pending_handoff_json !== "string" || !wb.pending_handoff_json) return false;
    if (match) {
      let parsed: PendingHandoffPayload | null = null;
      try { parsed = this.decodePendingHandoff(wb.pending_handoff_json); } catch { return false; }
      if (!parsed) return false;
      if (match.handoffGen && parsed.handoffGen && parsed.handoffGen !== match.handoffGen) return false;
      if (match.targetKey && parsed.startedKey && parsed.startedKey !== match.targetKey) return false;
      if (match.entryId && parsed.firstEntryId !== match.entryId) return false;
      if (match.opId && parsed.handoffGen ? parsed.firstSendOpId !== match.opId : (match.opId && parsed.firstSendOpId && parsed.firstSendOpId !== match.opId)) return false;
    }
    const at = now();
    this.store.run("UPDATE cli_agent_workbench_events SET pending=0 WHERE workbench_id=? AND pending=1", workbenchId);
    this.store.run("UPDATE cli_agent_workbench SET pending_handoff_json=NULL, version=version+1, updated_at=? WHERE id=?", at, workbenchId);
    return true;
  }

  private commitPendingHandoff(workbenchId: string): void {
    const wb = this.rowOf(workbenchId);
    if (!wb || typeof wb.pending_handoff_json !== "string" || !wb.pending_handoff_json) return;
    const at = now();
    this.store.transaction(() => {
      this.store.run("UPDATE cli_agent_workbench_events SET pending=0 WHERE workbench_id=? AND pending=1", workbenchId);
      this.store.run("UPDATE cli_agent_workbench SET pending_handoff_json=NULL, version=version+1, updated_at=? WHERE id=?", at, workbenchId);
    });
    this.pushWorkbench();
  }

  private pushWorkbench() {
    this.hub.notifyWorkbench(this.list());
  }

  private staleOrMissing(logicalId: string): CliOpError {
    return this.rowOf(logicalId) ? new CliOpError("conflict") : new CliOpError("not_found");
  }

  // -------------------------------------------------------------------------
  // Notes: annotations on a conversation's messages

  /** The notes of one logical session, by logical id or native key. A session
   * the workbench never touched has none, and asking does not create its row. */
  listNotes(ref: string): CliNoteView[] {
    const row = this.rowOf(ref) ?? this.store.get("SELECT * FROM cli_agent_workbench WHERE session_key=? AND deleted_at IS NULL", ref);
    if (!row) return [];
    return this.store.all("SELECT * FROM cli_agent_notes WHERE workbench_id=? ORDER BY created_at,id", String(row.id)).map((note) => this.noteView(note, row));
  }

  /** Creates a note. The client's id makes a retry harmless: the same id under
   * the same session answers with the stored note, under another one it is a conflict. */
  createNote(ref: string, input: CliNoteInput): CliNoteView {
    const row = this.resolve(ref);
    const noteId = input.id ?? id();
    const existing = this.store.get("SELECT * FROM cli_agent_notes WHERE id=?", noteId);
    if (existing) {
      if (String(existing.workbench_id) !== String(row.id)) throw new CliOpError("conflict");
      return this.noteView(existing, row);
    }
    const count = Number(this.store.get("SELECT COUNT(*) n FROM cli_agent_notes WHERE workbench_id=?", String(row.id))?.n ?? 0);
    if (count >= MAX_NOTES_PER_SESSION) throw new CliOpError("too_large", "注释太多，先删除一些");
    const at = now();
    this.store.insert("cli_agent_notes", {
      id: noteId, workbench_id: String(row.id), message_id: input.message, num: input.num ?? count + 1,
      sel_start: input.start ?? null, sel_end: input.end ?? null,
      content: this.store.encrypt(JSON.stringify({ quote: input.quote, context: input.context, body: input.body })),
      version: 1, created_at: at, updated_at: at,
    });
    return this.noteView(this.noteRow(noteId), row);
  }

  /** Changes the text of a note; a stale version is a conflict. */
  updateNote(noteId: string, expectedVersion: number, body: string): CliNoteView {
    const current = this.noteRow(noteId);
    const content = this.noteContent(current);
    const changes = Number(this.store.run(
      "UPDATE cli_agent_notes SET content=?,version=version+1,updated_at=? WHERE id=? AND version=?",
      this.store.encrypt(JSON.stringify({ ...content, body })), now(), noteId, expectedVersion,
    ).changes);
    if (!changes) throw new CliOpError("conflict");
    return this.noteView(this.noteRow(noteId), this.rowOf(String(current.workbench_id)));
  }

  deleteNote(noteId: string, expectedVersion: number): void {
    this.noteRow(noteId);
    const changes = Number(this.store.run("DELETE FROM cli_agent_notes WHERE id=? AND version=?", noteId, expectedVersion).changes);
    if (!changes) throw new CliOpError("conflict");
  }

  private noteRow(noteId: string): Row {
    const row = this.store.get("SELECT * FROM cli_agent_notes WHERE id=?", noteId);
    if (!row) throw new CliOpError("not_found", "注释不存在");
    return row;
  }

  private noteContent(row: Row): Pick<CliNoteView, "quote" | "body" | "context"> {
    try {
      const value = JSON.parse(this.store.decrypt(String(row.content))) as Record<string, unknown>;
      return {
        quote: typeof value.quote === "string" ? value.quote : "",
        body: typeof value.body === "string" ? value.body : "",
        context: parseCliNoteContext(value.context),
      };
    } catch {
      return { quote: "", body: "" };
    }
  }

  private noteView(row: Row, workbench: Row | undefined): CliNoteView {
    return {
      id: String(row.id),
      sessionKey: workbench?.session_key == null ? null : (String(workbench.session_key) as CliSessionKey),
      message: String(row.message_id),
      num: Number(row.num),
      start: row.sel_start === null ? null : Number(row.sel_start),
      end: row.sel_end === null ? null : Number(row.sel_end),
      ...this.noteContent(row),
      version: Number(row.version),
      createdAt: Number(row.created_at),
      updatedAt: Number(row.updated_at),
    };
  }

  // -------------------------------------------------------------------------
  // Submitting: send, queue, steer, edit-and-resend

  async submit(actor: string, key: string, input: WorkbenchSubmitInput): Promise<WorkbenchSubmitResult> {
    return this.submitEntry(actor, key, input, false);
  }

  private async submitEntry(actor: string, key: string, input: WorkbenchSubmitInput, woke: boolean): Promise<WorkbenchSubmitResult> {
    const shape = fingerprintOf({ key, ...input });
    // Check requestId dedup BEFORE ensureSession so retries on a folded old key return the original receipt.
    const request = this.store.get("SELECT * FROM cli_agent_send_requests WHERE request_id=?", input.requestId);
    if (request) {
      if (String(request.fingerprint) !== shape) throw new CliOpError("conflict");
      const entry = this.entryRow(String(request.outbox_id));
      return this.submitResult(entry, null);
    }
    const row = this.ensureSession(key);
    const workbenchId = String(row.id);
    const activeKey = typeof row.session_key === "string" && row.session_key ? row.session_key : key;
    const duplicate = this.store.get(
      "SELECT * FROM cli_agent_outbox WHERE workbench_id=? AND client_message_id=? AND status!='withdrawn'",
      workbenchId, input.clientMessageId,
    );
    if (duplicate) {
      const body = this.entryBody(duplicate);
      if (JSON.stringify(body.claudeSettings) !== JSON.stringify(input.claudeSettings)) throw new CliOpError("conflict");
      if (parseCliKey(activeKey)?.engine === "codex" && (duplicate.session_key !== activeKey || body.text !== input.text)) {
        throw new CliOpError("conflict");
      }
      if (input.regenerate) {
        if (!body.regenerate || body.text !== input.text || duplicate.revises_message_id !== input.revisesMessageId) throw new CliOpError("conflict");
      }
      return this.submitResult(duplicate, null);
    }
    const deviceId = parseCliKey(activeKey)?.deviceId;
    if (!woke && deviceId && this.hub.onWakeDevice && !this.hub.isDeviceOnline(deviceId) && this.hub.wakeableDevicesProvider?.().has(deviceId)) {
      await this.hub.ensureAwake(deviceId, "send");
      // Another submit may have claimed this request or changed the active key during wake.
      return this.submitEntry(actor, key, input, true);
    }
    const pendingCount = Number(this.store.get(
      "SELECT COUNT(*) n FROM cli_agent_outbox WHERE workbench_id=? AND status='pending'", workbenchId,
    )?.n ?? 0);
    if (pendingCount >= CLI_LIMITS.requestsPerSession) throw new CliOpError("busy", "排队条目太多，先处理再发");
    const pendingHandoff = typeof row.pending_handoff_json === "string" && row.pending_handoff_json.length > 0;
    const session = this.hub.session(activeKey) ?? (pendingHandoff ? this.syntheticStoppedSession(row, activeKey) : null);
    if (!session) throw new CliOpError("not_found");
    if (this.hub.isDeviceSyncing(session.deviceId)) throw new CliOpError("busy", "设备正在同步状态，请稍后重试");
    this.clearStaleStoppedPause(workbenchId);
    const queueState = this.queueState(workbenchId);
    const outside = isOutsideChannel(session);
    if (input.claudeSettings) {
      if (pendingHandoff || session.engine !== "claude" || session.liveIn !== "nexbot" || !session.terminal || outside ||
          !isHumanSendActor(actor) || input.delivery === "steer" || input.revisesMessageId || input.regenerate) throw new CliOpError("invalid");
      this.hub.requireFeature(session.deviceId, "claudeSettings");
    }
    const waitForSettings = input.claudeSettings && (session.state === "running" || session.state === "waiting" ||
      queueState.paused || pendingCount > 0 || this.hub.busy(activeKey) || this.pendingRequests(activeKey).length > 0);
    const compact = outside ? undefined : this.compactEntry(workbenchId);
    const afterCompact = compact?.status === "failed" ? undefined : compact;
    if (input.delivery === "steer" && afterCompact?.status === "claimed") throw new CliOpError("busy");
    if (input.noQueueFallback && input.delivery === "send" && afterCompact) throw new CliOpError("busy");
    const endedGuide = input.delivery === "steer" && !input.noQueueFallback && session.state === "idle" && !input.questionId && !input.interruptWaiting && !this.pendingRequests(activeKey).length;
    if (input.delivery === "steer") {
      if (queueState.paused && queueState.pauseReason === "stopped") throw new CliOpError("busy", "停止受理中，引导已拒绝");
      if (!endedGuide) this.requireSteering(session, input, input.text);
    }
    if (input.regenerate) {
      if (!input.revisesMessageId || input.delivery !== "send" || input.questionId || input.interruptWaiting) throw new CliOpError("invalid");
      if (!session.online) throw new CliOpError("device_offline");
      this.hub.requireFeature(session.deviceId, "regenerate");
      if (session.state !== "running" && session.state !== "waiting") throw new CliOpError("turn_changed");
      if (afterCompact || queueState.paused || this.stopping.has(workbenchId) || this.replacingTurn.has(activeKey)) throw new CliOpError("busy");
      // Two clients can still see the same prompt before the new transcript arrives.
      const previous = this.store.get(
        `SELECT status,body FROM cli_agent_outbox WHERE workbench_id=? AND revises_message_id=?
         AND status IN ('claimed','uncertain','sent','confirmed') ORDER BY seq DESC LIMIT 1`,
        workbenchId, input.revisesMessageId,
      );
      if (previous && this.entryBody(previous).regenerate === true) {
        throw new CliOpError(previous.status === "claimed" || previous.status === "uncertain" ? "busy" : "turn_changed");
      }
    } else if (input.delivery === "send" && !outside && !afterCompact) {
      if (this.replacingTurn.has(activeKey)) throw new CliOpError("busy");
      if (session.state === "stopped" && !pendingHandoff) throw new CliOpError("stopped");
      if (!waitForSettings && (session.state === "running" || session.state === "waiting")) throw new CliOpError("busy", "当前轮次还在运行");
    }
    // Never accept recovery authority from the request body, or grant it to
    // automation, revisions, terminal commands or an account handoff.
    const recoverTerminal = isHumanSendActor(actor) && input.delivery !== "steer" && !input.revisesMessageId &&
      !pendingHandoff && !input.text.trimStart().startsWith("/") && session.liveIn === "nexbot" && session.terminal &&
      (session.engine === "codex" || session.engine === "claude") && this.hub.hasFeature(session.deviceId, "terminalRecovery")
      ? session.terminal : undefined;
    // The entry is recorded before anything leaves Core, so a crash between the
    // two leaves a pending row instead of a message nobody can account for.
    const entryId = this.store.transaction(() => {
      this.images?.publish(input.text, session.deviceId);
      return this.insertEntry(workbenchId, activeKey, input, { status: input.regenerate ? "claimed" : "pending", actor, fingerprintKey: key, recoverTerminal });
    });
    if (input.delivery === "queue" || waitForSettings || endedGuide || (input.delivery === "send" && afterCompact) || (input.delivery !== "steer" && this.hub.isDeviceSyncing(session.deviceId))) {
      this.pushQueue(workbenchId);
      if (!this.hub.isDeviceSyncing(session.deviceId)) this.pump(workbenchId);
      return this.submitResult(this.entryRow(entryId), null);
    }
    if (this.hub.isDeviceSyncing(session.deviceId)) {
      throw new CliOpError("busy", "设备正在同步状态，请稍后重试");
    }
    const op = input.delivery === "steer" ? ("steer" as const) : ("send" as const);
    if (!input.regenerate && (input.delivery === "steer" || input.noQueueFallback || !outside)) {
      const claimed = Number(this.store.run(
        "UPDATE cli_agent_outbox SET status='claimed',version=version+1,updated_at=? WHERE id=? AND status='pending'",
        now(), entryId,
      ).changes);
      if (!claimed) return this.submitResult(this.entryRow(entryId), null);
    }
    const outcome: DispatchOutcome = {};
    const failure = await this.dispatch(actor, activeKey, session.deviceId, op, entryId, outcome, input);
    if (!failure) {
      if (input.regenerate) this.pump(workbenchId);
      return { ...this.submitResult(this.entryRow(entryId), this.entryOpId(entryId)), ...outcome };
    }
    if (failure.code === "unknown") {
      const ch = Number(this.store.run("UPDATE cli_agent_outbox SET status='uncertain',op_id=?,version=version+1,updated_at=? WHERE id=? AND status IN ('claimed','pending')", failure.opId, now(), entryId).changes);
      // A steer that already ended unknown only pauses the queue when later pending messages are waiting behind it.
      if (ch > 0 && (input.delivery !== "steer" || this.headEntry(workbenchId))) this.pause(workbenchId, "uncertain");
      this.pushQueue(workbenchId);
      if (ch > 0) this.reconcileUncertainFromTranscript(activeKey, this.hub.recentItems(activeKey, 30));
    } else if (input.regenerate || input.noQueueFallback) {
      // A rejected revision or strict no-fallback steer/send is never silently queued or allowed to pause the queue.
      this.dispatchBaselines.delete(entryId);
      this.store.run("UPDATE cli_agent_outbox SET status='withdrawn',error_code=?,op_id=?,version=version+1,updated_at=? WHERE id=?", failure.code, failure.opId, now(), entryId);
      this.pushQueue(workbenchId);
      this.pump(workbenchId);
      throw new CliOpError(failure.code, input.regenerate ? undefined : failure.hint);
    } else if (!input.questionId && !input.interruptWaiting && (
      failure.code === "device_offline" || failure.code === "busy" || failure.code === "paused" ||
      (input.delivery === "steer" && failure.code === "turn_changed")
    )) {
      // nothing left Core: clear any stale op_id and return to pending, the consumer decides when it may go
      this.dispatchBaselines.delete(entryId);
      const ch = Number(this.store.run("UPDATE cli_agent_outbox SET status='pending',op_id=NULL,version=version+1,updated_at=? WHERE id=? AND status='claimed'", now(), entryId).changes);
      this.pushQueue(workbenchId);
      if (ch > 0 && !this.preSendRetryTimers.has(workbenchId)) this.pump(workbenchId);
    } else {
      this.dispatchBaselines.delete(entryId);
      this.failEntry(workbenchId, entryId, failure);
      this.pushQueue(workbenchId);
    }
    return this.submitResult(this.entryRow(entryId), failure.opId);
  }

  private pendingRequests(key: string) {
    const at = now();
    return this.hub.requests(key, { includeHidden: true }).filter((request) => request.expiresAt > at);
  }

  private requireSteering(session: CliSessionView, { questionId, interruptWaiting }: WaitingSteer, text: string): void {
    if (this.replacingTurn.has(session.key)) throw new CliOpError("busy");
    const pending = this.pendingRequests(session.key);
    const managed = session.liveIn === "nexbot" && session.terminal;
    if (questionId !== undefined) {
      if (!managed || session.engine !== "claude" || (session.state !== "running" && session.state !== "waiting") || cliQuestionToSteer(pending) !== questionId) {
        throw new CliOpError("turn_changed");
      }
      if (questionGuidance(text).length > CLI_LIMITS.answerMessage) throw new CliOpError("too_large");
      return;
    }
    if (pending.length) throw new CliOpError("turn_changed");
    if (interruptWaiting) {
      if (managed && session.engine === "claude" && session.state === "waiting") return;
      throw new CliOpError("turn_changed");
    }
    if ((managed || session.sendVia === "rpc" || session.sendVia === "acp" || session.sendVia === "host") && session.state === "running") return;
    if (session.engine === "claude" && session.sendVia === "inbox" && session.state === "running") {
      this.hub.requireFeature(session.deviceId, "inboxSteer");
      return;
    }
    throw new CliOpError("turn_changed");
  }

  /** The operation table stores success/failure only. Keep incomplete delivery
   * receipts with the encrypted prompt so an HTTP retry cannot upgrade them. */
  private receiptBody(body: Record<string, unknown>, result: DispatchOutcome) {
    if (typeof body.text !== "string" || (!result.nativeQueued && result.delivery !== "unconfirmed" && !result.held)) return null;
    return this.store.encrypt(JSON.stringify({ ...body, delivery: "unconfirmed",
      ...(result.nativeQueued ? { nativeQueued: true } : {}), ...(result.held ? { held: true } : {}),
    }));
  }

  /** Read a lost HTTP receipt, including confirmed rows that have left the visible queue.
   * Never dispatch, create a workbench, or return the stored message body. */
  sendReceipt(key: string, requestId: string, clientMessageId: string): WorkbenchSubmitResult | null {
    const workbench = this.find(key);
    if (!workbench) return null;
    const entry = this.store.get(
      "SELECT * FROM cli_agent_outbox WHERE workbench_id=? AND request_id=? AND client_message_id=?",
      String(workbench.id), requestId, clientMessageId,
    );
    return entry ? this.submitResult(entry, null) : null;
  }

  private submitResult(entry: Row, operationId: string | null): WorkbenchSubmitResult {
    const receipt = entry.status === "sent" ? this.entryBody(entry) : undefined;
    const failed = entry.status === "failed" ? this.entryView(entry) : undefined;
    return {
      messageId: String(entry.id),
      operationId,
      status: String(entry.status) as CliQueueStatus,
      version: Number(entry.version),
      queued: !["sent", "confirmed"].includes(String(entry.status)),
      ...(receipt?.delivery === "unconfirmed" || receipt?.nativeQueued === true ? { delivery: "unconfirmed" as const } : {}),
      ...(receipt?.nativeQueued === true ? { nativeQueued: true } : {}),
      ...(receipt?.held === true ? { held: true } : {}),
      ...(failed?.errorCode ? { errorCode: failed.errorCode } : {}),
      ...(failed?.errorMessage ? { errorMessage: failed.errorMessage } : {}),
    };
  }

  /** Sends or steers one recorded entry and settles it. Returns null on
   * success, otherwise the failure code (with the op id when the device
   * actually got the command). Records in the caller’s outcome the device’s
   * "this began a turn" answer, which the consumer uses to wait or advance. */
  private async dispatch(actor: string, key: string, deviceId: string, op: "send" | "steer", entryId: string, outcome?: DispatchOutcome, { questionId, interruptWaiting, regenerate, revisesMessageId }: WaitingSteer & Pick<WorkbenchSubmitInput, "regenerate" | "revisesMessageId"> = {}): Promise<DispatchFailure | null> {
    const ref = parseCliKey(key)?.ref ?? "";
    let compact = false;
    if (interruptWaiting || regenerate) this.replacingTurn.add(key);
    try {
      const entry = this.entryRow(entryId);
      compact = isCompact(entry);
      const body = this.entryBody(entry);
      const message = typeof body.text === "string" ? body.text : "";
      const claudeSettings = body.claudeSettings === undefined ? undefined : parseClaudeSettings(body.claudeSettings);
      if (claudeSettings === null || (claudeSettings && (op !== "send" || key !== entry.session_key || !ref.startsWith("claude:") ||
          this.hasPendingHandoff(key)))) throw new CliOpError("invalid");
      if (compact) {
        const session = this.hub.session(key);
        if (!session || !this.hub.canCompact(session)) throw new CliOpError("not_in_terminal");
        if (op !== "send" || (message !== "/compact" && !message.startsWith("/compact "))) throw new CliOpError("invalid");
        const instructions = message.slice("/compact".length).trim();
        const { opId } = await this.hub.opTracked(actor, deviceId, key, "compact", {
          ref, requestedAt: Number(entry.created_at), ...(instructions ? { instructions } : {}),
        }, id => this.store.run("UPDATE cli_agent_outbox SET op_id=? WHERE id=?", id, entryId));
        this.store.run("UPDATE cli_agent_outbox SET status='confirmed',op_id=?,version=version+1,updated_at=? WHERE id=?", opId, now(), entryId);
        return null;
      }
      if (questionId !== undefined) {
        // Claude receives the deny reason as tool feedback within the current turn.
        await this.hub.answer(actor, questionId, "deny", undefined, questionGuidance(message));
        this.store.run("UPDATE cli_agent_outbox SET status='sent',op_id=NULL,version=version+1,updated_at=? WHERE id=?", now(), entryId);
        return null;
      }
      let text = this.images?.delivery(message, deviceId) ?? message;
      let handoffPrefix = "";
      let targetKey = key;
      let targetRef = ref;
      let didMaterialize = false;
      let materializedGen: string | undefined;
      if (op === "send" && !interruptWaiting) {
        const materialized = await this.materializePendingHandoff(actor, String(entry.workbench_id), entryId);
        if (materialized) {
          didMaterialize = true;
          materializedGen = materialized.handoffGen;
          targetKey = materialized.newKey;
          targetRef = parseCliKey(targetKey)?.ref ?? targetRef;
          if (materialized.handoffContext) {
            const sep = "\n\n---\n\n";
            const reserve = Buffer.byteLength(text, "utf8") + Buffer.byteLength(sep, "utf8") + 256;
            const budget = MAX_SEND_TEXT - reserve;
            if (budget <= 200) {
              throw new CliOpError("too_large", "消息过长，无法附带跨账号上下文交接摘要，请先缩短首条消息");
            }
            const trimmed = truncateUtf8(materialized.handoffContext, budget);
            handoffPrefix = trimmed + sep;
            text = handoffPrefix + text;
          }
        } else {
          const latestWb = this.rowOf(String(entry.workbench_id));
          if (!latestWb) throw new CliOpError("not_found");
          if (typeof latestWb.session_key === "string" && latestWb.session_key) {
            targetKey = latestWb.session_key;
            targetRef = parseCliKey(targetKey)?.ref ?? targetRef;
          }
        }
      }
      if (interruptWaiting) {
        const { outcome: interrupted } = await this.hub.interrupt(actor, targetKey);
        if (interrupted !== "interrupted") throw new CliOpError("turn_changed");
        if (this.queueState(String(entry.workbench_id)).pauseReason === "stopped" || this.pendingRequests(targetKey).length) {
          throw new CliOpError("turn_changed");
        }
      }
      const preCheck = this.store.get("SELECT status FROM cli_agent_outbox WHERE id=?", entryId);
      if (!preCheck || (preCheck.status !== "claimed" && preCheck.status !== "pending")) {
        throw new CliOpError("conflict", "entry_aborted");
      }
      const before = regenerate ? this.hub.lastTurn(targetKey) : undefined;
      const recordOpId = (id: string) => {
        if (this.reviewDelivery(entry) !== "send") throw new CliOpError("paused");
        if (!compact && !regenerate && !targetRef.startsWith("codex:")) {
          const knownUserIds = new Set<string>();
          for (const item of this.hub.recentItems(targetKey, 50)) {
            if (item.kind === "user") knownUserIds.add(item.id);
          }
          this.dispatchBaselines.set(entryId, { dispatchAt: now(), knownUserIds });
        }
        this.store.transaction(() => {
          const ch = Number(this.store.run("UPDATE cli_agent_outbox SET op_id=? WHERE id=? AND status IN ('claimed','pending')", id, entryId).changes);
          if (ch === 0) throw new CliOpError("conflict", "entry_aborted");
          const ranges = parseCliPasteRanges(message, body.pasteRanges);
          if (ranges) recordPastes(this.store, targetKey, id, handoffPrefix + message,
            ranges.map(range => ({ ...range, start: range.start + handoffPrefix.length })));
          if (didMaterialize) this.recordHandoffSendOpInTx(String(entry.workbench_id), entryId, id);
        });
      };
      const recoverTerminal = op === "send" && !interruptWaiting && !didMaterialize && targetKey === entry.session_key &&
        isHumanSendActor(actor) && typeof body.recoverTerminal === "string" && this.hub.hasFeature(deviceId, "terminalRecovery")
        ? body.recoverTerminal : undefined;
      const { result, opId } = regenerate
        ? await this.hub.opTracked(actor, deviceId, targetKey, "send", {
          ref: targetRef, text, clientMessageId: String(entry.client_message_id), regenerateFrom: revisesMessageId,
        }, recordOpId)
        : await this.hub.opTracked(actor, deviceId, targetKey, interruptWaiting ? "send" : op, {
          ref: targetRef, text, clientMessageId: String(entry.client_message_id), ...(claudeSettings ? { claudeSettings } : {}), ...(recoverTerminal ? { recoverTerminal } : {}),
        }, recordOpId);
      const { started, turn } = result as { started?: boolean; turn?: number };
      if (outcome) {
        outcome.started = started === true;
        outcome.turn = turn;
        outcome.actualKey = targetKey;
      }
      if ((interruptWaiting || regenerate) && started) {
        const session = regenerate && this.hub.session(targetKey);
        const expected = session && isManagedProtocol(session) ? turn ?? null : null;
        const ended = regenerate && this.hub.lastTurn(targetKey);
        if (!ended || ended === before || expected === null || ended.turn !== expected) this.markAwaitingTurnEnd(String(entry.workbench_id), expected);
      }
      const receipt = result as DispatchOutcome;
      const acknowledgedBody = op === "send" ? this.receiptBody(body, receipt) : null;
      const delivery = acknowledgedBody ? "unconfirmed" : receipt.delivery;
      if (outcome && delivery) outcome.delivery = delivery;
      if (outcome && receipt.waiting === true) outcome.waiting = true;
      if (outcome && receipt.held === true && delivery === "unconfirmed") outcome.held = true;
      const hiddenCommand = isHiddenQueueCommand(message);
      let committedHandoff = false;
      this.store.transaction(() => {
        this.store.run(
          "UPDATE cli_agent_outbox SET status=?,op_id=?,body=coalesce(?,body),version=version+1,updated_at=? WHERE id=?",
          hiddenCommand || delivery === "confirmed" ? "confirmed" : "sent", opId, acknowledgedBody, now(), entryId,
        );
        if (didMaterialize) {
          committedHandoff = this.commitPendingHandoffInTx(String(entry.workbench_id), {
            handoffGen: materializedGen, targetKey, entryId, opId,
          });
        }
      });
      this.dispatchBaselines.delete(entryId);
      if (committedHandoff) this.pushWorkbench();
      return null;
    } catch (error) {
      if (error instanceof TrackedOpError) {
        const { code, message } = error.error;
        const allowed = (code === "read_only" && ((ref.startsWith("codex:") && isCodexInputHint(message)) ||
          (ref.startsWith("claude:") && isClaudeSettingHint(message)) || (compact && isAllowedReadOnlyHint(message))))
          || (compact && code === "busy" && isCompactBusyHint(message))
          || (!compact && isAllowedFailedSendHint(message));
        return new DispatchFailure(error.opId, code, allowed ? message : undefined);
      }
      if (error instanceof CliOpError) {
        return new DispatchFailure(null, error.code, !compact && isAllowedFailedSendHint(error.message) ? error.message : undefined);
      }
      return new DispatchFailure(null, "unknown");
    } finally {
      if (interruptWaiting || regenerate) this.replacingTurn.delete(key);
    }
  }

  private failEntry(workbenchId: string, entryId: string, failure: DispatchFailure, compact = false) {
    // Store only the allowlisted hint alongside the encrypted message. Editing
    // the entry replaces this body, so a later attempt cannot inherit the hint.
    const body = failure.hint ? this.entryBody(this.entryRow(entryId)) : null;
    const annotated = body && typeof body.text === "string" ? this.store.encrypt(JSON.stringify({ ...body, errorMessage: failure.hint })) : null;
    const ch = Number(this.store.run("UPDATE cli_agent_outbox SET status='failed',error_code=?,body=coalesce(?,body),version=version+1,updated_at=? WHERE id=? AND status IN ('pending','claimed')",
      failure.code, annotated, now(), entryId).changes);
    if (ch > 0) {
      if (compact) this.pump(workbenchId);
      else this.pause(workbenchId, "failed");
    }
  }

  private entryOpId(entryId: string): string | null {
    const row = this.store.get("SELECT op_id FROM cli_agent_outbox WHERE id=?", entryId);
    return row && row.op_id !== null ? String(row.op_id) : null;
  }

  private insertEntry(workbenchId: string, key: string, input: WorkbenchSubmitInput, extra: { status: CliQueueStatus; compactFingerprint?: string; actor?: string; trustRequestId?: string; fingerprintKey?: string; recoverTerminal?: string }): string {
    const at = now();
    const entryId = id();
    const next = Number(this.store.get("SELECT next_seq FROM cli_agent_queue_state WHERE workbench_id=?", workbenchId)?.next_seq ?? 1);
    const seq = extra.compactFingerprint ? COMPACT_SEQ : next;
    this.store.transaction(() => {
      this.store.insert("cli_agent_outbox", {
        id: entryId, workbench_id: workbenchId, session_key: key, seq,
        client_message_id: input.clientMessageId, request_id: input.requestId,
        body: this.store.encrypt(JSON.stringify({
          text: input.text,
          pasteRanges: input.pasteRanges ?? (input.regenerate && input.revisesMessageId
            ? this.hub.revisedPastes(key, input.revisesMessageId, input.text) : undefined),
          claudeSettings: input.claudeSettings,
          ...(extra.actor ? { actor: extra.actor } : {}),
          ...(extra.trustRequestId ? { trustRequestId: extra.trustRequestId } : {}),
          ...(extra.recoverTerminal ? { recoverTerminal: extra.recoverTerminal } : {}),
          ...(input.regenerate ? { regenerate: true } : {}),
          ...(input.noQueueFallback ? { noQueueFallback: true } : {}),
          ...(input.attachments?.length ? { attachments: input.attachments } : {}),
        })),
        revises_message_id: input.revisesMessageId ?? null,
        delivery: input.delivery, status: extra.status, error_code: null,
        op_id: null, version: 1, created_at: at, updated_at: at,
      });
      this.store.run(
        `INSERT INTO cli_agent_queue_state(workbench_id,session_key,paused,pause_reason,next_seq,updated_at)
         VALUES(?,?,0,NULL,?,?)
         ON CONFLICT(workbench_id) DO UPDATE SET next_seq=excluded.next_seq,updated_at=excluded.updated_at`,
        workbenchId, key, extra.compactFingerprint ? next : next + 1, at,
      );
      this.store.insert("cli_agent_send_requests", {
        request_id: input.requestId,
        fingerprint: extra.compactFingerprint ?? fingerprintOf({ key: extra.fingerprintKey ?? key, ...input }),
        outbox_id: entryId, created_at: at,
      });
    });
    return entryId;
  }

  private entryRow(entryId: string): Row {
    const row = this.store.get("SELECT * FROM cli_agent_outbox WHERE id=?", entryId);
    if (!row) throw new CliOpError("not_found");
    return row;
  }

  // -------------------------------------------------------------------------
  // Queue commands

  private compactEntry(workbenchId: string): Row | undefined {
    return this.store.get(
      "SELECT * FROM cli_agent_outbox WHERE workbench_id=? AND seq=? AND status IN ('pending','claimed','uncertain','failed') LIMIT 1",
      workbenchId, COMPACT_SEQ,
    );
  }

  compact(key: string, requestId: string, instructions?: string, retry?: WorkbenchEntryInput): CliQueueView {
    const session = this.hub.session(key);
    if (!session) throw new CliOpError("not_found");
    if (this.hub.isDeviceSyncing(session.deviceId)) throw new CliOpError("busy", "设备正在同步状态，请稍后重试");
    if (!session.online) throw new CliOpError("device_offline");
    this.hub.requireFeature(session.deviceId, "compact");
    if (!this.hub.canCompact(session)) throw new CliOpError("not_in_terminal");
    const focus = instructions?.trim().replace(/\s+/gu, " ") || undefined;
    if (focus && focus.length > 4096) throw new CliOpError("too_large");
    if (!parseCliOpArgs("compact", { ref: parseCliKey(key)?.ref, instructions: focus, requestedAt: now() })) throw new CliOpError("invalid");
    const workbenchId = String(this.ensureSession(key).id);
    const fingerprint = createHash("sha256").update(JSON.stringify({ key, command: "compact", focus, retry })).digest("hex");
    const previous = this.store.get("SELECT fingerprint FROM cli_agent_send_requests WHERE request_id=?", requestId);
    if (previous) {
      if (previous.fingerprint !== fingerprint) throw new CliOpError("conflict");
      return this.queueForWorkbench(workbenchId);
    }
    const existing = this.compactEntry(workbenchId);
    if (retry && (!existing || existing.id !== retry.entryId || existing.status !== "failed" || existing.version !== retry.expectedVersion)) {
      throw new CliOpError("conflict");
    }
    if (!retry && existing) throw new CliOpError("busy");
    this.clearStaleStoppedPause(workbenchId);
    const text = existing ? this.entryText(existing) : focus ? `/compact ${focus}` : "/compact";
    this.store.transaction(() => {
      if (existing) this.store.run("UPDATE cli_agent_outbox SET status='withdrawn',version=version+1,updated_at=? WHERE id=?", now(), existing.id);
      this.insertEntry(workbenchId, key, { requestId, text, clientMessageId: id(), delivery: "queue" }, { status: "pending", compactFingerprint: fingerprint });
    });
    if (retry) this.clearResolvedPause(workbenchId);
    this.pushQueue(workbenchId);
    this.pump(workbenchId);
    return this.queueForWorkbench(workbenchId);
  }

  // A resolved but unconfirmed input with messages behind it needs an explicit
  // Resume. Persist this on the queue, not in individual encrypted messages.
  private retainUncertainPause(workbenchId: string): void {
    this.store.run(`UPDATE cli_agent_queue_state SET paused=1,pause_reason='uncertain_retained',updated_at=?
      WHERE workbench_id=? AND (paused=0 OR pause_reason IN ('failed','uncertain'))
      AND EXISTS (SELECT 1 FROM cli_agent_outbox WHERE workbench_id=? AND status='pending')`,
      now(), workbenchId, workbenchId);
  }

  private clearResolvedPause(workbenchId: string): void {
    this.store.run(`UPDATE cli_agent_queue_state SET paused=0,pause_reason=NULL,updated_at=?
      WHERE workbench_id=? AND (pause_reason IN ('failed','uncertain')
        OR (pause_reason='uncertain_retained' AND NOT EXISTS (
          SELECT 1 FROM cli_agent_outbox WHERE workbench_id=? AND status='pending')))
      AND NOT EXISTS (SELECT 1 FROM cli_agent_outbox WHERE workbench_id=? AND ${BLOCKING_ISSUE})`,
      now(), workbenchId, workbenchId, workbenchId);
  }

  /** Edits a pending or definitively failed entry. A paused queue still needs to be resumed. */
  editEntry(input: WorkbenchEntryInput, text: string): CliQueueEntryView {
    const row = this.entryRow(input.entryId);
    if (isCompact(row) || this.isBotDispatch(row)) throw new CliOpError("invalid");
    if (row.status !== "pending" && row.status !== "failed") throw new CliOpError("conflict", "条目已投递，可编辑后重发");
    const body = this.entryBody(row);
    const pasteRanges = typeof body.text === "string"
      ? editedPastes(body.text, parseCliPasteRanges(body.text, body.pasteRanges), text) : undefined;
    this.store.transaction(() => {
      const changes = Number(this.store.run(
        "UPDATE cli_agent_outbox SET body=?,status='pending',error_code=NULL,op_id=NULL,version=version+1,updated_at=? WHERE id=? AND status IN ('pending','failed') AND version=?",
        this.store.encrypt(JSON.stringify({ text, pasteRanges, claudeSettings: body.claudeSettings })), now(), input.entryId, input.expectedVersion,
      ).changes);
      if (!changes) throw this.staleEntry(input.entryId);
      const deviceId = parseCliKey(String(row.session_key))?.deviceId;
      if (deviceId) this.images?.publish(text, deviceId);
    });
    this.pushQueue(String(row.workbench_id));
    return this.entryView(this.entryRow(input.entryId));
  }

  /** Withdraws a queued or uncertain entry; terminal state, the consumer never dispatches it. */
  withdrawEntry(input: WorkbenchEntryInput): CliQueueEntryView {
    const row = this.entryRow(input.entryId);
    if (row.status !== "pending" && row.status !== "failed" && row.status !== "uncertain") throw new CliOpError("conflict", "条目已投递，不能撤回");
    const changes = Number(this.store.run(
      "UPDATE cli_agent_outbox SET status='withdrawn',version=version+1,updated_at=? WHERE id=? AND status=? AND version=?",
      now(), input.entryId, row.status, input.expectedVersion,
    ).changes);
    if (!changes) throw this.staleEntry(input.entryId);
    const workbenchId = String(row.workbench_id);
    this.dispatchBaselines.delete(input.entryId);
    const wasRetryingThis = this.preSendRetries.get(workbenchId)?.entryId === input.entryId;
    if (wasRetryingThis) this.clearPreSendRetry(workbenchId);
    const wasBusyRetryingThis = this.busyRetries.get(workbenchId)?.entryId === input.entryId;
    if (wasBusyRetryingThis) this.clearBusyRetry(workbenchId);
    const wbRow = this.rowOf(workbenchId);
    if (wbRow && typeof wbRow.pending_handoff_json === "string" && wbRow.pending_handoff_json) {
      try {
        const parsed = this.decodePendingHandoff(wbRow.pending_handoff_json);
        if (parsed && (parsed.waitingEntryId === input.entryId || parsed.firstEntryId === input.entryId)) {
          this.savePendingPayload(workbenchId, {
            ...parsed,
            ...(parsed.waitingEntryId === input.entryId ? { waitingEntryId: undefined } : {}),
            ...(parsed.firstEntryId === input.entryId ? { firstEntryId: undefined } : {}),
          });
        }
      } catch { /* ignore */ }
    }
    this.clearStaleStoppedPause(workbenchId);
    if (row.status !== "pending" || !this.headEntry(workbenchId)) this.clearResolvedPause(workbenchId);
    this.pushQueue(workbenchId);
    if ((isCompact(row) || row.status !== "pending" || wasRetryingThis || wasBusyRetryingThis) && !this.queueState(workbenchId).paused) this.pump(workbenchId);
    return this.entryView(this.entryRow(input.entryId));
  }

  /** Turns a queued entry into guidance for the running turn. The entry must
   * still be pending and the session running; otherwise the text comes back
   * and the caller chooses queueing or resending. Reject stale turn-bound
   * requests before changing the original entry. */
  async steerEntry(input: WorkbenchEntryInput, expectedTurnId?: string, waitingSteer: WaitingSteer = {}): Promise<CliQueueEntryView> {
    const row = this.entryRow(input.entryId);
    if (isCompact(row)) throw new CliOpError("invalid");
    if (["claimed", "sent", "confirmed"].includes(String(row.status))) return this.entryView(row);
    if (this.isBotDispatch(row)) throw new CliOpError("invalid");
    if (row.status !== "pending" || Number(row.version) !== input.expectedVersion) throw this.staleEntry(input.entryId);
    const workbenchId = String(row.workbench_id);
    const wb = this.rowOf(workbenchId);
    const key = String(wb?.session_key ?? row.session_key);
    const session = this.hub.session(key);
    if (!session) throw new CliOpError("not_found");
    if (this.hub.isDeviceSyncing(session.deviceId)) throw new CliOpError("busy", "设备正在同步状态，请稍后重试");
    if (this.compactEntry(workbenchId)?.status === "claimed") throw new CliOpError("busy");
    const queue = this.queueState(workbenchId);
    if (queue.paused && queue.pauseReason === "stopped") throw new CliOpError("busy", "停止受理中，引导已拒绝");
    if (session.engine === "codex" && expectedTurnId !== undefined) {
      const tail = this.hub.recentItems(key, 50).findLast(item => item.kind === "turn" || item.turnId);
      const turn = tail?.kind === "turn" ? (tail.phase === "started" ? tail.id : undefined) : tail?.turnId;
      if (session.state !== "running" || key !== row.session_key || !turn ||
          (turn !== expectedTurnId && turn !== expectedTurnId + ":started")) throw new CliOpError("turn_changed");
    }
    if (session.state === "idle" && !waitingSteer.questionId && !waitingSteer.interruptWaiting && !this.pendingRequests(key).length) {
      this.pump(workbenchId);
      return this.entryView(this.entryRow(input.entryId));
    }
    if (this.entryBody(row).claudeSettings) throw new CliOpError("busy", "切换设置需等待当前轮次结束");
    this.requireSteering(session, waitingSteer, this.entryText(row));
    const claimed = Number(this.store.run(
      "UPDATE cli_agent_outbox SET status='claimed',delivery='steer',version=version+1,updated_at=? WHERE id=? AND status='pending' AND version=?",
      now(), input.entryId, input.expectedVersion,
    ).changes);
    if (!claimed) throw this.staleEntry(input.entryId);
    if (session.engine === "codex") this.pushQueue(workbenchId);
    const outcome: DispatchOutcome = {};
    const failure = await this.dispatch("workbench", key, session.deviceId, "steer", input.entryId, outcome, waitingSteer);
    if (outcome.started) this.markAwaitingTurnEnd(workbenchId, null);
    if (!failure) {
      this.pushQueue(workbenchId);
      return this.entryView(this.entryRow(input.entryId));
    }
    // Do not silently turn an input protection refusal into an automatic
    // next-turn send. Keep the same entry editable for an explicit retry.
    if (session.engine === "codex" && (failure.code === "read_only" || (expectedTurnId !== undefined && failure.code !== "unknown"))) {
      this.failEntry(workbenchId, input.entryId, failure);
      this.pushQueue(workbenchId);
      return this.entryView(this.entryRow(input.entryId));
    }
    if (failure.code === "unknown") {
      const ch = Number(this.store.run("UPDATE cli_agent_outbox SET status='uncertain',op_id=?,version=version+1,updated_at=? WHERE id=? AND status='claimed'", failure.opId, now(), input.entryId).changes);
      if (ch > 0 && this.headEntry(workbenchId)) this.pause(workbenchId, "uncertain");
    } else {
      // steering did not happen: clear any stale op_id and put the text back where it was
      this.dispatchBaselines.delete(input.entryId);
      this.store.run("UPDATE cli_agent_outbox SET status='pending',op_id=NULL,version=version+1,updated_at=? WHERE id=? AND status='claimed'", now(), input.entryId);
    }
    this.pushQueue(workbenchId);
    if (failure.code === "unknown") {
      this.reconcileUncertainFromTranscript(key, this.hub.recentItems(key, 30));
    } else {
      // A waiting session was stopped for this message, or the turn already ended: it is the next message either way,
      // and the queue sends it as soon as the session takes input.
      if (waitingSteer.interruptWaiting || (failure.code === "turn_changed" && !waitingSteer.questionId)) this.pump(workbenchId);
      else if (!waitingSteer.questionId) {
        const hint = failure.code === "read_only" && isAllowedReadOnlyHint(failure.hint) ? `（${failure.hint}）` : "";
        throw new CliOpError(failure.code, `没能插入这一轮${hint}，会在这一轮结束后发送`);
      }
    }
    return this.entryView(this.entryRow(input.entryId));
  }

  /** Stops the running turn: the queue pauses before the interrupt leaves, so
   * no queued message can fire into the turn that follows. When no queued
   * entries exist once the interrupt settles, the stopped pause is cleared so
   * future queued messages on later turns do not inherit a stale pause. */
  async stop(actor: string, key: string): Promise<{ outcome: string }> {
    const row = this.ensureSession(key);
    const workbenchId = String(row.id);
    this.stopping.add(workbenchId);
    this.pause(workbenchId, "stopped");
    try {
      return await this.hub.interrupt(actor, key);
    } finally {
      this.stopping.delete(workbenchId);
      this.clearStaleStoppedPause(workbenchId);
      this.pushQueue(workbenchId);
    }
  }

  /** Clears whatever pause holds the queue and tries the head again. Human-only. */
  resume(actor: string, key: string): void {
    if (!isHumanSendActor(actor)) {
      throw new CliOpError("invalid", "只有用户本人可以恢复暂停的队列");
    }
    const row = this.resolve(key);
    const workbenchId = String(row.id);
    if (this.switching.has(workbenchId)) {
      throw new CliOpError("busy", "正在切换账号，请稍候");
    }
    this.store.run("UPDATE cli_agent_queue_state SET paused=0,pause_reason=NULL,updated_at=? WHERE workbench_id=?", now(), workbenchId);
    this.clearBusyRetry(workbenchId);
    this.awaitingTurnEnd.delete(workbenchId);
    this.reconcileUncertain(workbenchId);
    this.pushQueue(workbenchId);
    this.pump(workbenchId);
  }

  /** Keep the previous result quiet through the claim and send receipt, even
   * when the device still reports idle until the next session update. */
  private autoSendingKeys(keys: readonly string[]): Set<string> {
    const active = new Set<string>();
    if (!keys.length) return active;
    for (const row of this.store.all(
      `SELECT w.id,w.session_key,o.status FROM cli_agent_workbench w
       LEFT JOIN cli_agent_queue_state q ON q.workbench_id=w.id
       LEFT JOIN cli_agent_outbox o ON o.workbench_id=w.id AND o.status IN ('pending','claimed')
       WHERE w.session_key IN (SELECT value FROM json_each(?))
         AND w.deleted_at IS NULL AND COALESCE(q.paused,0)=0`,
      JSON.stringify(keys),
    )) {
      const id = String(row.id);
      if (row.status === "pending" || (row.status === "claimed" && this.pumping.has(id)) || this.awaitingTurnEnd.has(id)) {
        active.add(String(row.session_key));
      }
    }
    return active;
  }

  queueForSessionKey(key: string): CliQueueView | null {
    const row = this.store.get("SELECT id FROM cli_agent_workbench WHERE session_key=? AND deleted_at IS NULL", key);
    return row ? this.queueForWorkbench(String(row.id)) : null;
  }

  queueForWorkbench(workbenchId: string): CliQueueView {
    const wb = this.rowOf(workbenchId);
    if (!wb) throw new CliOpError("not_found");
    const key = String(wb.session_key ?? "");
    const state = this.queueState(workbenchId);
    const entries = this.store.all(
      `SELECT * FROM cli_agent_outbox WHERE workbench_id=? AND status IN (${LIVE_STATUSES.map(() => "?").join(",")}) ORDER BY seq`,
      workbenchId, ...LIVE_STATUSES,
    ).map((row) => this.entryView(row));
    return {
      workbenchId,
      sessionKey: key as CliSessionKey,
      paused: state.paused,
      ...(state.pauseReason ? { pauseReason: state.pauseReason } : {}),
      entries,
    };
  }

  /** Every live queue, for a client that just loaded the page. */
  queues(): CliQueueView[] {
    return this.store.all("SELECT id FROM cli_agent_workbench WHERE deleted_at IS NULL").flatMap((row) => {
      const view = this.queueForWorkbench(String(row.id));
      return view.entries.length || view.paused ? [view] : [];
    });
  }

  private queueState(workbenchId: string): { paused: boolean; pauseReason?: string } {
    const row = this.store.get("SELECT paused,pause_reason FROM cli_agent_queue_state WHERE workbench_id=?", workbenchId);
    if (!row) return { paused: false };
    const reason = row.pause_reason === "uncertain_retained" ? "uncertain" : row.pause_reason;
    return { paused: row.paused === 1, ...(reason !== null ? { pauseReason: String(reason) } : {}) };
  }

  private hasQueuedEntries(workbenchId: string): boolean {
    return Boolean(this.store.get(
      `SELECT 1 FROM cli_agent_outbox WHERE workbench_id=? AND (status IN ('pending','claimed') OR ${BLOCKING_ISSUE}) LIMIT 1`,
      workbenchId,
    ));
  }

  private clearStaleStoppedPause(workbenchId: string): boolean {
    if (this.stopping.has(workbenchId) || this.switching.has(workbenchId)) return false;
    const state = this.queueState(workbenchId);
    if (!state.paused || state.pauseReason !== "stopped") return false;
    if (this.hasQueuedEntries(workbenchId)) return false;
    this.store.run("UPDATE cli_agent_queue_state SET paused=0,pause_reason=NULL,updated_at=? WHERE workbench_id=?", now(), workbenchId);
    return true;
  }

  private pause(workbenchId: string, reason: "stopped" | "switching" | "uncertain" | "failed" | "device_offline" | "not_found") {
    this.clearBusyRetry(workbenchId);
    const wb = this.rowOf(workbenchId);
    const key = !wb || wb.session_key === null ? "" : String(wb.session_key);
    this.store.run(
      `INSERT INTO cli_agent_queue_state(workbench_id,session_key,paused,pause_reason,next_seq,updated_at)
       VALUES(?,?,1,?,1,?)
       ON CONFLICT(workbench_id) DO UPDATE SET paused=1,pause_reason=excluded.pause_reason,updated_at=excluded.updated_at
       WHERE excluded.pause_reason NOT IN ('failed','uncertain')
          OR COALESCE(cli_agent_queue_state.pause_reason,'') NOT IN ('stopped','switching','uncertain_retained')`,
      workbenchId, key, reason, now(),
    );
  }

  private staleEntry(entryId: string): CliOpError {
    const row = this.store.get("SELECT status FROM cli_agent_outbox WHERE id=?", entryId);
    return row ? new CliOpError("conflict") : new CliOpError("not_found");
  }

  private headEntry(workbenchId: string): Row | undefined {
    return this.store.get("SELECT * FROM cli_agent_outbox WHERE workbench_id=? AND status='pending' ORDER BY seq LIMIT 1", workbenchId);
  }

  private entryBody(row: Row): Record<string, unknown> {
    try { return JSON.parse(this.store.decrypt(String(row.body))) ?? {}; }
    catch { return {}; }
  }

  private entryActor(row: Row): string {
    const { actor } = this.entryBody(row);
    return typeof actor === "string" && actor ? actor : "workbench";
  }

  private isBotDispatch(row?: Row): boolean {
    return !!row && row.request_id === "bot-trust:" + row.client_message_id && this.entryActor(row).startsWith("bot:");
  }

  // A review assignment may have reached the durable outbox before a pause, a
  // cancellation or a worker pull. A restart must respect the same gate as submit.
  private reviewDelivery(row: Row): "send" | "hold" | "withdraw" {
    if (this.isBotDispatch(row)) {
      const dispatch = this.store.get("SELECT status,session_key FROM bot_cli_dispatches WHERE id=?", row.client_message_id);
      if (dispatch?.status !== "running" || dispatch.session_key !== row.session_key) return "withdraw";
      const key = String(row.session_key);
      const trust = this.hub.directoryTrustStatus(key, String(this.entryBody(row).trustRequestId));
      if (trust !== "allowed" || this.hub.automationPaused() || this.pendingRequests(key).length) return "hold";
      return "send";
    }
    if (!String(row.request_id).startsWith("team-mail:")) return "send";
    const mail = this.store.get(`SELECT r.status AS run_status, m.status, w.status AS worker_status
      FROM cli_team_mail m JOIN cli_team_runs r ON r.id=m.run_id
      JOIN cli_team_workers w ON w.id=substr(m.recipient,8) AND w.run_id=r.id
      LEFT JOIN cli_team_reviews g ON w.id=g.implementer OR w.id=g.reviewer
      WHERE m.delivery_request_id=? AND m.recipient LIKE 'worker:%'
      AND (g.implementer IS NOT NULL OR w.review_replaced_by IS NOT NULL) LIMIT 1`, row.request_id);
    if (!mail) return "send";
    if (mail.worker_status !== "active" || mail.status !== "queued" || !["active", "paused"].includes(String(mail.run_status))) return "withdraw";
    return mail.run_status === "paused" ? "hold" : "send";
  }

  private isLegacyOpenEntry(row: Row): boolean {
    return this.entryActor(row) === "team:open";
  }

  private isStrictTeamSteer(row: Row): boolean {
    // Clients supply request IDs. Only the scheduler can set the delivery flag
    // or the worker actor used on rows written before the flag was persisted.
    if (!String(row.request_id ?? "").startsWith("team-steer:")) return false;
    const { actor, noQueueFallback } = this.entryBody(row);
    return noQueueFallback === true || (typeof actor === "string" && /^team:[^:]+:worker$/.test(actor));
  }

  private entryText(row: Row): string {
    const { text } = this.entryBody(row);
    return typeof text === "string" ? text : "";
  }

  private entryView(row: Row): CliQueueEntryView {
    const body = this.entryBody(row);
    const view: CliQueueEntryView = {
      id: String(row.id),
      seq: Number(row.seq),
      clientMessageId: String(row.client_message_id),
      ...(isCompact(row) ? { command: "compact" as const } : {}),
      delivery: row.delivery as CliQueueEntryView["delivery"],
      text: typeof body.text === "string" ? body.text : "",
      ...(row.status === "failed" && (
        (row.error_code === "read_only" && isAllowedReadOnlyHint(body.errorMessage))
        || (!isCompact(row) && isAllowedFailedSendHint(body.errorMessage))
      ) ? { errorMessage: body.errorMessage } : {}),
      status: String(row.status) as CliQueueStatus,
      version: Number(row.version),
      createdAt: Number(row.created_at),
      updatedAt: Number(row.updated_at),
    };
    if (body.pasteRanges) view.pasteRanges = parseCliPasteRanges(view.text, body.pasteRanges);
    if (row.revises_message_id !== null) view.revisesMessageId = String(row.revises_message_id);
    if (row.error_code !== null) view.errorCode = String(row.error_code) as CliErrorCode;
    if (view.command === "compact" && view.status === "failed" && !view.errorMessage) {
      if (view.errorCode === "read_only") view.errorMessage = "请检查终端和会话记录";
      if (view.errorCode === "busy") view.errorMessage = isCompactBusyHint(body.errorMessage) ? body.errorMessage : CLI_COMPACT_BUSY_HINTS.settling;
      if (view.errorCode === "stopped" || view.errorCode === "not_in_terminal") view.errorMessage = "终端已变更，请检查会话";
    }
    return view;
  }

  private pushQueue(workbenchId: string) {
    const wb = this.rowOf(workbenchId);
    if (!wb || wb.session_key === null) return;
    this.hub.notifyQueue(this.queueForWorkbench(workbenchId));
  }

  private markAwaitingTurnEnd(workbenchId: string, turn: number | null): void {
    this.awaitingTurnEnd.set(workbenchId, { turn, sawActive: false });
  }

  private clearBusyRetry(workbenchId: string): void {
    this.busyRetries.delete(workbenchId);
    const timer = this.busyRetryTimers.get(workbenchId);
    if (timer) {
      clearTimeout(timer);
      this.busyRetryTimers.delete(workbenchId);
    }
  }

  private waitForInputRelease(workbenchId: string, key: string): boolean {
    if (this.waitingForInput.has(workbenchId)) return true;
    const registered = this.hub.afterInput(key, () => setImmediate(() => {
      this.waitingForInput.delete(workbenchId);
      if (!this.closed) this.pump(workbenchId);
    }));
    if (registered) this.waitingForInput.add(workbenchId);
    return registered;
  }

  private scheduleBusyRetry(workbenchId: string, entryId: string): void {
    if (this.closed) return;
    const prev = this.busyRetries.get(workbenchId);
    const count = prev && prev.entryId === entryId ? prev.count + 1 : 1;
    if (count > 5) return;
    this.busyRetries.set(workbenchId, { entryId, count });
    const existing = this.busyRetryTimers.get(workbenchId);
    if (existing) clearTimeout(existing);
    const timer = setTimeout(() => {
      this.busyRetryTimers.delete(workbenchId);
      if (!this.closed) this.pump(workbenchId);
    }, Math.min(5000, 1000 * count));
    timer.unref?.();
    this.busyRetryTimers.set(workbenchId, timer);
  }

  // -------------------------------------------------------------------------
  // The consumer

  pump(workbenchId: string): void {
    if (this.pumping.has(workbenchId)) {
      this.repump.add(workbenchId);
      return;
    }
    this.pumping.add(workbenchId);
    void (async () => {
      try {
        do {
          this.repump.delete(workbenchId);
          await this.pumpOnce(workbenchId);
        } while (this.repump.has(workbenchId));
      } catch {
        // a bug here must not break the queue for everyone else
      } finally {
        this.pumping.delete(workbenchId);
      }
    })();
  }

  /** One dispatch attempt for the head of one queue. Everything that may take
   * time runs after the entry was atomically claimed, so a second consumer or
   * a second client cannot double-send. */
  private async pumpOnce(workbenchId: string): Promise<void> {
    const wb = this.rowOf(workbenchId);
    if (!wb || wb.session_key === null) return;
    if (this.queueState(workbenchId).paused) return;
    const head = this.headEntry(workbenchId);
    if (!head) return;
    // A steer can time out before the first queued input exists. Recheck when
    // there is a head, including after recovery, before idle can dispatch it.
    if (this.store.get(`SELECT 1 FROM cli_agent_outbox
        WHERE workbench_id=? AND delivery='steer' AND status='uncertain' LIMIT 1`, workbenchId)) {
      this.pause(workbenchId, "uncertain");
      this.pushQueue(workbenchId);
      return;
    }
    // the previous dispatch opened a turn nobody has ended yet: even an idle
    // session row in between does not release the next entry
    const key = String(wb.session_key);
    if (this.awaitingTurnEnd.has(workbenchId) && this.hub.session(key)?.state !== "stopped") return;
    const review = this.reviewDelivery(head);
    if (review === "hold") return;
    if (this.isStrictTeamSteer(head)) {
      if (head.op_id !== null) {
        const ch = Number(this.store.run(
          "UPDATE cli_agent_outbox SET status='uncertain',version=version+1,updated_at=? WHERE id=? AND status='pending' AND version=?",
          now(), head.id, head.version,
        ).changes);
        if (ch > 0) {
          this.pause(workbenchId, "uncertain");
          this.pushQueue(workbenchId);
        }
      } else {
        const ch = Number(this.store.run(
          "UPDATE cli_agent_outbox SET status='withdrawn',version=version+1,updated_at=? WHERE id=? AND status='pending' AND version=?",
          now(), head.id, head.version,
        ).changes);
        if (ch > 0) {
          this.clearStaleStoppedPause(workbenchId);
          this.pushQueue(workbenchId);
          if (!this.queueState(workbenchId).paused && this.headEntry(workbenchId)) this.repump.add(workbenchId);
        }
      }
      return;
    }
    if (review === "withdraw" || this.isLegacyOpenEntry(head)) {
      const ch = Number(this.store.run(
        "UPDATE cli_agent_outbox SET status='withdrawn',version=version+1,updated_at=? WHERE id=? AND status='pending' AND version=?",
        now(), head.id, head.version,
      ).changes);
      if (ch > 0) {
        this.clearStaleStoppedPause(workbenchId);
        this.pushQueue(workbenchId);
        if (!this.queueState(workbenchId).paused && this.headEntry(workbenchId)) this.repump.add(workbenchId);
      }
      return;
    }
    const wbDeviceId = typeof wb.device_id === "string" && wb.device_id ? wb.device_id : (parseCliKey(key)?.deviceId ?? "");
    // Gate all queue claims, pauses, and handoff materialization while the device is still completing syncProtocol=2 (S1.04).
    if (wbDeviceId && this.hub.isDeviceSyncing(wbDeviceId)) return;
    const hasHandoff = typeof wb.pending_handoff_json === "string" && wb.pending_handoff_json.length > 0;
    const session = this.hub.session(key) ?? (hasHandoff ? this.syntheticStoppedSession(wb, key) : null);
    if (!session) {
      // Listing the session pumps again. Until then its CLI may still be drawing the first screen after the folder question.
      if (this.isBotDispatch(head)) return;
      this.pause(workbenchId, "not_found");
      this.pushQueue(workbenchId);
      return;
    }
    if (!session.online) {
      this.pause(workbenchId, "device_offline");
      this.pushQueue(workbenchId);
      return;
    }
    if (session.state === "stopped" && !hasHandoff) {
      if (isCompact(head)) {
        this.failEntry(workbenchId, String(head.id), new DispatchFailure(null, "stopped"), true);
        this.pushQueue(workbenchId);
        return;
      }
      const body = this.entryBody(head);
      if (session.hidden || session.archived || key !== head.session_key || !body.recoverTerminal ||
          !isHumanSendActor(this.entryActor(head)) || !this.hub.hasFeature(session.deviceId, "terminalRecovery")) {
        this.pause(workbenchId, "stopped");
        this.pushQueue(workbenchId);
        return;
      }
      if (this.pendingRequests(key).length) return;
      this.awaitingTurnEnd.delete(workbenchId);
    }
    if (session.state === "running" || session.state === "waiting" || this.replacingTurn.has(key)) return;
    if (this.hub.busy(key)) {
      if (!this.waitForInputRelease(workbenchId, key)) {
        this.scheduleBusyRetry(workbenchId, String(head.id));
      }
      return;
    }
    // A team submission may already be queued when the owner pauses automation.
    const actor = this.entryActor(head);
    if (this.hub.automationPaused() && isTeamAssignment(actor)) return;
    // A Codex approval can be on screen while its terminal still reports idle. An automatic
    // follow-up must not answer a dialog or implicitly dismiss an outstanding question.
    if (this.pendingRequests(key).length && (session.engine === "codex" || isCompact(head) ||
        String(head.request_id).startsWith("team-mail:") || this.entryBody(head).claudeSettings)) return;
    // Preserve `queue` and `send` (expected by workbench tests and client queue bubbles);
    // only convert a non-compact `steer` returned to the queue into `queue` so `claimed + steer`
    // strictly denotes an in-flight steer/answer operation.
    const nextDelivery = !isCompact(head) && head.delivery === "steer" ? "queue" : String(head.delivery);
    const claimed = Number(this.store.run(
      "UPDATE cli_agent_outbox SET status='claimed',delivery=?,version=version+1,updated_at=? WHERE id=? AND status='pending'",
      nextDelivery, now(), head.id,
    ).changes);
    if (!claimed) return;
    this.pushQueue(workbenchId);
    const outcome: DispatchOutcome = {};
    const before = this.hub.lastTurn(key);
    const failure = await this.dispatch(actor, key, session.deviceId, "send", String(head.id), outcome);
    if (!failure) {
      this.clearBusyRetry(workbenchId);
      // A managed protocol response (RPC, ACP or background ZCode app-server) can finish before its send receipt.
      // Only an event for the turn this dispatch started can release the next message.
      // Internal `/model` and `/effort` switches never open an LLM turn.
      const hiddenCommand = isHiddenQueueCommand(this.entryText(head));
      const actualKey = outcome.actualKey ?? key;
      const actualSession = actualKey !== key ? (this.hub.session(actualKey) ?? session) : session;
      const turn = isManagedProtocol(actualSession) ? outcome.turn ?? null : null;
      const ended = this.hub.lastTurn(actualKey);
      const alreadyEnded = turn !== null && ended !== (actualKey === key ? before : undefined) && ended?.turn === turn;
      if (!hiddenCommand && outcome.started && !alreadyEnded) this.markAwaitingTurnEnd(workbenchId, turn);
      else this.pump(workbenchId);
      this.pushQueue(workbenchId);
      return;
    }
    if (failure.code === "unknown") {
      this.clearBusyRetry(workbenchId);
      const ch = Number(this.store.run("UPDATE cli_agent_outbox SET status='uncertain',op_id=?,version=version+1,updated_at=? WHERE id=? AND status='claimed'", failure.opId, now(), head.id).changes);
      if (ch > 0 && (!isCompact(head) || !this.queueState(workbenchId).paused)) this.pause(workbenchId, "uncertain");
      if (ch > 0) this.reconcileUncertainFromTranscript(key, this.hub.recentItems(key, 30));
    } else if (failure.code === "device_offline" || failure.code === "paused" || (failure.code === "busy" && !isCompact(head))) {
      // nothing left Core: clear any stale op_id and return to pending
      this.dispatchBaselines.delete(String(head.id));
      this.store.run("UPDATE cli_agent_outbox SET status='pending',op_id=NULL,version=version+1,updated_at=? WHERE id=? AND status='claimed'", now(), head.id);
      if (failure.code === "busy") {
        if (this.hub.busy(key)) {
          if (!this.waitForInputRelease(workbenchId, key)) this.scheduleBusyRetry(workbenchId, String(head.id));
        } else if (this.hub.session(key)?.state === "idle") {
          this.scheduleBusyRetry(workbenchId, String(head.id));
        }
      }
    } else {
      this.clearBusyRetry(workbenchId);
      this.dispatchBaselines.delete(String(head.id));
      this.failEntry(workbenchId, String(head.id), failure, isCompact(head));
    }
    this.pushQueue(workbenchId);
  }

  private applyTurnEnd(event: CliTurnEvent, shouldPump: boolean) {
    const row = this.store.get("SELECT id FROM cli_agent_workbench WHERE session_key=? AND deleted_at IS NULL", event.key);
    if (!row) return;
    const id = String(row.id);
    const expected = this.awaitingTurnEnd.get(id);
    if (typeof expected?.turn === "number" && expected.turn !== event.turn) return;
    this.awaitingTurnEnd.delete(id);
    this.clearBusyRetry(id);
    const engine = this.hub.session(event.key)?.engine ?? parseCliKey(event.key)?.engine;
    if (event.reason === "error" && (engine === "agy" || engine === "zcode" || engine === "pi") && this.headEntry(id)) {
      this.pause(id, "failed");
      this.pushQueue(id);
      return;
    }
    if (shouldPump) this.pump(id);
  }

  /** A turn ended on the device: the next queued message may go. */
  private onTurnEnd(event: CliTurnEvent) {
    if (this.hub.isDeviceSyncing(event.deviceId)) {
      // Defer turn-end handling (including AGY/ZCode error pause) until sync completes, bound strictly to the
      // current `(workbenchId, sessionKey, deviceId)` so mid-sync disconnects preserve failures without polluting
      // switched or deleted sessions (S1.04).
      const row = this.store.get("SELECT id, device_id FROM cli_agent_workbench WHERE session_key=? AND deleted_at IS NULL", event.key);
      if (!row || String(row.device_id ?? "") !== event.deviceId) return;
      const workbenchId = String(row.id);
      let bucket = this.deferredTurnEnds.get(event.deviceId);
      if (!bucket) {
        bucket = [];
        this.deferredTurnEnds.set(event.deviceId, bucket);
      }
      if (bucket.some((item) =>
        item.workbenchId === workbenchId &&
        item.sessionKey === event.key &&
        item.event.turn === event.turn &&
        item.event.endedAt === event.endedAt,
      )) {
        return;
      }
      bucket.push({ event, workbenchId, sessionKey: event.key, deviceId: event.deviceId });
      return;
    }
    this.applyTurnEnd(event, true);
  }

  /** A device came back: uncertain outcomes reconcile against the op rows the
   * device answered late, device_offline pauses retry. */
  private reconcileAllPendingStarts(deviceId?: string): void {
    const rows = deviceId
      ? this.store.all("SELECT id, session_key, pending_handoff_json FROM cli_agent_workbench WHERE deleted_at IS NULL AND device_id=? AND pending_handoff_json IS NOT NULL", deviceId)
      : this.store.all("SELECT id, session_key, pending_handoff_json FROM cli_agent_workbench WHERE deleted_at IS NULL AND pending_handoff_json IS NOT NULL");
    for (const wbRow of rows) {
      try {
        const parsed = this.decodePendingHandoff(wbRow.pending_handoff_json);
        if (!parsed || parsed.startedKey || !parsed.startOpId) continue;
        const op = this.store.get("SELECT status, session_key, error_code FROM cli_agent_ops WHERE id=?", parsed.startOpId);
        if (!op) continue;
        const wbId = String(wbRow.id);
        const oldKey = parsed.sourceSessionKey ?? (typeof wbRow.session_key === "string" ? wbRow.session_key : "");
        if (op.status === "succeeded" && typeof op.session_key === "string" && op.session_key) {
          this.adoptAndRestoreWaiting(wbId, parsed, oldKey, op.session_key);
        } else if (op.status === "failed" && op.error_code && op.error_code !== "unknown") {
          this.failPendingStart(wbId, parsed, String(op.error_code) as CliErrorCode);
        }
      } catch { /* ignore */ }
    }
    this.reconcileAbandonedStarts(deviceId);
  }

  private stopAbandonedSession(opId: string, sessionKey: string, attempt = 0): void {
    const existingTimer = this.abandonRetryTimers.get(opId);
    if (existingTimer) {
      clearTimeout(existingTimer);
      this.abandonRetryTimers.delete(opId);
    }
    if (this.closed || this.stoppingAbandoned.has(opId)) return;
    const row = this.store.get("SELECT session_key, stopped FROM cli_agent_abandoned_starts WHERE op_id=?", opId);
    if (!row || row.stopped === 1 || String(row.session_key ?? "") !== sessionKey) return;
    const deviceId = parseCliKey(sessionKey)?.deviceId;
    if (!deviceId || !this.hub.isDeviceOnline(deviceId)) return;
    this.stoppingAbandoned.add(opId);
    const scheduleRetry = () => {
      if (attempt < 4 && !this.closed) {
        const prev = this.abandonRetryTimers.get(opId);
        if (prev) clearTimeout(prev);
        const timer = setTimeout(() => {
          this.abandonRetryTimers.delete(opId);
          this.stopAbandonedSession(opId, sessionKey, attempt + 1);
        }, Math.min(30_000, 3000 * 2 ** attempt));
        timer.unref?.();
        this.abandonRetryTimers.set(opId, timer);
      }
    };
    const markStopped = () => {
      const prev = this.abandonRetryTimers.get(opId);
      if (prev) {
        clearTimeout(prev);
        this.abandonRetryTimers.delete(opId);
      }
      if (!this.closed) {
        try { this.store.run("UPDATE cli_agent_abandoned_starts SET stopped=1 WHERE op_id=?", opId); } catch { /* ignore */ }
      }
    };
    const release = (stopped: boolean) => {
      this.stoppingAbandoned.delete(opId);
      if (!stopped) scheduleRetry();
    };
    void this.hub.stopSession("workbench", sessionKey, true).then(
      (res) => {
        if (res.stopped) {
          markStopped();
          release(true);
        } else {
          release(false);
        }
      },
      (err) => {
        if (err instanceof CliOpError && err.code === "not_found") {
          markStopped();
          release(true);
        } else {
          release(false);
        }
      },
    );
  }

  private reconcileAbandonedStarts(deviceId?: string): void {
    const unresolved = deviceId
      ? this.store.all("SELECT op_id FROM cli_agent_abandoned_starts WHERE session_key IS NULL AND device_id=?", deviceId)
      : this.store.all("SELECT op_id FROM cli_agent_abandoned_starts WHERE session_key IS NULL");
    for (const r of unresolved) {
      const opId = String(r.op_id);
      const op = this.store.get("SELECT status, session_key, error_code FROM cli_agent_ops WHERE id=?", opId);
      if (!op) continue;
      if (op.status === "succeeded" && typeof op.session_key === "string" && op.session_key) {
        this.store.run("UPDATE cli_agent_abandoned_starts SET session_key=? WHERE op_id=?", op.session_key, opId);
        this.hub.hide(op.session_key, true);
        this.hub.emitSessionDelta([], [op.session_key]);
        this.stopAbandonedSession(opId, op.session_key);
      } else if (op.status === "failed" && op.error_code && op.error_code !== "unknown") {
        this.store.run("DELETE FROM cli_agent_abandoned_starts WHERE op_id=?", opId);
      }
    }
    const unstopped = deviceId
      ? this.store.all("SELECT op_id, session_key FROM cli_agent_abandoned_starts WHERE session_key IS NOT NULL AND stopped=0 AND device_id=?", deviceId)
      : this.store.all("SELECT op_id, session_key FROM cli_agent_abandoned_starts WHERE session_key IS NOT NULL AND stopped=0");
    for (const r of unstopped) {
      this.stopAbandonedSession(String(r.op_id), String(r.session_key));
    }
  }

  private onDeviceOnline(deviceId: string) {
    if (this.hub.isDeviceSyncing(deviceId)) return;
    this.reconcileAllPendingStarts(deviceId);
    const deferred = this.deferredTurnEnds.get(deviceId);
    this.deferredTurnEnds.delete(deviceId);
    for (const row of this.store.all("SELECT id FROM cli_agent_workbench WHERE device_id=? AND deleted_at IS NULL", deviceId)) {
      const workbenchId = String(row.id);
      // a restart lost the turn the last dispatch opened: reconnect ends the wait
      this.awaitingTurnEnd.delete(workbenchId);
      const reconciled = this.reconcileUncertain(workbenchId);
      const state = this.queueState(workbenchId);
      if (state.paused && state.pauseReason === "device_offline") {
        this.store.run("UPDATE cli_agent_queue_state SET paused=0,pause_reason=NULL,updated_at=? WHERE workbench_id=?", now(), workbenchId);
      }
      if (reconciled) this.pushQueue(workbenchId);
    }
    // Replay ALL preserved deferred turn-end events without intermediate pumping so multi-event sequences
    // and mid-sync disconnects (even when the node does not re-emit `cli.turn` on reconnect) pause cleanly
    // before any dispatch, while verifying `(workbenchId, deviceId, sessionKey)` still matches (S1.04).
    if (deferred) {
      for (const item of deferred) {
        const current = this.store.get(
          "SELECT id, device_id, session_key FROM cli_agent_workbench WHERE id=? AND deleted_at IS NULL",
          item.workbenchId,
        );
        if (!current || String(current.device_id ?? "") !== item.deviceId || String(current.session_key ?? "") !== item.sessionKey) {
          continue;
        }
        if (
          item.event.reason === "error" &&
          deferred.some(
            (other) =>
              other !== item &&
              other.workbenchId === item.workbenchId &&
              other.sessionKey === item.sessionKey &&
              other.event.reason !== "error" &&
              (other.event.turn > item.event.turn || other.event.endedAt > item.event.endedAt),
          )
        ) {
          continue;
        }
        this.applyTurnEnd(item.event, false);
      }
    }
    for (const row of this.store.all("SELECT id FROM cli_agent_workbench WHERE device_id=? AND deleted_at IS NULL", deviceId)) {
      this.pump(String(row.id));
    }
  }

  /** Reconciles any uncertain outbox rows for a session against settled `cli_agent_ops`. */
  reconcileUncertainForSession(key: string): boolean {
    const row = this.store.get("SELECT id FROM cli_agent_workbench WHERE session_key=? AND deleted_at IS NULL", key);
    if (!row) return false;
    const workbenchId = String(row.id);
    const changed = this.reconcileUncertain(workbenchId);
    if (changed) this.pushQueue(workbenchId);
    return changed;
  }

  /** Only the scheduler's turn-bound steer can expire. Keep the device op as
   * an anti-replay record and commit the mail outcome with the queue change. */
  settleTeamSteer(key: string, input: WorkbenchEntryInput, outcome: "confirmed" | "undelivered" | "unverified", settleMail: () => void): boolean {
    const row = this.entryRow(input.entryId);
    if (row.session_key !== key || row.delivery !== "steer" || !this.isStrictTeamSteer(row)) return false;
    const workbenchId = String(row.workbench_id);
    const error = outcome === "confirmed" ? null : outcome === "undelivered" ? "turn_changed" : "unknown";
    const changed = this.store.transaction(() => {
      const result = this.store.run(
        `UPDATE cli_agent_outbox SET status=?,error_code=?,version=version+1,updated_at=?
         WHERE id=? AND status='uncertain' AND version=?`,
        error ? "withdrawn" : "confirmed", error, now(), input.entryId, input.expectedVersion,
      );
      if (!Number(result.changes)) return false;
      settleMail();
      if (outcome === "unverified") this.retainUncertainPause(workbenchId);
      this.clearResolvedPause(workbenchId);
      return true;
    });
    if (!changed) return false;
    this.pushQueue(workbenchId);
    if (outcome !== "unverified" && !this.queueState(workbenchId).paused) this.pump(workbenchId);
    return true;
  }

  /** Clears a queue pause caused by a resolved team-mail entry when no uncertain/failed entries or retained pauses remain. */
  clearTeamPause(key: string, reason: "uncertain" | "failed"): boolean {
    const row = this.store.get("SELECT id FROM cli_agent_workbench WHERE session_key=? AND deleted_at IS NULL", key);
    if (!row) return false;
    const workbenchId = String(row.id);
    const state = this.queueState(workbenchId);
    if (!state.paused || state.pauseReason !== reason) return false;
    this.clearResolvedPause(workbenchId);
    const after = this.queueState(workbenchId);
    if (after.paused && after.pauseReason === reason) return false;
    this.pushQueue(workbenchId);
    if (!after.paused) this.pump(workbenchId);
    return !after.paused;
  }

  private handleAbandonedStartSettled(event: CliOpSettledEvent): boolean {
    const abandoned = this.store.get("SELECT op_id FROM cli_agent_abandoned_starts WHERE op_id=?", event.opId);
    if (!abandoned) return false;
    if (event.ok && event.sessionKey) {
      // Late success from a user-abandoned unknown start: persist key (filtered by foldedSessionKeys & list),
      // hide any cached row, remove from active lists, and stop the orphaned process.
      this.store.run("UPDATE cli_agent_abandoned_starts SET session_key=? WHERE op_id=?", event.sessionKey, event.opId);
      this.hub.hide(event.sessionKey, true);
      this.hub.emitSessionDelta([], [event.sessionKey]);
      this.stopAbandonedSession(event.opId, event.sessionKey);
    } else if (!event.ok && event.errorCode && event.errorCode !== "unknown") {
      this.store.run("DELETE FROM cli_agent_abandoned_starts WHERE op_id=?", event.opId);
    }
    return true;
  }

  private onOpSettled(event: CliOpSettledEvent) {
    if (event.op === "start") {
      if (this.handleAbandonedStartSettled(event)) return;
      for (const wbRow of this.store.all("SELECT id, session_key, pending_handoff_json FROM cli_agent_workbench WHERE deleted_at IS NULL AND pending_handoff_json IS NOT NULL")) {
        try {
          const parsed = this.decodePendingHandoff(wbRow.pending_handoff_json);
          if (parsed && !parsed.startedKey && parsed.startOpId === event.opId) {
            const wbId = String(wbRow.id);
            const oldKey = typeof wbRow.session_key === "string" ? wbRow.session_key : "";
            void this.withWorkbenchLock(wbId, async () => {
              // Re-check abandoned starts AFTER acquiring the lock so a concurrent switchAccount abandon commit is never missed.
              if (this.handleAbandonedStartSettled(event)) return;
              const fresh = this.rowOf(wbId);
              if (!fresh || typeof fresh.pending_handoff_json !== "string" || !fresh.pending_handoff_json) return;
              const current = this.decodePendingHandoff(fresh.pending_handoff_json);
              if (!current || current.startedKey || current.startOpId !== event.opId) return;
              if (event.ok && event.sessionKey) {
                this.adoptAndRestoreWaiting(wbId, current, oldKey, event.sessionKey);
                if (!this.queueState(wbId).paused) this.pump(wbId);
              } else if (!event.ok && event.errorCode && event.errorCode !== "unknown") {
                this.failPendingStart(wbId, current, event.errorCode as CliErrorCode);
              }
            }).then(() => undefined, () => undefined);
          }
        } catch { /* ignore */ }
      }
    }
    const rows = this.store.all("SELECT DISTINCT workbench_id FROM cli_agent_outbox WHERE op_id=? AND status='uncertain'", event.opId);
    for (const row of rows) {
      const workbenchId = String(row.workbench_id);
      if (this.reconcileUncertain(workbenchId, event)) {
        this.pushQueue(workbenchId);
        if (!this.queueState(workbenchId).paused) this.pump(workbenchId);
      }
    }
  }

  /** An uncertain entry whose op row settled while nobody watched moves to its
   * real outcome; nobody is ever re-sent here. Still-unknown ops remain
   * `uncertain` until a late reply arrives. */
  private reconcileUncertain(workbenchId: string, event?: CliOpSettledEvent): boolean {
    let changed = false;
    for (const row of this.store.all("SELECT * FROM cli_agent_outbox WHERE workbench_id=? AND status='uncertain' AND op_id IS NOT NULL", workbenchId)) {
      const op = this.store.get("SELECT status,error_code FROM cli_agent_ops WHERE id=?", String(row.op_id));
      // Older Core versions recorded an explicit unknown reply as failed +
      // unknown. It is not a definite failure and must not become editable.
      if (!op || (op.status !== "succeeded" && (op.status !== "failed" || !op.error_code || op.error_code === "unknown"))) continue;
      const result = event?.ok && event.opId === row.op_id && (event.op === "send" || event.op === "steer") ? event.result as DispatchOutcome : undefined;
      const confirmed = result?.delivery === "confirmed" && !result.nativeQueued && parseCliKey(String(row.session_key))?.engine === "codex";
      const body = this.entryBody(row);
      const revision = body.regenerate === true;
      // A late rejection must not become an editable queue entry. After a restart
      // the success bit alone cannot tell whether a replacement was held.
      const settled = op.status === "succeeded" ? (isCompact(row) || confirmed ? "confirmed" : "sent") : revision ? "withdrawn" : "failed";
      const acknowledged = this.receiptBody(body, result ?? (revision ? { delivery: "unconfirmed" } : {}));
      let updated = 0;
      let committedHandoff = false;
      this.store.transaction(() => {
        updated = Number(this.store.run(
          "UPDATE cli_agent_outbox SET status=?,error_code=?,body=coalesce(?,body),version=version+1,updated_at=? WHERE id=? AND status='uncertain'",
          settled, op.status === "failed" ? op.error_code : null, op.status === "succeeded" ? acknowledged : null, now(), row.id,
        ).changes);
        if (updated && settled === "sent" && isHumanSendActor(this.entryActor(row))) {
          this.retainUncertainPause(workbenchId);
        }
        if (updated && op.status === "succeeded" && row.op_id !== null) {
          committedHandoff = this.commitPendingHandoffInTx(workbenchId, {
            entryId: String(row.id),
            opId: String(row.op_id),
            targetKey: typeof row.session_key === "string" ? row.session_key : undefined,
          });
        }
      });
      if (updated) {
        this.dispatchBaselines.delete(String(row.id));
        changed = true;
      }
      if (committedHandoff) this.pushWorkbench();
      if (settled === "failed" && !isCompact(row)) this.pause(workbenchId, "failed");
      // A resolved empty queue has no Resume control. Keep any later messages
      // paused until explicitly resumed, except for compact, rejected revisions and confirmed Codex receipts.
      else if (updated && (confirmed || isCompact(row) || settled === "withdrawn" || !this.headEntry(workbenchId))) {
        this.clearResolvedPause(workbenchId);
      }
    }
    return changed;
  }

  /** Confirms uncertain outbox entries once a newly written matching user item
   * appears in the session transcript, clearing any resulting uncertain pause. */
  private reconcileUncertainFromTranscript(key: string, items: readonly CliItem[]): void {
    // Codex projects an answer envelope as plain user text. Even a fresh,
    // identical row can belong to another call or turn. Wait for the op receipt.
    if (parseCliKey(key)?.engine === "codex") return;
    const userItems = items
      .filter((item): item is Extract<CliItem, { kind: "user" }> =>
        item.kind === "user" && !item.queued && !this.reconciledTranscriptItems.has(`${key}\0${item.id}`),
      )
      .sort((a, b) => a.ts - b.ts);
    if (!userItems.length) return;
    const wb = this.findBySessionKey(key);
    if (!wb || (typeof wb.pending_handoff_json === "string" && wb.pending_handoff_json.length > 0)) return;
    const workbenchId = String(wb.id);
    const uncertainRows = this.store.all(
      `SELECT * FROM cli_agent_outbox
       WHERE workbench_id=? AND status='uncertain' AND op_id IS NOT NULL
         AND seq<>? AND revises_message_id IS NULL
       ORDER BY seq ASC`,
      workbenchId, COMPACT_SEQ,
    );
    if (!uncertainRows.length) return;
    let changed = false;
    const usedIds = new Set<string>();
    for (const row of uncertainRows) {
      const body = this.entryBody(row);
      if (body.regenerate === true || typeof body.text !== "string") continue;
      const expected = normalizeReconcileText(body.text);
      if (!expected || isHiddenQueueCommand(expected)) continue;
      const entryId = String(row.id);
      const baseline = this.dispatchBaselines.get(entryId);
      const opRow = this.store.get("SELECT created_at FROM cli_agent_ops WHERE id=?", String(row.op_id));
      const dispatchAt = baseline?.dispatchAt ?? Number(opRow?.created_at ?? row.created_at);
      const minTs = dispatchAt - 15_000;
      const matched = userItems.find((item) =>
        !usedIds.has(item.id) &&
        !baseline?.knownUserIds.has(item.id) &&
        item.ts >= minTs &&
        withoutLineBreaks(item.text) === withoutLineBreaks(expected),
      );
      if (!matched) continue;
      const updated = Number(this.store.run(
        "UPDATE cli_agent_outbox SET status='confirmed',error_code=NULL,version=version+1,updated_at=? WHERE id=? AND status='uncertain'",
        now(), entryId,
      ).changes);
      if (!updated) continue;
      usedIds.add(matched.id);
      this.reconciledTranscriptItems.add(`${key}\0${matched.id}`);
      if (this.reconciledTranscriptItems.size > 500) {
        const oldest = this.reconciledTranscriptItems.values().next().value;
        if (oldest !== undefined) this.reconciledTranscriptItems.delete(oldest);
      }
      this.dispatchBaselines.delete(entryId);
      changed = true;
    }
    if (!changed) return;
    this.clearResolvedPause(workbenchId);
    this.pushQueue(workbenchId);
    if (!this.queueState(workbenchId).paused) this.pump(workbenchId);
  }

  /** Harnesses without turn events still end turns: their session row flips to
   * idle, which is a list delta. Also mirrors native archive state back into
   * existing workbench rows when the device supports `sessionManage`. */
  private onListDelta(delta: { upserts: { key: string; deviceId: string; state: string; archived?: boolean }[]; removes?: readonly string[]; devices?: { id: string; online: boolean }[] }) {
    // Preserve unconsumed deferred turn-end events across transient mid-sync disconnects (AGY/ZCode do not re-emit
    // `cli.turn` on reconnect), pruning only sessions explicitly removed or revoked (S1.04).
    if (delta.removes?.length && this.deferredTurnEnds.size > 0) {
      const removed = new Set(delta.removes);
      for (const [devId, bucket] of this.deferredTurnEnds.entries()) {
        const kept = bucket.filter((item) => !removed.has(item.sessionKey));
        if (kept.length === 0) this.deferredTurnEnds.delete(devId);
        else if (kept.length !== bucket.length) this.deferredTurnEnds.set(devId, kept);
      }
    }
    let workbenchChanged = false;
    for (const upsert of delta.upserts) {
      const row = this.store.get("SELECT id,archived FROM cli_agent_workbench WHERE session_key=? AND deleted_at IS NULL", upsert.key);
      if (row) {
        const workbenchId = String(row.id);
        const awaiting = this.awaitingTurnEnd.get(workbenchId);
        if (awaiting && !this.hub.isDeviceSyncing(upsert.deviceId)) {
          if (upsert.state === "running" || upsert.state === "waiting") {
            awaiting.sawActive = true;
          } else if (upsert.state === "idle" && awaiting.turn === null && awaiting.sawActive) {
            this.awaitingTurnEnd.delete(workbenchId);
          }
        }
        if (this.hub.hasFeature(upsert.deviceId, "sessionManage")) {
          const want = upsert.archived === true ? 1 : 0;
          if (Number(row.archived) !== want) {
            this.store.run("UPDATE cli_agent_workbench SET archived=?,version=version+1,updated_at=? WHERE id=? AND deleted_at IS NULL", want, now(), row.id);
            workbenchChanged = true;
          }
        }
        if ((upsert.state === "idle" || (upsert.state === "stopped" && this.headEntry(workbenchId))) && !this.hub.isDeviceSyncing(upsert.deviceId)) this.pump(workbenchId);
      }
    }
    if (workbenchChanged) this.pushWorkbench();
  }
}
