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
  CLI_LIMITS,
  cliQuestionToSteer,
  isHiddenQueueCommand,
  parseCliOpArgs,
  type CliDelivery,
  type CliDeliveryAction,
  type CliErrorCode,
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
import { CliOpError, TrackedOpError, type CliAgentHub, type CliOpSettledEvent, type CliTurnEvent } from "./hub.ts";
import type { CliImages } from "./images.ts";

const CLAUDE_COMPACT_HINTS = new Set([
  "请确认 Claude 输入框为空",
  "无法读取会话记录，请稍后重试",
  "无法核对压缩记录，请稍后重试",
]);

function isAllowedReadOnlyHint(message: unknown): message is string {
  return typeof message === "string" && (isCodexInputHint(message) || CLAUDE_COMPACT_HINTS.has(message));
}

export interface WaitingSteer {
  questionId?: string;
  interruptWaiting?: boolean;
}

export interface WorkbenchSubmitInput extends WaitingSteer {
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
interface DispatchOutcome { started?: boolean; turn?: number; delivery?: CliDelivery; waiting?: boolean; nativeQueued?: boolean; held?: boolean }

/** Outbox statuses a browser is shown, oldest queue position first. */
const LIVE_STATUSES: readonly CliQueueStatus[] = ["pending", "claimed", "sent", "uncertain", "failed"];

/** Harnesses whose sessions take a new message while a turn runs (their inbox,
 * daemon, or an external desktop ZCode host accepts it); their send results
 * report started=false, so the queue advances right after the dispatch instead
 * of waiting for a turn end nobody reports. */
const OUTSIDE_VIA = new Set(["inbox", "daemon"]);
const isManagedProtocol = (session: CliSessionView): boolean =>
  session.sendVia === "acp" || (session.sendVia === "host" && session.liveIn === "background");
const isOutsideChannel = (session: CliSessionView): boolean =>
  OUTSIDE_VIA.has(session.sendVia ?? "") || (session.sendVia === "host" && session.liveIn !== "background");

const fingerprintOf = (input: Pick<WorkbenchSubmitInput, "text" | "revisesMessageId" | "regenerate" | "questionId" | "interruptWaiting"> & { key: string; delivery: string }): string =>
  JSON.stringify({ key: input.key, delivery: input.delivery, text: input.text, ...(input.regenerate ? { regenerate: true } : {}), ...(input.revisesMessageId ? { revises: input.revisesMessageId } : {}), ...(input.questionId ? { questionId: input.questionId } : {}), ...(input.interruptWaiting ? { interruptWaiting: true } : {}) });

const questionGuidance = (text: string): string => "用户取消了当前提问，改为以下指示：\n" + text;

export class CliAgentWorkbench {
  /** Single-flight per logical session: a re-entrant pump sets this and runs once more. */
  private readonly pumping = new Set<string>();
  private readonly repump = new Set<string>();
  private readonly replacingTurn = new Set<string>();
  private readonly stopping = new Set<string>();
  /** The last dispatch's device answer: did this message begin a turn? */
  /** Queues whose dispatched message started a turn: the next entry waits for
   * that turn's end, whatever the session rows say in between. */
  private readonly awaitingTurnEnd = new Map<string, number | null>();
  private readonly detach = new Set<() => void>();

  constructor(
    private readonly hub: CliAgentHub,
    private readonly store: CoreStore,
    private readonly images?: CliImages,
  ) {
    hub.workbench = {
      queueForSessionKey: (key) => this.queueForSessionKey(key),
      autoSendingKeys: (keys) => this.autoSendingKeys(keys),
      list: () => this.list(),
    };
    this.store.run(
      `UPDATE cli_agent_queue_state SET paused=0,pause_reason=NULL,updated_at=?
       WHERE paused=1 AND pause_reason='stopped'
         AND NOT EXISTS (
           SELECT 1 FROM cli_agent_outbox
           WHERE workbench_id=cli_agent_queue_state.workbench_id
             AND status IN ('pending','claimed','uncertain','failed')
         )`,
      now(),
    );
    // The terminal may already have received the command when Core stopped.
    for (const row of store.all("SELECT id,workbench_id FROM cli_agent_outbox WHERE (seq=? OR revises_message_id IS NOT NULL) AND status='claimed'", COMPACT_SEQ)) {
      store.run("UPDATE cli_agent_outbox SET status='uncertain',version=version+1,updated_at=? WHERE id=?", now(), row.id);
      this.pause(String(row.workbench_id), "uncertain");
      this.reconcileUncertain(String(row.workbench_id));
    }
    this.detach.add(hub.onRequests(message => {
      if (message.type !== "request.resolved") return;
      const row = this.find(message.key);
      if (row && this.compactEntry(String(row.id))?.status === "pending") this.pump(String(row.id));
    }));
    this.detach.add(hub.onTurnEnd((event) => this.onTurnEnd(event)));
    this.detach.add(hub.onDeviceOnline((deviceId) => this.onDeviceOnline(deviceId)));
    this.detach.add(hub.onOpSettled((event) => this.onOpSettled(event)));
    this.detach.add(hub.onList((delta) => this.onListDelta(delta)));
  }

  close(): void {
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
  ensureSession(key: string): Row {
    const parsed = parseCliKey(key);
    if (!parsed) throw new CliOpError("invalid");
    const existing = this.store.get("SELECT * FROM cli_agent_workbench WHERE session_key=? AND deleted_at IS NULL", key);
    if (existing) return existing;
    const session = this.hub.session(key);
    if (!session) throw new CliOpError("not_found");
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

  /** Looks up an existing logical session by logical id or native session key without creating one. */
  find(ref: string): Row | undefined {
    const byId = this.rowOf(ref);
    if (byId) return byId;
    if (!parseCliKey(ref)) return undefined;
    return this.store.get("SELECT * FROM cli_agent_workbench WHERE session_key=? AND deleted_at IS NULL", ref);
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

  /** Deletes the logical workbench row (paired with native deletion on the device).
   * Children move up to their grandparent instead of disappearing with the parent. */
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

  /** Non-deleted rows, parents before children. */
  list(): CliWorkbenchSessionView[] {
    return this.store.all("SELECT * FROM cli_agent_workbench WHERE deleted_at IS NULL ORDER BY created_at,id").map((row) => this.workbenchView(row));
  }

  /** Native session keys that have been soft-deleted in the workbench, so clients hide them across restarts. */
  deletedKeys(): CliSessionKey[] {
    return this.store
      .all("SELECT DISTINCT session_key FROM cli_agent_workbench WHERE deleted_at IS NOT NULL AND session_key IS NOT NULL")
      .map((row) => String(row.session_key) as CliSessionKey);
  }

  /** One row as the wire sees it, for the mutation answers. */
  viewOf(row: Row): CliWorkbenchSessionView {
    return this.workbenchView(row);
  }

  private workbenchView(row: Row): CliWorkbenchSessionView {
    const sessionKey = row.session_key === null ? null : (String(row.session_key) as CliSessionKey);
    return {
      id: String(row.id),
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
    };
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
    if (!row) throw new CliOpError("not_found");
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
    const row = this.ensureSession(key);
    const workbenchId = String(row.id);
    const shape = fingerprintOf({ key, ...input });
    const request = this.store.get("SELECT * FROM cli_agent_send_requests WHERE request_id=?", input.requestId);
    if (request) {
      if (String(request.fingerprint) !== shape) throw new CliOpError("conflict");
      const entry = this.entryRow(String(request.outbox_id));
      return this.submitResult(entry, null);
    }
    const duplicate = this.store.get(
      "SELECT * FROM cli_agent_outbox WHERE workbench_id=? AND client_message_id=? AND status!='withdrawn'",
      workbenchId, input.clientMessageId,
    );
    if (duplicate) {
      if (input.regenerate) {
        const body = this.entryBody(duplicate);
        if (!body.regenerate || body.text !== input.text || duplicate.revises_message_id !== input.revisesMessageId) throw new CliOpError("conflict");
      }
      return this.submitResult(duplicate, null);
    }
    const pendingCount = Number(this.store.get(
      "SELECT COUNT(*) n FROM cli_agent_outbox WHERE workbench_id=? AND status='pending'", workbenchId,
    )?.n ?? 0);
    if (pendingCount >= CLI_LIMITS.requestsPerSession) throw new CliOpError("busy", "排队条目太多，先处理再发");
    const session = this.hub.session(key);
    if (!session) throw new CliOpError("not_found");
    this.clearStaleStoppedPause(workbenchId);
    const queueState = this.queueState(workbenchId);
    const outside = isOutsideChannel(session);
    const afterCompact = outside ? undefined : this.compactEntry(workbenchId);
    if (input.delivery === "steer" && afterCompact?.status === "claimed") throw new CliOpError("busy");
    const endedGuide = input.delivery === "steer" && session.state === "idle" && !input.questionId && !input.interruptWaiting && !this.pendingRequests(key).length;
    if (input.delivery === "steer") {
      if (queueState.paused && queueState.pauseReason === "stopped") throw new CliOpError("busy", "停止受理中，引导已拒绝");
      if (!endedGuide) this.requireSteering(session, input, input.text);
    }
    if (input.regenerate) {
      if (!input.revisesMessageId || input.delivery !== "send" || input.questionId || input.interruptWaiting) throw new CliOpError("invalid");
      if (!session.online) throw new CliOpError("device_offline");
      this.hub.requireFeature(session.deviceId, "regenerate");
      if (session.state !== "running" && session.state !== "waiting") throw new CliOpError("turn_changed");
      if (afterCompact || queueState.paused || this.stopping.has(workbenchId) || this.replacingTurn.has(key)) throw new CliOpError("busy");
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
      if (this.replacingTurn.has(key)) throw new CliOpError("busy");
      if (session.state === "stopped") throw new CliOpError("stopped");
      if (session.state === "running" || session.state === "waiting") throw new CliOpError("busy", "当前轮次还在运行");
    }
    // The entry is recorded before anything leaves Core, so a crash between the
    // two leaves a pending row instead of a message nobody can account for.
    const entryId = this.store.transaction(() => {
      this.images?.publish(input.text, session.deviceId);
      return this.insertEntry(workbenchId, key, input, { status: input.regenerate ? "claimed" : "pending", actor });
    });
    if (input.delivery === "queue" || endedGuide || (input.delivery === "send" && afterCompact)) {
      this.pushQueue(workbenchId);
      this.pump(workbenchId);
      return this.submitResult(this.entryRow(entryId), null);
    }
    const op = input.delivery === "steer" ? ("steer" as const) : ("send" as const);
    if (!input.regenerate && (input.delivery === "steer" || !outside)) {
      const claimed = Number(this.store.run(
        "UPDATE cli_agent_outbox SET status='claimed',version=version+1,updated_at=? WHERE id=? AND status='pending'",
        now(), entryId,
      ).changes);
      if (!claimed) return this.submitResult(this.entryRow(entryId), null);
    }
    const outcome: DispatchOutcome = {};
    const failure = await this.dispatch(actor, key, session.deviceId, op, entryId, outcome, input);
    if (!failure) {
      if (input.regenerate) this.pump(workbenchId);
      return { ...this.submitResult(this.entryRow(entryId), this.entryOpId(entryId)), ...outcome };
    }
    if (failure.code === "unknown") {
      this.store.run("UPDATE cli_agent_outbox SET status='uncertain',op_id=?,version=version+1,updated_at=? WHERE id=?", failure.opId, now(), entryId);
      this.pause(workbenchId, "uncertain");
      this.pushQueue(workbenchId);
    } else if (input.regenerate) {
      // A rejected revision is not a queued message. Never retry it on another turn.
      this.store.run("UPDATE cli_agent_outbox SET status='withdrawn',error_code=?,op_id=?,version=version+1,updated_at=? WHERE id=?", failure.code, failure.opId, now(), entryId);
      this.pushQueue(workbenchId);
      this.pump(workbenchId);
      throw new CliOpError(failure.code);
    } else if (!input.questionId && !input.interruptWaiting && (failure.code === "device_offline" || failure.code === "busy")) {
      // nothing left Core: back to pending, the consumer decides when it may go
      this.store.run("UPDATE cli_agent_outbox SET status='pending',version=version+1,updated_at=? WHERE id=?", now(), entryId);
      this.pushQueue(workbenchId);
      this.pump(workbenchId);
    } else {
      this.failEntry(workbenchId, entryId, failure);
      this.pushQueue(workbenchId);
    }
    return this.submitResult(this.entryRow(entryId), failure.opId);
  }

  private pendingRequests(key: string) {
    const at = now();
    return this.hub.requests(key).filter((request) => request.expiresAt > at);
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
    if ((managed || session.sendVia === "acp" || session.sendVia === "host") && session.state === "running") return;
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

  private submitResult(entry: Row, operationId: string | null): WorkbenchSubmitResult {
    const receipt = entry.status === "sent" ? this.entryBody(entry) : undefined;
    return {
      messageId: String(entry.id),
      operationId,
      status: String(entry.status) as CliQueueStatus,
      version: Number(entry.version),
      queued: !["sent", "confirmed"].includes(String(entry.status)),
      ...(receipt?.delivery === "unconfirmed" || receipt?.nativeQueued === true ? { delivery: "unconfirmed" as const } : {}),
      ...(receipt?.nativeQueued === true ? { nativeQueued: true } : {}),
      ...(receipt?.held === true ? { held: true } : {}),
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
      const text = this.images?.delivery(message, deviceId) ?? message;
      if (interruptWaiting) {
        const { outcome: interrupted } = await this.hub.interrupt(actor, key);
        if (interrupted !== "interrupted") throw new CliOpError("turn_changed");
        if (this.queueState(String(entry.workbench_id)).pauseReason === "stopped" || this.pendingRequests(key).length) {
          throw new CliOpError("turn_changed");
        }
      }
      const before = regenerate ? this.hub.lastTurn(key) : undefined;
      const { result, opId } = regenerate
        ? await this.hub.opTracked(actor, deviceId, key, "send", { ref, text, regenerateFrom: revisesMessageId },
            id => this.store.run("UPDATE cli_agent_outbox SET op_id=? WHERE id=?", id, entryId))
        : await this.hub.opTracked(actor, deviceId, key, interruptWaiting ? "send" : op, { ref, text });
      const { started, turn } = result as { started?: boolean; turn?: number };
      if (outcome) {
        outcome.started = started === true;
        outcome.turn = turn;
      }
      if ((interruptWaiting || regenerate) && started) {
        const session = regenerate && this.hub.session(key);
        const expected = session && isManagedProtocol(session) ? turn ?? null : null;
        const ended = regenerate && this.hub.lastTurn(key);
        if (!ended || ended === before || expected === null || ended.turn !== expected) this.awaitingTurnEnd.set(String(entry.workbench_id), expected);
      }
      const receipt = result as DispatchOutcome;
      const acknowledgedBody = op === "send" ? this.receiptBody(body, receipt) : null;
      const delivery = acknowledgedBody ? "unconfirmed" : receipt.delivery;
      if (outcome && delivery) outcome.delivery = delivery;
      if (outcome && receipt.waiting === true) outcome.waiting = true;
      const hiddenCommand = isHiddenQueueCommand(message);
      this.store.run(
        "UPDATE cli_agent_outbox SET status=?,op_id=?,body=coalesce(?,body),version=version+1,updated_at=? WHERE id=?",
        hiddenCommand || delivery === "confirmed" ? "confirmed" : "sent", opId, acknowledgedBody, now(), entryId,
      );
      return null;
    } catch (error) {
      if (error instanceof TrackedOpError) {
        const hint = error.error.code === "read_only" &&
          ((ref.startsWith("codex:") && isCodexInputHint(error.error.message)) ||
            (compact && isAllowedReadOnlyHint(error.error.message)))
          ? error.error.message : undefined;
        return new DispatchFailure(error.opId, error.error.code, hint);
      }
      if (error instanceof CliOpError) return new DispatchFailure(null, error.code);
      return new DispatchFailure(null, "unknown");
    } finally {
      if (interruptWaiting || regenerate) this.replacingTurn.delete(key);
    }
  }

  private failEntry(workbenchId: string, entryId: string, failure: DispatchFailure) {
    // Store only the allowlisted hint alongside the encrypted message. Editing
    // the entry replaces this body, so a later attempt cannot inherit the hint.
    const body = failure.hint ? this.entryBody(this.entryRow(entryId)) : null;
    const annotated = body && typeof body.text === "string" ? this.store.encrypt(JSON.stringify({ ...body, errorMessage: failure.hint })) : null;
    this.store.run("UPDATE cli_agent_outbox SET status='failed',error_code=?,body=coalesce(?,body),version=version+1,updated_at=? WHERE id=? AND status IN ('pending','claimed')",
      failure.code, annotated, now(), entryId);
    this.pause(workbenchId, "failed");
  }

  private entryOpId(entryId: string): string | null {
    const row = this.store.get("SELECT op_id FROM cli_agent_outbox WHERE id=?", entryId);
    return row && row.op_id !== null ? String(row.op_id) : null;
  }

  private insertEntry(workbenchId: string, key: string, input: WorkbenchSubmitInput, extra: { status: CliQueueStatus; compactFingerprint?: string; actor?: string }): string {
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
          ...(extra.actor ? { actor: extra.actor } : {}),
          ...(input.regenerate ? { regenerate: true } : {}),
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
        fingerprint: extra.compactFingerprint ?? fingerprintOf({ key, ...input }),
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

  private clearResolvedPause(workbenchId: string): void {
    this.store.run(`UPDATE cli_agent_queue_state SET paused=0,pause_reason=NULL,updated_at=?
      WHERE workbench_id=? AND pause_reason IN ('failed','uncertain')
      AND NOT EXISTS (SELECT 1 FROM cli_agent_outbox WHERE workbench_id=? AND status IN ('uncertain','failed'))`, now(), workbenchId, workbenchId);
  }

  /** Edits a pending or definitively failed entry. A paused queue still needs to be resumed. */
  editEntry(input: WorkbenchEntryInput, text: string): CliQueueEntryView {
    const row = this.entryRow(input.entryId);
    if (isCompact(row)) throw new CliOpError("invalid");
    if (row.status !== "pending" && row.status !== "failed") throw new CliOpError("conflict", "条目已投递，可编辑后重发");
    this.store.transaction(() => {
      const changes = Number(this.store.run(
        "UPDATE cli_agent_outbox SET body=?,status='pending',error_code=NULL,op_id=NULL,version=version+1,updated_at=? WHERE id=? AND status IN ('pending','failed') AND version=?",
        this.store.encrypt(JSON.stringify({ text })), now(), input.entryId, input.expectedVersion,
      ).changes);
      if (!changes) throw this.staleEntry(input.entryId);
      const deviceId = parseCliKey(String(row.session_key))?.deviceId;
      if (deviceId) this.images?.publish(text, deviceId);
    });
    this.pushQueue(String(row.workbench_id));
    return this.entryView(this.entryRow(input.entryId));
  }

  /** Withdraws a queued entry; terminal state, the consumer never dispatches it. */
  withdrawEntry(input: WorkbenchEntryInput): CliQueueEntryView {
    const row = this.entryRow(input.entryId);
    if (row.status !== "pending" && row.status !== "failed" && !(isCompact(row) && row.status === "uncertain")) throw new CliOpError("conflict", "条目已投递，不能撤回");
    const changes = Number(this.store.run(
      "UPDATE cli_agent_outbox SET status='withdrawn',version=version+1,updated_at=? WHERE id=? AND status=? AND version=?",
      now(), input.entryId, row.status, input.expectedVersion,
    ).changes);
    if (!changes) throw this.staleEntry(input.entryId);
    const workbenchId = String(row.workbench_id);
    this.clearStaleStoppedPause(workbenchId);
    if (isCompact(row) && row.status !== "pending") this.clearResolvedPause(workbenchId);
    this.pushQueue(workbenchId);
    if (isCompact(row)) this.pump(workbenchId);
    return this.entryView(this.entryRow(input.entryId));
  }

  /** Turns a queued entry into guidance for the running turn. The entry must
   * still be pending and the session running; otherwise the text comes back
   * and the caller chooses queueing or resending. `expectedTurnId` stays part
   * of the contract for a device-side turn check once a harness offers one. */
  async steerEntry(input: WorkbenchEntryInput, expectedTurnId?: string, waitingSteer: WaitingSteer = {}): Promise<CliQueueEntryView> {
    void expectedTurnId;
    const row = this.entryRow(input.entryId);
    if (isCompact(row)) throw new CliOpError("invalid");
    if (["claimed", "sent", "confirmed"].includes(String(row.status))) return this.entryView(row);
    if (row.status !== "pending" || Number(row.version) !== input.expectedVersion) throw this.staleEntry(input.entryId);
    const workbenchId = String(row.workbench_id);
    const wb = this.rowOf(workbenchId);
    const key = String(wb?.session_key ?? row.session_key);
    const session = this.hub.session(key);
    if (!session) throw new CliOpError("not_found");
    if (this.compactEntry(workbenchId)?.status === "claimed") throw new CliOpError("busy");
    const queue = this.queueState(workbenchId);
    if (queue.paused && queue.pauseReason === "stopped") throw new CliOpError("busy", "停止受理中，引导已拒绝");
    if (session.state === "idle" && !waitingSteer.questionId && !waitingSteer.interruptWaiting && !this.pendingRequests(key).length) {
      this.pump(workbenchId);
      return this.entryView(this.entryRow(input.entryId));
    }
    this.requireSteering(session, waitingSteer, this.entryText(row));
    const claimed = Number(this.store.run(
      "UPDATE cli_agent_outbox SET status='claimed',version=version+1,updated_at=? WHERE id=? AND status='pending' AND version=?",
      now(), input.entryId, input.expectedVersion,
    ).changes);
    if (!claimed) throw this.staleEntry(input.entryId);
    const outcome: DispatchOutcome = {};
    const failure = await this.dispatch("workbench", key, session.deviceId, "steer", input.entryId, outcome, waitingSteer);
    if (outcome.started) this.awaitingTurnEnd.set(workbenchId, null);
    if (!failure) {
      this.pushQueue(workbenchId);
      return this.entryView(this.entryRow(input.entryId));
    }
    if (failure.code === "unknown") {
      this.store.run("UPDATE cli_agent_outbox SET status='uncertain',op_id=?,version=version+1,updated_at=? WHERE id=?", failure.opId, now(), input.entryId);
      this.pause(workbenchId, "uncertain");
    } else {
      // steering did not happen: put the text back where it was
      this.store.run("UPDATE cli_agent_outbox SET status='pending',version=version+1,updated_at=? WHERE id=?", now(), input.entryId);
    }
    this.pushQueue(workbenchId);
    if (failure.code !== "unknown") {
      // A waiting session was stopped for this message, or the turn already ended: it is the next message either way,
      // and the queue sends it as soon as the session takes input.
      if (waitingSteer.interruptWaiting || (failure.code === "turn_changed" && !waitingSteer.questionId)) this.pump(workbenchId);
      else if (!waitingSteer.questionId) throw new CliOpError(failure.code, "没能插入这一轮，会在这一轮结束后发送");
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
    this.store.run("UPDATE cli_agent_queue_state SET paused=0,pause_reason=NULL,updated_at=? WHERE workbench_id=?", now(), workbenchId);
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
    return { paused: row.paused === 1, ...(row.pause_reason !== null ? { pauseReason: String(row.pause_reason) } : {}) };
  }

  private hasQueuedEntries(workbenchId: string): boolean {
    return Boolean(this.store.get(
      "SELECT 1 FROM cli_agent_outbox WHERE workbench_id=? AND status IN ('pending','claimed','uncertain','failed') LIMIT 1",
      workbenchId,
    ));
  }

  private clearStaleStoppedPause(workbenchId: string): boolean {
    if (this.stopping.has(workbenchId)) return false;
    const state = this.queueState(workbenchId);
    if (!state.paused || state.pauseReason !== "stopped") return false;
    if (this.hasQueuedEntries(workbenchId)) return false;
    this.store.run("UPDATE cli_agent_queue_state SET paused=0,pause_reason=NULL,updated_at=? WHERE workbench_id=?", now(), workbenchId);
    return true;
  }

  private pause(workbenchId: string, reason: "stopped" | "uncertain" | "failed" | "device_offline" | "not_found") {
    const wb = this.rowOf(workbenchId);
    const key = !wb || wb.session_key === null ? "" : String(wb.session_key);
    this.store.run(
      `INSERT INTO cli_agent_queue_state(workbench_id,session_key,paused,pause_reason,next_seq,updated_at)
       VALUES(?,?,1,?,1,?)
       ON CONFLICT(workbench_id) DO UPDATE SET paused=1,pause_reason=excluded.pause_reason,updated_at=excluded.updated_at`,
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
      ...(row.status === "failed" && row.error_code === "read_only" && isAllowedReadOnlyHint(body.errorMessage) ? { errorMessage: body.errorMessage } : {}),
      status: String(row.status) as CliQueueStatus,
      version: Number(row.version),
      createdAt: Number(row.created_at),
      updatedAt: Number(row.updated_at),
    };
    if (row.revises_message_id !== null) view.revisesMessageId = String(row.revises_message_id);
    if (row.error_code !== null) view.errorCode = String(row.error_code) as CliErrorCode;
    if (view.command === "compact" && view.status === "failed" && !view.errorMessage) {
      if (view.errorCode === "read_only") view.errorMessage = "请检查终端和会话记录";
      if (view.errorCode === "busy") view.errorMessage = "请等待终端空闲";
      if (view.errorCode === "stopped" || view.errorCode === "not_in_terminal") view.errorMessage = "终端已变更，请检查会话";
    }
    return view;
  }

  private pushQueue(workbenchId: string) {
    const wb = this.rowOf(workbenchId);
    if (!wb || wb.session_key === null) return;
    this.hub.notifyQueue(this.queueForWorkbench(workbenchId));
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
    // the previous dispatch opened a turn nobody has ended yet: even an idle
    // session row in between does not release the next entry
    if (this.awaitingTurnEnd.has(workbenchId)) return;
    const head = this.headEntry(workbenchId);
    if (!head) return;
    const key = String(wb.session_key);
    const session = this.hub.session(key);
    if (!session) {
      this.pause(workbenchId, "not_found");
      this.pushQueue(workbenchId);
      return;
    }
    if (!session.online) {
      this.pause(workbenchId, "device_offline");
      this.pushQueue(workbenchId);
      return;
    }
    if (session.state === "stopped") {
      this.pause(workbenchId, "stopped");
      this.pushQueue(workbenchId);
      return;
    }
    if (session.state === "running" || session.state === "waiting" || this.hub.busy(key) || this.replacingTurn.has(key)) return;
    if (isCompact(head) && this.pendingRequests(key).length) return;
    const claimed = Number(this.store.run(
      "UPDATE cli_agent_outbox SET status='claimed',version=version+1,updated_at=? WHERE id=? AND status='pending'",
      now(), head.id,
    ).changes);
    if (!claimed) return;
    this.pushQueue(workbenchId);
    const outcome: DispatchOutcome = {};
    const before = this.hub.lastTurn(key);
    const failure = await this.dispatch(this.entryActor(head), key, session.deviceId, "send", String(head.id), outcome);
    if (!failure) {
      // A managed protocol response (ACP or background ZCode app-server) can finish before its send receipt.
      // Only an event for the turn this dispatch started can release the next message.
      // Internal `/model` and `/effort` switches never open an LLM turn.
      const hiddenCommand = isHiddenQueueCommand(this.entryText(head));
      const turn = isManagedProtocol(session) ? outcome.turn ?? null : null;
      const ended = this.hub.lastTurn(key);
      const alreadyEnded = turn !== null && ended !== before && ended?.turn === turn;
      if (!hiddenCommand && outcome.started && !alreadyEnded) this.awaitingTurnEnd.set(workbenchId, turn);
      else this.pump(workbenchId);
      this.pushQueue(workbenchId);
      return;
    }
    if (failure.code === "unknown") {
      this.store.run("UPDATE cli_agent_outbox SET status='uncertain',op_id=?,version=version+1,updated_at=? WHERE id=?", failure.opId, now(), head.id);
      this.pause(workbenchId, "uncertain");
    } else if (failure.code === "device_offline" || (failure.code === "busy" && !isCompact(head))) {
      // nothing left Core: the entry goes back to pending and waits
      this.store.run("UPDATE cli_agent_outbox SET status='pending',version=version+1,updated_at=? WHERE id=?", now(), head.id);
    } else {
      this.failEntry(workbenchId, String(head.id), failure);
    }
    this.pushQueue(workbenchId);
  }

  /** A turn ended on the device: the next queued message may go. */
  private onTurnEnd(event: CliTurnEvent) {
    const row = this.store.get("SELECT id FROM cli_agent_workbench WHERE session_key=? AND deleted_at IS NULL", event.key);
    if (!row) return;
    const id = String(row.id);
    const expected = this.awaitingTurnEnd.get(id);
    if (typeof expected === "number" && expected !== event.turn) return;
    this.awaitingTurnEnd.delete(id);
    const engine = this.hub.session(event.key)?.engine;
    if (event.reason === "error" && (engine === "agy" || engine === "zcode") && this.headEntry(id)) {
      this.pause(id, "failed");
      this.pushQueue(id);
      return;
    }
    this.pump(id);
  }

  /** A device came back: uncertain outcomes reconcile against the op rows the
   * device answered late, device_offline pauses retry. */
  private onDeviceOnline(deviceId: string) {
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
      this.pump(workbenchId);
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

  /** Clears a queue pause caused by a resolved team-mail entry when no uncertain/failed entries remain. */
  clearTeamPause(key: string, reason: "uncertain" | "failed"): boolean {
    const row = this.store.get("SELECT id FROM cli_agent_workbench WHERE session_key=? AND deleted_at IS NULL", key);
    if (!row) return false;
    const workbenchId = String(row.id);
    const state = this.queueState(workbenchId);
    if (!state.paused || state.pauseReason !== reason) return false;
    const blocking = Number(
      this.store.get("SELECT COUNT(*) n FROM cli_agent_outbox WHERE workbench_id=? AND status IN ('uncertain','failed')", workbenchId)?.n ?? 0,
    );
    if (blocking > 0) return false;
    this.store.run("UPDATE cli_agent_queue_state SET paused=0,pause_reason=NULL,updated_at=? WHERE workbench_id=?", now(), workbenchId);
    this.pushQueue(workbenchId);
    this.pump(workbenchId);
    return true;
  }

  private onOpSettled(event: CliOpSettledEvent) {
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
      const result = event?.ok && event.opId === row.op_id && event.op === "send" ? event.result as DispatchOutcome : undefined;
      const body = this.entryBody(row);
      const revision = body.regenerate === true;
      // A late rejection must not become an editable queue entry. After a restart
      // the success bit alone cannot tell whether a replacement was held.
      const settled = op.status === "succeeded" ? (isCompact(row) ? "confirmed" : "sent") : revision ? "withdrawn" : "failed";
      const acknowledged = this.receiptBody(body, result ?? (revision ? { delivery: "unconfirmed" } : {}));
      const updated = Number(this.store.run(
        "UPDATE cli_agent_outbox SET status=?,error_code=?,body=coalesce(?,body),version=version+1,updated_at=? WHERE id=? AND status='uncertain'",
        settled, op.status === "failed" ? op.error_code : null, op.status === "succeeded" ? acknowledged : null, now(), row.id,
      ).changes);
      if (updated) changed = true;
      if (settled === "failed") this.pause(workbenchId, "failed");
      // With no pending queue there is no Resume control. Do not leave a
      // resolved revision blocking the next turn indefinitely.
      else if (updated && (isCompact(row) || (revision && (settled === "withdrawn" || !this.headEntry(workbenchId))))) {
        this.clearResolvedPause(workbenchId);
      }
    }
    return changed;
  }

  /** Harnesses without turn events still end turns: their session row flips to
   * idle, which is a list delta. Also mirrors native archive state back into
   * existing workbench rows when the device supports `sessionManage`. */
  private onListDelta(delta: { upserts: { key: string; deviceId: string; state: string; archived?: boolean }[] }) {
    let workbenchChanged = false;
    for (const upsert of delta.upserts) {
      const row = this.store.get("SELECT id,archived FROM cli_agent_workbench WHERE session_key=? AND deleted_at IS NULL", upsert.key);
      if (row) {
        if (this.hub.hasFeature(upsert.deviceId, "sessionManage")) {
          const want = upsert.archived === true ? 1 : 0;
          if (Number(row.archived) !== want) {
            this.store.run("UPDATE cli_agent_workbench SET archived=?,version=version+1,updated_at=? WHERE id=? AND deleted_at IS NULL", want, now(), row.id);
            workbenchChanged = true;
          }
        }
        if (upsert.state === "idle") this.pump(String(row.id));
      }
    }
    if (workbenchChanged) this.pushWorkbench();
  }
}
