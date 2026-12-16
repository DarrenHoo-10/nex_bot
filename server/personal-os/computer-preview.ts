import { randomUUID } from "node:crypto";
import type { IncomingMessage } from "node:http";
import type { Duplex } from "node:stream";
import { WebSocket, WebSocketServer, type RawData } from "ws";
import { WS_PING_MS, WS_PONG_TIMEOUT_MS } from "../../shared/cli-agents.ts";
import {
  PREVIEW_KEEPALIVE_MS,
  PREVIEW_MAX_BUFFERED_BYTES,
  PREVIEW_RECHECK_MS,
  PREVIEW_STEP_HISTORY,
  encodeViewerFrame,
  type ComputerFrameMessage,
  type ComputerPreviewPausedMessage,
  type ComputerPreviewPauseReason,
  type ViewerEndReason,
  type ViewerMessage,
  type ViewerStatus,
} from "../../shared/computer-preview.ts";
import { summarizeComputerCall } from "./agents.ts";
import type { ComputerPreviewSink, ComputerStepEvent, DeviceGateway } from "./devices.ts";
import { ownerSocketLogin, refuseUpgrade, type OwnerSocketAccess } from "./owner-socket.ts";
import { now, type CoreStore } from "./store.ts";

export interface ComputerPreviewOptions extends OwnerSocketAccess {
  keepaliveMs?: number;
  recheckMs?: number;
  pingMs?: number;
  pongTimeoutMs?: number;
  reauthMs?: number;
}

const MAX_SOCKETS_PER_SESSION = 4;
const MAX_VIEWER_PAYLOAD_BYTES = 4096;
const CALL_TASK_CACHE_MAX = 1024;

interface Viewer {
  ws: WebSocket;
  sessionId: string;
  token: string;
  taskId: string;
  deviceId?: string;
  status: ViewerStatus;
  lastApp?: string;
  lastTitle?: string;
  lastPauseReason?: ComputerPreviewPauseReason;
  lastSeen: number;
}

interface ActiveStream {
  key: string;
  taskId: string;
  deviceId: string;
  streamId: string;
  keepaliveTimer: NodeJS.Timeout;
  pausedReason?: ComputerPreviewPauseReason;
  lastFrame?: { encoded: Uint8Array; app?: string; title?: string; callId: string };
}

function streamKey(taskId: string, deviceId: string): string {
  return `${taskId}\0${deviceId}`;
}

function endReasonForTask(status: string): ViewerEndReason | null {
  if (status === "succeeded") return "finished";
  if (status === "cancelling" || status === "cancelled") return "cancelled";
  if (status === "failed") return "failed";
  return null;
}

function isEligibleTaskStatus(status: string, endedAt: unknown): boolean {
  return endedAt === null && (status === "running" || status === "awaiting_approval");
}

function mapToolCallStepStatus(status: string): "running" | "done" | "failed" | "unknown" | null {
  if (status === "executing") return "running";
  if (status === "succeeded") return "done";
  if (status === "failed" || status === "cancelled" || status === "rejected") return "failed";
  if (status === "unknown") return "unknown";
  return null;
}

function rawDataToText(raw: RawData): string {
  if (Buffer.isBuffer(raw)) return raw.toString("utf8");
  if (Array.isArray(raw)) return Buffer.concat(raw).toString("utf8");
  return Buffer.from(raw).toString("utf8");
}

function parsePingMessage(raw: RawData): boolean {
  let parsed: unknown;
  try {
    parsed = JSON.parse(rawDataToText(raw));
  } catch {
    return false;
  }
  if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) return false;
  const record = parsed as Record<string, unknown>;
  return record.type === "ping" && Object.keys(record).length === 1;
}

/**
 * Owner-only read-only WebSocket relay (`/api/computer/stream?taskId=<id>`) for live computer preview.
 * Frames stay strictly in memory, are filtered by `tool_calls.task_id`, and drop per slow viewer
 * (latest-frame-wins) whenever `ws.bufferedAmount > PREVIEW_MAX_BUFFERED_BYTES`.
 */
export class ComputerPreviewHub implements ComputerPreviewSink {
  readonly wss = new WebSocketServer({ noServer: true, maxPayload: MAX_VIEWER_PAYLOAD_BYTES });
  droppedBackpressureFrames = 0;

  private readonly viewers = new Set<Viewer>();
  private readonly streamsByKey = new Map<string, ActiveStream>();
  private readonly streamsById = new Map<string, ActiveStream>();
  private readonly callTaskCache = new Map<string, string>();
  private readonly keepaliveMs: number;
  private readonly recheckMs: number;
  private readonly pongTimeoutMs: number;
  private readonly reauthMs: number;
  private readonly recheckTimer: NodeJS.Timeout;
  private readonly pingTimer: NodeJS.Timeout;
  private lastReauth = Date.now();
  private rechecking = false;
  private closed = false;

  constructor(
    private readonly store: CoreStore,
    private readonly gateway: DeviceGateway,
    private readonly options: ComputerPreviewOptions,
  ) {
    this.keepaliveMs = options.keepaliveMs ?? PREVIEW_KEEPALIVE_MS;
    this.recheckMs = options.recheckMs ?? PREVIEW_RECHECK_MS;
    const pingMs = options.pingMs ?? WS_PING_MS;
    this.pongTimeoutMs = options.pongTimeoutMs ?? WS_PONG_TIMEOUT_MS;
    this.reauthMs = options.reauthMs ?? this.recheckMs;

    this.recheckTimer = setInterval(() => this.triggerRecheck(), this.recheckMs);
    this.recheckTimer.unref();
    this.pingTimer = setInterval(() => this.pingTick(), pingMs);
    this.pingTimer.unref();
  }

  /** Number of open viewer sockets, for tests and diagnostics. */
  get size(): number {
    return this.viewers.size;
  }

  /** Number of active device preview streams, for tests and diagnostics. */
  get activeStreams(): number {
    return this.streamsByKey.size;
  }

  readonly handleUpgrade = (request: IncomingMessage, socket: Duplex, head: Buffer) => {
    socket.on("error", () => socket.destroy());
    void this.upgrade(request, socket, head).catch(() => refuseUpgrade(socket, 503));
  };

  private async upgrade(request: IncomingMessage, socket: Duplex, head: Buffer) {
    if (this.closed) return refuseUpgrade(socket, 403);
    const auth = await ownerSocketLogin(request, this.options);
    if (!auth.ok) return refuseUpgrade(socket, auth.status);

    let sameSession = 0;
    for (const viewer of this.viewers) {
      if (viewer.sessionId === auth.sessionId) sameSession++;
    }
    if (sameSession >= MAX_SOCKETS_PER_SESSION) return refuseUpgrade(socket, 429);
    if (this.closed || socket.destroyed) return;

    const url = new URL(request.url ?? "/", "http://localhost");
    const taskId = (url.searchParams.get("taskId") ?? "").trim().slice(0, 128);
    this.wss.handleUpgrade(request, socket, head, (ws) => this.attach(ws, auth.sessionId, auth.token, taskId));
  }

  private attach(ws: WebSocket, sessionId: string, token: string, taskId: string) {
    const viewer: Viewer = {
      ws,
      sessionId,
      token,
      taskId,
      status: "waiting",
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
    if (!this.gateway.isOnline(deviceId)) {
      this.endViewer(viewer, "device_offline");
      return;
    }

    const deviceName = this.deviceName(deviceId);
    if (!this.gateway.supportsComputerPreview(deviceId)) {
      viewer.status = "unsupported";
      this.sendJson(viewer, {
        type: "state",
        taskId,
        status: "unsupported",
        deviceId,
        ...(deviceName ? { deviceName } : {}),
      });
      this.replaySteps(viewer);
      return;
    }

    const existing = this.streamsByKey.get(streamKey(taskId, deviceId));
    if (existing?.lastFrame && isEligibleTaskStatus(String(task.status), task.ended_at)) {
      viewer.status = "live";
      viewer.lastApp = existing.lastFrame.app;
      viewer.lastTitle = existing.lastFrame.title;
      this.sendJson(viewer, {
        type: "state",
        taskId,
        status: "live",
        deviceId,
        ...(deviceName ? { deviceName } : {}),
        ...(existing.lastFrame.app !== undefined ? { app: existing.lastFrame.app } : {}),
        ...(existing.lastFrame.title !== undefined ? { title: existing.lastFrame.title } : {}),
      });
      this.replaySteps(viewer);
      if (ws.readyState === WebSocket.OPEN && ws.bufferedAmount <= PREVIEW_MAX_BUFFERED_BYTES) {
        ws.send(existing.lastFrame.encoded, { binary: true });
      }
    } else if (existing?.pausedReason && isEligibleTaskStatus(String(task.status), task.ended_at)) {
      viewer.status = "paused";
      viewer.lastPauseReason = existing.pausedReason;
      this.sendJson(viewer, {
        type: "state",
        taskId,
        status: "paused",
        reason: existing.pausedReason,
        deviceId,
        ...(deviceName ? { deviceName } : {}),
      });
      this.replaySteps(viewer);
    } else {
      viewer.status = "waiting";
      this.sendJson(viewer, {
        type: "state",
        taskId,
        status: "waiting",
        deviceId,
        ...(deviceName ? { deviceName } : {}),
      });
      this.replaySteps(viewer);
    }

    this.syncStream(taskId, deviceId);
  }

  private detach(viewer: Viewer) {
    if (!this.viewers.delete(viewer)) return;
    if (viewer.deviceId) this.syncStream(viewer.taskId, viewer.deviceId);
  }

  private onViewerMessage(viewer: Viewer, raw: RawData, isBinary: boolean) {
    if (!this.viewers.has(viewer) || viewer.ws.readyState !== WebSocket.OPEN) return;
    if (isBinary || !parsePingMessage(raw)) {
      viewer.ws.close(1008, "read-only");
      this.detach(viewer);
      return;
    }
    this.sendJson(viewer, { type: "pong" });
  }

  private sendJson(viewer: Viewer, message: ViewerMessage) {
    if (viewer.ws.readyState !== WebSocket.OPEN) return;
    viewer.ws.send(JSON.stringify(message));
  }

  private endViewer(viewer: Viewer, reason: ViewerEndReason, closeCode = 1000) {
    if (!this.viewers.has(viewer)) return;
    const deviceName = viewer.deviceId ? this.deviceName(viewer.deviceId) : undefined;
    this.sendJson(viewer, {
      type: "state",
      taskId: viewer.taskId,
      status: "ended",
      reason,
      ...(viewer.deviceId ? { deviceId: viewer.deviceId } : {}),
      ...(deviceName ? { deviceName } : {}),
    });
    viewer.status = "ended";
    if (viewer.ws.readyState === WebSocket.OPEN || viewer.ws.readyState === WebSocket.CONNECTING) {
      viewer.ws.close(closeCode, reason);
    }
    this.detach(viewer);
  }

  private endTaskViewers(taskId: string, reason: ViewerEndReason) {
    for (const viewer of Array.from(this.viewers)) {
      if (viewer.taskId === taskId) this.endViewer(viewer, reason);
    }
  }

  private replaySteps(viewer: Viewer) {
    const rows = this.store.all(
      `SELECT id, arguments_json, status, created_at
       FROM tool_calls
       WHERE task_id=? AND workspace_id=? AND owner_user_id=?
         AND tool_name='device.computer'
         AND status IN ('executing','succeeded','failed','unknown','cancelled','rejected')
       ORDER BY created_at DESC, rowid DESC
       LIMIT ?`,
      viewer.taskId,
      this.store.workspace,
      this.store.owner,
      PREVIEW_STEP_HISTORY,
    );
    rows.reverse();
    for (const row of rows) {
      const mapped = mapToolCallStepStatus(String(row.status));
      if (!mapped) continue;
      let args: Record<string, unknown> = {};
      if (typeof row.arguments_json === "string" && row.arguments_json) {
        try {
          const parsed = JSON.parse(row.arguments_json);
          if (parsed && typeof parsed === "object" && !Array.isArray(parsed)) args = parsed as Record<string, unknown>;
        } catch {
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

  private loadTask(taskId: string) {
    return this.store.get(
      "SELECT id, status, ended_at FROM tasks WHERE id=? AND workspace_id=? AND owner_user_id=?",
      taskId,
      this.store.workspace,
      this.store.owner,
    );
  }

  private latestComputerDeviceId(taskId: string): string | undefined {
    const row = this.store.get(
      "SELECT target_id FROM tool_calls WHERE task_id=? AND workspace_id=? AND owner_user_id=? AND tool_name='device.computer' ORDER BY created_at DESC, rowid DESC LIMIT 1",
      taskId,
      this.store.workspace,
      this.store.owner,
    );
    return typeof row?.target_id === "string" && row.target_id ? row.target_id : undefined;
  }

  private deviceName(deviceId: string): string | undefined {
    const row = this.store.get(
      "SELECT name FROM devices WHERE id=? AND workspace_id=? AND owner_user_id=?",
      deviceId,
      this.store.workspace,
      this.store.owner,
    );
    return typeof row?.name === "string" && row.name ? row.name : undefined;
  }

  private cacheCallTask(callId: string, taskId: string) {
    if (this.callTaskCache.has(callId)) return;
    this.callTaskCache.set(callId, taskId);
    if (this.callTaskCache.size > CALL_TASK_CACHE_MAX) {
      const oldest = this.callTaskCache.keys().next().value;
      if (oldest !== undefined) this.callTaskCache.delete(oldest);
    }
  }

  private taskIdForCall(callId: string): string | null {
    const cached = this.callTaskCache.get(callId);
    if (cached !== undefined) return cached;
    const row = this.store.get(
      "SELECT task_id FROM tool_calls WHERE id=? AND workspace_id=? AND owner_user_id=?",
      callId,
      this.store.workspace,
      this.store.owner,
    );
    if (!row?.task_id) return null;
    const taskId = String(row.task_id);
    this.cacheCallTask(callId, taskId);
    return taskId;
  }

  private hasOpenViewer(taskId: string, deviceId: string): boolean {
    for (const viewer of this.viewers) {
      if (viewer.taskId === taskId && viewer.deviceId === deviceId && viewer.ws.readyState === WebSocket.OPEN) {
        return true;
      }
    }
    return false;
  }

  private openViewersFor(taskId: string, deviceId: string): Viewer[] {
    const matched: Viewer[] = [];
    for (const viewer of this.viewers) {
      if (viewer.taskId === taskId && viewer.deviceId === deviceId && viewer.ws.readyState === WebSocket.OPEN) {
        matched.push(viewer);
      }
    }
    return matched;
  }

  private syncStream(taskId: string, deviceId: string) {
    const key = streamKey(taskId, deviceId);
    const existing = this.streamsByKey.get(key);
    const hasViewer = this.hasOpenViewer(taskId, deviceId);
    const task = hasViewer ? this.loadTask(taskId) : undefined;
    const eligible = !this.closed &&
      hasViewer &&
      !!task &&
      isEligibleTaskStatus(String(task.status), task.ended_at) &&
      this.gateway.supportsComputerPreview(deviceId);

    if (!eligible) {
      if (existing) this.stopStream(existing, true);
      return;
    }
    if (existing) return;

    const streamId = randomUUID();
    if (!this.gateway.sendComputerPreview(deviceId, streamId, true)) return;
    const stream: ActiveStream = {
      key,
      taskId,
      deviceId,
      streamId,
      keepaliveTimer: setInterval(() => this.keepaliveStream(key, streamId), this.keepaliveMs),
    };
    stream.keepaliveTimer.unref();
    this.streamsByKey.set(key, stream);
    this.streamsById.set(streamId, stream);
  }

  private keepaliveStream(key: string, streamId: string) {
    const stream = this.streamsByKey.get(key);
    if (!stream || stream.streamId !== streamId) return;
    const task = this.loadTask(stream.taskId);
    const eligible = !this.closed &&
      this.hasOpenViewer(stream.taskId, stream.deviceId) &&
      !!task &&
      isEligibleTaskStatus(String(task.status), task.ended_at) &&
      this.gateway.supportsComputerPreview(stream.deviceId);
    if (!eligible) {
      this.stopStream(stream, true);
      return;
    }
    if (!this.gateway.sendComputerPreview(stream.deviceId, stream.streamId, true)) {
      this.stopStream(stream, false);
    }
  }

  private stopStream(stream: ActiveStream, notifyDevice: boolean) {
    if (this.streamsByKey.get(stream.key) !== stream) return;
    clearInterval(stream.keepaliveTimer);
    stream.lastFrame = undefined;
    this.streamsByKey.delete(stream.key);
    this.streamsById.delete(stream.streamId);
    if (notifyDevice) this.gateway.sendComputerPreview(stream.deviceId, stream.streamId, false);
  }

  private stopStreamsForTask(taskId: string, notifyDevice: boolean) {
    for (const stream of Array.from(this.streamsByKey.values())) {
      if (stream.taskId === taskId) this.stopStream(stream, notifyDevice);
    }
  }

  deviceOnline(deviceId: string, supported: boolean) {
    if (this.closed) return;
    const viewers = Array.from(this.viewers).filter((viewer) => viewer.deviceId === deviceId);
    const deviceName = this.deviceName(deviceId);
    if (!supported) {
      for (const stream of Array.from(this.streamsByKey.values())) {
        if (stream.deviceId === deviceId) this.stopStream(stream, true);
      }
      for (const viewer of viewers) {
        if (!this.viewers.has(viewer) || viewer.ws.readyState !== WebSocket.OPEN) continue;
        if (viewer.status !== "unsupported") {
          viewer.status = "unsupported";
          viewer.lastApp = undefined;
          viewer.lastTitle = undefined;
          viewer.lastPauseReason = undefined;
          this.sendJson(viewer, {
            type: "state",
            taskId: viewer.taskId,
            status: "unsupported",
            deviceId,
            ...(deviceName ? { deviceName } : {}),
          });
        }
      }
      return;
    }
    for (const viewer of viewers) {
      if (!this.viewers.has(viewer) || viewer.ws.readyState !== WebSocket.OPEN) continue;
      if (viewer.status === "unsupported") {
        viewer.status = "waiting";
        this.sendJson(viewer, {
          type: "state",
          taskId: viewer.taskId,
          status: "waiting",
          deviceId,
          ...(deviceName ? { deviceName } : {}),
        });
      }
      this.syncStream(viewer.taskId, deviceId);
    }
  }

  deviceOffline(deviceId: string) {
    for (const stream of Array.from(this.streamsByKey.values())) {
      if (stream.deviceId === deviceId) this.stopStream(stream, false);
    }
    for (const viewer of Array.from(this.viewers)) {
      if (viewer.deviceId === deviceId) this.endViewer(viewer, "device_offline");
    }
  }

  onFrame(deviceId: string, frame: ComputerFrameMessage, jpegBytes?: Uint8Array) {
    if (this.closed) return;
    const stream = this.streamsById.get(frame.streamId);
    if (!stream || stream.deviceId !== deviceId) return;

    const task = this.loadTask(stream.taskId);
    if (!task || !isEligibleTaskStatus(String(task.status), task.ended_at)) {
      const reason = task ? endReasonForTask(String(task.status)) : "not_found";
      this.stopStream(stream, true);
      if (reason) this.endTaskViewers(stream.taskId, reason);
      return;
    }
    if (this.taskIdForCall(frame.callId) !== stream.taskId) return;

    const viewers = this.openViewersFor(stream.taskId, deviceId);
    if (viewers.length === 0) {
      this.stopStream(stream, true);
      return;
    }

    const deviceName = this.deviceName(deviceId);
    const app = frame.window.app;
    const title = frame.window.title;

    if (jpegBytes) {
      stream.pausedReason = undefined;
      const encoded = encodeViewerFrame({
        seq: frame.seq,
        width: frame.width,
        height: frame.height,
        capturedAt: frame.capturedAt,
        jpeg: jpegBytes,
      });
      stream.lastFrame = { encoded, app, title, callId: frame.callId };
      for (const viewer of viewers) {
        if (viewer.ws.readyState !== WebSocket.OPEN) continue;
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
            taskId: stream.taskId,
            status: "live",
            deviceId,
            ...(deviceName ? { deviceName } : {}),
            ...(app !== undefined ? { app } : {}),
            ...(title !== undefined ? { title } : {}),
          });
        }
        if (viewer.ws.readyState === WebSocket.OPEN) {
          viewer.ws.send(encoded, { binary: true });
        }
      }
      return;
    }

    for (const viewer of viewers) {
      if (viewer.ws.readyState !== WebSocket.OPEN) continue;
      if (viewer.ws.bufferedAmount > PREVIEW_MAX_BUFFERED_BYTES) {
        this.droppedBackpressureFrames++;
        continue;
      }
      if (viewer.status === "live" && (viewer.lastApp !== app || viewer.lastTitle !== title)) {
        viewer.lastApp = app;
        viewer.lastTitle = title;
        this.sendJson(viewer, {
          type: "state",
          taskId: stream.taskId,
          status: "live",
          deviceId,
          ...(deviceName ? { deviceName } : {}),
          ...(app !== undefined ? { app } : {}),
          ...(title !== undefined ? { title } : {}),
        });
      }
      this.sendJson(viewer, { type: "tick", capturedAt: frame.capturedAt });
    }
  }

  onPaused(deviceId: string, paused: ComputerPreviewPausedMessage) {
    if (this.closed) return;
    const stream = this.streamsById.get(paused.streamId);
    if (!stream || stream.deviceId !== deviceId) return;

    const task = this.loadTask(stream.taskId);
    if (!task || !isEligibleTaskStatus(String(task.status), task.ended_at)) {
      const reason = task ? endReasonForTask(String(task.status)) : "not_found";
      this.stopStream(stream, true);
      if (reason) this.endTaskViewers(stream.taskId, reason);
      return;
    }
    if (paused.callId !== undefined && this.taskIdForCall(paused.callId) !== stream.taskId) return;

    const viewers = this.openViewersFor(stream.taskId, deviceId);
    if (viewers.length === 0) {
      this.stopStream(stream, true);
      return;
    }

    stream.pausedReason = paused.reason;
    stream.lastFrame = undefined;
    const deviceName = this.deviceName(deviceId);
    for (const viewer of viewers) {
      if (viewer.ws.readyState !== WebSocket.OPEN) continue;
      if (viewer.status === "paused" && viewer.lastPauseReason === paused.reason) continue;
      viewer.status = "paused";
      viewer.lastPauseReason = paused.reason;
      viewer.lastApp = undefined;
      viewer.lastTitle = undefined;
      this.sendJson(viewer, {
        type: "state",
        taskId: stream.taskId,
        status: "paused",
        reason: paused.reason,
        deviceId,
        ...(deviceName ? { deviceName } : {}),
      });
    }
  }

  onStep(step: ComputerStepEvent) {
    if (this.closed) return;
    this.cacheCallTask(step.callId, step.taskId);
    const stepText = summarizeComputerCall(step.args);
    const matching = Array.from(this.viewers).filter((viewer) => viewer.taskId === step.taskId);
    if (matching.length === 0) return;

    const deviceName = this.deviceName(step.deviceId);
    for (const viewer of matching) {
      if (!this.viewers.has(viewer) || viewer.ws.readyState !== WebSocket.OPEN) continue;
      if (viewer.deviceId !== step.deviceId) {
        const previousDeviceId = viewer.deviceId;
        viewer.deviceId = step.deviceId;
        if (previousDeviceId) this.syncStream(viewer.taskId, previousDeviceId);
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
            deviceId: step.deviceId,
            ...(deviceName ? { deviceName } : {}),
          });
        } else {
          viewer.status = "waiting";
          viewer.lastApp = undefined;
          viewer.lastTitle = undefined;
          viewer.lastPauseReason = undefined;
          this.sendJson(viewer, {
            type: "state",
            taskId: viewer.taskId,
            status: "waiting",
            deviceId: step.deviceId,
            ...(deviceName ? { deviceName } : {}),
          });
        }
      }
      this.sendJson(viewer, {
        type: "step",
        callId: step.callId,
        text: stepText,
        status: step.status,
        at: step.at,
        ...(step.pointer ? { pointer: step.pointer } : {}),
      });
    }
    this.syncStream(step.taskId, step.deviceId);
  }

  onTaskCancelled(taskId: string) {
    this.stopStreamsForTask(taskId, true);
    this.endTaskViewers(taskId, "cancelled");
  }

  onTaskSettled(taskId: string) {
    const task = this.loadTask(taskId);
    const reason = task ? (endReasonForTask(String(task.status)) ?? "finished") : "finished";
    this.stopStreamsForTask(taskId, true);
    this.endTaskViewers(taskId, reason);
  }

  closeSession(sessionId: string, temporary = false) {
    const code = temporary ? 1013 : 4401;
    for (const viewer of Array.from(this.viewers)) {
      if (viewer.sessionId === sessionId) this.endViewer(viewer, "session_lost", code);
    }
  }

  private pingTick() {
    const at = Date.now();
    for (const viewer of Array.from(this.viewers)) {
      if (at - viewer.lastSeen > this.pongTimeoutMs) {
        viewer.ws.terminate();
        continue;
      }
      if (viewer.ws.readyState === WebSocket.OPEN) viewer.ws.ping();
    }
  }

  private triggerRecheck() {
    if (this.closed || this.rechecking) return;
    if (this.viewers.size === 0 && this.streamsByKey.size === 0) return;
    this.rechecking = true;
    void this.recheck().finally(() => { this.rechecking = false; });
  }

  private async recheck() {
    const at = Date.now();
    if (at - this.lastReauth >= this.reauthMs && this.viewers.size > 0) {
      this.lastReauth = at;
      const tokens = new Set<string>();
      for (const viewer of this.viewers) tokens.add(viewer.token);
      for (const token of tokens) {
        if (this.closed) return;
        const auth = await this.options.authorize(token).catch(() => ({ ok: false, status: 503 } as const));
        if (auth.ok) continue;
        const code = auth.status === 503 ? 1013 : 4401;
        for (const viewer of Array.from(this.viewers)) {
          if (viewer.token === token) this.endViewer(viewer, "session_lost", code);
        }
      }
    }
    if (this.closed) return;

    for (const viewer of Array.from(this.viewers)) {
      if (!this.viewers.has(viewer)) continue;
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
      if (latestDeviceId && latestDeviceId !== viewer.deviceId) {
        const previousDeviceId = viewer.deviceId;
        viewer.deviceId = latestDeviceId;
        deviceChanged = true;
        if (previousDeviceId) this.syncStream(viewer.taskId, previousDeviceId);
      }

      if (!viewer.deviceId) continue;
      if (!this.gateway.isOnline(viewer.deviceId)) {
        this.endViewer(viewer, "device_offline");
        continue;
      }
      const deviceName = this.deviceName(viewer.deviceId);
      if (!this.gateway.supportsComputerPreview(viewer.deviceId)) {
        if (viewer.status !== "unsupported" || deviceChanged) {
          viewer.status = "unsupported";
          viewer.lastApp = undefined;
          viewer.lastTitle = undefined;
          viewer.lastPauseReason = undefined;
          this.sendJson(viewer, {
            type: "state",
            taskId: viewer.taskId,
            status: "unsupported",
            deviceId: viewer.deviceId,
            ...(deviceName ? { deviceName } : {}),
          });
        }
        this.syncStream(viewer.taskId, viewer.deviceId);
      } else {
        if (viewer.status === "unsupported" || deviceChanged) {
          viewer.status = "waiting";
          viewer.lastApp = undefined;
          viewer.lastTitle = undefined;
          viewer.lastPauseReason = undefined;
          this.sendJson(viewer, {
            type: "state",
            taskId: viewer.taskId,
            status: "waiting",
            deviceId: viewer.deviceId,
            ...(deviceName ? { deviceName } : {}),
          });
        }
        this.syncStream(viewer.taskId, viewer.deviceId);
      }
    }

    for (const stream of Array.from(this.streamsByKey.values())) {
      this.syncStream(stream.taskId, stream.deviceId);
    }
  }

  close() {
    this.closed = true;
    clearInterval(this.recheckTimer);
    clearInterval(this.pingTimer);
    for (const stream of Array.from(this.streamsByKey.values())) this.stopStream(stream, true);
    for (const viewer of Array.from(this.viewers)) {
      viewer.ws.terminate();
      this.viewers.delete(viewer);
    }
    this.callTaskCache.clear();
    this.wss.close();
  }
}
