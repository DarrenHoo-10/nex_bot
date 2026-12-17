import { spawn, type ChildProcessByStdio, type SpawnOptionsWithStdioTuple, type StdioNull, type StdioPipe } from "node:child_process";
import { lstatSync } from "node:fs";
import path from "node:path";
import type { Readable, Writable } from "node:stream";
import type { CapturedFrame, FrameCaptureParams } from "./computer.ts";
import { frameResult, hasFrameCaptureCapability, validateFrameCaptureParams } from "./computer-native.ts";

export interface WindowsPreviewSpawnOptions {
  binary: string;
}

export type WindowsPreviewSpawner = (
  file: string,
  args: readonly string[],
  options: SpawnOptionsWithStdioTuple<StdioPipe, StdioPipe, StdioNull>,
) => ChildProcessByStdio<Writable, Readable, null>;

export interface WindowsComputerPreviewOptions {
  /** Timeout for initial ping capability probe (default 4000ms). */
  probeTimeoutMs?: number;
  /** Timeout for a single frame/capture request (default 5000ms). */
  frameCaptureTimeoutMs?: number;
  /** Grace period after sending shutdown/closing stdin before killing child (default 500ms). */
  shutdownGraceMs?: number;
  /** Called whenever `supportsPreview` flips between true and false. */
  onCapabilityChange?: (supportsPreview: boolean) => void;
  /** Test seam for spawning a fake helper process on non-Windows hosts. */
  spawnImpl?: WindowsPreviewSpawner;
  /** Test seam for skipping the fixed-binary filesystem check or providing extra safe env vars (e.g. PATH). */
  env?: NodeJS.ProcessEnv;
}

const PROBE_TIMEOUT_MS = 4_000;
const FRAME_CAPTURE_TIMEOUT_MS = 5_000;
const SHUTDOWN_GRACE_MS = 500;
const MAX_LINE_BUFFER_BYTES = 16 * 1024 * 1024;
const MINIMAL_ENV_KEYS = ["SYSTEMROOT", "SystemRoot", "WINDIR", "windir", "SYSTEMDRIVE", "SystemDrive", "TEMP", "TMP", "LOCALAPPDATA", "APPDATA"] as const;

type Pending = {
  resolve: (value: unknown) => void;
  reject: (error: Error) => void;
};

type HelperChannel = {
  child: ChildProcessByStdio<Writable, Readable, null>;
  input: Writable;
  output: Readable;
  exited: Promise<void>;
  close: (immediate?: boolean) => void;
};

function minimalWindowsPreviewEnv(source: NodeJS.ProcessEnv = process.env): NodeJS.ProcessEnv {
  const out: NodeJS.ProcessEnv = {};
  for (const key of MINIMAL_ENV_KEYS) {
    const val = source[key];
    if (typeof val === "string" && val.length > 0) out[key] = val;
  }
  return out;
}

function verifyHelperBinary(binary: string): string {
  if (!binary || binary.includes("\0") || !path.isAbsolute(binary)) {
    throw new Error("Windows preview helper path must be absolute");
  }
  const resolved = path.resolve(binary);
  const stat = lstatSync(resolved);
  if (stat.isSymbolicLink() || !stat.isFile()) {
    throw new Error("Windows preview helper must be a regular file");
  }
  return resolved;
}

function isWindowsPreviewSupportedPing(result: unknown): boolean {
  if (!hasFrameCaptureCapability(result)) return false;
  const record = result as Record<string, unknown>;
  if (record.platform !== undefined && record.platform !== "windows") return false;
  if (record.backend !== undefined && record.backend !== "wgc") return false;
  return true;
}

/**
 * Isolated stdio NDJSON client for `nex-computer-preview.exe` (Windows Graphics Capture helper).
 *
 * Control/input stays on CUA 0.68.0. This helper is strictly read-only, runs hidden with a minimal
 * environment and private stdio pipes, allows at most one in-flight capture, discards late replies,
 * and is recycled on hang/crash without affecting CUA.
 */
export class WindowsComputerPreviewDriver {
  private readonly binary: string;
  private readonly probeTimeoutMs: number;
  private readonly frameCaptureTimeoutMs: number;
  private readonly shutdownGraceMs: number;
  private readonly onCapabilityChange?: (supportsPreview: boolean) => void;
  private readonly spawnImpl: WindowsPreviewSpawner;
  private readonly customEnv?: NodeJS.ProcessEnv;

  private readonly stopped = new AbortController();
  private readonly pending = new Map<number, Pending>();
  private readonly closingChannels = new Set<HelperChannel>();
  private channel?: HelperChannel;
  private opening?: Promise<void>;
  private probing?: Promise<boolean>;
  private previewSupported = false;
  private inFlightCapture = false;
  private nextId = 0;

  constructor(target: WindowsPreviewSpawnOptions, options: WindowsComputerPreviewOptions = {}) {
    this.binary = target.binary;
    this.probeTimeoutMs = Math.max(1, options.probeTimeoutMs ?? PROBE_TIMEOUT_MS);
    this.frameCaptureTimeoutMs = Math.max(1, options.frameCaptureTimeoutMs ?? FRAME_CAPTURE_TIMEOUT_MS);
    this.shutdownGraceMs = Math.max(0, options.shutdownGraceMs ?? SHUTDOWN_GRACE_MS);
    this.onCapabilityChange = options.onCapabilityChange;
    this.spawnImpl = options.spawnImpl ?? spawn;
    this.customEnv = options.env;
  }

  get supportsPreview(): boolean {
    return this.previewSupported && !this.stopped.signal.aborted;
  }

  private setPreviewSupported(supported: boolean) {
    if (this.previewSupported === supported) return;
    this.previewSupported = supported;
    this.onCapabilityChange?.(supported);
  }

  private createChannel(child: ChildProcessByStdio<Writable, Readable, null>): HelperChannel {
    let finished = child.exitCode !== null || child.signalCode !== null;
    let killTimer: NodeJS.Timeout | undefined;
    let resolveExited!: () => void;
    const exited = new Promise<void>((resolve) => { resolveExited = resolve; });

    const killChild = () => {
      if (finished || child.exitCode !== null || child.signalCode !== null) return;
      try {
        child.kill("SIGKILL");
      } catch {
        try { child.kill(); } catch { /* ignore already-exited child */ }
      }
    };

    let handle!: HelperChannel;
    const markFinished = () => {
      if (finished) return;
      finished = true;
      clearTimeout(killTimer);
      killTimer = undefined;
      this.closingChannels.delete(handle);
      resolveExited();
    };

    const close = (immediate = false) => {
      if (!immediate && !finished) {
        try {
          child.stdin.write(JSON.stringify({ id: ++this.nextId, method: "shutdown", params: {} }) + "\n");
        } catch { /* ignore write errors on closing stdin */ }
      }
      try { child.stdin.end(); } catch { /* ignore */ }
      try { child.stdout.destroy(); } catch { /* ignore */ }
      if (finished || child.exitCode !== null || child.signalCode !== null) {
        markFinished();
        return;
      }
      child.unref();
      this.closingChannels.add(handle);
      if (immediate || this.shutdownGraceMs <= 0) {
        killChild();
      } else if (!killTimer) {
        killTimer = setTimeout(() => {
          killTimer = undefined;
          killChild();
        }, this.shutdownGraceMs);
        killTimer.unref();
      }
    };

    handle = { child, input: child.stdin, output: child.stdout, exited, close };
    if (finished) {
      resolveExited();
    } else {
      child.once("exit", markFinished);
      child.once("error", markFinished);
    }
    return handle;
  }

  private attach(channel: HelperChannel) {
    this.channel = channel;
    const disconnect = () => {
      if (this.channel === channel) {
        this.disconnect(new Error("Windows preview helper disconnected"));
      }
    };
    channel.input.on("error", disconnect);
    channel.output.on("error", disconnect);
    channel.output.once("end", disconnect);
    channel.output.once("close", disconnect);
    channel.child.once("error", disconnect);
    channel.child.once("exit", disconnect);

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
          const parsed = JSON.parse(line) as { id?: unknown; result?: unknown; error?: { code?: unknown; message?: unknown } };
          if (typeof parsed.id !== "number") continue;
          const pending = this.pending.get(parsed.id);
          if (!pending) continue; // Cancelled, timed out, or late reply.
          this.pending.delete(parsed.id);
          if (parsed.error) {
            const code = typeof parsed.error.code === "string" ? parsed.error.code : "capture_failed";
            const message = typeof parsed.error.message === "string" ? parsed.error.message : "Windows preview helper error";
            pending.reject(Object.assign(new Error(message), { code }));
          } else if (parsed.result === undefined) {
            pending.reject(Object.assign(new Error("Invalid Windows preview helper response"), { code: "internal_error" }));
          } else {
            pending.resolve(parsed.result);
          }
        } catch {
          disconnect();
          return;
        }
      }
      if (buffer.length > MAX_LINE_BUFFER_BYTES) disconnect();
    });
  }

  private disconnect(error: Error, immediate = false) {
    const channel = this.channel;
    this.channel = undefined;
    for (const pending of this.pending.values()) pending.reject(error);
    this.pending.clear();
    channel?.close(immediate);
  }

  private sendCancel(targetId: number, channel: HelperChannel) {
    if (this.stopped.signal.aborted || this.channel !== channel) return;
    try {
      channel.input.write(JSON.stringify({ id: ++this.nextId, method: "cancel", params: { id: targetId } }) + "\n");
    } catch { /* ignore */ }
  }

  private async ensureConnected(): Promise<void> {
    if (this.stopped.signal.aborted) throw new Error("Windows preview helper is closed");
    if (this.channel) return;
    if (this.opening) return this.opening;
    this.opening = this.open().finally(() => { this.opening = undefined; });
    return this.opening;
  }

  private async open(): Promise<void> {
    const signal = AbortSignal.any([this.stopped.signal, AbortSignal.timeout(this.probeTimeoutMs)]);
    try {
      const resolvedBinary = verifyHelperBinary(this.binary);
      const child = this.spawnImpl(resolvedBinary, [], {
        windowsHide: true,
        stdio: ["pipe", "pipe", "ignore"],
        env: this.customEnv ?? minimalWindowsPreviewEnv(),
      });
      const channel = this.createChannel(child);
      this.attach(channel);
      const pingResult = await this.sendRequest("ping", {}, signal, channel);
      if (this.stopped.signal.aborted || this.channel !== channel) {
        throw new Error("Windows preview helper closed during handshake");
      }
      const supported = isWindowsPreviewSupportedPing(pingResult);
      this.setPreviewSupported(supported);
      if (!supported) {
        this.disconnect(new Error("Windows preview helper does not support WGC frame/capture"));
        throw Object.assign(new Error("Windows preview helper unsupported"), { code: "unsupported" });
      }
    } catch (error) {
      this.disconnect(new Error("Windows preview helper startup failed"), true);
      throw error;
    }
  }

  private sendRequest(
    method: "ping" | "frame/capture",
    params: object,
    signal: AbortSignal,
    explicitChannel?: HelperChannel,
  ): Promise<unknown> {
    if (signal.aborted) return Promise.reject(Object.assign(new Error("Windows preview request aborted"), { code: "user_aborted" }));
    let id: number | undefined;
    let sentChannel: HelperChannel | undefined;
    let abort!: () => void;
    return new Promise<unknown>((resolve, reject) => {
      abort = () => {
        if (id !== undefined) {
          this.pending.delete(id);
          if (method === "frame/capture" && sentChannel) this.sendCancel(id, sentChannel);
        }
        const reason = signal.reason as { name?: string } | undefined;
        const isTimeout = reason?.name === "TimeoutError";
        reject(Object.assign(
          new Error(isTimeout ? "Windows preview capture timed out" : "Windows preview request aborted"),
          { code: isTimeout ? "timeout" : "user_aborted" },
        ));
      };
      signal.addEventListener("abort", abort, { once: true });
      const send = () => {
        if (signal.aborted) return;
        const channel = explicitChannel ?? this.channel;
        if (!channel) {
          reject(Object.assign(new Error("Windows preview helper disconnected"), { code: "capture_failed" }));
          return;
        }
        sentChannel = channel;
        id = ++this.nextId;
        this.pending.set(id, { resolve, reject });
        try {
          channel.input.write(JSON.stringify({ id, method, params }) + "\n");
        } catch {
          this.pending.delete(id);
          reject(Object.assign(new Error("Windows preview helper write failed"), { code: "capture_failed" }));
        }
      };
      if (explicitChannel) send();
      else void this.ensureConnected().then(send).catch(reject);
    }).finally(() => {
      signal.removeEventListener("abort", abort);
      if (id !== undefined) this.pending.delete(id);
    });
  }

  async probe(): Promise<boolean> {
    if (this.stopped.signal.aborted) return false;
    if (this.probing) return this.probing;
    this.probing = (async () => {
      try {
        await this.ensureConnected();
        return this.supportsPreview;
      } catch {
        this.setPreviewSupported(false);
        return false;
      }
    })().finally(() => { this.probing = undefined; });
    return this.probing;
  }

  async captureFrame(params: FrameCaptureParams): Promise<CapturedFrame> {
    const wireParams = validateFrameCaptureParams(params);
    if (this.inFlightCapture) {
      throw Object.assign(new Error("A Windows preview capture is already in flight"), { code: "too_many_requests" });
    }
    this.inFlightCapture = true;
    const timeoutSignal = AbortSignal.timeout(this.frameCaptureTimeoutMs);
    const signal = params.signal ? AbortSignal.any([params.signal, timeoutSignal]) : timeoutSignal;
    try {
      const result = await this.sendRequest("frame/capture", wireParams, signal);
      return frameResult(result, "Windows preview");
    } catch (error) {
      const code = error && typeof error === "object" && "code" in error ? (error as { code?: unknown }).code : undefined;
      if (code === "timeout") {
        // Recycle only the stuck helper process; CUA stays untouched.
        this.disconnect(new Error("Windows preview helper recycled after timeout"), true);
      } else if (code === "method_not_found") {
        this.setPreviewSupported(false);
        this.disconnect(new Error("Windows preview helper unsupported"));
        throw Object.assign(new Error("Windows preview helper does not support frame/capture"), { code: "unsupported" });
      }
      throw error;
    } finally {
      this.inFlightCapture = false;
    }
  }

  beginShutdown() {
    this.stopped.abort();
    this.previewSupported = false;
    this.disconnect(new Error("Windows preview helper is closed"));
  }

  async shutdown() {
    this.beginShutdown();
    await this.opening?.catch(() => {});
    await this.probing?.catch(() => {});
    const pending = Array.from(this.closingChannels);
    if (pending.length === 0) return;
    let capTimer: NodeJS.Timeout | undefined;
    try {
      await Promise.race([
        Promise.allSettled(pending.map((ch) => ch.exited)),
        new Promise<void>((resolve) => {
          capTimer = setTimeout(resolve, this.shutdownGraceMs + 500);
        }),
      ]);
    } finally {
      clearTimeout(capTimer);
    }
  }
}
