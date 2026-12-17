import { execFile, spawn, type ChildProcessByStdio } from "node:child_process";
import { once } from "node:events";
import { lstatSync, readFileSync } from "node:fs";
import { createConnection, type Socket } from "node:net";
import path from "node:path";
import type { Readable, Writable } from "node:stream";
import { setTimeout as delay } from "node:timers/promises";
import { promisify } from "node:util";
import {
  PREVIEW_MAX_JPEG_BYTES,
  isValidPreviewDimensions,
  parseJpegDimensions,
} from "../../shared/computer-preview.ts";
import type { CapturedFrame, Driver, FrameCaptureParams, NativeResult } from "./computer.ts";

const execFileAsync = promisify(execFile);
export const NEX_COMPUTER_PROTOCOL_VERSION = 1;
const PREVIEW_MAX_JPEG_BASE64_LEN = Math.ceil(PREVIEW_MAX_JPEG_BYTES / 3) * 4;
const BASE64_PATTERN = /^[A-Za-z0-9+/]+={0,2}$/;

export type NexComputerTarget =
  | { provider: "nex-computer:embedded"; binary: string }
  | { provider: "nex-computer:standalone"; socketPath: string; appPath?: string };

export interface NexComputerDriverOptions {
  /** Grace period after closing embedded stdin before sending SIGTERM for handshaked children (default 2500ms, > Swift's 2s grace). */
  embeddedGraceMs?: number;
  /** Grace period after SIGTERM before sending SIGKILL (default 500ms). */
  embeddedKillGraceMs?: number;
  /** Faster grace period used by shutdown() before SIGTERM for unhandshaked children (default 250ms). */
  shutdownGraceMs?: number;
  /** Timeout for a single frame/capture request (default 5000ms). */
  frameCaptureTimeoutMs?: number;
  /** Called whenever `supportsPreview` changes (e.g. after ping capability probe or `method_not_found` downgrade). */
  onCapabilityChange?: (supportsPreview: boolean) => void;
}

// Swift's stdio/socket server gives cancelled in-flight tasks up to 2.0s to release held input and restore focus:
// - apps/mac-computer/Sources/NexComputerCore/Server/SocketServer.swift (SocketServer.defaultShutdownTimeoutSeconds = 2.0)
// - apps/mac-computer/Sources/nex-computer/main.swift (StdioServer.shutdown(timeout: 2.0))
// Foreground focus restoration polling alone can take ~800ms (Input/InputTarget.swift).
const SWIFT_CANCEL_CLEANUP_MS = 2_000;
const EMBEDDED_CLEANUP_MARGIN_MS = 500;
const EMBEDDED_DISCONNECT_GRACE_MS = SWIFT_CANCEL_CLEANUP_MS + EMBEDDED_CLEANUP_MARGIN_MS;
const EMBEDDED_KILL_GRACE_MS = 500;
const EMBEDDED_SHUTDOWN_GRACE_MS = 250;
const SHUTDOWN_WAIT_CAP_MARGIN_MS = 500;
const FRAME_CAPTURE_TIMEOUT_MS = 5_000;

type Pending = { resolve: (result: unknown) => void; reject: (error: Error) => void };
type Channel = {
  input: Writable;
  output: Readable;
  close: (fast?: boolean) => void;
  markHandshaked?: () => void;
};
type ClosingChild = {
  isHandshaked: () => boolean;
  accelerate: () => void;
  exited: Promise<void>;
};

class SocketSecurityError extends Error {
  readonly code = "socket_security";
  constructor(message: string) {
    super(message);
  }
}

function verifySocketPath(socketPath: string) {
  if (!socketPath || socketPath.includes("\0") || !path.isAbsolute(socketPath)) {
    throw new SocketSecurityError("Invalid socket path");
  }
  if (typeof process.getuid !== "function") return;
  const uid = process.getuid();
  const dir = path.dirname(socketPath);
  let dirStat;
  try {
    dirStat = lstatSync(dir);
  } catch (error) {
    if ((error as NodeJS.ErrnoException).code === "ENOENT") throw error;
    throw new SocketSecurityError("Socket directory unavailable");
  }
  if (dirStat.isSymbolicLink() || !dirStat.isDirectory() || dirStat.uid !== uid) {
    throw new SocketSecurityError("Socket directory type or owner mismatch");
  }
  const dirMode = dirStat.mode & 0o777;
  if ((dirMode & 0o022) !== 0) {
    throw new SocketSecurityError("Socket directory is group or world writable");
  }
  if (path.basename(dir) === "nex-computer" && (dirMode & 0o077) !== 0) {
    throw new SocketSecurityError("Default socket directory must be private (0700)");
  }
  let sockStat;
  try {
    sockStat = lstatSync(socketPath);
  } catch (error) {
    if ((error as NodeJS.ErrnoException).code === "ENOENT") throw error;
    throw new SocketSecurityError("Socket path unavailable");
  }
  if (sockStat.isSymbolicLink() || !sockStat.isSocket() || sockStat.uid !== uid) {
    throw new SocketSecurityError("Socket type or owner mismatch");
  }
  if ((sockStat.mode & 0o077) !== 0) {
    throw new SocketSecurityError("Socket permissions must be private (0600)");
  }
}

async function verifyPeerProcessUid(pid: number, expectedUid: number): Promise<boolean> {
  if (process.platform === "linux") {
    try {
      const status = readFileSync(`/proc/${pid}/status`, "utf8");
      const match = /^Uid:\s+(\d+)/m.exec(status);
      return match !== null && Number(match[1]) === expectedUid;
    } catch {
      return false;
    }
  }
  if (process.platform === "darwin") {
    try {
      const { stdout } = await execFileAsync("/bin/ps", ["-o", "uid=", "-p", String(pid)], { timeout: 2_000 });
      const parsed = Number(stdout.trim());
      return Number.isSafeInteger(parsed) && parsed === expectedUid;
    } catch {
      return false;
    }
  }
  return true;
}

function isAllowedBundleId(bundleId: string): boolean {
  return bundleId === "cn.nexorai.nexbot.computer" || bundleId.startsWith("cn.nexorai.nexbot.");
}

/**
 * Sanity-checks self-reported `ping` metadata for standalone daemon connections.
 *
 * Trust boundary: pure Node.js cannot query `LOCAL_PEERPID` / `SO_PEERCRED` on Unix domain sockets,
 * so this is NOT kernel-level peer authentication. Isolation relies on `verifySocketPath`
 * (non-symlink, same UID, `0700` directory, `0600` socket) and explicit standalone opt-in in
 * `ComputerExecutor.select()` (`NEX_COMPUTER_APP` or `NEXBOT_ALLOW_STANDALONE_COMPUTER=1`).
 */
async function checkStandalonePingMetadata(pingResult: unknown, appPath: string | undefined): Promise<void> {
  if (!pingResult || typeof pingResult !== "object" || Array.isArray(pingResult)) {
    throw new SocketSecurityError("Invalid ping response");
  }
  const record = pingResult as Record<string, unknown>;
  if (record.mode !== "standalone") {
    throw new SocketSecurityError("Unexpected peer mode");
  }
  if (typeof record.pid !== "number" || !Number.isSafeInteger(record.pid) || record.pid <= 0) {
    throw new SocketSecurityError("Invalid peer pid");
  }
  if (record.bundle_id !== undefined && record.bundle_id !== null) {
    if (typeof record.bundle_id !== "string" || !isAllowedBundleId(record.bundle_id)) {
      throw new SocketSecurityError("Unexpected peer bundle_id");
    }
  } else if (process.platform === "darwin" && appPath) {
    throw new SocketSecurityError("Missing peer bundle_id");
  }
  if (typeof process.getuid === "function") {
    const ok = await verifyPeerProcessUid(record.pid, process.getuid());
    if (!ok) throw new SocketSecurityError("Peer process owner mismatch");
  }
}

export function hasFrameCaptureCapability(pingResult: unknown): boolean {
  if (!pingResult || typeof pingResult !== "object" || Array.isArray(pingResult)) return false;
  const record = pingResult as Record<string, unknown>;
  if (record.protocol_version !== NEX_COMPUTER_PROTOCOL_VERSION) return false;
  if (!Array.isArray(record.capabilities)) return false;
  return record.capabilities.includes("frame/capture");
}

export function validateFrameCaptureParams(params: FrameCaptureParams): Record<string, unknown> {
  if (
    !Number.isSafeInteger(params.pid) || params.pid <= 0 ||
    !Number.isSafeInteger(params.windowId) || params.windowId <= 0
  ) {
    throw Object.assign(new Error("captureFrame requires positive integer pid and windowId"), {
      code: "invalid_arguments",
    });
  }
  const wireParams: Record<string, unknown> = {
    pid: params.pid,
    window_id: params.windowId,
  };
  if (params.maxDimension !== undefined) {
    if (!Number.isSafeInteger(params.maxDimension) || params.maxDimension < 1) {
      throw Object.assign(new Error("captureFrame maxDimension must be a positive integer"), {
        code: "invalid_arguments",
      });
    }
    wireParams.max_dimension = params.maxDimension;
  }
  if (params.quality !== undefined) {
    if (typeof params.quality !== "number" || !Number.isFinite(params.quality) || params.quality <= 0 || params.quality > 1) {
      throw Object.assign(new Error("captureFrame quality must be in (0, 1]"), {
        code: "invalid_arguments",
      });
    }
    wireParams.quality = params.quality;
  }
  if (params.previousHash !== undefined && params.previousHash !== "") {
    if (typeof params.previousHash !== "string" || params.previousHash.length > 256) {
      throw Object.assign(new Error("captureFrame previousHash is invalid"), {
        code: "invalid_arguments",
      });
    }
    wireParams.previous_hash = params.previousHash;
  }
  if (params.generation !== undefined) {
    if (!Number.isSafeInteger(params.generation) || params.generation < 1) {
      throw Object.assign(new Error("captureFrame generation must be a positive integer"), {
        code: "invalid_arguments",
      });
    }
    wireParams.generation = params.generation;
  }
  return wireParams;
}

async function dial(socketPath: string, signal: AbortSignal): Promise<Socket> {
  signal.throwIfAborted();
  verifySocketPath(socketPath);
  const socket = createConnection(socketPath);
  try {
    await once(socket, "connect", { signal });
    return socket;
  } catch (error) {
    socket.destroy();
    throw error;
  }
}

async function standalone(socketPath: string, appPath: string | undefined, signal: AbortSignal) {
  try {
    return await dial(socketPath, signal);
  } catch (error) {
    if (error instanceof SocketSecurityError || !appPath || signal.aborted) throw error;
  }
  // LaunchServices gives the standalone app its own macOS permission identity. `-n` because a running
  // NexComputer instance (e.g. on another socket) would otherwise just be activated and `serve` dropped;
  // a duplicate on a live default socket exits on its own.
  const launcher = spawn("/usr/bin/open", ["-n", "-g", "-a", appPath, "--args", "serve"], { stdio: "ignore", signal });
  const [code] = await once(launcher, "exit");
  if (code !== 0) throw new Error("NexComputer launch failed");
  for (;;) {
    try {
      return await dial(socketPath, signal);
    } catch (error) {
      if (error instanceof SocketSecurityError) throw error;
      await delay(100, undefined, { signal });
    }
  }
}

function nativeResult(value: unknown): NativeResult {
  if (!value || typeof value !== "object") throw new Error("Invalid NexComputer result");
  const { images, ...result } = value as {
    images: NativeResult["images"]; text: string; structured: unknown;
    isError: boolean; errorCode: string | null; completion: number;
  };
  if (typeof result.text !== "string" || typeof result.isError !== "boolean" ||
      ![1, 2].includes(result.completion) || (result.errorCode != null && typeof result.errorCode !== "string") ||
      !Array.isArray(images) || !images.every((image) => typeof image?.mimeType === "string" && typeof image.dataBase64 === "string")) {
    throw new Error("Invalid NexComputer result");
  }
  return {
    text: result.text,
    images,
    structuredJson: result.structured == null ? undefined : JSON.stringify(result.structured),
    isError: result.isError,
    errorCode: result.errorCode ?? undefined,
    rawJson: JSON.stringify(result),
    action: { completion: result.completion },
  };
}

export function frameResult(value: unknown, label = "NexComputer"): CapturedFrame {
  if (!value || typeof value !== "object" || Array.isArray(value)) {
    throw Object.assign(new Error(`Invalid ${label} frame result`), { code: "internal_error" });
  }
  const raw = value as {
    hash?: unknown;
    unchanged?: unknown;
    width?: unknown;
    height?: unknown;
    frame?: unknown;
    captured_at?: unknown;
    mime_type?: unknown;
    jpeg?: unknown;
  };
  const frame = raw.frame && typeof raw.frame === "object" && !Array.isArray(raw.frame)
    ? (raw.frame as { x?: unknown; y?: unknown; width?: unknown; height?: unknown })
    : undefined;
  if (
    typeof raw.hash !== "string" || raw.hash.length === 0 || raw.hash.length > 256 ||
    typeof raw.unchanged !== "boolean" ||
    !isValidPreviewDimensions(raw.width, raw.height) ||
    typeof raw.captured_at !== "number" || !Number.isFinite(raw.captured_at) || raw.captured_at < 0 ||
    !frame ||
    typeof frame.x !== "number" || !Number.isFinite(frame.x) ||
    typeof frame.y !== "number" || !Number.isFinite(frame.y) ||
    typeof frame.width !== "number" || !Number.isFinite(frame.width) || frame.width <= 0 ||
    typeof frame.height !== "number" || !Number.isFinite(frame.height) || frame.height <= 0 ||
    (raw.mime_type !== undefined && raw.mime_type !== "image/jpeg") ||
    (raw.jpeg !== undefined && typeof raw.jpeg !== "string") ||
    (!raw.unchanged && (typeof raw.jpeg !== "string" || raw.jpeg.length === 0))
  ) {
    throw Object.assign(new Error(`Invalid ${label} frame result`), { code: "internal_error" });
  }
  if (typeof raw.jpeg === "string" && !raw.unchanged) {
    if (
      raw.jpeg.length > PREVIEW_MAX_JPEG_BASE64_LEN ||
      raw.jpeg.length % 4 === 1 ||
      (raw.jpeg.includes("=") && raw.jpeg.length % 4 !== 0) ||
      !BASE64_PATTERN.test(raw.jpeg)
    ) {
      throw Object.assign(new Error(`Invalid ${label} frame JPEG encoding`), { code: "internal_error" });
    }
    const decoded = Buffer.from(raw.jpeg, "base64");
    if (decoded.byteLength === 0 || decoded.byteLength > PREVIEW_MAX_JPEG_BYTES) {
      throw Object.assign(new Error(`Invalid ${label} frame JPEG size`), { code: "internal_error" });
    }
    const dims = parseJpegDimensions(new Uint8Array(decoded.buffer, decoded.byteOffset, decoded.byteLength));
    if (!dims || dims.width !== raw.width || dims.height !== raw.height) {
      throw Object.assign(new Error(`Invalid ${label} frame JPEG dimensions`), { code: "internal_error" });
    }
  }
  return {
    hash: raw.hash,
    unchanged: raw.unchanged,
    width: raw.width,
    height: raw.height as number,
    frame: { x: frame.x, y: frame.y, width: frame.width, height: frame.height },
    capturedAt: raw.captured_at,
    ...(typeof raw.mime_type === "string" ? { mimeType: raw.mime_type } : {}),
    ...(typeof raw.jpeg === "string" && !raw.unchanged ? { jpeg: raw.jpeg } : {}),
  };
}

export class NexComputerDriver implements Driver {
  private previewSupported = false;
  private readonly stopped = new AbortController();
  private readonly pending = new Map<number, Pending>();
  private readonly closingChildren = new Set<ClosingChild>();
  private nextId = 0;
  private channel?: Channel;
  private opening?: Promise<void>;

  private readonly target: NexComputerTarget;
  private readonly embeddedGraceMs: number;
  private readonly embeddedKillGraceMs: number;
  private readonly shutdownGraceMs: number;
  private readonly frameCaptureTimeoutMs: number;
  private readonly onCapabilityChange?: (supportsPreview: boolean) => void;

  constructor(target: NexComputerTarget, options: NexComputerDriverOptions = {}) {
    this.target = target;
    this.embeddedGraceMs = Math.max(0, options.embeddedGraceMs ?? EMBEDDED_DISCONNECT_GRACE_MS);
    this.embeddedKillGraceMs = Math.max(0, options.embeddedKillGraceMs ?? EMBEDDED_KILL_GRACE_MS);
    this.shutdownGraceMs = Math.max(0, options.shutdownGraceMs ?? EMBEDDED_SHUTDOWN_GRACE_MS);
    this.frameCaptureTimeoutMs = Math.max(1, options.frameCaptureTimeoutMs ?? FRAME_CAPTURE_TIMEOUT_MS);
    this.onCapabilityChange = options.onCapabilityChange;
  }

  get supportsPreview(): boolean {
    return this.previewSupported;
  }

  private setPreviewSupported(supported: boolean) {
    if (this.previewSupported === supported) return;
    this.previewSupported = supported;
    this.onCapabilityChange?.(supported);
  }

  private createEmbeddedChannel(child: ChildProcessByStdio<Writable, Readable, null>): Channel {
    let finished = child.exitCode !== null || child.signalCode !== null;
    let handshaked = false;
    let termTimer: NodeJS.Timeout | undefined;
    let killTimer: NodeJS.Timeout | undefined;
    let closing = false;
    let accelerated = false;
    let termSent = false;
    let resolveExited!: () => void;
    const exited = new Promise<void>((resolve) => { resolveExited = resolve; });

    const clearTimers = () => {
      clearTimeout(termTimer);
      termTimer = undefined;
      clearTimeout(killTimer);
      killTimer = undefined;
    };

    const sendSignal = (sig: NodeJS.Signals) => {
      if (finished || child.exitCode !== null || child.signalCode !== null) return;
      try {
        child.kill(sig);
      } catch {
        // Ignore ESRCH / already-exited child.
      }
    };

    const armEscalation = (delayMs: number) => {
      if (finished || child.exitCode !== null || child.signalCode !== null || termSent) return;
      clearTimeout(termTimer);
      const fireTerm = () => {
        termTimer = undefined;
        if (finished || child.exitCode !== null || child.signalCode !== null) return;
        termSent = true;
        sendSignal("SIGTERM");
        clearTimeout(killTimer);
        killTimer = setTimeout(() => {
          killTimer = undefined;
          sendSignal("SIGKILL");
        }, this.embeddedKillGraceMs);
        killTimer.unref();
      };
      if (delayMs <= 0) {
        fireTerm();
      } else {
        termTimer = setTimeout(fireTerm, delayMs);
        termTimer.unref();
      }
    };

    let handle!: ClosingChild;

    const markFinished = () => {
      if (finished) return;
      finished = true;
      clearTimers();
      this.closingChildren.delete(handle);
      resolveExited();
    };

    const close = (fast = false) => {
      try { child.stdin.end(); } catch { /* ignore */ }
      try { child.stdout.destroy(); } catch { /* ignore */ }
      if (finished || child.exitCode !== null || child.signalCode !== null) {
        markFinished();
        return;
      }
      child.unref();
      this.closingChildren.add(handle);
      // Only accelerate children that never completed handshake (no active input/focus to restore);
      // handshaked children keep embeddedGraceMs (> Swift's 2s cleanup) before SIGTERM/SIGKILL.
      const useFast = fast && !handshaked;
      if (useFast) {
        if (!accelerated) {
          accelerated = true;
          closing = true;
          armEscalation(this.shutdownGraceMs);
        }
      } else if (!closing) {
        closing = true;
        armEscalation(this.embeddedGraceMs);
      }
    };

    handle = {
      isHandshaked: () => handshaked,
      accelerate: () => close(true),
      exited,
    };

    if (finished) {
      resolveExited();
    } else {
      child.once("exit", markFinished);
      child.once("error", markFinished);
    }

    return {
      input: child.stdin,
      output: child.stdout,
      close,
      markHandshaked: () => { handshaked = true; },
    };
  }

  async connect(): Promise<void> {
    if (this.stopped.signal.aborted) throw new Error("NexComputer is closed");
    if (this.opening) return this.opening;
    if (this.channel) return;
    this.opening = this.open().finally(() => { this.opening = undefined; });
    return this.opening;
  }

  private async open() {
    const signal = AbortSignal.any([this.stopped.signal, AbortSignal.timeout(8_000)]);
    try {
      let openedChannel: Channel;
      if (this.target.provider === "nex-computer:embedded") {
        const child = spawn(this.target.binary, ["stdio"], { stdio: ["pipe", "pipe", "ignore"] });
        openedChannel = this.createEmbeddedChannel(child);
        const disconnect = this.attach(openedChannel);
        child.once("error", disconnect);
        child.once("exit", disconnect);
      } else {
        const socket = await standalone(this.target.socketPath, this.target.appPath, signal);
        openedChannel = { input: socket, output: socket, close: () => socket.destroy() };
        this.attach(openedChannel);
      }
      const pingResult = await this.request("ping", {}, signal);
      if (this.target.provider === "nex-computer:standalone") {
        await checkStandalonePingMetadata(pingResult, this.target.appPath);
      }
      if (!this.stopped.signal.aborted && this.channel === openedChannel) {
        openedChannel.markHandshaked?.();
        this.setPreviewSupported(hasFrameCaptureCapability(pingResult));
      }
    } catch {
      // Never include paths, stderr or peer-provided messages in fallback logs.
      const error = new Error(signal.aborted ? "NexComputer connection timed out or stopped" : "NexComputer connection failed");
      this.disconnect(error, true);
      throw error;
    }
  }

  private attach(channel: Channel) {
    this.channel = channel;
    const disconnect = () => {
      if (this.channel === channel) this.disconnect(new Error("NexComputer disconnected"));
    };
    for (const stream of new Set([channel.input, channel.output])) stream.on("error", disconnect);
    channel.output.once("end", disconnect);
    channel.output.once("close", disconnect);
    let buffer = "";
    channel.output.setEncoding("utf8").on("data", (chunk: string) => {
      if (this.channel !== channel) return;
      let start = buffer.length;
      buffer += chunk;
      let newline: number;
      while ((newline = buffer.indexOf("\n", start)) !== -1) {
        const line = buffer.slice(0, newline);
        buffer = buffer.slice(newline + 1);
        start = 0;
        if (!line.trim()) continue;
        try {
          const { id, result, error } = JSON.parse(line);
          const pending = this.pending.get(id);
          if (!pending) continue; // Aborted or already answered.
          this.pending.delete(id);
          if (error) pending.reject(Object.assign(new Error(error.message), { code: error.code }));
          else if (result === undefined) pending.reject(new Error("Invalid NexComputer response"));
          else pending.resolve(result);
        } catch {
          disconnect();
          return;
        }
      }
      if (buffer.length > 16 * 1024 * 1024) disconnect();
    });
    return disconnect;
  }

  private disconnect(error: Error, fast = false) {
    const channel = this.channel;
    this.channel = undefined;
    this.setPreviewSupported(false);
    for (const pending of this.pending.values()) pending.reject(error);
    this.pending.clear();
    channel?.close(fast);
  }

  private sendCancel(targetId: number, channel: Channel) {
    if (this.stopped.signal.aborted || this.channel !== channel) return;
    const cancelId = ++this.nextId;
    try {
      channel.input.write(JSON.stringify({ id: cancelId, method: "cancel", params: { id: targetId } }) + "\n");
    } catch {
      // Fire-and-forget: ignore write failures on a closing channel.
    }
  }

  private async request(
    method: "ping" | "tools/list" | "tools/call" | "frame/capture",
    params: object,
    signal: AbortSignal,
  ) {
    if (signal.aborted) throw new Error("NexComputer request aborted");
    let id: number | undefined;
    let sentChannel: Channel | undefined;
    let abort!: () => void;
    try {
      return await new Promise<unknown>((resolve, reject) => {
        abort = () => {
          if (id !== undefined) {
            this.pending.delete(id);
            if ((method === "tools/call" || method === "frame/capture") && sentChannel) {
              this.sendCancel(id, sentChannel);
            }
          }
          reject(new Error("NexComputer request aborted"));
        };
        signal.addEventListener("abort", abort, { once: true });
        // A canceled call waiting for startup must never be sent. A call already
        // written to a failed channel must never be retried on a new one.
        const send = () => {
          if (signal.aborted) return;
          if (!this.channel) throw new Error("NexComputer disconnected");
          if (method === "frame/capture" && !this.previewSupported) {
            throw Object.assign(new Error("NexComputer does not support frame/capture"), { code: "unsupported" });
          }
          sentChannel = this.channel;
          id = ++this.nextId;
          this.pending.set(id, { resolve, reject });
          sentChannel.input.write(JSON.stringify({ id, method, params }) + "\n");
        };
        if (method === "ping") send();
        else void this.connect().then(send).catch(reject);
      });
    } finally {
      signal.removeEventListener("abort", abort);
      if (id !== undefined) this.pending.delete(id);
    }
  }

  async callTool(name: string, argsJson: string, { signal }: { signal: AbortSignal }) {
    const result = await this.request("tools/call", { name, arguments: JSON.parse(argsJson) }, signal);
    return nativeResult(result);
  }

  async captureFrame(params: FrameCaptureParams): Promise<CapturedFrame> {
    const wireParams = validateFrameCaptureParams(params);
    if (this.channel && !this.previewSupported) {
      throw Object.assign(new Error("NexComputer does not support frame/capture"), { code: "unsupported" });
    }
    // Always bounded: a stuck capture must not stall the preview loop, even when the caller can also cancel it.
    const timeoutSignal = AbortSignal.timeout(this.frameCaptureTimeoutMs);
    const signal = params.signal ? AbortSignal.any([params.signal, timeoutSignal]) : timeoutSignal;
    let result: unknown;
    try {
      result = await this.request("frame/capture", wireParams, signal);
    } catch (error) {
      const code = error && typeof error === "object" && "code" in error ? (error as { code?: unknown }).code : undefined;
      if (code === "method_not_found") {
        this.setPreviewSupported(false);
        throw Object.assign(new Error("NexComputer does not support frame/capture"), { code: "unsupported" });
      }
      throw error;
    }
    return frameResult(result);
  }

  async listToolsJson() {
    return JSON.stringify(await this.request("tools/list", {}, AbortSignal.timeout(30_000)));
  }

  /** Synchronously aborts any pending startup/requests and starts closing the active channel. */
  beginShutdown() {
    this.stopped.abort();
    this.previewSupported = false;
    this.disconnect(new Error("NexComputer is closed"), true);
  }

  async shutdown() {
    this.beginShutdown();
    await this.opening?.catch(() => {});
    const pending = Array.from(this.closingChildren);
    for (const child of pending) child.accelerate();
    if (pending.length > 0) {
      const hasHandshaked = pending.some((child) => child.isHandshaked());
      const termGrace = hasHandshaked
        ? Math.max(this.embeddedGraceMs, this.shutdownGraceMs)
        : this.shutdownGraceMs;
      const waitCap = termGrace + this.embeddedKillGraceMs + SHUTDOWN_WAIT_CAP_MARGIN_MS;
      let capTimer: NodeJS.Timeout | undefined;
      try {
        await Promise.race([
          Promise.allSettled(pending.map((child) => child.exited)),
          new Promise<void>((resolve) => {
            // Keep the Node event loop ref'd during explicit shutdown so stuck embedded children
            // are still terminated even when the host has no other active handles; cleared as soon
            // as all children exit or waitCap elapses.
            capTimer = setTimeout(resolve, waitCap);
          }),
        ]);
      } finally {
        clearTimeout(capTimer);
      }
    }
  }
}
