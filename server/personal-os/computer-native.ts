import { spawn } from "node:child_process";
import { once } from "node:events";
import { createConnection, type Socket } from "node:net";
import type { Readable, Writable } from "node:stream";
import { setTimeout as delay } from "node:timers/promises";
import type { CapturedFrame, Driver, FrameCaptureParams, NativeResult } from "./computer.ts";

export type NexComputerTarget =
  | { provider: "nex-computer:embedded"; binary: string }
  | { provider: "nex-computer:standalone"; socketPath: string; appPath?: string };

type Pending = { resolve: (result: unknown) => void; reject: (error: Error) => void };
type Channel = { input: Writable; output: Readable; close: () => void };

async function dial(socketPath: string, signal: AbortSignal): Promise<Socket> {
  signal.throwIfAborted();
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
    if (!appPath || signal.aborted) throw error;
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
    } catch {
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

function frameResult(value: unknown): CapturedFrame {
  if (!value || typeof value !== "object") {
    throw Object.assign(new Error("Invalid NexComputer frame result"), { code: "internal_error" });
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
  const frame = raw.frame && typeof raw.frame === "object"
    ? (raw.frame as { x?: unknown; y?: unknown; width?: unknown; height?: unknown })
    : undefined;
  if (
    typeof raw.hash !== "string" || !raw.hash ||
    typeof raw.unchanged !== "boolean" ||
    typeof raw.width !== "number" || !Number.isFinite(raw.width) || raw.width < 0 ||
    typeof raw.height !== "number" || !Number.isFinite(raw.height) || raw.height < 0 ||
    typeof raw.captured_at !== "number" || !Number.isFinite(raw.captured_at) ||
    !frame ||
    typeof frame.x !== "number" || !Number.isFinite(frame.x) ||
    typeof frame.y !== "number" || !Number.isFinite(frame.y) ||
    typeof frame.width !== "number" || !Number.isFinite(frame.width) ||
    typeof frame.height !== "number" || !Number.isFinite(frame.height) ||
    (raw.mime_type !== undefined && typeof raw.mime_type !== "string") ||
    (raw.jpeg !== undefined && typeof raw.jpeg !== "string") ||
    (!raw.unchanged && (typeof raw.jpeg !== "string" || raw.jpeg.length === 0))
  ) {
    throw Object.assign(new Error("Invalid NexComputer frame result"), { code: "internal_error" });
  }
  return {
    hash: raw.hash,
    unchanged: raw.unchanged,
    width: raw.width,
    height: raw.height,
    frame: { x: frame.x, y: frame.y, width: frame.width, height: frame.height },
    capturedAt: raw.captured_at,
    ...(typeof raw.mime_type === "string" ? { mimeType: raw.mime_type } : {}),
    ...(typeof raw.jpeg === "string" ? { jpeg: raw.jpeg } : {}),
  };
}

export class NexComputerDriver implements Driver {
  readonly supportsPreview = true;
  private readonly stopped = new AbortController();
  private readonly pending = new Map<number, Pending>();
  private nextId = 0;
  private channel?: Channel;
  private opening?: Promise<void>;

  private readonly target: NexComputerTarget;

  constructor(target: NexComputerTarget) {
    this.target = target;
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
      if (this.target.provider === "nex-computer:embedded") {
        const child = spawn(this.target.binary, ["stdio"], { stdio: ["pipe", "pipe", "ignore"] });
        const disconnect = this.attach({ input: child.stdin, output: child.stdout, close: () => child.stdin.end() });
        child.once("error", disconnect);
        child.once("exit", disconnect);
      } else {
        const socket = await standalone(this.target.socketPath, this.target.appPath, signal);
        this.attach({ input: socket, output: socket, close: () => socket.destroy() });
      }
      await this.request("ping", {}, signal);
    } catch {
      // Never include paths, stderr or peer-provided messages in fallback logs.
      const error = new Error(signal.aborted ? "NexComputer connection timed out or stopped" : "NexComputer connection failed");
      this.disconnect(error);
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

  private disconnect(error: Error) {
    const channel = this.channel;
    this.channel = undefined;
    for (const pending of this.pending.values()) pending.reject(error);
    this.pending.clear();
    channel?.close();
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
            if (method === "tools/call" && sentChannel) {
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
    if (params.maxDimension !== undefined) wireParams.max_dimension = params.maxDimension;
    if (params.quality !== undefined) wireParams.quality = params.quality;
    if (params.previousHash) wireParams.previous_hash = params.previousHash;
    // Always bounded: a stuck capture must not stall the preview loop, even when the caller can also cancel it.
    const signal = params.signal ? AbortSignal.any([params.signal, AbortSignal.timeout(5_000)]) : AbortSignal.timeout(5_000);
    const result = await this.request("frame/capture", wireParams, signal);
    return frameResult(result);
  }

  async listToolsJson() {
    return JSON.stringify(await this.request("tools/list", {}, AbortSignal.timeout(30_000)));
  }

  async shutdown() {
    this.stopped.abort();
    this.disconnect(new Error("NexComputer is closed"));
    await this.opening?.catch(() => {});
  }
}
