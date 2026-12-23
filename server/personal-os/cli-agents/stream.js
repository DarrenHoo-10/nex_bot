import { publicCliItem, publicModelFailure } from "../model-errors.ts";
import { ownerSocketLogin, refuseUpgrade } from "../owner-socket.ts";
import { createHash } from "node:crypto";
/* oxlint-disable unicorn/no-useless-spread -- the copies are deliberate: listeners and entries remove themselves while a loop runs over the collection */
// Browser WebSocket for Agent mode (`/api/cli-agents/stream`): the live session
// list, transcript items of the sessions a browser has open, and terminal bytes.
// A remote terminal is a remote shell, so this socket is owner-only, checks
// Host and Origin like the HTTP routes do, authenticates with the same session
// the page already has (the `nex` cookie) and re-checks it while it lives.
import { WebSocket, WebSocketServer } from "ws";
import { CLI_LIMITS, WS_PING_MS, WS_PONG_TIMEOUT_MS, MAX_ITEMS_PER_MESSAGE, parseClientMessage, } from "../../../shared/cli-agents.ts";
import { TERM_INPUT, decodeTermFrame } from "../../../shared/cli-agent-frames.ts";
import { CliOpError, errorCodeOf } from "./hub.ts";
const DEFAULT_LIST_BATCH_MS = 2000;
const MAX_SOCKETS_PER_SESSION = 8;
const MAX_SUBSCRIPTIONS = 50;
/** One JSON message stays well under the 1 MiB that proxies and browsers handle comfortably. */
const MESSAGE_BYTES = 900_000;
const SOCKET_BUFFER_MAX = 16 * 1024 * 1024;
function sessionFingerprint(view) {
    return {
        state: view.state,
        interactiveKey: JSON.stringify([
            view.waitingFor ?? "",
            view.online,
            view.title,
            view.archived === true,
            view.hidden,
            view.sortOrder ?? null,
            view.cwd,
            view.accountId ?? "",
            view.repoRoot ?? "",
            view.forkOf ?? "",
            view.sideOf ?? "",
            view.mobileNotify,
            view.liveIn ?? "",
            view.terminal ?? "",
            view.sendVia ?? "",
            view.writerUnknown === true,
            view.permissions ?? "",
            view.effort ?? "",
            view.commands ?? null,
        ]),
    };
}
function isUrgentSessionChange(prev, next, subscribed) {
    if (!prev)
        return true;
    if (prev.interactiveKey !== next.interactiveKey)
        return true;
    if (prev.state !== next.state) {
        if (prev.state === "waiting" || next.state === "waiting")
            return true;
        if (prev.state === "stopped" || next.state === "stopped")
            return true;
        if (subscribed)
            return true;
    }
    return false;
}
function attentionEntryFingerprint(entry) {
    return JSON.stringify([
        entry.phase,
        entry.counted,
        entry.since,
        entry.pendingResult === true,
        entry.mobilePendingResult === true,
        entry.error ?? "",
        entry.mobileTitle, entry.mobileSubtitle, entry.mobilePreview, entry.workerCards, entry.mobileTeam, entry.mobileSilent,
        entry.dispatch?.id ?? "",
    ]);
}
function teamWorkerFingerprint(worker) {
    return JSON.stringify([
        worker.id,
        worker.status,
        worker.sessionKey ?? "",
        worker.name,
        worker.role ?? "",
        worker.title,
        worker.permissions,
        worker.unused === true,
        worker.summary ?? "",
        worker.findingsCount ?? 0,
        worker.unreadCount ?? 0,
        worker.pendingRequest?.id ?? "",
        worker.pendingRequest?.kind ?? "",
    ]);
}
function teamRunBaseline(run) {
    const workerFps = new Map();
    const orderedWorkers = [];
    for (const worker of run.workers) {
        const fp = teamWorkerFingerprint(worker);
        workerFps.set(worker.id, fp);
        orderedWorkers.push(fp);
    }
    const runFp = JSON.stringify([
        run.status,
        run.limitHit ?? "",
        run.heldCount ?? 0,
        run.title,
        run.summary ?? "",
        orderedWorkers,
    ]);
    return { runFp, workerFps };
}
function isUrgentAttentionEntry(entry) {
    return entry.counted
        || entry.phase === "error"
        || entry.phase === "needs_you"
        || entry.phase === "decide"
        || entry.phase === "asked"
        || entry.phase === "done"
        || entry.pendingResult === true
        || entry.mobilePendingResult === true
        || Boolean(entry.error);
}
function isUrgentAttentionChange(batch, snapshot) {
    if (!batch.lastAttentionCounts)
        return true;
    if (snapshot.mobileCompletions?.length)
        return true;
    if (snapshot.needsYou !== batch.lastAttentionCounts.needsYou || snapshot.unread !== batch.lastAttentionCounts.unread) {
        return true;
    }
    const seen = new Set();
    for (const entry of snapshot.sessions) {
        seen.add(entry.key);
        const nextFp = attentionEntryFingerprint(entry);
        const nextUrgent = isUrgentAttentionEntry(entry);
        const nextDispatchId = entry.dispatch?.id ?? "";
        const prev = batch.knownAttention.get(entry.key);
        if ((prev?.dispatchId ?? "") !== nextDispatchId) {
            return true;
        }
        if (prev?.fp !== nextFp && (nextUrgent || prev?.urgent === true)) {
            return true;
        }
    }
    for (const [prevKey, prev] of batch.knownAttention) {
        if ((prev.urgent || prev.dispatchId !== "") && !seen.has(prevKey))
            return true;
    }
    return false;
}
function recordAttentionBaseline(batch, snapshot, json) {
    batch.knownAttention.clear();
    for (const entry of snapshot.sessions) {
        batch.knownAttention.set(entry.key, {
            urgent: isUrgentAttentionEntry(entry),
            fp: attentionEntryFingerprint(entry),
            dispatchId: entry.dispatch?.id ?? "",
        });
    }
    batch.lastAttentionCounts = { needsYou: snapshot.needsYou, unread: snapshot.unread };
    batch.lastSentAttentionJson = json;
}
function createListBatch(initialSessions, initialAttention, initialTeams) {
    const batch = {
        windowTimer: null,
        urgentScheduled: false,
        upserts: new Map(),
        removes: new Set(),
        summarySettingsChanged: false,
        urgentListKeys: new Set(),
        urgentListMeta: false,
        pendingMobileCompletions: new Map(),
        urgentAttention: false,
        attentionStale: false,
        attentionDroppedOnRemove: false,
        removedKeysSinceAttention: new Set(),
        teamById: new Map(),
        urgentTeamAll: false,
        urgentTeamIds: new Set(),
        knownSessions: new Map(),
        knownAttention: new Map(),
        lastAttentionCounts: null,
        lastSentAttentionJson: null,
        knownTeam: new Map(),
    };
    for (const view of initialSessions) {
        batch.knownSessions.set(view.key, sessionFingerprint(view));
    }
    if (initialAttention) {
        recordAttentionBaseline(batch, initialAttention, JSON.stringify(initialAttention));
    }
    if (initialTeams) {
        for (const run of initialTeams) {
            batch.knownTeam.set(run.id, teamRunBaseline(run));
        }
    }
    return batch;
}
const EMPTY_LIST_DELTA_BYTES = Buffer.byteLength('{"type":"list.delta","upserts":[],"removes":[]}', "utf8");
const SUMMARY_FIELD_BYTES = Buffer.byteLength(',"summarySettingsChanged":true', "utf8");
const DEVICES_PREFIX_BYTES = Buffer.byteLength(',"devices":', "utf8");
/** Packs incremental `list.delta` updates in O(N) into valid envelopes (<= MESSAGE_BYTES UTF-8 and <= CLI_LIMITS.listSessions per array),
 * never setting `continues: true` (reserved for initial chunked `list` snapshots) and never emitting empty no-op frames. */
export function packListDeltas(upserts, removes, devices, summarySettingsChanged) {
    const hasDevices = devices !== undefined;
    const hasSummary = summarySettingsChanged === true;
    if (!upserts.length && !removes.length && !hasDevices && !hasSummary)
        return [];
    const maxArray = CLI_LIMITS.listSessions;
    const upsertSizes = upserts.map((view) => Buffer.byteLength(JSON.stringify(view), "utf8"));
    const removeSizes = removes.map((key) => Buffer.byteLength(JSON.stringify(key), "utf8"));
    const devicesBytes = hasDevices ? DEVICES_PREFIX_BYTES + Buffer.byteLength(JSON.stringify(devices), "utf8") : 0;
    const summaryBytes = hasSummary ? SUMMARY_FIELD_BYTES : 0;
    if (upserts.length <= maxArray && removes.length <= maxArray) {
        let totalBytes = EMPTY_LIST_DELTA_BYTES + devicesBytes + summaryBytes;
        for (let i = 0; i < upsertSizes.length; i++)
            totalBytes += upsertSizes[i] + (i > 0 ? 1 : 0);
        for (let i = 0; i < removeSizes.length; i++)
            totalBytes += removeSizes[i] + (i > 0 ? 1 : 0);
        if (totalBytes <= MESSAGE_BYTES) {
            return [{
                    type: "list.delta",
                    upserts: [...upserts],
                    removes: [...removes],
                    ...(hasDevices ? { devices: [...devices] } : {}),
                    ...(hasSummary ? { summarySettingsChanged: true } : {}),
                }];
        }
    }
    const frames = [];
    if (upserts.length) {
        let current = [];
        let currentBytes = EMPTY_LIST_DELTA_BYTES;
        for (let i = 0; i < upserts.length; i++) {
            const view = upserts[i];
            const itemBytes = upsertSizes[i];
            const addBytes = itemBytes + (current.length > 0 ? 1 : 0);
            if (current.length && (current.length >= maxArray || currentBytes + addBytes > MESSAGE_BYTES)) {
                frames.push({ frame: { type: "list.delta", upserts: current, removes: [] }, bytes: currentBytes });
                current = [view];
                currentBytes = EMPTY_LIST_DELTA_BYTES + itemBytes;
            }
            else {
                current.push(view);
                currentBytes += addBytes;
            }
        }
        if (current.length) {
            frames.push({ frame: { type: "list.delta", upserts: current, removes: [] }, bytes: currentBytes });
        }
    }
    if (removes.length) {
        for (let i = 0; i < removes.length; i++) {
            const key = removes[i];
            const keyBytes = removeSizes[i];
            const last = frames.at(-1);
            if (last && last.frame.removes.length < maxArray) {
                const addBytes = keyBytes + (last.frame.removes.length > 0 ? 1 : 0);
                if (last.bytes + addBytes <= MESSAGE_BYTES) {
                    last.frame.removes.push(key);
                    last.bytes += addBytes;
                    continue;
                }
            }
            frames.push({
                frame: { type: "list.delta", upserts: [], removes: [key] },
                bytes: EMPTY_LIST_DELTA_BYTES + keyBytes,
            });
        }
    }
    if (hasDevices) {
        const devCopy = [...devices];
        const last = frames.at(-1);
        if (last && last.frame.devices === undefined && last.bytes + devicesBytes <= MESSAGE_BYTES) {
            last.frame.devices = devCopy;
            last.bytes += devicesBytes;
        }
        else {
            frames.push({
                frame: { type: "list.delta", upserts: [], removes: [], devices: devCopy },
                bytes: EMPTY_LIST_DELTA_BYTES + devicesBytes,
            });
        }
    }
    if (hasSummary) {
        const last = frames.at(-1);
        if (last && !last.frame.summarySettingsChanged && last.bytes + summaryBytes <= MESSAGE_BYTES) {
            last.frame.summarySettingsChanged = true;
            last.bytes += summaryBytes;
        }
        else {
            frames.push({
                frame: { type: "list.delta", upserts: [], removes: [], summarySettingsChanged: true },
                bytes: EMPTY_LIST_DELTA_BYTES + summaryBytes,
            });
        }
    }
    return frames.map((entry) => entry.frame);
}
/** Cuts a list into groups whose JSON stays under `MESSAGE_BYTES`; one oversized element still forms its own group. */
function groups(values, maxItems = Infinity) {
    const out = [];
    let current = [], size = 0;
    for (const value of values) {
        const bytes = Buffer.byteLength(JSON.stringify(value)) + 1;
        if (current.length && (current.length >= maxItems || size + bytes > MESSAGE_BYTES)) {
            out.push(current);
            current = [];
            size = 0;
        }
        current.push(value);
        size += bytes;
    }
    if (current.length || !out.length)
        out.push(current);
    return out;
}
export class CliAgentStream {
    hub;
    options;
    wss = new WebSocketServer({ noServer: true, maxPayload: 1024 * 1024 });
    connections = new Set();
    timer;
    pongTimeoutMs;
    reauthMs;
    listBatchMs;
    lastReauth = Date.now();
    reauthing = false;
    closed = false;
    constructor(hub, options) {
        this.hub = hub;
        this.options = options;
        const pingMs = options.pingMs ?? WS_PING_MS;
        this.pongTimeoutMs = options.pongTimeoutMs ?? WS_PONG_TIMEOUT_MS;
        this.reauthMs = options.reauthMs ?? 15_000;
        this.listBatchMs = options.listBatchMs ?? DEFAULT_LIST_BATCH_MS;
        this.timer = setInterval(() => this.tick(), pingMs);
        this.timer.unref();
    }
    /** Number of live sockets, for tests and diagnostics. */
    get size() {
        return this.connections.size;
    }
    handleUpgrade = (request, socket, head) => {
        socket.on("error", () => socket.destroy());
        void this.upgrade(request, socket, head).catch(() => refuseUpgrade(socket, 503));
    };
    async upgrade(request, socket, head) {
        if (this.closed)
            return refuseUpgrade(socket, 403);
        const auth = await ownerSocketLogin(request, this.options);
        if (!auth.ok)
            return refuseUpgrade(socket, auth.status);
        const token = auth.token;
        let sameSession = 0;
        for (const connection of this.connections)
            if (connection.sessionId === auth.sessionId)
                sameSession++;
        if (sameSession >= MAX_SOCKETS_PER_SESSION)
            return refuseUpgrade(socket, 429);
        if (this.closed || socket.destroyed)
            return;
        this.wss.handleUpgrade(request, socket, head, (ws) => this.attach(ws, auth.sessionId, token));
    }
    attach(ws, sessionId, token) {
        const connection = {
            ws, sessionId, token, lastSeen: Date.now(), subscriptions: new Map(),
            offList: null, offSummary: null, offAttention: null, offRequests: null, offWorkbench: null, offTeam: null, offAccounts: null, offAuth: null,
            listBatch: null,
            sink: undefined,
        };
        connection.sink = this.sinkFor(connection);
        this.connections.add(connection);
        ws.on("error", () => ws.terminate());
        ws.on("pong", () => { connection.lastSeen = Date.now(); });
        ws.on("message", (raw, isBinary) => { connection.lastSeen = Date.now(); this.onMessage(connection, raw, isBinary); });
        ws.on("close", () => this.detach(connection));
    }
    detach(connection) {
        if (!this.connections.delete(connection))
            return;
        this.clearListBatch(connection);
        for (const subscription of connection.subscriptions.values())
            subscription.off();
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
    send(connection, message) {
        const { ws } = connection;
        if (ws.readyState !== WebSocket.OPEN)
            return;
        if (ws.bufferedAmount > SOCKET_BUFFER_MAX) {
            ws.terminate();
            return;
        }
        if (message.type === "items") {
            message = { ...message, items: message.items.map(publicCliItem) };
        }
        else if (message.type === "attention") {
            message = {
                ...message,
                sessions: message.sessions.map(row => row.error ? { ...row, error: publicModelFailure(row.error) } : row),
                ...(message.mobileCompletions ? {
                    mobileCompletions: message.mobileCompletions.map(row => row.error ? { ...row, error: publicModelFailure(row.error) } : row),
                } : {}),
            };
        }
        else if (message.type === "error" && message.message) {
            message = { ...message, message: publicModelFailure(message.message) };
        }
        ws.send(JSON.stringify(message));
    }
    sendError(connection, code, req, message) {
        this.send(connection, { type: "error", code, ...(req ? { req } : {}), ...(message ? { message } : {}) });
    }
    sinkFor(connection) {
        return {
            sessionId: connection.sessionId,
            opened: (req, sid, cols, rows, observe) => this.send(connection, { type: "term.opened", req, sid, cols, rows, observe }),
            size: (sid, cols, rows) => this.send(connection, { type: "term.size", sid, cols, rows }),
            closed: (sid, reason) => this.send(connection, { type: "term.closed", sid, reason }),
            error: (code, req, message) => this.sendError(connection, code, req, message),
            data: (frame, done) => {
                const { ws } = connection;
                if (ws.readyState !== WebSocket.OPEN) {
                    done();
                    return;
                }
                ws.send(frame, { binary: true }, () => done());
            },
        };
    }
    onMessage(connection, raw, isBinary) {
        if (!this.connections.has(connection) || connection.ws.readyState !== WebSocket.OPEN)
            return;
        if (isBinary) {
            const bytes = Array.isArray(raw) ? Buffer.concat(raw) : raw instanceof ArrayBuffer ? new Uint8Array(raw) : raw;
            const frame = decodeTermFrame(new Uint8Array(bytes));
            if (frame?.type === TERM_INPUT)
                this.hub.streamInput(connection.sink, frame.sid, frame.payload);
            return;
        }
        let parsed;
        try {
            parsed = JSON.parse(raw.toString());
        }
        catch {
            parsed = null;
        }
        const message = parseClientMessage(parsed);
        if (!message) {
            this.sendError(connection, "invalid");
            return;
        }
        switch (message.type) {
            case "ping":
                this.send(connection, { type: "pong" });
                break;
            case "sub.list":
                this.subscribeList(connection);
                break;
            case "sub.session":
                void this.subscribeSession(connection, message.key, message.known, message.sync === 2, message.view);
                break;
            case "unsub.session": {
                connection.subscriptions.get(message.key)?.off();
                connection.subscriptions.delete(message.key);
                // the list subscription takes over this session's request updates
                if (connection.offRequests)
                    this.send(connection, { type: "requests", key: message.key, requests: this.hub.requests(message.key) });
                break;
            }
            case "term.open":
                this.hub.openStream(connection.sink, message.key, message.req, message.cols, message.rows, message.observe);
                break;
            case "term.resize":
                this.hub.streamResize(connection.sink, message.sid, message.cols, message.rows);
                break;
            case "term.credit":
                this.hub.streamCredit(connection.sink, message.sid, message.bytes);
                break;
            case "term.close":
                this.hub.streamClose(connection.sink, message.sid);
                break;
        }
    }
    clearListBatch(connection) {
        const batch = connection.listBatch;
        if (!batch)
            return;
        if (batch.windowTimer !== null) {
            clearTimeout(batch.windowTimer);
            batch.windowTimer = null;
        }
        batch.urgentScheduled = false;
        connection.listBatch = null;
    }
    hasPendingBatchData(batch) {
        return batch.upserts.size > 0
            || batch.removes.size > 0
            || batch.devices !== undefined
            || batch.summarySettingsChanged
            || batch.attention !== undefined
            || batch.pendingMobileCompletions.size > 0
            || batch.attentionStale
            || batch.teamRuns !== undefined
            || batch.teamById.size > 0;
    }
    ensureWindowTimer(connection, batch) {
        if (this.listBatchMs <= 0 || batch.windowTimer !== null)
            return;
        batch.windowTimer = setTimeout(() => {
            batch.windowTimer = null;
            this.drainListBatch(connection, batch, true);
        }, this.listBatchMs);
        batch.windowTimer.unref?.();
    }
    scheduleUrgentDrain(connection, batch) {
        if (batch.urgentScheduled)
            return;
        batch.urgentScheduled = true;
        queueMicrotask(() => {
            if (!this.connections.has(connection) || connection.listBatch !== batch)
                return;
            this.drainListBatch(connection, batch, false);
        });
    }
    enqueueListDelta(connection, delta) {
        if (this.listBatchMs <= 0) {
            for (const frame of packListDeltas(delta.upserts, delta.removes, delta.devices, delta.summarySettingsChanged)) {
                this.send(connection, frame);
            }
            return;
        }
        const batch = connection.listBatch;
        if (!batch)
            return;
        let urgent = false;
        if (delta.removes.length) {
            for (const key of delta.removes) {
                batch.upserts.delete(key);
                batch.urgentListKeys.delete(key);
                batch.removes.add(key);
                batch.removedKeysSinceAttention.add(key);
                batch.pendingMobileCompletions.delete(key);
            }
            batch.urgentListMeta = true;
            if (batch.attention !== undefined) {
                batch.attention = undefined;
                batch.attentionDroppedOnRemove = true;
            }
            batch.attentionStale = true;
            urgent = true;
        }
        for (const view of delta.upserts) {
            batch.removes.delete(view.key);
            batch.removedKeysSinceAttention.delete(view.key);
            batch.upserts.set(view.key, view);
            const nextFp = sessionFingerprint(view);
            if (isUrgentSessionChange(batch.knownSessions.get(view.key), nextFp, connection.subscriptions.has(view.key))) {
                batch.urgentListKeys.add(view.key);
                urgent = true;
            }
        }
        if (delta.devices !== undefined) {
            batch.devices = delta.devices;
            batch.urgentListMeta = true;
            urgent = true;
        }
        if (delta.summarySettingsChanged) {
            batch.summarySettingsChanged = true;
            batch.urgentListMeta = true;
            urgent = true;
        }
        if (urgent)
            this.scheduleUrgentDrain(connection, batch);
        if (this.hasPendingBatchData(batch))
            this.ensureWindowTimer(connection, batch);
    }
    enqueueAttention(connection, snapshot) {
        if (this.listBatchMs <= 0) {
            this.send(connection, { type: "attention", ...snapshot });
            return;
        }
        const batch = connection.listBatch;
        if (!batch)
            return;
        if (snapshot.mobileCompletions?.length) {
            for (const entry of snapshot.mobileCompletions) {
                batch.pendingMobileCompletions.set(entry.key, entry);
            }
        }
        batch.attention = snapshot;
        batch.attentionStale = false;
        if (batch.pendingMobileCompletions.size > 0 || isUrgentAttentionChange(batch, snapshot)) {
            batch.urgentAttention = true;
            this.scheduleUrgentDrain(connection, batch);
        }
        else {
            this.ensureWindowTimer(connection, batch);
        }
    }
    enqueueTeam(connection, message) {
        if (message.type !== "cli.team" || this.listBatchMs <= 0) {
            this.send(connection, message);
            return;
        }
        const batch = connection.listBatch;
        if (!batch)
            return;
        if ("runs" in message && message.runs) {
            batch.teamRuns = [...message.runs];
            batch.teamById.clear();
            batch.urgentTeamAll = true;
            this.scheduleUrgentDrain(connection, batch);
            return;
        }
        if ("run" in message && message.run) {
            const run = message.run;
            if (batch.teamRuns) {
                const idx = batch.teamRuns.findIndex((entry) => entry.id === run.id);
                batch.teamRuns = idx >= 0
                    ? batch.teamRuns.map((entry, index) => (index === idx ? run : entry))
                    : [...batch.teamRuns, run];
            }
            else {
                batch.teamById.set(run.id, run);
            }
            if (batch.knownTeam.get(run.id)?.runFp !== teamRunBaseline(run).runFp) {
                batch.urgentTeamIds.add(run.id);
                this.scheduleUrgentDrain(connection, batch);
            }
            else {
                this.ensureWindowTimer(connection, batch);
            }
        }
    }
    drainListBatch(connection, batch, fullWindow) {
        if (!this.connections.has(connection) || connection.listBatch !== batch || connection.ws.readyState !== WebSocket.OPEN) {
            return;
        }
        if (!fullWindow) {
            batch.urgentScheduled = false;
        }
        // Step 1: Extract and emit `list.delta` first within this drain.
        const upsertsToSend = [];
        let removesToSend = [];
        let devicesToSend;
        let summarySettingsChangedToSend = false;
        if (fullWindow) {
            for (const view of batch.upserts.values())
                upsertsToSend.push(view);
            batch.upserts.clear();
            batch.urgentListKeys.clear();
            removesToSend = [...batch.removes];
            batch.removes.clear();
            devicesToSend = batch.devices;
            batch.devices = undefined;
            summarySettingsChangedToSend = batch.summarySettingsChanged;
            batch.summarySettingsChanged = false;
            batch.urgentListMeta = false;
        }
        else {
            const keysToPull = new Set(batch.urgentListKeys);
            batch.urgentListKeys.clear();
            // Pull only the lead and workers whose interactive fingerprint actually changed in urgent team runs,
            // leaving unchanged siblings (e.g. stats-only ticks) inside the 2s window.
            if (batch.urgentTeamIds.size) {
                for (const runId of batch.urgentTeamIds) {
                    const run = batch.teamById.get(runId) ?? batch.teamRuns?.find((entry) => entry.id === runId);
                    if (!run)
                        continue;
                    if (batch.upserts.has(run.leadKey))
                        keysToPull.add(run.leadKey);
                    const prevWorkers = batch.knownTeam.get(run.id)?.workerFps;
                    for (const worker of run.workers) {
                        if (!worker.sessionKey || !batch.upserts.has(worker.sessionKey))
                            continue;
                        if (!prevWorkers || prevWorkers.get(worker.id) !== teamWorkerFingerprint(worker)) {
                            keysToPull.add(worker.sessionKey);
                        }
                    }
                }
            }
            for (const key of keysToPull) {
                const view = batch.upserts.get(key);
                if (view) {
                    batch.upserts.delete(key);
                    upsertsToSend.push(view);
                }
            }
            if (batch.urgentListMeta) {
                removesToSend = [...batch.removes];
                batch.removes.clear();
                devicesToSend = batch.devices;
                batch.devices = undefined;
                summarySettingsChangedToSend = batch.summarySettingsChanged;
                batch.summarySettingsChanged = false;
                batch.urgentListMeta = false;
            }
        }
        for (const frame of packListDeltas(upsertsToSend, removesToSend, devicesToSend, summarySettingsChangedToSend)) {
            this.send(connection, frame);
        }
        for (const key of removesToSend)
            batch.knownSessions.delete(key);
        for (const view of upsertsToSend)
            batch.knownSessions.set(view.key, sessionFingerprint(view));
        // Step 2: Emit `attention` after `list.delta`, refreshing fresh snapshot if removals invalidated cached attention.
        if (removesToSend.length > 0 || (fullWindow && batch.attentionStale)) {
            let touchedKnown = false;
            for (const key of removesToSend) {
                if (batch.knownAttention.has(key)) {
                    touchedKnown = true;
                    break;
                }
            }
            if (!touchedKnown) {
                for (const key of batch.removedKeysSinceAttention) {
                    if (batch.knownAttention.has(key)) {
                        touchedKnown = true;
                        break;
                    }
                }
            }
            const droppedPending = batch.attentionDroppedOnRemove;
            batch.attentionStale = false;
            batch.attentionDroppedOnRemove = false;
            batch.removedKeysSinceAttention.clear();
            if ((touchedKnown || droppedPending || batch.pendingMobileCompletions.size > 0) && this.options.attention) {
                batch.attention = undefined;
                batch.urgentAttention = false;
                const freshBase = this.options.attention.snapshot();
                const mergedMobile = new Map(batch.pendingMobileCompletions);
                batch.pendingMobileCompletions.clear();
                for (const entry of freshBase.mobileCompletions ?? [])
                    mergedMobile.set(entry.key, entry);
                for (const key of removesToSend)
                    mergedMobile.delete(key);
                const fresh = mergedMobile.size > 0
                    ? { ...freshBase, mobileCompletions: [...mergedMobile.values()].sort((a, b) => a.rank - b.rank || b.since - a.since || a.key.localeCompare(b.key)) }
                    : freshBase;
                const freshJson = JSON.stringify(fresh);
                if (freshJson !== batch.lastSentAttentionJson) {
                    this.send(connection, { type: "attention", ...fresh });
                    recordAttentionBaseline(batch, fresh, freshJson);
                }
            }
        }
        else if ((batch.attention || batch.pendingMobileCompletions.size > 0) && (fullWindow || batch.urgentAttention)) {
            const snapBase = batch.attention ?? this.options.attention?.snapshot();
            batch.attention = undefined;
            batch.urgentAttention = false;
            batch.attentionStale = false;
            if (snapBase) {
                const mergedMobile = new Map(batch.pendingMobileCompletions);
                batch.pendingMobileCompletions.clear();
                for (const entry of snapBase.mobileCompletions ?? [])
                    mergedMobile.set(entry.key, entry);
                const snap = mergedMobile.size > 0
                    ? { ...snapBase, mobileCompletions: [...mergedMobile.values()].sort((a, b) => a.rank - b.rank || b.since - a.since || a.key.localeCompare(b.key)) }
                    : snapBase;
                const snapJson = JSON.stringify(snap);
                if (snapJson !== batch.lastSentAttentionJson) {
                    this.send(connection, { type: "attention", ...snap });
                    recordAttentionBaseline(batch, snap, snapJson);
                }
            }
            else {
                batch.pendingMobileCompletions.clear();
            }
        }
        // Step 3: Emit `cli.team` last within this drain.
        if (batch.teamRuns && (fullWindow || batch.urgentTeamAll)) {
            const runs = batch.teamRuns;
            batch.teamRuns = undefined;
            batch.urgentTeamAll = false;
            batch.urgentTeamIds.clear();
            batch.teamById.clear();
            this.send(connection, { type: "cli.team", runs });
            batch.knownTeam.clear();
            for (const run of runs)
                batch.knownTeam.set(run.id, teamRunBaseline(run));
        }
        else {
            const ids = fullWindow ? [...batch.teamById.keys()] : [...batch.urgentTeamIds];
            batch.urgentTeamIds.clear();
            for (const id of ids) {
                const run = batch.teamById.get(id);
                if (!run)
                    continue;
                batch.teamById.delete(id);
                this.send(connection, { type: "cli.team", run });
                batch.knownTeam.set(run.id, teamRunBaseline(run));
            }
        }
        // Step 4: Clean up or re-arm window timer for any remaining non-urgent buffered entries.
        if (!this.hasPendingBatchData(batch)) {
            if (batch.windowTimer !== null) {
                clearTimeout(batch.windowTimer);
                batch.windowTimer = null;
            }
        }
        else if (batch.windowTimer === null) {
            this.ensureWindowTimer(connection, batch);
        }
    }
    /** Flushes any buffered list/team state for `key` immediately when a client opens that session mid-window. */
    flushKeyOnSubscribe(connection, key) {
        const batch = connection.listBatch;
        if (!batch || connection.ws.readyState !== WebSocket.OPEN)
            return;
        const view = batch.upserts.get(key);
        if (view) {
            batch.upserts.delete(key);
            batch.urgentListKeys.delete(key);
            for (const frame of packListDeltas([view], []))
                this.send(connection, frame);
            batch.knownSessions.set(view.key, sessionFingerprint(view));
        }
        const matchingRuns = [];
        for (const [id, run] of batch.teamById) {
            if (run.leadKey === key || run.workers.some((worker) => worker.sessionKey === key)) {
                matchingRuns.push(run);
                batch.teamById.delete(id);
                batch.urgentTeamIds.delete(id);
            }
        }
        for (const run of matchingRuns) {
            this.send(connection, { type: "cli.team", run });
            batch.knownTeam.set(run.id, teamRunBaseline(run));
        }
        if (!this.hasPendingBatchData(batch) && batch.windowTimer !== null) {
            clearTimeout(batch.windowTimer);
            batch.windowTimer = null;
        }
    }
    subscribeList(connection) {
        connection.offList?.();
        connection.offSummary?.();
        connection.offAttention?.();
        connection.offRequests?.();
        connection.offWorkbench?.();
        connection.offTeam?.();
        connection.offAccounts?.();
        connection.offAuth?.();
        this.clearListBatch(connection);
        const { devices, sessions } = this.hub.list();
        const [first = [], ...rest] = groups(sessions);
        this.send(connection, { type: "list", devices, sessions: first, ...(rest.length ? { continues: true } : {}) });
        // Older clients still see ordinary upserts; newer ones swap in the complete list atomically.
        rest.forEach((upserts, index) => this.send(connection, {
            type: "list.delta", upserts, removes: [], ...(index < rest.length - 1 ? { continues: true } : {}),
        }));
        this.send(connection, { type: "summary", ...this.hub.summary() });
        const initialAttention = this.options.attention ? this.options.attention.snapshot() : null;
        if (initialAttention) {
            this.send(connection, { type: "attention", ...initialAttention });
        }
        if (this.hub.workbench?.list) {
            this.send(connection, { type: "workbench", sessions: this.hub.workbench.list() });
        }
        const initialTeams = this.hub.teamSnapshot ? this.hub.teamSnapshot() : null;
        if (initialTeams) {
            this.send(connection, { type: "cli.team", runs: initialTeams });
        }
        // Pending permission and question cards, one message per session that has any.
        for (const [key, requests] of this.hub.requestsByKey())
            this.send(connection, { type: "requests", key, requests });
        connection.listBatch = this.listBatchMs > 0 ? createListBatch(sessions, initialAttention, initialTeams) : null;
        connection.offList = this.hub.onList((delta) => this.enqueueListDelta(connection, delta));
        connection.offSummary = this.hub.onSummary((summary) => this.send(connection, { type: "summary", ...summary }));
        connection.offAttention = this.options.attention
            ? this.options.attention.onChange((snapshot) => this.enqueueAttention(connection, snapshot))
            : null;
        connection.offWorkbench = this.hub.onWorkbench((message) => this.send(connection, message));
        connection.offTeam = this.hub.onTeam((message) => this.enqueueTeam(connection, message));
        connection.offAccounts = this.hub.onAccounts((message) => this.send(connection, message));
        connection.offAuth = this.hub.onAuth((message) => this.send(connection, message));
        connection.offRequests = this.hub.onRequests((message) => {
            if (message.type !== "requests" && message.type !== "request.resolved")
                return;
            // a session this socket has open already gets them from its own subscription
            if (connection.subscriptions.has(message.key))
                return;
            this.send(connection, message);
        });
    }
    sendItems(connection, key, items, more, epoch, view, nextBefore, removeIds) {
        const itemParts = groups(items, MAX_ITEMS_PER_MESSAGE);
        const removeParts = removeIds?.length ? groups(removeIds, MAX_ITEMS_PER_MESSAGE) : [];
        const total = Math.max(itemParts.length, removeParts.length, 1);
        for (let index = 0; index < total; index += 1) {
            const first = index === 0;
            const last = index === total - 1;
            const part = itemParts[index] ?? [];
            const rem = removeParts[index];
            this.send(connection, {
                type: "items", key: key, items: part, ...(view ? { view } : {}),
                ...(epoch !== undefined ? { epoch } : {}),
                ...(rem?.length ? { removeIds: rem } : {}),
                ...(first ? { reset: true } : {}), ...(more ? { more: true } : {}),
                ...((first || last) && nextBefore ? { nextBefore } : {}),
                ...(!last ? { continues: true } : {}),
            });
        }
    }
    forwardItems(connection, subscription, key, message) {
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
        }
        else if (message.type === "items" && subscription.resetBatch) {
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
                }
                else if (connection.subscriptions.get(key) === subscription) {
                    void this.subscribeSession(connection, key, undefined, subscription.syncV2, batch.view);
                }
                return;
            }
            batch.items.push(...message.items);
            if (message.removeIds?.length) {
                batch.removeIds = [...(batch.removeIds ?? []), ...message.removeIds];
            }
            if (message.continues)
                return;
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
    async subscribeSession(connection, key, known, syncV2 = false, view) {
        this.flushKeyOnSubscribe(connection, key);
        connection.subscriptions.get(key)?.off();
        connection.subscriptions.delete(key);
        if (connection.subscriptions.size >= MAX_SUBSCRIPTIONS) {
            this.sendError(connection, "busy", undefined, key);
            return;
        }
        const subscription = { ready: false, syncV2, view, queue: [], off: () => undefined };
        let guardSig = null;
        let guardEpoch;
        let guardMore = false;
        const isDuplicateReset = (message) => {
            if (!guardSig || message.type !== "items")
                return false;
            const sigToMatch = guardSig;
            guardSig = null;
            if (!message.reset || message.epoch !== guardEpoch || !!message.more !== guardMore || message.continues || message.removeIds?.length || message.items.length > 200)
                return false;
            const sig = message.items.map((item) => `${createHash("sha256").update(JSON.stringify(item)).digest("hex")}:${item.id}`).join("|");
            return sig === sigToMatch;
        };
        const sendPage = (page) => {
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
                const frame = {
                    type: "items", key: key, items: missing, view: pageView,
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
            this.send(connection, { type: "requests", key: key, requests: this.hub.requests(key) });
            for (const message of subscription.queue.splice(0)) {
                if (!isDuplicateReset(message))
                    this.forwardItems(connection, subscription, key, message);
            }
        };
        try {
            const unsub = this.hub.subscribe(key, message => {
                if (subscription.ready) {
                    if (!isDuplicateReset(message))
                        this.forwardItems(connection, subscription, key, message);
                }
                else if (message.type === "items" && message.view === "conversation" && message.reset) {
                    // A watch snapshot is authoritative. Never hold a finished answer behind
                    // a slower concurrent read, nor let that read replace it afterwards.
                    if (message.continues || message.removeIds?.length)
                        subscription.queue.push(message);
                    else
                        sendPage(message);
                    ready();
                }
                else
                    subscription.queue.push(message);
            }, subscription.view);
            subscription.off = () => {
                subscription.resetBatch = undefined;
                unsub();
            };
        }
        catch (error) {
            this.sendError(connection, errorCodeOf(error), undefined, key);
            return;
        }
        connection.subscriptions.set(key, subscription);
        if (subscription.ready)
            return;
        try {
            const page = await this.hub.items(connection.sessionId, key, undefined, { view: subscription.view });
            if (connection.subscriptions.get(key) !== subscription || subscription.ready)
                return;
            if (!subscription.queue.some(message => message.type === "items" && message.reset))
                sendPage(page);
        }
        catch (error) {
            if (connection.subscriptions.get(key) !== subscription || subscription.ready)
                return;
            this.sendError(connection, error instanceof CliOpError ? error.code : "unknown", undefined, key);
        }
        ready();
    }
    tick() {
        const at = Date.now();
        for (const connection of [...this.connections]) {
            if (at - connection.lastSeen > this.pongTimeoutMs) {
                connection.ws.terminate();
                continue;
            }
            if (connection.ws.readyState === WebSocket.OPEN)
                connection.ws.ping();
        }
        if (at - this.lastReauth >= this.reauthMs && !this.reauthing && !this.closed) {
            this.lastReauth = at;
            this.reauthing = true;
            void this.reauthorize().finally(() => { this.reauthing = false; });
        }
    }
    /** A logout, revoke or lost upstream login ends the socket within one re-check even when no hook fired. */
    async reauthorize() {
        for (const token of new Set([...this.connections].map((connection) => connection.token))) {
            if (this.closed)
                return;
            const auth = await this.options.authorize(token).catch(() => ({ ok: false, status: 503 }));
            if (auth.ok)
                continue;
            const temporary = auth.status === 503;
            for (const connection of [...this.connections])
                if (connection.token === token)
                    this.closeConnection(connection, temporary);
        }
    }
    /** Called when a login ends (logout, revoke, lost upstream session). */
    closeSession(sessionId, temporary = false) {
        for (const connection of [...this.connections])
            if (connection.sessionId === sessionId)
                this.closeConnection(connection, temporary);
    }
    closeConnection(connection, temporary) {
        connection.ws.close(temporary ? 1013 : 4401, temporary ? "try again later" : "session ended");
        this.detach(connection);
    }
    close() {
        this.closed = true;
        clearInterval(this.timer);
        for (const connection of [...this.connections]) {
            connection.ws.terminate();
            this.detach(connection);
        }
        this.wss.close();
    }
}
