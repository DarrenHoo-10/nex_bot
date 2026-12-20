import {
  COMPUTER_STREAM_PATH,
  PREVIEW_MAX_JPEG_BYTES,
  VIEWER_FRAME_HEADER_BYTES,
  VIEWER_FRAME_KIND,
  decodeViewerFrame,
  normalizeComputerDevicePlatform,
  parseComputerPointer,
  type ComputerPreviewPauseReason,
  type ViewerClientMessage,
  type ViewerEndReason,
  type ViewerFrame,
  type ViewerMessage,
  type ViewerStatus,
} from "../../../shared/computer-preview";
import {
  CLOSE_TRY_AGAIN,
  CLOSE_UNAUTHORIZED,
  type ComputerPreviewLinkPhase,
  type ComputerPreviewStepStatus,
} from "./state";

export const PING_INTERVAL_MS = 15_000;
export const SILENCE_TIMEOUT_MS = 35_000;
export const RECONNECT_MIN_MS = 500;
export const RECONNECT_MAX_MS = 5_000;
export const RECONNECT_JITTER = 0.15;

const OPEN = 1;
const PING_PAYLOAD = JSON.stringify({ type: "ping" } satisfies ViewerClientMessage);
const RESYNC_PAYLOAD = JSON.stringify({ type: "resync" } satisfies ViewerClientMessage);
const VIEWER_STATUSES = new Set<ViewerStatus>(["waiting", "live", "paused", "unsupported", "ended"]);
const STEP_STATUSES = new Set<ComputerPreviewStepStatus>(["running", "done", "failed", "unknown"]);

export interface SocketLike {
  binaryType: string;
  readyState: number;
  onopen: ((event: unknown) => void) | null;
  onmessage: ((event: { data: unknown }) => void) | null;
  onclose: ((event: { code: number }) => void) | null;
  onerror: ((event: unknown) => void) | null;
  send(data: string): void;
  close(code?: number, reason?: string): void;
}

export interface StreamTimers {
  setTimeout: (fn: () => void, ms: number) => unknown;
  clearTimeout: (handle: unknown) => void;
  setInterval: (fn: () => void, ms: number) => unknown;
  clearInterval: (handle: unknown) => void;
}

export type ComputerPreviewStreamEvent =
  | { type: "link"; phase: ComputerPreviewLinkPhase; code?: number }
  | { type: "message"; message: ViewerMessage }
  | { type: "frame"; frame: ViewerFrame }
  | { type: "frame_invalid" };

export type SessionCheckResult = "ok" | "unauthorized" | "error";

export interface ComputerPreviewStreamOptions {
  taskId: string;
  url?: string;
  createSocket?: (url: string) => SocketLike;
  timers?: StreamTimers;
  shouldReconnect?: () => boolean;
  random?: () => number;
  checkSession?: () => Promise<SessionCheckResult>;
}

const defaultTimers: StreamTimers = {
  setTimeout: (fn, ms) => globalThis.setTimeout(fn, ms),
  clearTimeout: (handle) => globalThis.clearTimeout(handle as ReturnType<typeof setTimeout>),
  setInterval: (fn, ms) => globalThis.setInterval(fn, ms),
  clearInterval: (handle) => globalThis.clearInterval(handle as ReturnType<typeof setInterval>),
};

export function isComputerPreviewSupported(): boolean {
  if (typeof window === "undefined") return true;
  const host = (window as unknown as { nex?: { platform?: string } }).nex;
  return host?.platform !== "android";
}

export function computerStreamUrl(
  taskId: string,
  loc?: Pick<Location, "protocol" | "host">,
): string {
  const target = loc ?? (typeof location !== "undefined" ? location : undefined);
  const protocol = target?.protocol === "https:" ? "wss:" : "ws:";
  const host = target?.host || "localhost";
  return `${protocol}//${host}${COMPUTER_STREAM_PATH}?taskId=${encodeURIComponent(taskId)}`;
}

/** 重连退避：从 0.5 秒翻倍到 5 秒，叠加不超过 15% 的抖动并限幅在 [500ms, 5000ms]。 */
export function reconnectDelay(attempt: number, random = 0): number {
  const safeAttempt = Math.max(0, Math.min(attempt, 10));
  const base = Math.min(RECONNECT_MAX_MS, RECONNECT_MIN_MS * 2 ** safeAttempt);
  const clamped = Math.max(0, Math.min(1, random));
  const jittered = Math.round(base * (1 + RECONNECT_JITTER * clamped));
  return Math.min(RECONNECT_MAX_MS, Math.max(RECONNECT_MIN_MS, jittered));
}

export function parseViewerMessage(raw: unknown): ViewerMessage | null {
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) return null;
  const record = raw as Record<string, unknown>;
  switch (record.type) {
    case "pong":
      return { type: "pong" };
    case "tick": {
      if (typeof record.capturedAt !== "number" || !Number.isFinite(record.capturedAt)) return null;
      return { type: "tick", capturedAt: record.capturedAt };
    }
    case "state": {
      if (typeof record.taskId !== "string") return null;
      if (typeof record.status !== "string" || !VIEWER_STATUSES.has(record.status as ViewerStatus)) {
        return null;
      }
      const message: Extract<ViewerMessage, { type: "state" }> = {
        type: "state",
        taskId: record.taskId,
        status: record.status as ViewerStatus,
      };
      if (typeof record.reason === "string") {
        message.reason = record.reason as ComputerPreviewPauseReason | ViewerEndReason;
      }
      if (typeof record.deviceId === "string") message.deviceId = record.deviceId;
      if (typeof record.deviceName === "string") message.deviceName = record.deviceName;
      const devicePlatform = normalizeComputerDevicePlatform(record.devicePlatform);
      if (devicePlatform) message.devicePlatform = devicePlatform;
      if (typeof record.app === "string") message.app = record.app;
      if (typeof record.title === "string") message.title = record.title;
      return message;
    }
    case "step": {
      if (
        typeof record.callId !== "string" ||
        typeof record.text !== "string" ||
        typeof record.status !== "string" ||
        typeof record.at !== "number" ||
        !Number.isFinite(record.at)
      ) {
        return null;
      }
      const status: ComputerPreviewStepStatus = STEP_STATUSES.has(record.status as ComputerPreviewStepStatus)
        ? (record.status as ComputerPreviewStepStatus)
        : "unknown";
      const pointer = parseComputerPointer(record.pointer);
      return {
        type: "step",
        callId: record.callId,
        text: record.text,
        status,
        at: record.at,
        ...(pointer ? { pointer } : {}),
      };
    }
    default:
      return null;
  }
}

function createDefaultSocket(url: string): SocketLike {
  return new WebSocket(url) as unknown as SocketLike;
}

export class ComputerPreviewStream {
  private socket: SocketLike | null = null;
  private listeners = new Set<(event: ComputerPreviewStreamEvent) => void>();
  private running = false;
  private endedByServer = false;
  private opened = false;
  private dropGeneration = 0;
  private attempt = 0;
  private currentPhase: ComputerPreviewLinkPhase = "idle";
  private reconnectTimer: unknown = undefined;
  private pingTimer: unknown = undefined;
  private silenceTimer: unknown = undefined;

  private readonly taskId: string;
  private readonly url: string | undefined;
  private readonly createSocket: (url: string) => SocketLike;
  private readonly timers: StreamTimers;
  private readonly shouldReconnect: () => boolean;
  private readonly random: () => number;
  private readonly checkSession: (() => Promise<SessionCheckResult>) | undefined;

  constructor(options: ComputerPreviewStreamOptions) {
    this.taskId = options.taskId;
    this.url = options.url;
    this.createSocket = options.createSocket ?? createDefaultSocket;
    this.timers = options.timers ?? defaultTimers;
    this.shouldReconnect = options.shouldReconnect ?? (() => true);
    this.random = options.random ?? Math.random;
    this.checkSession = options.checkSession;
  }

  get phase(): ComputerPreviewLinkPhase {
    return this.currentPhase;
  }

  get ended(): boolean {
    return this.endedByServer;
  }

  on(listener: (event: ComputerPreviewStreamEvent) => void): () => void {
    this.listeners.add(listener);
    return () => {
      this.listeners.delete(listener);
    };
  }

  start(): void {
    if (this.running || this.endedByServer) return;
    this.running = true;
    this.dropGeneration += 1;
    this.attempt = 0;
    this.connect("connecting");
  }

  stop(): void {
    this.running = false;
    this.dropGeneration += 1;
    this.clearAllTimers();
    this.closeActiveSocket(1000);
    if (this.currentPhase !== "closed") {
      this.setPhase("closed", 1000);
    }
  }

  requestResync(): boolean {
    if (!this.running || this.endedByServer || this.socket?.readyState !== OPEN) return false;
    try {
      this.socket.send(RESYNC_PAYLOAD);
      return true;
    } catch {
      return false;
    }
  }

  private emit(event: ComputerPreviewStreamEvent): void {
    for (const listener of Array.from(this.listeners)) {
      listener(event);
    }
  }

  private setPhase(phase: ComputerPreviewLinkPhase, code?: number): void {
    if (this.currentPhase === phase && code === undefined) return;
    this.currentPhase = phase;
    this.emit(code === undefined ? { type: "link", phase } : { type: "link", phase, code });
  }

  private connect(phase: ComputerPreviewLinkPhase): void {
    this.opened = false;
    this.dropGeneration += 1;
    this.setPhase(phase);
    let socket: SocketLike;
    try {
      socket = this.createSocket(this.url ?? computerStreamUrl(this.taskId));
    } catch {
      this.handleDrop(1006);
      return;
    }
    socket.binaryType = "arraybuffer";
    this.socket = socket;

    socket.onopen = () => {
      if (this.socket !== socket) return;
      this.opened = true;
      this.setPhase("open");
      this.startKeepalive(socket);
    };

    socket.onmessage = (event) => {
      if (this.socket !== socket) return;
      this.attempt = 0;
      this.resetSilenceTimer(socket);
      this.receive(event.data);
    };

    socket.onerror = () => {
      // 交由 onclose 统一驱动重连
    };

    socket.onclose = (event) => {
      if (this.socket !== socket) return;
      this.socket = null;
      this.clearKeepalive();
      if (!this.running) return;
      this.handleDrop(event.code);
    };
  }

  private receive(data: unknown): void {
    if (typeof data === "string") {
      let parsed: unknown;
      try {
        parsed = JSON.parse(data);
      } catch {
        return;
      }
      const message = parseViewerMessage(parsed);
      if (!message) return;
      if (message.type === "state" && message.status === "ended") {
        this.endedByServer = true;
        this.running = false;
        this.dropGeneration += 1;
        this.emit({ type: "message", message });
        this.clearAllTimers();
        this.closeActiveSocket(1000);
        this.setPhase("closed", 1000);
        return;
      }
      this.emit({ type: "message", message });
      return;
    }

    const bytes =
      data instanceof ArrayBuffer
        ? new Uint8Array(data)
        : ArrayBuffer.isView(data)
          ? new Uint8Array(data.buffer, data.byteOffset, data.byteLength)
          : null;
    if (!bytes || bytes.byteLength === 0 || bytes[0] !== VIEWER_FRAME_KIND) return;
    const jpegBytes = bytes.byteLength - VIEWER_FRAME_HEADER_BYTES;
    if (jpegBytes <= 0 || jpegBytes > PREVIEW_MAX_JPEG_BYTES) {
      this.emit({ type: "frame_invalid" });
      return;
    }
    const frame = decodeViewerFrame(bytes);
    if (!frame || !Number.isFinite(frame.capturedAt) || frame.jpeg.byteLength > PREVIEW_MAX_JPEG_BYTES) {
      this.emit({ type: "frame_invalid" });
      return;
    }
    this.emit({ type: "frame", frame });
  }

  private handleDrop(code: number): void {
    if (!this.running || this.endedByServer) return;
    if (code === CLOSE_UNAUTHORIZED || !this.shouldReconnect()) {
      this.running = false;
      this.clearAllTimers();
      this.setPhase("closed", code);
      return;
    }
    if (code === CLOSE_TRY_AGAIN) {
      this.scheduleReconnect(CLOSE_TRY_AGAIN);
      return;
    }
    if (!this.opened && code === 1006 && this.checkSession) {
      const check = this.checkSession;
      const generation = ++this.dropGeneration;
      this.setPhase("reconnecting");
      let pending: Promise<SessionCheckResult>;
      try {
        pending = check();
      } catch {
        this.scheduleReconnect();
        return;
      }
      void pending.then(
        (result) => {
          if (!this.running || this.endedByServer || this.dropGeneration !== generation) return;
          if (result === "unauthorized" || !this.shouldReconnect()) {
            this.running = false;
            this.clearAllTimers();
            this.setPhase("closed", result === "unauthorized" ? CLOSE_UNAUTHORIZED : code);
            return;
          }
          this.scheduleReconnect();
        },
        () => {
          if (!this.running || this.endedByServer || this.dropGeneration !== generation) return;
          if (!this.shouldReconnect()) {
            this.running = false;
            this.clearAllTimers();
            this.setPhase("closed", code);
            return;
          }
          this.scheduleReconnect();
        },
      );
      return;
    }
    this.scheduleReconnect();
  }

  private scheduleReconnect(code?: number): void {
    this.setPhase("reconnecting", code);
    this.clearReconnectTimer();
    const delay = reconnectDelay(this.attempt++, this.random());
    this.reconnectTimer = this.timers.setTimeout(() => {
      this.reconnectTimer = undefined;
      if (this.running && !this.endedByServer) {
        this.connect("reconnecting");
      }
    }, delay);
  }

  private startKeepalive(socket: SocketLike): void {
    this.clearKeepalive();
    this.pingTimer = this.timers.setInterval(() => {
      if (this.socket !== socket || socket.readyState !== OPEN) return;
      try {
        socket.send(PING_PAYLOAD);
      } catch {
        // 发送失败由静默超时或 onclose 回收
      }
    }, PING_INTERVAL_MS);
    this.resetSilenceTimer(socket);
  }

  private resetSilenceTimer(socket: SocketLike): void {
    if (this.silenceTimer !== undefined) {
      this.timers.clearTimeout(this.silenceTimer);
      this.silenceTimer = undefined;
    }
    if (this.socket !== socket || !this.running) return;
    this.silenceTimer = this.timers.setTimeout(() => {
      this.silenceTimer = undefined;
      if (this.socket !== socket) return;
      this.clearKeepalive();
      this.closeActiveSocket(4000, "silence_timeout");
      this.handleDrop(1006);
    }, SILENCE_TIMEOUT_MS);
  }

  private closeActiveSocket(code: number, reason?: string): void {
    const socket = this.socket;
    this.socket = null;
    if (!socket) return;
    socket.onopen = null;
    socket.onmessage = null;
    socket.onclose = null;
    socket.onerror = null;
    try {
      socket.close(code, reason);
    } catch {
      // socket 可能已关闭
    }
  }

  private clearKeepalive(): void {
    if (this.pingTimer !== undefined) {
      this.timers.clearInterval(this.pingTimer);
      this.pingTimer = undefined;
    }
    if (this.silenceTimer !== undefined) {
      this.timers.clearTimeout(this.silenceTimer);
      this.silenceTimer = undefined;
    }
  }

  private clearReconnectTimer(): void {
    if (this.reconnectTimer !== undefined) {
      this.timers.clearTimeout(this.reconnectTimer);
      this.reconnectTimer = undefined;
    }
  }

  private clearAllTimers(): void {
    this.clearKeepalive();
    this.clearReconnectTimer();
  }
}
