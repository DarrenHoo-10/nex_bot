import { randomUUID } from "node:crypto";
import { WebSocket, WebSocketServer } from "ws";
import { WS_PING_MS, WS_PONG_TIMEOUT_MS } from "../../shared/cli-agents.ts";
import { PREVIEW_KEEPALIVE_MS, PREVIEW_MAX_ALLOWED_CALL_IDS, PREVIEW_MAX_BUFFERED_BYTES, PREVIEW_RECHECK_MS, PREVIEW_STEP_HISTORY, encodeViewerFrame, normalizeComputerDevicePlatform, } from "../../shared/computer-preview.ts";
import { summarizeComputerCall } from "./agents.ts";
import { ownerSocketLogin, refuseUpgrade } from "./owner-socket.ts";
import { now } from "./store.ts";
const MAX_SOCKETS_PER_SESSION = 4;
const MAX_VIEWER_PAYLOAD_BYTES = 4096;
const MAX_CALL_IDS_PER_TASK = 32;
const VIEWER_RESYNC_MIN_INTERVAL_MS = 1_500;
const DEVICE_RESYNC_MIN_INTERVAL_MS = 1_000;
function endReasonForTask(status) {
    if (status === "succeeded")
        return "finished";
    if (status === "cancelling" || status === "cancelled")
        return "cancelled";
    if (status === "failed")
        return "failed";
    return null;
}
function isEligibleTaskStatus(status, endedAt) {
    return endedAt === null && (status === "running" || status === "awaiting_approval");
}
function mapToolCallStepStatus(status) {
    if (status === "executing")
        return "running";
    if (status === "succeeded")
        return "done";
    if (status === "failed" || status === "cancelled" || status === "rejected")
        return "failed";
    if (status === "unknown")
        return "unknown";
    return null;
}
function rawDataToText(raw) {
    if (Buffer.isBuffer(raw))
        return raw.toString("utf8");
    if (Array.isArray(raw))
        return Buffer.concat(raw).toString("utf8");
    return Buffer.from(raw).toString("utf8");
}
function parseViewerClientMessage(raw) {
    let parsed;
    try {
        parsed = JSON.parse(rawDataToText(raw));
    }
    catch {
        return null;
    }
    if (!parsed || typeof parsed !== "object" || Array.isArray(parsed))
        return null;
    const record = parsed;
    if (Object.keys(record).length !== 1)
        return null;
    if (record.type === "ping")
        return "ping";
    if (record.type === "resync")
        return "resync";
    return null;
}
/**
 * Owner-only read-only WebSocket relay (`/api/computer/stream?taskId=<id>`) for live computer preview.
 * Frames stay strictly in memory, are filtered by `tool_calls.task_id`, and drop per slow viewer
 * (latest-frame-wins) whenever `ws.bufferedAmount > PREVIEW_MAX_BUFFERED_BYTES`.
 */
export class ComputerPreviewHub {
    store;
    gateway;
    options;
    wss = new WebSocketServer({ noServer: true, maxPayload: MAX_VIEWER_PAYLOAD_BYTES });
    droppedBackpressureFrames = 0;
    viewers = new Set();
    pendingUpgrades = new Set();
    streamsByDevice = new Map();
    streamsById = new Map();
    keepaliveMs;
    recheckMs;
    pongTimeoutMs;
    reauthMs;
    deviceResyncMinIntervalMs;
    recheckTimer;
    pingTimer;
    lastReauth = Date.now();
    rechecking = false;
    closed = false;
    constructor(store, gateway, options) {
        this.store = store;
        this.gateway = gateway;
        this.options = options;
        this.keepaliveMs = options.keepaliveMs ?? PREVIEW_KEEPALIVE_MS;
        this.recheckMs = options.recheckMs ?? PREVIEW_RECHECK_MS;
        const pingMs = options.pingMs ?? WS_PING_MS;
        this.pongTimeoutMs = options.pongTimeoutMs ?? WS_PONG_TIMEOUT_MS;
        this.reauthMs = options.reauthMs ?? this.recheckMs;
        this.deviceResyncMinIntervalMs = Math.max(0, options.deviceResyncMinIntervalMs ?? DEVICE_RESYNC_MIN_INTERVAL_MS);
        this.recheckTimer = setInterval(() => this.triggerRecheck(), this.recheckMs);
        this.recheckTimer.unref();
        this.pingTimer = setInterval(() => this.pingTick(), pingMs);
        this.pingTimer.unref();
    }
    /** Number of open viewer sockets, for tests and diagnostics. */
    get size() {
        return this.viewers.size;
    }
    /** Number of active device preview streams, for tests and diagnostics. */
    get activeStreams() {
        return this.streamsByDevice.size;
    }
    handleUpgrade = (request, socket, head) => {
        socket.on("error", () => socket.destroy());
        void this.upgrade(request, socket, head).catch(() => refuseUpgrade(socket, 503));
    };
    async upgrade(request, socket, head) {
        if (this.closed)
            return refuseUpgrade(socket, 503);
        this.pendingUpgrades.add(socket);
        const onClose = () => this.pendingUpgrades.delete(socket);
        socket.once("close", onClose);
        let auth;
        try {
            auth = await ownerSocketLogin(request, this.options);
        }
        finally {
            socket.off("close", onClose);
            this.pendingUpgrades.delete(socket);
        }
        if (this.closed) {
            if (!socket.destroyed)
                refuseUpgrade(socket, 503);
            return;
        }
        if (socket.destroyed)
            return;
        if (!auth.ok)
            return refuseUpgrade(socket, auth.status);
        let sameSession = 0;
        for (const viewer of this.viewers) {
            if (viewer.sessionId === auth.sessionId)
                sameSession++;
        }
        if (sameSession >= MAX_SOCKETS_PER_SESSION)
            return refuseUpgrade(socket, 429);
        if (this.closed) {
            if (!socket.destroyed)
                refuseUpgrade(socket, 503);
            return;
        }
        if (socket.destroyed)
            return;
        const url = new URL(request.url ?? "/", "http://localhost");
        const taskId = (url.searchParams.get("taskId") ?? "").trim().slice(0, 128);
        this.wss.handleUpgrade(request, socket, head, (ws) => this.attach(ws, auth.sessionId, auth.token, taskId));
    }
    attach(ws, sessionId, token, taskId) {
        if (this.closed) {
            ws.terminate();
            return;
        }
        const viewer = {
            ws,
            sessionId,
            token,
            taskId,
            deviceGeneration: 0,
            status: "waiting",
            lastResyncAt: 0,
            lastSeen: Date.now(),
        };
        this.viewers.add(viewer);
        ws.on("error", () => ws.terminate());
        ws.on("pong", () => { viewer.lastSeen = Date.now(); });
        ws.on("message", (raw, isBinary) => {
            viewer.lastSeen = Date.now();
            this.onViewerMessage(viewer, raw, isBinary);
        });
        ws.on("close", () => this.detach(viewer));
        if (!taskId) {
            this.endViewer(viewer, "not_found");
            return;
        }
        const task = this.loadTask(taskId);
        if (!task) {
            this.endViewer(viewer, "not_found");
            return;
        }
        const endedReason = endReasonForTask(String(task.status));
        if (endedReason || task.ended_at !== null) {
            this.endViewer(viewer, endedReason ?? "finished");
            return;
        }
        const deviceId = this.latestComputerDeviceId(taskId);
        if (!deviceId) {
            viewer.status = "waiting";
            this.sendJson(viewer, { type: "state", taskId, status: "waiting" });
            return;
        }
        viewer.deviceId = deviceId;
        viewer.deviceGeneration = 1;
        if (!this.gateway.isOnline(deviceId)) {
            this.endViewer(viewer, "device_offline");
            return;
        }
        const deviceFields = this.deviceMetaFields(deviceId);
        if (!this.gateway.supportsComputerPreview(deviceId)) {
            viewer.status = "unsupported";
            this.sendJson(viewer, {
                type: "state",
                taskId,
                status: "unsupported",
                ...deviceFields,
            });
            this.replaySteps(viewer);
            return;
        }
        const existingStream = this.streamsByDevice.get(deviceId);
        const cached = existingStream?.taskStates.get(taskId);
        const devicePrivacyPause = existingStream?.devicePrivacyPauseReason;
        let needsResync = false;
        const cachedFrameValid = Boolean(existingStream &&
            cached?.lastFrame &&
            isEligibleTaskStatus(String(task.status), task.ended_at) &&
            existingStream.allowedCallIds.has(cached.lastFrame.callId) &&
            this.verifyDeliveredCall(cached.lastFrame.callId, deviceId)?.taskId === taskId);
        if (cached?.lastFrame && !cachedFrameValid) {
            cached.lastFrame = undefined;
        }
        if (devicePrivacyPause && isEligibleTaskStatus(String(task.status), task.ended_at)) {
            viewer.status = "paused";
            viewer.lastPauseReason = devicePrivacyPause;
            needsResync = true;
            this.sendJson(viewer, {
                type: "state",
                taskId,
                status: "paused",
                reason: devicePrivacyPause,
                ...deviceFields,
            });
            this.replaySteps(viewer);
        }
        else if (existingStream && cached?.lastFrame && cachedFrameValid) {
            viewer.status = "live";
            viewer.lastApp = cached.lastFrame.app;
            viewer.lastTitle = cached.lastFrame.title;
            this.sendJson(viewer, {
                type: "state",
                taskId,
                status: "live",
                ...deviceFields,
                ...(cached.lastFrame.app !== undefined ? { app: cached.lastFrame.app } : {}),
                ...(cached.lastFrame.title !== undefined ? { title: cached.lastFrame.title } : {}),
            });
            this.replaySteps(viewer);
            if (ws.readyState === WebSocket.OPEN && ws.bufferedAmount <= PREVIEW_MAX_BUFFERED_BYTES) {
                ws.send(cached.lastFrame.encoded, { binary: true });
                viewer.lastSentStreamId = existingStream.streamId;
                viewer.lastSentSeq = cached.lastFrame.seq;
                viewer.lastSentCallId = cached.lastFrame.callId;
                viewer.lastSentGeneration = cached.lastFrame.generation;
            }
        }
        else if (cached?.pausedReason && isEligibleTaskStatus(String(task.status), task.ended_at)) {
            viewer.status = "paused";
            viewer.lastPauseReason = cached.pausedReason;
            this.sendJson(viewer, {
                type: "state",
                taskId,
                status: "paused",
                reason: cached.pausedReason,
                ...deviceFields,
            });
            this.replaySteps(viewer);
        }
        else {
            viewer.status = "waiting";
            needsResync = Boolean(existingStream);
            this.sendJson(viewer, {
                type: "state",
                taskId,
                status: "waiting",
                ...deviceFields,
            });
            this.replaySteps(viewer);
        }
        this.syncDeviceStream(deviceId, needsResync);
    }
    detach(viewer) {
        if (!this.viewers.delete(viewer))
            return;
        if (viewer.deviceId) {
            if (!this.hasOpenViewer(viewer.taskId, viewer.deviceId)) {
                this.streamsByDevice.get(viewer.deviceId)?.taskStates.delete(viewer.taskId);
            }
            this.syncDeviceStream(viewer.deviceId);
        }
    }
    onViewerMessage(viewer, raw, isBinary) {
        if (!this.viewers.has(viewer) || viewer.ws.readyState !== WebSocket.OPEN)
            return;
        const kind = isBinary ? null : parseViewerClientMessage(raw);
        if (!kind) {
            viewer.ws.close(1008, "read-only");
            this.detach(viewer);
            return;
        }
        if (kind === "ping") {
            this.sendJson(viewer, { type: "pong" });
            return;
        }
        // Rate-limited decode-failure recovery: invalidate cached frame and ask device for a fresh key frame.
        const at = Date.now();
        if (!viewer.deviceId || at - viewer.lastResyncAt < VIEWER_RESYNC_MIN_INTERVAL_MS)
            return;
        if (viewer.status !== "live" && viewer.status !== "waiting")
            return;
        viewer.lastResyncAt = at;
        viewer.lastSentStreamId = undefined;
        viewer.lastSentSeq = undefined;
        const stream = this.streamsByDevice.get(viewer.deviceId);
        const taskState = stream?.taskStates.get(viewer.taskId);
        if (taskState)
            taskState.lastFrame = undefined;
        this.syncDeviceStream(viewer.deviceId, true);
    }
    sendJson(viewer, message) {
        if (viewer.ws.readyState !== WebSocket.OPEN)
            return;
        viewer.ws.send(JSON.stringify(message));
    }
    endViewer(viewer, reason, closeCode = 1000) {
        if (!this.viewers.has(viewer))
            return;
        const deviceFields = viewer.deviceId && reason !== "session_lost" && reason !== "not_found"
            ? this.deviceMetaFields(viewer.deviceId)
            : {};
        this.sendJson(viewer, {
            type: "state",
            taskId: viewer.taskId,
            status: "ended",
            reason,
            ...deviceFields,
        });
        viewer.status = "ended";
        if (viewer.ws.readyState === WebSocket.OPEN || viewer.ws.readyState === WebSocket.CONNECTING) {
            viewer.ws.close(closeCode, reason);
        }
        this.detach(viewer);
    }
    /** Closes a viewer after a transient auth check failure without emitting a terminal `ended` state. */
    closeViewerTemporarily(viewer) {
        if (!this.viewers.has(viewer))
            return;
        const ws = viewer.ws;
        this.detach(viewer);
        if (ws.readyState === WebSocket.OPEN || ws.readyState === WebSocket.CONNECTING) {
            ws.close(1013, "try again later");
        }
    }
    endTaskViewers(taskId, reason) {
        for (const viewer of Array.from(this.viewers)) {
            if (viewer.taskId === taskId)
                this.endViewer(viewer, reason);
        }
    }
    replaySteps(viewer) {
        const rows = this.store.all(`SELECT id, arguments_json, status, created_at
       FROM tool_calls
       WHERE task_id=? AND workspace_id=? AND owner_user_id=?
         AND tool_name='device.computer'
         AND status IN ('executing','succeeded','failed','unknown','cancelled','rejected')
       ORDER BY created_at DESC, rowid DESC
       LIMIT ?`, viewer.taskId, this.store.workspace, this.store.owner, PREVIEW_STEP_HISTORY);
        rows.reverse();
        for (const row of rows) {
            const mapped = mapToolCallStepStatus(String(row.status));
            if (!mapped)
                continue;
            let args = {};
            if (typeof row.arguments_json === "string" && row.arguments_json) {
                try {
                    const parsed = JSON.parse(row.arguments_json);
                    if (parsed && typeof parsed === "object" && !Array.isArray(parsed))
                        args = parsed;
                }
                catch {
                    // Ignore malformed arguments_json during replay.
                }
            }
            this.sendJson(viewer, {
                type: "step",
                callId: String(row.id),
                text: summarizeComputerCall(args),
                status: mapped,
                at: Number(row.created_at ?? now()),
            });
        }
    }
    loadTask(taskId) {
        return this.store.get("SELECT id, status, ended_at FROM tasks WHERE id=? AND workspace_id=? AND owner_user_id=?", taskId, this.store.workspace, this.store.owner);
    }
    latestComputerDeviceId(taskId) {
        const row = this.store.get("SELECT target_id FROM tool_calls WHERE task_id=? AND workspace_id=? AND owner_user_id=? AND tool_name='device.computer' AND status!='rejected' ORDER BY created_at DESC, rowid DESC LIMIT 1", taskId, this.store.workspace, this.store.owner);
        return typeof row?.target_id === "string" && row.target_id ? row.target_id : undefined;
    }
    deviceMetaFields(deviceId) {
        const row = this.store.get("SELECT name, platform FROM devices WHERE id=? AND workspace_id=? AND owner_user_id=?", deviceId, this.store.workspace, this.store.owner);
        const deviceName = typeof row?.name === "string" && row.name ? row.name : undefined;
        const devicePlatform = normalizeComputerDevicePlatform(row?.platform);
        return {
            deviceId,
            ...(deviceName ? { deviceName } : {}),
            ...(devicePlatform ? { devicePlatform } : {}),
        };
    }
    /**
     * Verifies that `callId` is a genuinely delivered `device.computer` call targeting `deviceId`
     * within this workspace and owner, and returns its task row.
     */
    verifyDeliveredCall(callId, deviceId) {
        const row = this.store.get(`SELECT t.task_id, k.status, k.ended_at
       FROM tool_calls t
       JOIN device_calls d
         ON d.id = t.id
        AND d.workspace_id = t.workspace_id
        AND d.owner_user_id = t.owner_user_id
        AND d.device_id = t.target_id
       JOIN tasks k
         ON k.id = t.task_id
        AND k.workspace_id = t.workspace_id
        AND k.owner_user_id = t.owner_user_id
       WHERE t.id = ?
         AND t.workspace_id = ?
         AND t.owner_user_id = ?
         AND t.tool_name = 'device.computer'
         AND t.target_kind = 'device'
         AND t.target_id = ?
         AND t.status IN ('executing', 'succeeded', 'failed', 'unknown', 'cancelled')
         AND d.delivery_count > 0
         AND d.status != 'queued'
       LIMIT 1`, callId, this.store.workspace, this.store.owner, deviceId);
        if (!row?.task_id)
            return null;
        return { taskId: String(row.task_id), status: String(row.status), endedAt: row.ended_at };
    }
    deliveredCallIdsForTasks(deviceId, taskIds) {
        const ids = new Set();
        for (const taskId of taskIds) {
            const rows = this.store.all(`SELECT t.id
         FROM tool_calls t
         JOIN device_calls d
           ON d.id = t.id
          AND d.workspace_id = t.workspace_id
          AND d.owner_user_id = t.owner_user_id
          AND d.device_id = t.target_id
         WHERE t.task_id = ?
           AND t.workspace_id = ?
           AND t.owner_user_id = ?
           AND t.tool_name = 'device.computer'
           AND t.target_kind = 'device'
           AND t.target_id = ?
           AND t.status IN ('executing', 'succeeded', 'failed', 'unknown', 'cancelled')
           AND d.delivery_count > 0
           AND d.status != 'queued'
         ORDER BY t.created_at DESC, t.rowid DESC
         LIMIT ?`, taskId, this.store.workspace, this.store.owner, deviceId, MAX_CALL_IDS_PER_TASK);
            for (const row of rows) {
                if (typeof row.id === "string" && row.id.length > 0 && row.id.length <= 128) {
                    ids.add(row.id);
                    if (ids.size >= PREVIEW_MAX_ALLOWED_CALL_IDS)
                        return Array.from(ids).sort();
                }
            }
        }
        return Array.from(ids).sort();
    }
    hasOpenViewer(taskId, deviceId) {
        for (const viewer of this.viewers) {
            if (viewer.taskId === taskId && viewer.deviceId === deviceId && viewer.ws.readyState === WebSocket.OPEN) {
                return true;
            }
        }
        return false;
    }
    openViewersFor(taskId, deviceId) {
        const matched = [];
        for (const viewer of this.viewers) {
            if (viewer.taskId === taskId && viewer.deviceId === deviceId && viewer.ws.readyState === WebSocket.OPEN) {
                matched.push(viewer);
            }
        }
        return matched;
    }
    getOrCreateTaskState(stream, taskId) {
        let state = stream.taskStates.get(taskId);
        if (!state) {
            state = {};
            stream.taskStates.set(taskId, state);
        }
        return state;
    }
    eligibleTaskIdsForDevice(deviceId) {
        const candidates = new Set();
        for (const viewer of this.viewers) {
            if (viewer.deviceId === deviceId && viewer.ws.readyState === WebSocket.OPEN) {
                candidates.add(viewer.taskId);
            }
        }
        const eligible = new Set();
        for (const taskId of candidates) {
            const task = this.loadTask(taskId);
            if (task && isEligibleTaskStatus(String(task.status), task.ended_at)) {
                eligible.add(taskId);
            }
        }
        return eligible;
    }
    scheduleDeviceResync(stream) {
        if (stream.pendingResyncTimer || this.closed)
            return;
        const elapsed = Date.now() - stream.lastResyncSentAt;
        const delay = Math.max(1, this.deviceResyncMinIntervalMs - elapsed);
        stream.pendingResyncTimer = setTimeout(() => {
            stream.pendingResyncTimer = undefined;
            if (this.closed || this.streamsByDevice.get(stream.deviceId) !== stream)
                return;
            if (!stream.resyncPending)
                return;
            this.syncDeviceStream(stream.deviceId, true);
        }, delay);
        stream.pendingResyncTimer.unref?.();
    }
    pruneDisallowedCachedFrames(stream) {
        for (const taskState of stream.taskStates.values()) {
            if (taskState.lastFrame && !stream.allowedCallIds.has(taskState.lastFrame.callId)) {
                taskState.lastFrame = undefined;
            }
        }
    }
    syncDeviceStream(deviceId, forceResync = false) {
        const existing = this.streamsByDevice.get(deviceId);
        const canStream = !this.closed && this.gateway.supportsComputerPreview(deviceId);
        const eligibleTasks = canStream ? this.eligibleTaskIdsForDevice(deviceId) : new Set();
        if (eligibleTasks.size === 0) {
            if (existing)
                this.stopStream(existing, true);
            return;
        }
        const allowedCallIds = this.deliveredCallIdsForTasks(deviceId, eligibleTasks);
        const allowedKey = allowedCallIds.join("\0");
        const ts = Date.now();
        if (existing) {
            for (const taskId of Array.from(existing.taskStates.keys())) {
                if (!eligibleTasks.has(taskId))
                    existing.taskStates.delete(taskId);
            }
            const allowedChanged = allowedKey !== existing.allowedCallIdsKey;
            const wantResync = forceResync || existing.resyncPending;
            const canResyncNow = wantResync && (this.deviceResyncMinIntervalMs === 0 || ts - existing.lastResyncSentAt >= this.deviceResyncMinIntervalMs);
            if (allowedChanged || canResyncNow) {
                existing.version += 1;
                existing.allowedCallIds = new Set(allowedCallIds);
                existing.allowedCallIdsKey = allowedKey;
                this.pruneDisallowedCachedFrames(existing);
                if (canResyncNow) {
                    clearTimeout(existing.pendingResyncTimer);
                    existing.pendingResyncTimer = undefined;
                    existing.resyncPending = false;
                    existing.lastResyncSentAt = ts;
                }
                else if (wantResync) {
                    existing.resyncPending = true;
                    this.scheduleDeviceResync(existing);
                }
                if (!this.gateway.sendComputerPreview(deviceId, existing.streamId, true, {
                    version: existing.version,
                    allowedCallIds,
                    ...(canResyncNow ? { resync: true } : {}),
                })) {
                    this.stopStream(existing, false);
                }
            }
            else if (wantResync) {
                existing.resyncPending = true;
                this.scheduleDeviceResync(existing);
            }
            return;
        }
        const streamId = randomUUID();
        const version = 1;
        if (!this.gateway.sendComputerPreview(deviceId, streamId, true, { version, allowedCallIds, resync: true }))
            return;
        const stream = {
            deviceId,
            streamId,
            version,
            allowedCallIds: new Set(allowedCallIds),
            allowedCallIdsKey: allowedKey,
            lastResyncSentAt: ts,
            resyncPending: false,
            keepaliveTimer: setInterval(() => this.keepaliveStream(deviceId, streamId), this.keepaliveMs),
            taskStates: new Map(),
        };
        stream.keepaliveTimer.unref();
        this.streamsByDevice.set(deviceId, stream);
        this.streamsById.set(streamId, stream);
    }
    keepaliveStream(deviceId, streamId) {
        const stream = this.streamsByDevice.get(deviceId);
        if (!stream || stream.streamId !== streamId)
            return;
        const canStream = !this.closed && this.gateway.supportsComputerPreview(deviceId);
        const eligibleTasks = canStream ? this.eligibleTaskIdsForDevice(deviceId) : new Set();
        if (eligibleTasks.size === 0) {
            this.stopStream(stream, true);
            return;
        }
        for (const taskId of Array.from(stream.taskStates.keys())) {
            if (!eligibleTasks.has(taskId))
                stream.taskStates.delete(taskId);
        }
        const allowedCallIds = this.deliveredCallIdsForTasks(deviceId, eligibleTasks);
        const allowedKey = allowedCallIds.join("\0");
        const ts = Date.now();
        const allowedChanged = allowedKey !== stream.allowedCallIdsKey;
        const flushResync = stream.resyncPending && (this.deviceResyncMinIntervalMs === 0 || ts - stream.lastResyncSentAt >= this.deviceResyncMinIntervalMs);
        if (allowedChanged || flushResync) {
            stream.version += 1;
            stream.allowedCallIds = new Set(allowedCallIds);
            stream.allowedCallIdsKey = allowedKey;
            this.pruneDisallowedCachedFrames(stream);
            if (flushResync) {
                clearTimeout(stream.pendingResyncTimer);
                stream.pendingResyncTimer = undefined;
                stream.resyncPending = false;
                stream.lastResyncSentAt = ts;
            }
        }
        if (!this.gateway.sendComputerPreview(stream.deviceId, stream.streamId, true, {
            version: stream.version,
            allowedCallIds,
            ...(flushResync ? { resync: true } : {}),
        })) {
            this.stopStream(stream, false);
        }
    }
    stopStream(stream, notifyDevice) {
        if (this.streamsByDevice.get(stream.deviceId) !== stream)
            return;
        clearInterval(stream.keepaliveTimer);
        clearTimeout(stream.pendingResyncTimer);
        stream.pendingResyncTimer = undefined;
        stream.resyncPending = false;
        stream.devicePrivacyPauseReason = undefined;
        stream.taskStates.clear();
        this.streamsByDevice.delete(stream.deviceId);
        this.streamsById.delete(stream.streamId);
        if (notifyDevice)
            this.gateway.sendComputerPreview(stream.deviceId, stream.streamId, false);
    }
    finishTaskStreams(taskId, reason) {
        const affectedDevices = new Set();
        for (const stream of this.streamsByDevice.values()) {
            if (stream.taskStates.delete(taskId))
                affectedDevices.add(stream.deviceId);
        }
        for (const viewer of this.viewers) {
            if (viewer.taskId === taskId && viewer.deviceId)
                affectedDevices.add(viewer.deviceId);
        }
        this.endTaskViewers(taskId, reason);
        for (const deviceId of affectedDevices)
            this.syncDeviceStream(deviceId);
    }
    deviceOnline(deviceId, supported) {
        if (this.closed)
            return;
        const viewers = Array.from(this.viewers).filter((viewer) => viewer.deviceId === deviceId);
        const deviceFields = this.deviceMetaFields(deviceId);
        if (!supported) {
            const existing = this.streamsByDevice.get(deviceId);
            if (existing)
                this.stopStream(existing, true);
            for (const viewer of viewers) {
                if (!this.viewers.has(viewer) || viewer.ws.readyState !== WebSocket.OPEN)
                    continue;
                if (viewer.status !== "unsupported") {
                    viewer.status = "unsupported";
                    viewer.lastApp = undefined;
                    viewer.lastTitle = undefined;
                    viewer.lastPauseReason = undefined;
                    viewer.lastSentStreamId = undefined;
                    viewer.lastSentSeq = undefined;
                    this.sendJson(viewer, {
                        type: "state",
                        taskId: viewer.taskId,
                        status: "unsupported",
                        ...deviceFields,
                    });
                }
            }
            return;
        }
        let needsResync = false;
        for (const viewer of viewers) {
            if (!this.viewers.has(viewer) || viewer.ws.readyState !== WebSocket.OPEN)
                continue;
            if (viewer.status === "unsupported") {
                viewer.status = "waiting";
                viewer.lastSentStreamId = undefined;
                viewer.lastSentSeq = undefined;
                viewer.lastSentCallId = undefined;
                viewer.lastSentGeneration = undefined;
                needsResync = true;
                this.sendJson(viewer, {
                    type: "state",
                    taskId: viewer.taskId,
                    status: "waiting",
                    ...deviceFields,
                });
            }
        }
        this.syncDeviceStream(deviceId, needsResync);
    }
    deviceOffline(deviceId) {
        const existing = this.streamsByDevice.get(deviceId);
        if (existing)
            this.stopStream(existing, false);
        for (const viewer of Array.from(this.viewers)) {
            if (viewer.deviceId === deviceId)
                this.endViewer(viewer, "device_offline");
        }
    }
    onFrame(deviceId, frame, jpegBytes) {
        if (this.closed)
            return;
        const stream = this.streamsById.get(frame.streamId);
        if (!stream || stream.deviceId !== deviceId)
            return;
        if (!this.gateway.supportsComputerPreview(deviceId))
            return;
        if (!stream.allowedCallIds.has(frame.callId))
            return;
        const verified = this.verifyDeliveredCall(frame.callId, deviceId);
        if (!verified)
            return;
        const { taskId, status, endedAt } = verified;
        if (!isEligibleTaskStatus(status, endedAt)) {
            stream.taskStates.delete(taskId);
            const reason = endReasonForTask(status);
            if (reason)
                this.endTaskViewers(taskId, reason);
            this.syncDeviceStream(deviceId);
            return;
        }
        if (this.latestComputerDeviceId(taskId) !== deviceId) {
            stream.taskStates.delete(taskId);
            this.syncDeviceStream(deviceId);
            return;
        }
        const viewers = this.openViewersFor(taskId, deviceId);
        if (viewers.length === 0) {
            stream.taskStates.delete(taskId);
            this.syncDeviceStream(deviceId);
            return;
        }
        const taskState = this.getOrCreateTaskState(stream, taskId);
        const deviceFields = this.deviceMetaFields(deviceId);
        const app = frame.window.app;
        const title = frame.window.title;
        if (jpegBytes) {
            let encoded;
            try {
                encoded = encodeViewerFrame({
                    seq: frame.seq,
                    width: frame.width,
                    height: frame.height,
                    capturedAt: frame.capturedAt,
                    jpeg: jpegBytes,
                });
            }
            catch {
                return;
            }
            stream.devicePrivacyPauseReason = undefined;
            taskState.pausedReason = undefined;
            taskState.lastFrame = {
                seq: frame.seq,
                encoded,
                app,
                title,
                callId: frame.callId,
                ...(frame.generation !== undefined ? { generation: frame.generation } : {}),
            };
            for (const viewer of viewers) {
                if (viewer.ws.readyState !== WebSocket.OPEN)
                    continue;
                if (viewer.ws.bufferedAmount > PREVIEW_MAX_BUFFERED_BYTES) {
                    this.droppedBackpressureFrames++;
                    continue;
                }
                if (viewer.status !== "live" || viewer.lastApp !== app || viewer.lastTitle !== title) {
                    viewer.status = "live";
                    viewer.lastApp = app;
                    viewer.lastTitle = title;
                    viewer.lastPauseReason = undefined;
                    this.sendJson(viewer, {
                        type: "state",
                        taskId,
                        status: "live",
                        ...deviceFields,
                        ...(app !== undefined ? { app } : {}),
                        ...(title !== undefined ? { title } : {}),
                    });
                }
                if (viewer.ws.readyState === WebSocket.OPEN) {
                    viewer.ws.send(encoded, { binary: true });
                    viewer.lastSentStreamId = stream.streamId;
                    viewer.lastSentSeq = frame.seq;
                    viewer.lastSentCallId = frame.callId;
                    viewer.lastSentGeneration = frame.generation;
                }
            }
            return;
        }
        let cached = taskState.lastFrame;
        if (cached && !stream.allowedCallIds.has(cached.callId)) {
            taskState.lastFrame = undefined;
            cached = undefined;
        }
        for (const viewer of viewers) {
            if (viewer.ws.readyState !== WebSocket.OPEN)
                continue;
            if (viewer.ws.bufferedAmount > PREVIEW_MAX_BUFFERED_BYTES) {
                this.droppedBackpressureFrames++;
                continue;
            }
            if (cached &&
                cached.callId === frame.callId &&
                (viewer.lastSentStreamId !== stream.streamId || viewer.lastSentSeq !== cached.seq)) {
                const catchupApp = app !== undefined ? app : cached.app;
                const catchupTitle = title !== undefined ? title : cached.title;
                if (viewer.status !== "live" || viewer.lastApp !== catchupApp || viewer.lastTitle !== catchupTitle) {
                    viewer.status = "live";
                    viewer.lastApp = catchupApp;
                    viewer.lastTitle = catchupTitle;
                    viewer.lastPauseReason = undefined;
                    this.sendJson(viewer, {
                        type: "state",
                        taskId,
                        status: "live",
                        ...deviceFields,
                        ...(catchupApp !== undefined ? { app: catchupApp } : {}),
                        ...(catchupTitle !== undefined ? { title: catchupTitle } : {}),
                    });
                }
                if (viewer.ws.readyState === WebSocket.OPEN) {
                    viewer.ws.send(cached.encoded, { binary: true });
                    viewer.lastSentStreamId = stream.streamId;
                    viewer.lastSentSeq = cached.seq;
                    viewer.lastSentCallId = cached.callId;
                    viewer.lastSentGeneration = cached.generation;
                }
                if (viewer.ws.readyState === WebSocket.OPEN && viewer.ws.bufferedAmount <= PREVIEW_MAX_BUFFERED_BYTES) {
                    this.sendJson(viewer, { type: "tick", capturedAt: frame.capturedAt });
                }
                continue;
            }
            if (viewer.status === "live" && (viewer.lastApp !== app || viewer.lastTitle !== title)) {
                viewer.lastApp = app;
                viewer.lastTitle = title;
                this.sendJson(viewer, {
                    type: "state",
                    taskId,
                    status: "live",
                    ...deviceFields,
                    ...(app !== undefined ? { app } : {}),
                    ...(title !== undefined ? { title } : {}),
                });
            }
            this.sendJson(viewer, { type: "tick", capturedAt: frame.capturedAt });
        }
    }
    applyDeviceWidePrivacyPause(stream, deviceId, reason, deviceFields) {
        // Device-wide lock or screen-recording permission loss scrubs cached frames for ALL tasks on this
        // stream and transitions every open viewer so a late joiner never replays another task's old frame.
        stream.devicePrivacyPauseReason = reason;
        const eligibleTasks = this.eligibleTaskIdsForDevice(deviceId);
        for (const taskId of Array.from(stream.taskStates.keys())) {
            if (!eligibleTasks.has(taskId))
                stream.taskStates.delete(taskId);
        }
        for (const taskId of eligibleTasks) {
            const taskState = this.getOrCreateTaskState(stream, taskId);
            taskState.pausedReason = reason;
            taskState.lastFrame = undefined;
            for (const viewer of this.openViewersFor(taskId, deviceId)) {
                if (viewer.ws.readyState !== WebSocket.OPEN)
                    continue;
                if (viewer.status === "paused" && viewer.lastPauseReason === reason)
                    continue;
                viewer.status = "paused";
                viewer.lastPauseReason = reason;
                viewer.lastApp = undefined;
                viewer.lastTitle = undefined;
                viewer.lastSentStreamId = undefined;
                viewer.lastSentSeq = undefined;
                viewer.lastSentCallId = undefined;
                viewer.lastSentGeneration = undefined;
                this.sendJson(viewer, {
                    type: "state",
                    taskId,
                    status: "paused",
                    reason,
                    ...deviceFields,
                });
            }
        }
        if (eligibleTasks.size === 0) {
            this.syncDeviceStream(deviceId);
        }
    }
    onPaused(deviceId, paused) {
        if (this.closed)
            return;
        const stream = this.streamsById.get(paused.streamId);
        if (!stream || stream.deviceId !== deviceId)
            return;
        if (!this.gateway.supportsComputerPreview(deviceId))
            return;
        const deviceFields = this.deviceMetaFields(deviceId);
        const isDevicePrivacyPause = paused.reason === "screen_locked" || paused.reason === "permission";
        if (paused.callId !== undefined) {
            const inAllowed = stream.allowedCallIds.has(paused.callId);
            if (!inAllowed && paused.reason !== "no_window")
                return;
            const verified = this.verifyDeliveredCall(paused.callId, deviceId);
            if (!verified)
                return;
            const { taskId, status, endedAt } = verified;
            if (paused.reason === "no_window") {
                // Explicit revocation (`no_window` with callId): compare device target generations when available
                // so revoking a newer target before its first frame still scrubs an older cached frame, while a
                // delayed revocation with an older generation never wipes a newer frame.
                const taskState = stream.taskStates.get(taskId);
                const cachedFrame = taskState?.lastFrame;
                let matchesCached = false;
                let hasNewerCached = false;
                if (cachedFrame) {
                    if (paused.generation !== undefined && cachedFrame.generation !== undefined) {
                        if (cachedFrame.callId === paused.callId || paused.generation >= cachedFrame.generation) {
                            matchesCached = true;
                        }
                        else {
                            hasNewerCached = true;
                        }
                    }
                    else if (cachedFrame.callId === paused.callId) {
                        matchesCached = true;
                    }
                    else {
                        hasNewerCached = true;
                    }
                }
                if (matchesCached && taskState) {
                    taskState.lastFrame = undefined;
                }
                const viewerMatchesRevocation = (viewer) => {
                    if (paused.generation !== undefined && viewer.lastSentGeneration !== undefined) {
                        return viewer.lastSentCallId === paused.callId || paused.generation >= viewer.lastSentGeneration;
                    }
                    return matchesCached || viewer.lastSentCallId === paused.callId;
                };
                if (!inAllowed || hasNewerCached) {
                    for (const viewer of this.openViewersFor(taskId, deviceId)) {
                        if (viewer.ws.readyState !== WebSocket.OPEN || viewer.status !== "live")
                            continue;
                        if (!viewerMatchesRevocation(viewer))
                            continue;
                        viewer.status = "waiting";
                        viewer.lastApp = undefined;
                        viewer.lastTitle = undefined;
                        viewer.lastPauseReason = undefined;
                        viewer.lastSentStreamId = undefined;
                        viewer.lastSentSeq = undefined;
                        viewer.lastSentCallId = undefined;
                        viewer.lastSentGeneration = undefined;
                        this.sendJson(viewer, { type: "state", taskId, status: "waiting", ...deviceFields });
                    }
                    return;
                }
            }
            if (!isEligibleTaskStatus(status, endedAt)) {
                stream.taskStates.delete(taskId);
                const reason = endReasonForTask(status);
                if (reason)
                    this.endTaskViewers(taskId, reason);
                if (isDevicePrivacyPause) {
                    this.applyDeviceWidePrivacyPause(stream, deviceId, paused.reason, deviceFields);
                }
                else {
                    this.syncDeviceStream(deviceId);
                }
                return;
            }
            if (this.latestComputerDeviceId(taskId) !== deviceId) {
                stream.taskStates.delete(taskId);
                this.syncDeviceStream(deviceId);
                return;
            }
            if (isDevicePrivacyPause) {
                this.applyDeviceWidePrivacyPause(stream, deviceId, paused.reason, deviceFields);
                return;
            }
            const viewers = this.openViewersFor(taskId, deviceId);
            if (viewers.length === 0) {
                stream.taskStates.delete(taskId);
                this.syncDeviceStream(deviceId);
                return;
            }
            const taskState = this.getOrCreateTaskState(stream, taskId);
            taskState.pausedReason = paused.reason;
            taskState.lastFrame = undefined;
            for (const viewer of viewers) {
                if (viewer.ws.readyState !== WebSocket.OPEN)
                    continue;
                if (paused.reason === "no_window" &&
                    viewer.status === "live" &&
                    paused.generation !== undefined &&
                    viewer.lastSentGeneration !== undefined &&
                    viewer.lastSentCallId !== paused.callId &&
                    viewer.lastSentGeneration > paused.generation) {
                    continue;
                }
                if (viewer.status === "paused" && viewer.lastPauseReason === paused.reason)
                    continue;
                viewer.status = "paused";
                viewer.lastPauseReason = paused.reason;
                viewer.lastApp = undefined;
                viewer.lastTitle = undefined;
                viewer.lastSentStreamId = undefined;
                viewer.lastSentSeq = undefined;
                viewer.lastSentCallId = undefined;
                viewer.lastSentGeneration = undefined;
                this.sendJson(viewer, {
                    type: "state",
                    taskId,
                    status: "paused",
                    reason: paused.reason,
                    ...deviceFields,
                });
            }
            return;
        }
        if (isDevicePrivacyPause) {
            this.applyDeviceWidePrivacyPause(stream, deviceId, paused.reason, deviceFields);
            return;
        }
        const eligibleTasks = this.eligibleTaskIdsForDevice(deviceId);
        if (eligibleTasks.size === 0) {
            this.syncDeviceStream(deviceId);
            return;
        }
        for (const taskId of eligibleTasks) {
            const waitingViewers = this.openViewersFor(taskId, deviceId).filter((viewer) => viewer.status === "waiting");
            if (waitingViewers.length === 0)
                continue;
            const taskState = this.getOrCreateTaskState(stream, taskId);
            if (!taskState.lastFrame)
                taskState.pausedReason = paused.reason;
            for (const viewer of waitingViewers) {
                if (viewer.ws.readyState !== WebSocket.OPEN)
                    continue;
                viewer.status = "paused";
                viewer.lastPauseReason = paused.reason;
                viewer.lastApp = undefined;
                viewer.lastTitle = undefined;
                viewer.lastSentStreamId = undefined;
                viewer.lastSentSeq = undefined;
                viewer.lastSentCallId = undefined;
                viewer.lastSentGeneration = undefined;
                this.sendJson(viewer, {
                    type: "state",
                    taskId,
                    status: "paused",
                    reason: paused.reason,
                    ...deviceFields,
                });
            }
        }
    }
    onStep(step) {
        if (this.closed)
            return;
        const stepText = summarizeComputerCall(step.args);
        const matching = Array.from(this.viewers).filter((viewer) => viewer.taskId === step.taskId);
        if (matching.length === 0)
            return;
        const latestDeviceId = this.latestComputerDeviceId(step.taskId);
        const canRebindToStepDevice = latestDeviceId === step.deviceId;
        const deviceFields = this.deviceMetaFields(step.deviceId);
        const previousDevices = new Set();
        let reboundAny = false;
        for (const viewer of matching) {
            if (!this.viewers.has(viewer) || viewer.ws.readyState !== WebSocket.OPEN)
                continue;
            // Late results for an older call only update step history; never switch a viewer back to a stale device.
            if (viewer.deviceId !== step.deviceId && canRebindToStepDevice) {
                const previousDeviceId = viewer.deviceId;
                viewer.deviceId = step.deviceId;
                viewer.deviceGeneration += 1;
                viewer.lastSentStreamId = undefined;
                viewer.lastSentSeq = undefined;
                viewer.lastSentCallId = undefined;
                viewer.lastSentGeneration = undefined;
                reboundAny = true;
                if (previousDeviceId)
                    previousDevices.add(previousDeviceId);
                if (!this.gateway.isOnline(step.deviceId)) {
                    this.endViewer(viewer, "device_offline");
                    continue;
                }
                if (!this.gateway.supportsComputerPreview(step.deviceId)) {
                    viewer.status = "unsupported";
                    viewer.lastApp = undefined;
                    viewer.lastTitle = undefined;
                    viewer.lastPauseReason = undefined;
                    this.sendJson(viewer, {
                        type: "state",
                        taskId: viewer.taskId,
                        status: "unsupported",
                        ...deviceFields,
                    });
                }
                else {
                    viewer.status = "waiting";
                    viewer.lastApp = undefined;
                    viewer.lastTitle = undefined;
                    viewer.lastPauseReason = undefined;
                    this.sendJson(viewer, {
                        type: "state",
                        taskId: viewer.taskId,
                        status: "waiting",
                        ...deviceFields,
                    });
                }
            }
            if (this.viewers.has(viewer) && viewer.ws.readyState === WebSocket.OPEN) {
                this.sendJson(viewer, {
                    type: "step",
                    callId: step.callId,
                    text: stepText,
                    status: step.status,
                    at: step.at,
                    ...(step.pointer && viewer.deviceId === step.deviceId ? { pointer: step.pointer } : {}),
                });
            }
        }
        for (const previousDeviceId of previousDevices) {
            if (!this.hasOpenViewer(step.taskId, previousDeviceId)) {
                this.streamsByDevice.get(previousDeviceId)?.taskStates.delete(step.taskId);
            }
            this.syncDeviceStream(previousDeviceId);
        }
        if (canRebindToStepDevice) {
            this.syncDeviceStream(step.deviceId, reboundAny);
        }
        else if (latestDeviceId) {
            this.syncDeviceStream(latestDeviceId);
        }
    }
    onTaskCancelled(taskId) {
        this.finishTaskStreams(taskId, "cancelled");
    }
    onTaskSettled(taskId) {
        const task = this.loadTask(taskId);
        const reason = task ? (endReasonForTask(String(task.status)) ?? "finished") : "finished";
        this.finishTaskStreams(taskId, reason);
    }
    closeSession(sessionId, temporary = false) {
        for (const viewer of Array.from(this.viewers)) {
            if (viewer.sessionId !== sessionId)
                continue;
            if (temporary)
                this.closeViewerTemporarily(viewer);
            else
                this.endViewer(viewer, "session_lost", 4401);
        }
    }
    pingTick() {
        const at = Date.now();
        for (const viewer of Array.from(this.viewers)) {
            if (at - viewer.lastSeen > this.pongTimeoutMs) {
                viewer.ws.terminate();
                continue;
            }
            if (viewer.ws.readyState === WebSocket.OPEN)
                viewer.ws.ping();
        }
    }
    triggerRecheck() {
        if (this.closed || this.rechecking)
            return;
        if (this.viewers.size === 0 && this.streamsByDevice.size === 0)
            return;
        this.rechecking = true;
        void this.recheck().finally(() => { this.rechecking = false; });
    }
    async recheck() {
        const at = Date.now();
        if (at - this.lastReauth >= this.reauthMs && this.viewers.size > 0) {
            this.lastReauth = at;
            const tokens = new Set();
            for (const viewer of this.viewers)
                tokens.add(viewer.token);
            for (const token of tokens) {
                if (this.closed)
                    return;
                const auth = await this.options.authorize(token).catch(() => ({ ok: false, status: 503 }));
                if (auth.ok)
                    continue;
                const temporary = auth.status === 503;
                for (const viewer of Array.from(this.viewers)) {
                    if (viewer.token !== token)
                        continue;
                    if (temporary)
                        this.closeViewerTemporarily(viewer);
                    else
                        this.endViewer(viewer, "session_lost", 4401);
                }
            }
        }
        if (this.closed)
            return;
        for (const viewer of Array.from(this.viewers)) {
            if (!this.viewers.has(viewer))
                continue;
            const task = this.loadTask(viewer.taskId);
            if (!task) {
                this.endViewer(viewer, "not_found");
                continue;
            }
            const endedReason = endReasonForTask(String(task.status));
            if (endedReason || task.ended_at !== null) {
                this.endViewer(viewer, endedReason ?? "finished");
                continue;
            }
            const latestDeviceId = this.latestComputerDeviceId(viewer.taskId);
            let deviceChanged = false;
            if (!latestDeviceId) {
                if (viewer.deviceId) {
                    const previousDeviceId = viewer.deviceId;
                    viewer.deviceId = undefined;
                    viewer.deviceGeneration += 1;
                    viewer.status = "waiting";
                    viewer.lastApp = undefined;
                    viewer.lastTitle = undefined;
                    viewer.lastPauseReason = undefined;
                    viewer.lastSentStreamId = undefined;
                    viewer.lastSentSeq = undefined;
                    if (!this.hasOpenViewer(viewer.taskId, previousDeviceId)) {
                        this.streamsByDevice.get(previousDeviceId)?.taskStates.delete(viewer.taskId);
                    }
                    this.syncDeviceStream(previousDeviceId);
                    this.sendJson(viewer, {
                        type: "state",
                        taskId: viewer.taskId,
                        status: "waiting",
                    });
                }
                continue;
            }
            if (latestDeviceId !== viewer.deviceId) {
                const previousDeviceId = viewer.deviceId;
                viewer.deviceId = latestDeviceId;
                viewer.deviceGeneration += 1;
                viewer.lastSentStreamId = undefined;
                viewer.lastSentSeq = undefined;
                viewer.lastSentCallId = undefined;
                viewer.lastSentGeneration = undefined;
                deviceChanged = true;
                if (previousDeviceId) {
                    if (!this.hasOpenViewer(viewer.taskId, previousDeviceId)) {
                        this.streamsByDevice.get(previousDeviceId)?.taskStates.delete(viewer.taskId);
                    }
                    this.syncDeviceStream(previousDeviceId);
                }
            }
            if (!viewer.deviceId)
                continue;
            if (!this.gateway.isOnline(viewer.deviceId)) {
                this.endViewer(viewer, "device_offline");
                continue;
            }
            const deviceFields = this.deviceMetaFields(viewer.deviceId);
            if (!this.gateway.supportsComputerPreview(viewer.deviceId)) {
                if (viewer.status !== "unsupported" || deviceChanged) {
                    viewer.status = "unsupported";
                    viewer.lastApp = undefined;
                    viewer.lastTitle = undefined;
                    viewer.lastPauseReason = undefined;
                    viewer.lastSentStreamId = undefined;
                    viewer.lastSentSeq = undefined;
                    this.sendJson(viewer, {
                        type: "state",
                        taskId: viewer.taskId,
                        status: "unsupported",
                        ...deviceFields,
                    });
                }
                this.syncDeviceStream(viewer.deviceId);
            }
            else {
                if (viewer.status === "unsupported" || deviceChanged) {
                    viewer.status = "waiting";
                    viewer.lastApp = undefined;
                    viewer.lastTitle = undefined;
                    viewer.lastPauseReason = undefined;
                    viewer.lastSentStreamId = undefined;
                    viewer.lastSentSeq = undefined;
                    this.sendJson(viewer, {
                        type: "state",
                        taskId: viewer.taskId,
                        status: "waiting",
                        ...deviceFields,
                    });
                }
                this.syncDeviceStream(viewer.deviceId, deviceChanged);
            }
        }
        for (const deviceId of Array.from(this.streamsByDevice.keys())) {
            this.syncDeviceStream(deviceId);
        }
    }
    close() {
        this.closed = true;
        clearInterval(this.recheckTimer);
        clearInterval(this.pingTimer);
        for (const socket of Array.from(this.pendingUpgrades)) {
            this.pendingUpgrades.delete(socket);
            socket.destroy();
        }
        for (const stream of Array.from(this.streamsByDevice.values()))
            this.stopStream(stream, true);
        for (const viewer of Array.from(this.viewers)) {
            viewer.ws.terminate();
            this.viewers.delete(viewer);
        }
        this.wss.close();
    }
}
