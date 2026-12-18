import { publicCliItem, publicModelFailure } from "../model-errors.ts";
import { ownerSocketLogin, refuseUpgrade, type OwnerSocketAccess } from "../owner-socket.ts";
import { createHash } from "node:crypto";
/* oxlint-disable unicorn/no-useless-spread -- the copies are deliberate: listeners and entries remove themselves while a loop runs over the collection */
// Browser WebSocket for Agent mode (`/api/cli-agents/stream`): the live session
// list, transcript items of the sessions a browser has open, and terminal bytes.
// A remote terminal is a remote shell, so this socket is owner-only, checks
// Host and Origin like the HTTP routes do, authenticates with the same session
// the page already has (the `nex` cookie) and re-checks it while it lives.
import { WebSocket, WebSocketServer, type RawData } from "ws";
import type { IncomingMessage } from "node:http";
import type { Duplex } from "node:stream";
import {
  WS_PING_MS,
  WS_PONG_TIMEOUT_MS,
  MAX_ITEMS_PER_MESSAGE,
  parseClientMessage,
  type CliErrorCode,
  type CliItem,
  type CliSessionKey,
  type ServerMessage,
} from "../../../shared/cli-agents.ts";
import { TERM_INPUT, decodeTermFrame } from "../../../shared/cli-agent-frames.ts";
import { CliOpError, errorCodeOf, type CliAgentHub, type StreamSink } from "./hub.ts";
import type { CliAttention } from "./attention.ts";

export type { StreamAuth } from "../owner-socket.ts";

export interface StreamOptions extends OwnerSocketAccess {
  pingMs?: number;
  pongTimeoutMs?: number;
  /** How often live sockets are re-authorized. */
  reauthMs?: number;
  /** Agent area phase 2 attention snapshots and change stream. */
  attention?: CliAttention;
}

const MAX_SOCKETS_PER_SESSION = 8;
const MAX_SUBSCRIPTIONS = 50;
/** One JSON message stays well under the 1 MiB that proxies and browsers handle comfortably. */
const MESSAGE_BYTES = 900_000;
const SOCKET_BUFFER_MAX = 16 * 1024 * 1024;

interface ResetBatch {
  items: CliItem[];
  more?: boolean;
  epoch?: number;
  view?: "conversation";
  removeIds?: string[];
}

interface Subscription {
  ready: boolean;
  syncV2: boolean;
  view?: "conversation";
  queue: ServerMessage[];
  resetBatch?: ResetBatch;
  off: () => void;
}

interface Connection {
  ws: WebSocket;
  sessionId: string;
  token: string;
  lastSeen: number;
  subscriptions: Map<string, Subscription>;
  offList: (() => void) | null;
  offSummary: (() => void) | null;
  offAttention: (() => void) | null;
  offRequests: (() => void) | null;
  offWorkbench: (() => void) | null;
  offTeam: (() => void) | null;
  offAccounts: (() => void) | null;
  offAuth: (() => void) | null;
  sink: StreamSink;
}

/** Cuts a list into groups whose JSON stays under `MESSAGE_BYTES`; one oversized element still forms its own group. */
function groups<T>(values: readonly T[], maxItems = Infinity): T[][] {
  const out: T[][] = [];
  let current: T[] = [], size = 0;
  for (const value of values) {
    const bytes = Buffer.byteLength(JSON.stringify(value)) + 1;
    if (current.length && (current.length >= maxItems || size + bytes > MESSAGE_BYTES)) { out.push(current); current = []; size = 0; }
    current.push(value);
    size += bytes;
  }
  if (current.length || !out.length) out.push(current);
  return out;
}

export class CliAgentStream {
  readonly wss = new WebSocketServer({ noServer: true, maxPayload: 1024 * 1024 });
  private readonly connections = new Set<Connection>();
  private readonly timer: NodeJS.Timeout;
  private readonly pongTimeoutMs: number;
  private readonly reauthMs: number;
  private lastReauth = Date.now();
  private reauthing = false;
  private closed = false;

  constructor(
    private readonly hub: CliAgentHub,
    private readonly options: StreamOptions,
  ) {
    const pingMs = options.pingMs ?? WS_PING_MS;
    this.pongTimeoutMs = options.pongTimeoutMs ?? WS_PONG_TIMEOUT_MS;
    this.reauthMs = options.reauthMs ?? 15_000;
    this.timer = setInterval(() => this.tick(), pingMs);
    this.timer.unref();
  }

  /** Number of live sockets, for tests and diagnostics. */
  get size() {
    return this.connections.size;
  }

  readonly handleUpgrade = (request: IncomingMessage, socket: Duplex, head: Buffer) => {
    socket.on("error", () => socket.destroy());
    void this.upgrade(request, socket, head).catch(() => refuseUpgrade(socket, 503));
  };

  private async upgrade(request: IncomingMessage, socket: Duplex, head: Buffer) {
    if (this.closed) return refuseUpgrade(socket, 403);
    const auth = await ownerSocketLogin(request, this.options);
    if (!auth.ok) return refuseUpgrade(socket, auth.status);
    const token = auth.token;
    let sameSession = 0;
    for (const connection of this.connections) if (connection.sessionId === auth.sessionId) sameSession++;
    if (sameSession >= MAX_SOCKETS_PER_SESSION) return refuseUpgrade(socket, 429);
    if (this.closed || socket.destroyed) return;
    this.wss.handleUpgrade(request, socket, head, (ws) => this.attach(ws, auth.sessionId, token));
  }

  private attach(ws: WebSocket, sessionId: string, token: string) {
    const connection: Connection = {
      ws, sessionId, token, lastSeen: Date.now(), subscriptions: new Map(),
      offList: null, offSummary: null, offAttention: null, offRequests: null, offWorkbench: null, offTeam: null, offAccounts: null, offAuth: null,
      sink: undefined as unknown as StreamSink,
    };
    connection.sink = this.sinkFor(connection);
    this.connections.add(connection);
    ws.on("error", () => ws.terminate());
    ws.on("pong", () => { connection.lastSeen = Date.now(); });
    ws.on("message", (raw, isBinary) => { connection.lastSeen = Date.now(); this.onMessage(connection, raw, isBinary); });
    ws.on("close", () => this.detach(connection));
  }

  private detach(connection: Connection) {
    if (!this.connections.delete(connection)) return;
    for (const subscription of connection.subscriptions.values()) subscription.off();
    connection.subscriptions.clear();
    connection.offList?.();
    connection.offSummary?.();
    connection.offAttention?.();
    connection.offRequests?.();
    connection.offWorkbench?.();
    connection.offTeam?.();
    connection.offAccounts?.();
    connection.offAuth?.();
    this.hub.closeSink(connection.sink);
  }

  private send(connection: Connection, message: ServerMessage) {
    const { ws } = connection;
    if (ws.readyState !== WebSocket.OPEN) return;
    if (ws.bufferedAmount > SOCKET_BUFFER_MAX) { ws.terminate(); return; }
    if (message.type === "items") {
      message = { ...message, items: message.items.map(publicCliItem) };
    } else if (message.type === "attention") {
      message = { ...message, sessions: message.sessions.map(row => row.error ? { ...row, error: publicModelFailure(row.error) } : row) };
    } else if (message.type === "error" && message.message) {
      message = { ...message, message: publicModelFailure(message.message) };
    }
    ws.send(JSON.stringify(message));
  }

  private sendError(connection: Connection, code: CliErrorCode, req?: string, message?: string) {
    this.send(connection, { type: "error", code, ...(req ? { req } : {}), ...(message ? { message } : {}) });
  }

  private sinkFor(connection: Connection): StreamSink {
    return {
      sessionId: connection.sessionId,
      opened: (req, sid, cols, rows, observe) => this.send(connection, { type: "term.opened", req, sid, cols, rows, observe }),
      size: (sid, cols, rows) => this.send(connection, { type: "term.size", sid, cols, rows }),
      closed: (sid, reason) => this.send(connection, { type: "term.closed", sid, reason }),
      error: (code, req, message) => this.sendError(connection, code, req, message),
      data: (frame, done) => {
        const { ws } = connection;
        if (ws.readyState !== WebSocket.OPEN) { done(); return; }
        ws.send(frame, { binary: true }, () => done());
      },
    };
  }

  private onMessage(connection: Connection, raw: RawData, isBinary: boolean) {
    if (!this.connections.has(connection) || connection.ws.readyState !== WebSocket.OPEN) return;
    if (isBinary) {
      const bytes = Array.isArray(raw) ? Buffer.concat(raw) : raw instanceof ArrayBuffer ? new Uint8Array(raw) : raw;
      const frame = decodeTermFrame(new Uint8Array(bytes));
      if (frame?.type === TERM_INPUT) this.hub.streamInput(connection.sink, frame.sid, frame.payload);
      return;
    }
    let parsed: unknown;
    try { parsed = JSON.parse(raw.toString()); } catch { parsed = null; }
    const message = parseClientMessage(parsed);
    if (!message) { this.sendError(connection, "invalid"); return; }
    switch (message.type) {
      case "ping": this.send(connection, { type: "pong" }); break;
      case "sub.list": this.subscribeList(connection); break;
      case "sub.session": void this.subscribeSession(connection, message.key, message.known, message.sync === 2, message.view); break;
      case "unsub.session": {
        connection.subscriptions.get(message.key)?.off();
        connection.subscriptions.delete(message.key);
        // the list subscription takes over this session's request updates
        if (connection.offRequests) this.send(connection, { type: "requests", key: message.key, requests: this.hub.requests(message.key) });
        break;
      }
      case "term.open": this.hub.openStream(connection.sink, message.key, message.req, message.cols, message.rows, message.observe); break;
      case "term.resize": this.hub.streamResize(connection.sink, message.sid, message.cols, message.rows); break;
      case "term.credit": this.hub.streamCredit(connection.sink, message.sid, message.bytes); break;
      case "term.close": this.hub.streamClose(connection.sink, message.sid); break;
    }
  }

  private subscribeList(connection: Connection) {
    connection.offList?.();
    connection.offSummary?.();
    connection.offAttention?.();
    connection.offRequests?.();
    connection.offWorkbench?.();
    connection.offTeam?.();
    connection.offAccounts?.();
    connection.offAuth?.();
    connection.offList = this.hub.onList((delta) => this.send(connection, { type: "list.delta", ...delta }));
    connection.offSummary = this.hub.onSummary((summary) => this.send(connection, { type: "summary", ...summary }));
    connection.offAttention = this.options.attention
      ? this.options.attention.onChange((snapshot) => this.send(connection, { type: "attention", ...snapshot }))
      : null;
    connection.offWorkbench = this.hub.onWorkbench((message) => this.send(connection, message));
    connection.offTeam = this.hub.onTeam((message) => this.send(connection, message));
    connection.offAccounts = this.hub.onAccounts((message) => this.send(connection, message));
    connection.offAuth = this.hub.onAuth((message) => this.send(connection, message));
    const { devices, sessions } = this.hub.list();
    const [first = [], ...rest] = groups(sessions);
    this.send(connection, { type: "list", devices, sessions: first, ...(rest.length ? { continues: true } : {}) });
    // Older clients still see ordinary upserts; newer ones swap in the complete list atomically.
    rest.forEach((upserts, index) => this.send(connection, {
      type: "list.delta", upserts, removes: [], ...(index < rest.length - 1 ? { continues: true } : {}),
    }));
    this.send(connection, { type: "summary", ...this.hub.summary() });
    if (this.options.attention) {
      this.send(connection, { type: "attention", ...this.options.attention.snapshot() });
    }
    if (this.hub.workbench?.list) {
      this.send(connection, { type: "workbench", sessions: this.hub.workbench.list() });
    }
    if (this.hub.teamSnapshot) {
      this.send(connection, { type: "cli.team", runs: this.hub.teamSnapshot() });
    }
    // Pending permission and question cards, one message per session that has any.
    connection.offRequests = this.hub.onRequests((message) => {
      if (message.type !== "requests" && message.type !== "request.resolved") return;
      // a session this socket has open already gets them from its own subscription
      if (connection.subscriptions.has(message.key)) return;
      this.send(connection, message);
    });
    for (const [key, requests] of this.hub.requestsByKey()) this.send(connection, { type: "requests", key, requests });
  }

  private sendItems(connection: Connection, key: string, items: CliItem[], more: boolean, epoch?: number, view?: "conversation", nextBefore?: string, removeIds?: string[]) {
    const itemParts = groups(items, MAX_ITEMS_PER_MESSAGE);
    const removeParts = removeIds?.length ? groups(removeIds, MAX_ITEMS_PER_MESSAGE) : [];
    const total = Math.max(itemParts.length, removeParts.length, 1);
    for (let index = 0; index < total; index += 1) {
      const first = index === 0;
      const last = index === total - 1;
      const part = itemParts[index] ?? [];
      const rem = removeParts[index];
      this.send(connection, {
        type: "items", key: key as CliSessionKey, items: part, ...(view ? { view } : {}),
        ...(epoch !== undefined ? { epoch } : {}),
        ...(rem?.length ? { removeIds: rem } : {}),
        ...(first ? { reset: true } : {}), ...(more ? { more: true } : {}),
        ...((first || last) && nextBefore ? { nextBefore } : {}),
        ...(!last ? { continues: true } : {}),
      });
    }
  }

  private forwardItems(connection: Connection, subscription: Subscription, key: string, message: ServerMessage) {
    if (message.type === "items" && !message.view && !subscription.syncV2 && message.removeIds?.length) {
      subscription.resetBatch = undefined;
      // Legacy client does not understand `removeIds`: send an authoritative reset page from Core's updated cache.
      const page = this.hub.cachedPage(key);
      const decorated = this.hub.workbench?.decorateInitialPage?.(key, { items: [...page.items], more: page.more });
      const items = decorated ? decorated.items : page.items;
      const more = decorated ? decorated.more : (page.more || this.hub.workbench?.hasOlderSegments?.(key) === true);
      const nextBefore = decorated?.nextBefore ?? this.hub.workbench?.initialNextBefore?.(key, { items: page.items, more: page.more });
      this.sendItems(connection, key, items, more, page.epoch, undefined, nextBefore);
      return;
    }
    if (message.type === "items" && message.reset) {
      subscription.resetBatch = undefined;
      if (message.continues) {
        subscription.resetBatch = {
          items: [...message.items],
          more: message.more,
          epoch: message.epoch,
          view: message.view,
          ...(message.removeIds?.length ? { removeIds: [...message.removeIds] } : {}),
        };
        return;
      }
      const decorated = this.hub.workbench?.decorateInitialPage?.(key, {
        items: [...message.items],
        more: message.more,
        view: message.view,
      });
      if (decorated) {
        this.sendItems(connection, key, decorated.items, decorated.more, message.epoch, message.view, decorated.nextBefore, message.removeIds);
        return;
      }
    } else if (message.type === "items" && subscription.resetBatch) {
      const batch = subscription.resetBatch;
      const nextItemsLen = batch.items.length + message.items.length;
      const nextRemLen = (batch.removeIds?.length ?? 0) + (message.removeIds?.length ?? 0);
      if (batch.epoch !== message.epoch || batch.view !== message.view || nextItemsLen > 10_000 || nextRemLen > 10_000) {
        // Mismatched epoch/view or oversized batch: discard incomplete buffer and resync from authoritative cache.
        subscription.resetBatch = undefined;
        if (!batch.view) {
          const page = this.hub.cachedPage(key);
          const decorated = this.hub.workbench?.decorateInitialPage?.(key, { items: [...page.items], more: page.more });
          const items = decorated ? decorated.items : page.items;
          const more = decorated ? decorated.more : (page.more || this.hub.workbench?.hasOlderSegments?.(key) === true);
          const nextBefore = decorated?.nextBefore ?? this.hub.workbench?.initialNextBefore?.(key, { items: page.items, more: page.more });
          this.sendItems(connection, key, items, more, page.epoch, undefined, nextBefore);
        } else if (connection.subscriptions.get(key) === subscription) {
          void this.subscribeSession(connection, key, undefined, subscription.syncV2, batch.view);
        }
        return;
      }
      batch.items.push(...message.items);
      if (message.removeIds?.length) {
        batch.removeIds = [...(batch.removeIds ?? []), ...message.removeIds];
      }
      if (message.continues) return;
      subscription.resetBatch = undefined;
      const decorated = this.hub.workbench?.decorateInitialPage?.(key, {
        items: batch.items,
        more: batch.more,
        view: batch.view,
      });
      const items = decorated ? decorated.items : batch.items;
      const more = decorated ? decorated.more : Boolean(batch.more);
      this.sendItems(connection, key, items, more, batch.epoch, batch.view, decorated?.nextBefore, batch.removeIds);
      return;
    }
    this.send(connection, message);
  }

  private async subscribeSession(connection: Connection, key: string, known?: string[], syncV2 = false, view?: "conversation") {
    connection.subscriptions.get(key)?.off();
    connection.subscriptions.delete(key);
    if (connection.subscriptions.size >= MAX_SUBSCRIPTIONS) { this.sendError(connection, "busy", undefined, key); return; }
    const subscription: Subscription = { ready: false, syncV2, view, queue: [], off: () => undefined };
    let guardSig: string | null = null;
    let guardEpoch: number | undefined;
    let guardMore = false;
    const isDuplicateReset = (message: ServerMessage): boolean => {
      if (!guardSig || message.type !== "items") return false;
      const sigToMatch = guardSig;
      guardSig = null;
      if (!message.reset || message.epoch !== guardEpoch || !!message.more !== guardMore || message.continues || message.removeIds?.length || message.items.length > 200) return false;
      const sig = message.items.map((item) => `${createHash("sha256").update(JSON.stringify(item)).digest("hex")}:${item.id}`).join("|");
      return sig === sigToMatch;
    };
    const sendPage = (page: { items: CliItem[]; epoch?: number; more?: boolean; view?: "conversation" | "detail" }) => {
      const pageView = page.view === "conversation" ? page.view : undefined;
      const decorated = this.hub.workbench?.decorateInitialPage?.(key, { items: [...page.items], more: page.more, view: pageView });
      const items = decorated ? decorated.items : page.items;
      const snapshot = items.length <= 200
        ? items.map(item => `${createHash("sha256").update(JSON.stringify(item)).digest("hex")}:${item.id}`)
        : null;
      guardSig = snapshot ? snapshot.join("|") : null;
      guardEpoch = page.epoch;
      const hasOlder = this.hub.workbench?.hasOlderSegments?.(key) === true;
      const nextBefore = decorated?.nextBefore ?? this.hub.workbench?.initialNextBefore?.(key, { items: page.items, more: page.more, view: pageView });
      const effectiveMore = decorated ? decorated.more : (!!page.more || hasOlder || Boolean(nextBefore));
      guardMore = effectiveMore;
      if (known && snapshot) {
        const have = new Set(known);
        const missing = items.filter((_, index) => !have.has(snapshot[index]));
        const frame: ServerMessage = {
          type: "items", key: key as CliSessionKey, items: missing, view: pageView,
          epoch: page.epoch, reset: true, more: effectiveMore, snapshot,
          ...(nextBefore ? { nextBefore } : {}),
        };
        if (snapshot.every(mark => mark.length <= 512) && Buffer.byteLength(JSON.stringify(frame)) <= MESSAGE_BYTES) {
          this.send(connection, frame);
          return;
        }
      }
      this.sendItems(connection, key, items, effectiveMore, page.epoch, pageView, nextBefore);
    };
    const ready = () => {
      subscription.ready = true;
      this.send(connection, { type: "requests", key: key as CliSessionKey, requests: this.hub.requests(key) });
      for (const message of subscription.queue.splice(0)) {
        if (!isDuplicateReset(message)) this.forwardItems(connection, subscription, key, message);
      }
    };
    try {
      const unsub = this.hub.subscribe(key, message => {
        if (subscription.ready) {
          if (!isDuplicateReset(message)) this.forwardItems(connection, subscription, key, message);
        } else if (message.type === "items" && message.view === "conversation" && message.reset) {
          // A watch snapshot is authoritative. Never hold a finished answer behind
          // a slower concurrent read, nor let that read replace it afterwards.
          if (message.continues || message.removeIds?.length) subscription.queue.push(message);
          else sendPage(message);
          ready();
        } else subscription.queue.push(message);
      }, subscription.view);
      subscription.off = () => {
        subscription.resetBatch = undefined;
        unsub();
      };
    } catch (error) { this.sendError(connection, errorCodeOf(error), undefined, key); return; }
    connection.subscriptions.set(key, subscription);
    if (subscription.ready) return;
    try {
      const page = await this.hub.items(connection.sessionId, key, undefined, { view: subscription.view });
      if (connection.subscriptions.get(key) !== subscription || subscription.ready) return;
      if (!subscription.queue.some(message => message.type === "items" && message.reset)) sendPage(page);
    } catch (error) {
      if (connection.subscriptions.get(key) !== subscription || subscription.ready) return;
      this.sendError(connection, error instanceof CliOpError ? error.code : "unknown", undefined, key);
    }
    ready();
  }

  private tick() {
    const at = Date.now();
    for (const connection of [...this.connections]) {
      if (at - connection.lastSeen > this.pongTimeoutMs) { connection.ws.terminate(); continue; }
      if (connection.ws.readyState === WebSocket.OPEN) connection.ws.ping();
    }
    if (at - this.lastReauth >= this.reauthMs && !this.reauthing && !this.closed) {
      this.lastReauth = at;
      this.reauthing = true;
      void this.reauthorize().finally(() => { this.reauthing = false; });
    }
  }

  /** A logout, revoke or lost upstream login ends the socket within one re-check even when no hook fired. */
  private async reauthorize() {
    for (const token of new Set([...this.connections].map((connection) => connection.token))) {
      if (this.closed) return;
      const auth = await this.options.authorize(token).catch(() => ({ ok: false, status: 503 } as const));
      if (auth.ok) continue;
      const temporary = auth.status === 503;
      for (const connection of [...this.connections]) if (connection.token === token) this.closeConnection(connection, temporary);
    }
  }

  /** Called when a login ends (logout, revoke, lost upstream session). */
  closeSession(sessionId: string, temporary = false) {
    for (const connection of [...this.connections]) if (connection.sessionId === sessionId) this.closeConnection(connection, temporary);
  }

  private closeConnection(connection: Connection, temporary: boolean) {
    connection.ws.close(temporary ? 1013 : 4401, temporary ? "try again later" : "session ended");
    this.detach(connection);
  }

  close() {
    this.closed = true;
    clearInterval(this.timer);
    for (const connection of [...this.connections]) { connection.ws.terminate(); this.detach(connection); }
    this.wss.close();
  }
}
