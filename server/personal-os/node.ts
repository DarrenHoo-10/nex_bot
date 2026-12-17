import { mkdirSync, readFileSync, realpathSync, readdirSync, statSync, statfsSync, openSync, fstatSync, closeSync } from "node:fs";
import path from "node:path";
import { execFile, execFileSync, spawn, type ChildProcess } from "node:child_process";
import { StringDecoder } from "node:string_decoder";
import { DatabaseSync } from "node:sqlite";
import { isIP } from "node:net";
import { WebSocket } from "ws";
import { hash, now, text, type CoreStore } from "./store.ts";
import os from "node:os";
import { ComputerExecutor, isDeviceRead, type PreviewTarget } from "./computer.ts";
import { nodeRetentionSchema, pruneNodeCalls, retentionKey } from "./call-retention.ts";
import { CliAgentBridge, type CliAgentBridgeOptions } from "./cli-agents-node/bridge.ts";
import { CollectorSidecarManager } from "./cli-agents-node/collector-sidecar.ts";
import { DEVICE_DEADLINE_MS, DEVICE_LEASE_MS } from "./devices.ts";
import { CLI_LINK_FRAME_MAX } from "../../shared/cli-agents.ts";
import { CLI_VIDEO_MAX_BYTES, cliVideoMime, isVideoFileName } from "../../shared/cli-images.ts";
import {
  COMPUTER_PREVIEW_PROTOCOL_VERSION,
  PREVIEW_FRAME_INTERVAL_MS,
  PREVIEW_IDLE_STOP_MS,
  PREVIEW_MAX_ALLOWED_CALL_IDS,
  PREVIEW_MAX_BUFFERED_BYTES,
  PREVIEW_MAX_JPEG_BYTES,
  PREVIEW_MAX_SEQ,
  PREVIEW_TICK_MS,
  type ComputerFrameMessage,
  type ComputerPreviewPausedMessage,
  type ComputerPreviewPauseReason,
} from "../../shared/computer-preview.ts";
import type { CollectorBootstrapPayload } from "../../shared/cli-stats.ts";
import type { DeviceTelemetry } from "../../shared/device-telemetry.ts";
import { StreamMasker, maskDeep, parseExactSecretTemplate, secretRefsIn, type MaskEntry } from "../../shared/secrets.ts";

interface CpuSnapshot { idle: number; total: number }

function snapshotCpu(): CpuSnapshot {
  let idle = 0, total = 0;
  for (const cpu of os.cpus()) {
    idle += cpu.times.idle;
    total += cpu.times.user + cpu.times.nice + cpu.times.sys + cpu.times.idle + cpu.times.irq;
  }
  return { idle, total };
}

function cleanCpuModel(raw: string | undefined): string | undefined {
  if (!raw) return undefined;
  const cleaned = raw
    .replace(/\(R\)|\(TM\)|\(C\)/gi, "")
    .replace(/\b(?:Processor|CPU)\b/gi, "")
    .replace(/@\s*[\d.]+\s*[GM]Hz/gi, "")
    .replace(/\s+/g, " ")
    .trim();
  return cleaned ? cleaned.slice(0, 80) : undefined;
}

function linuxAvailableMemBytes(): number | undefined {
  if (process.platform !== "linux") return undefined;
  try {
    const raw = readFileSync("/proc/meminfo", "utf8");
    const match = /^MemAvailable:\s+(\d+)\s+kB$/m.exec(raw);
    if (match) return Number(match[1]) * 1024;
  } catch { /* fallback to os.freemem */ }
  return undefined;
}

/**
 * Parses macOS `vm_stat` output using Activity Monitor's "Memory Used" formula:
 *   App Memory (max(0, Anonymous - Purgeable)) + Wired + Occupied by Compressor.
 * Excludes reclaimable file-backed cache and purgeable pages so a healthy Mac
 * with large Cached Files is not misreported at 95%+ memory usage.
 */
export function parseMacosVmStatUsedBytes(raw: string, memTotalBytes: number): number | undefined {
  const pageMatch = /page size of (\d+) bytes/i.exec(raw);
  const pageSize = pageMatch ? Number(pageMatch[1]) : 0;
  if (!Number.isFinite(pageSize) || pageSize <= 0) return undefined;

  const readPages = (label: string): number | undefined => {
    const escaped = label.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
    const match = new RegExp(`^${escaped}:\\s+(\\d+)\\.?\\s*$`, "m").exec(raw);
    if (!match) return undefined;
    const value = Number(match[1]);
    return Number.isFinite(value) && value >= 0 ? value : undefined;
  };

  const wired = readPages("Pages wired down");
  const compressed = readPages("Pages occupied by compressor") ?? 0;
  const anonymous = readPages("Anonymous pages");
  const purgeable = readPages("Pages purgeable") ?? 0;

  let usedPages: number | undefined;
  if (anonymous !== undefined && wired !== undefined) {
    usedPages = Math.max(0, anonymous - purgeable) + wired + compressed;
  } else {
    const active = readPages("Pages active");
    if (active !== undefined && wired !== undefined) {
      usedPages = active + wired + compressed;
    }
  }
  if (usedPages === undefined) return undefined;
  return Math.max(0, Math.min(memTotalBytes, Math.round(usedPages * pageSize)));
}

const MACOS_VM_STAT_OPTS = { encoding: "utf8" as const, timeout: 1000, env: { ...process.env, LC_ALL: "C" } };

function macosUsedMemBytesSync(memTotalBytes: number): number | undefined {
  if (process.platform !== "darwin") return undefined;
  try {
    const raw = execFileSync("/usr/bin/vm_stat", [], { ...MACOS_VM_STAT_OPTS, stdio: ["ignore", "pipe", "ignore"] });
    return parseMacosVmStatUsedBytes(raw, memTotalBytes);
  } catch { /* fallback to os.freemem */ }
  return undefined;
}

function macosUsedMemBytesAsync(memTotalBytes: number): Promise<number | undefined> {
  if (process.platform !== "darwin") return Promise.resolve(undefined);
  return new Promise((resolve) => {
    execFile("/usr/bin/vm_stat", [], MACOS_VM_STAT_OPTS, (err, stdout) => {
      if (err || typeof stdout !== "string") { resolve(undefined); return; }
      resolve(parseMacosVmStatUsedBytes(stdout, memTotalBytes));
    });
  });
}

export function collectHostTelemetry(
  prevCpu?: CpuSnapshot,
  rootDir?: string,
  overrides?: { memUsedBytes?: number; skipMacosVmStat?: boolean },
): { metrics: DeviceTelemetry; cpu: CpuSnapshot } {
  const cpus = os.cpus();
  const cpu = snapshotCpu();
  let cpuPercent = 0;
  if (prevCpu && cpu.total > prevCpu.total) {
    const idleDelta = Math.max(0, cpu.idle - prevCpu.idle);
    const totalDelta = cpu.total - prevCpu.total;
    cpuPercent = Math.round(Math.min(100, Math.max(0, (1 - idleDelta / totalDelta) * 100)));
  }

  const memTotalBytes = os.totalmem();
  let memUsedBytes: number;
  if (typeof overrides?.memUsedBytes === "number" && Number.isFinite(overrides.memUsedBytes)) {
    memUsedBytes = Math.max(0, Math.min(memTotalBytes, Math.round(overrides.memUsedBytes)));
  } else {
    const darwinUsed = overrides?.skipMacosVmStat ? undefined : macosUsedMemBytesSync(memTotalBytes);
    if (darwinUsed !== undefined) {
      memUsedBytes = darwinUsed;
    } else {
      const availBytes = linuxAvailableMemBytes() ?? os.freemem();
      memUsedBytes = Math.max(0, Math.min(memTotalBytes, memTotalBytes - availBytes));
    }
  }

  let diskTotalBytes: number | undefined;
  let diskUsedBytes: number | undefined;
  let diskMount: string | undefined;
  try {
    const target = rootDir && rootDir.trim() ? rootDir : os.homedir();
    const stat = statfsSync(target);
    const total = stat.bsize * stat.blocks;
    const avail = stat.bsize * stat.bavail;
    if (Number.isFinite(total) && total > 0 && Number.isFinite(avail) && avail >= 0) {
      diskTotalBytes = Math.round(total);
      diskUsedBytes = Math.round(Math.max(0, total - avail));
      diskMount = process.platform === "win32"
        ? (path.parse(path.resolve(target)).root.replace(/\\+$/, "") || "C:")
        : "/";
    }
  } catch { /* ignore unavailable fs stats */ }

  let loadAvg: [number, number, number] | undefined;
  if (process.platform !== "win32") {
    const [a = 0, b = 0, c = 0] = os.loadavg();
    loadAvg = [Math.round(a * 100) / 100, Math.round(b * 100) / 100, Math.round(c * 100) / 100];
  }

  const cpuModel = cleanCpuModel(cpus[0]?.model);
  return {
    cpu,
    metrics: {
      sampledAt: now(),
      cpuPercent,
      cpuCores: Math.max(1, cpus.length),
      ...(cpuModel ? { cpuModel } : {}),
      ...(loadAvg ? { loadAvg } : {}),
      memUsedBytes,
      memTotalBytes,
      ...(diskTotalBytes !== undefined && diskUsedBytes !== undefined
        ? { diskUsedBytes, diskTotalBytes, ...(diskMount ? { diskMount } : {}) }
        : {}),
      uptimeSec: Math.max(0, Math.floor(os.uptime())),
    },
  };
}

/** A call whose absolute lease is staler than this means the device clock is badly wrong, not merely drifting. */
const CLOCK_SKEW_TOLERANCE_MS = 5 * 60_000;

// Strip only Core internal secrets and incompatible PS7 module paths while preserving
// full user/proxy/developer environment variables (HOME, HTTP_PROXY, HTTPS_PROXY, PATH, etc.).
const STRIPPED_COMMAND_ENV = /^(?:PSMODULEPATH|NEX_CORE_|OPENAI_API_KEY|ANTHROPIC_API_KEY|NEX_GITHUB_CLIENT_SECRET|NEX_GMAIL_CLIENT_SECRET)/i;
// Windows PowerShell 5.1 writes redirected output in the system code page
// (GBK on Chinese Windows). Switch its output to UTF-8 before the command runs.
const windowsUtf8Prelude = "try{[Console]::OutputEncoding=[Text.UTF8Encoding]::new($false)}catch{};$OutputEncoding=[Text.UTF8Encoding]::new($false);";

/** Decodes command output line by line: UTF-8 where valid, otherwise the Windows Chinese code page. */
export function decodeCommandOutput(bytes: Buffer, windows = process.platform === "win32") {
  if (!windows) return bytes.toString("utf8");
  const utf8 = new TextDecoder("utf-8", { fatal: true }), legacy = new TextDecoder("gb18030");
  const lines: string[] = [];
  let start = 0;
  for (let index = 0; index <= bytes.length; index++) {
    if (index < bytes.length && bytes[index] !== 0x0a) continue;
    const line = bytes.subarray(start, Math.min(index + 1, bytes.length));
    try { lines.push(utf8.decode(line)); } catch { lines.push(legacy.decode(line)); }
    start = index + 1;
  }
  return lines.join("");
}

function incompleteUtf8TailLength(buf: Buffer): number {
  const len = buf.length;
  if (len === 0 || buf[len - 1]! < 0x80) return 0;
  for (let back = 1; back <= Math.min(4, len); back++) {
    const b = buf[len - back]!;
    if ((b & 0xc0) === 0x80) continue;
    const expected = (b & 0xe0) === 0xc0 ? 2 : (b & 0xf0) === 0xe0 ? 3 : (b & 0xf8) === 0xf0 ? 4 : 1;
    return back < expected ? back : 0;
  }
  return 0;
}

/**
 * Streams command output through `StreamMasker` BEFORE enforcing char/byte limits.
 * When a hard limit is hit mid-stream, any unverified buffered tail is discarded so
 * no plaintext prefix can survive truncation or reach `node_calls`.
 */
export class BoundedOutputCollector {
  private readonly masker: StreamMasker | null;
  private readonly utf8Decoder: StringDecoder | null;
  private winPending: Buffer = Buffer.alloc(0);
  /** Set while a long Windows line without a newline is GB18030; it keeps split characters across chunks. */
  private winLegacy: TextDecoder | null = null;
  private out = "";
  private bytes = 0;
  private capped = false;

  constructor(
    private readonly maxBytes: number,
    private readonly maxChars: number,
    maskEntries: readonly MaskEntry[],
    private readonly windows = process.platform === "win32",
  ) {
    this.masker = maskEntries.length > 0 ? new StreamMasker(maskEntries) : null;
    this.utf8Decoder = windows ? null : new StringDecoder("utf8");
  }

  private emitText(decoded: string): void {
    if (!decoded || this.capped) return;
    if (this.masker) {
      const safe = this.masker.push(decoded);
      if (safe) this.out += safe;
    } else {
      this.out += decoded;
    }
    if (this.out.length >= this.maxChars) {
      this.capped = true;
      this.masker?.discard();
      this.winPending = Buffer.alloc(0);
    }
  }

  push(chunk: Buffer): void {
    if (this.capped || chunk.length === 0) return;
    let slice = chunk;
    let hitByteCap = false;
    if (this.bytes + chunk.length > this.maxBytes) {
      const remaining = this.maxBytes - this.bytes;
      slice = remaining > 0 ? chunk.subarray(0, remaining) : Buffer.alloc(0);
      hitByteCap = true;
    }
    this.bytes += slice.length;
    if (this.windows) {
      // Reaching the byte cap ends the output, so flush whatever is buffered.
      if (slice.length > 0 || hitByteCap) this.pushWindows(slice, hitByteCap);
    } else if (slice.length > 0) {
      this.emitText(this.utf8Decoder!.write(slice));
    }
    if (hitByteCap && !this.capped) {
      this.capped = true;
      this.masker?.discard();
    }
  }

  /** Decodes complete Windows lines; a long unterminated line is committed in complete characters only. */
  private pushWindows(slice: Buffer, final: boolean): void {
    let rest = this.winPending.length > 0 ? Buffer.concat([this.winPending, slice]) : slice;
    this.winPending = Buffer.alloc(0);
    if (this.winLegacy) {
      const nl = rest.indexOf(0x0a);
      const end = nl >= 0 ? nl + 1 : rest.length;
      const lineDone = nl >= 0 || final;
      this.emitText(this.winLegacy.decode(rest.subarray(0, end), { stream: !lineDone }));
      if (lineDone) this.winLegacy = null;
      rest = rest.subarray(end);
    }
    const lastNl = rest.lastIndexOf(0x0a);
    if (lastNl >= 0) {
      this.emitText(decodeCommandOutput(rest.subarray(0, lastNl + 1), true));
      rest = rest.subarray(lastNl + 1);
    }
    if (final) {
      if (rest.length > 0) this.emitText(decodeCommandOutput(rest, true));
      return;
    }
    if (rest.length >= 4096) {
      const cut = rest.length - incompleteUtf8TailLength(rest);
      let utf8: string | null = null;
      try { utf8 = new TextDecoder("utf-8", { fatal: true }).decode(rest.subarray(0, cut)); } catch { /* not UTF-8 */ }
      if (utf8 !== null) {
        this.emitText(utf8);
        rest = rest.subarray(cut);
      } else {
        // GB18030 characters are not UTF-8 shaped, so the rest of this line
        // goes through one streaming decoder instead of per-chunk decodes.
        this.winLegacy = new TextDecoder("gb18030");
        this.emitText(this.winLegacy.decode(rest, { stream: true }));
        rest = Buffer.alloc(0);
      }
    }
    if (!this.capped) this.winPending = Buffer.from(rest);
  }

  finish(): { text: string; masked: number } {
    if (!this.capped) {
      if (this.windows) {
        this.pushWindows(Buffer.alloc(0), true);
      } else {
        const tail = this.utf8Decoder!.end();
        if (tail) this.emitText(tail);
      }
      if (!this.capped && this.masker) {
        this.out += this.masker.flush();
      }
    }
    return {
      text: this.out.slice(0, this.maxChars),
      masked: this.masker?.count ?? 0,
    };
  }
}

export function windowsCommandEnvironment(source: NodeJS.ProcessEnv = process.env): NodeJS.ProcessEnv {
  return Object.fromEntries(Object.entries(source).filter(([key, value]) => value !== undefined && !STRIPPED_COMMAND_ENV.test(key)));
}

export function posixCommandEnvironment(source: NodeJS.ProcessEnv = process.env): NodeJS.ProcessEnv {
  return Object.fromEntries(Object.entries(source).filter(([key, value]) => value !== undefined && !/^(?:NEX_CORE_|OPENAI_API_KEY|ANTHROPIC_API_KEY|NEX_GITHUB_CLIENT_SECRET|NEX_GMAIL_CLIENT_SECRET)/i.test(key)));
}

/** Resolves any absolute, ~-prefixed, or root-relative path on the device without artificial directory confinement. */
export function confined(root: string, target: string) {
  if (target.includes("\0")) throw new Error("路径无效");
  const base = root ? realpathSync(root) : os.homedir();
  const expanded = target === "~" ? os.homedir() : /^~[\\/]/.test(target) ? path.join(os.homedir(), target.slice(2)) : target;
  return realpathSync(path.resolve(base, expanded));
}
interface NodeConfig { origin: string; token: string; root: string; exec: boolean; computer?: boolean; cliAgents?: boolean; policyVersion: number }
interface PreviewStream {
  readonly streamId: string;
  readonly ws: WebSocket;
  readonly bindingId: string;
  controlVersion: number;
  allowedCallIds: Set<string>;
  resyncPending: boolean;
  seq: number;
  previousHash?: string;
  lastTargetKey?: string;
  lastTargetGeneration?: number;
  lastFrameSentAt?: number;
  lastPollStartedAt?: number;
  lastPausedKey?: string;
  pendingRevokedCallIds: Array<{ callId: string; generation?: number }>;
  inFlight: boolean;
  inFlightCallId?: string;
  inFlightTargetGeneration?: number;
  inFlightSentPreviousHash?: boolean;
  captureAbort?: AbortController;
  nextTimer?: NodeJS.Timeout;
  idleTimer?: NodeJS.Timeout;
}
function mapPreviewErrorReason(error: unknown): ComputerPreviewPauseReason {
  const code = error && typeof error === "object" && "code" in error ? (error as { code?: unknown }).code : undefined;
  switch (code) {
    case "window_not_found":
    case "window_id_not_found":
    case "window_gone":
    case "window_owner_pid_mismatch":
    case "pid_not_running":
      return "window_gone";
    case "window_not_visible":
      return "window_hidden";
    case "screen_locked":
      return "screen_locked";
    case "permission_denied":
      return "permission";
    default:
      return "capture_failed";
  }
}
function sameStringSet(a: ReadonlySet<string>, b: ReadonlySet<string>): boolean {
  if (a.size !== b.size) return false;
  for (const item of a) if (!b.has(item)) return false;
  return true;
}
/** Opt-in Agent mode: the executor app passes it, the Core-hosted node never does. */
export type AgentModeOptions = Partial<Omit<CliAgentBridgeOptions, "dir">>;
const rawBuffer = (raw: unknown): Buffer => Buffer.isBuffer(raw) ? raw : Array.isArray(raw) ? Buffer.concat(raw as Buffer[]) : Buffer.from(raw as ArrayBuffer);
function stopOwnedCommand(child: ChildProcess) {
  if (!child.pid) return;
  if (process.platform === "win32") spawn("taskkill.exe", ["/PID", String(child.pid), "/T", "/F"], { windowsHide: true, stdio: "ignore" });
  else {
    // POSIX commands get their own group; stop shell descendants as well.
    // Otherwise inherited output pipes stay open after the shell is killed.
    try { process.kill(-child.pid, "SIGKILL"); }
    catch (error) { if ((error as NodeJS.ErrnoException).code !== "ESRCH") child.kill("SIGKILL"); }
  }
}
export class DeviceNode {
  readonly journal: DatabaseSync;
  private readonly retentionTimer: NodeJS.Timeout;
  socket?: WebSocket;
  config?: NodeConfig;
  timer?: NodeJS.Timeout;
  stopping = false;
  status = "未连接";
  binding?: { coreId: string; deviceId: string; ownerId: string };
  executing = false;
  activeCall?: { bindingId: string; callId: string; digest: string; controller: AbortController };
  readonly operations = new Set<Promise<void>>();
  readonly commands = new Set<ChildProcess>();
  readonly computer = new ComputerExecutor();
  readonly collector = new CollectorSidecarManager({ onChange: () => { this.syncCollectorIdentity(); this.changed(); } });
  private collectorBootstrappedFor?: string;
  private lastReportedCollectorIdentity = "";
  private lastReportedComputerPreview?: boolean | null;
  private telemetryInitTimer?: NodeJS.Timeout;
  private telemetryTimer?: NodeJS.Timeout;
  private telemetryInFlight = false;
  private telemetryRunId = 0;
  private prevCpuSample?: CpuSnapshot;
  private preview?: PreviewStream;
  private previewInFlight?: Promise<void>;
  private previewReleaseInFlight?: Promise<void>;
  /** Highest `previewGeneration` dispatched to the capture driver/helper. */
  private lastDispatchedPreviewGeneration = 0;
  /** Highest `previewGeneration` known to have ended with `window_gone` or lost helper identity; survives helper restarts. */
  private invalidatedPreviewGeneration = 0;
  bridge?: CliAgentBridge;
  private clearPreviewDedup(stream: PreviewStream) {
    stream.previousHash = undefined;
    stream.lastTargetKey = undefined;
    stream.lastTargetGeneration = undefined;
    stream.lastPausedKey = undefined;
    stream.lastFrameSentAt = undefined;
  }
  private invalidatePreviewGeneration(generation: number) {
    if (generation > this.invalidatedPreviewGeneration) {
      this.invalidatedPreviewGeneration = generation;
    }
  }
  private markPreviewHelperStateLost() {
    if (!this.computer.usesWindowsPreviewHelper) return;
    const currentTargetGen = this.computer.previewTarget ? this.computer.previewGeneration : 0;
    const highest = Math.max(this.lastDispatchedPreviewGeneration, currentTargetGen);
    if (highest > 0) this.invalidatePreviewGeneration(highest);
  }
  private releasePreviewSession() {
    const trackedGen = Math.max(
      this.lastDispatchedPreviewGeneration,
      this.computer.previewTarget ? this.computer.previewGeneration : 0,
    );
    const prev = this.previewReleaseInFlight;
    const run = (async () => {
      if (prev) await prev.catch(() => {});
      try {
        const result = await this.computer.releasePreviewSession();
        if (result?.invalidated) {
          this.invalidatePreviewGeneration(trackedGen);
        }
      } catch {
        if (this.computer.usesWindowsPreviewHelper) {
          this.invalidatePreviewGeneration(trackedGen);
        }
      }
    })();
    const tracked = run.finally(() => {
      if (this.previewReleaseInFlight === tracked) this.previewReleaseInFlight = undefined;
    });
    this.previewReleaseInFlight = tracked;
  }
  private onComputerPreviewTargetChanged(previous?: PreviewTarget, generation = this.computer.previewGeneration) {
    const next = this.computer.previewTarget;
    if (!next || "desktop" in next) {
      // Drop any held WGC window capture session immediately when target is revoked or switches to desktop.
      this.releasePreviewSession();
    }
    const stream = this.preview;
    if (!stream) return;
    this.clearPreviewDedup(stream);
    stream.captureAbort?.abort();
    if (!next && previous?.callId && this.isPreviewActive(stream)) {
      const revokedGen = generation > 0 ? generation : undefined;
      // Notify Core with the revoked callId and generation so an older cached frame (even when a newer
      // target was revoked before its first frame) is immediately scrubbed. Under backpressure, queue it.
      if (!this.sendPreviewPaused(stream, "no_window", previous.callId, revokedGen)) {
        const existingIdx = stream.pendingRevokedCallIds.findIndex((item) => item.callId === previous.callId);
        if (existingIdx >= 0) stream.pendingRevokedCallIds.splice(existingIdx, 1);
        stream.pendingRevokedCallIds.push({ callId: previous.callId, generation: revokedGen });
        if (stream.pendingRevokedCallIds.length > 16) stream.pendingRevokedCallIds.shift();
      }
    }
    if (!stream.inFlight && this.isPreviewActive(stream)) {
      clearTimeout(stream.nextTimer);
      stream.nextTimer = undefined;
      this.kickPreview(stream);
    }
  }
  private stopPreview() {
    const stream = this.preview;
    if (!stream) {
      this.releasePreviewSession();
      return;
    }
    this.preview = undefined;
    stream.pendingRevokedCallIds.length = 0;
    this.clearPreviewDedup(stream);
    clearTimeout(stream.nextTimer);
    stream.nextTimer = undefined;
    clearTimeout(stream.idleTimer);
    stream.idleTimer = undefined;
    stream.captureAbort?.abort();
    stream.captureAbort = undefined;
    // Explicitly release idle WGC session/frame pool/staging texture instead of only aborting in-flight calls.
    this.releasePreviewSession();
  }
  private isPreviewActive(stream: PreviewStream): boolean {
    return this.preview === stream
      && !this.stopping
      && this.socket === stream.ws
      && stream.ws.readyState === WebSocket.OPEN
      && this.config?.computer === true
      && !!this.binding
      && `${this.binding.coreId}:${this.binding.deviceId}` === stream.bindingId;
  }
  private resetPreviewIdleTimer(stream: PreviewStream) {
    clearTimeout(stream.idleTimer);
    stream.idleTimer = setTimeout(() => {
      if (this.preview === stream) this.stopPreview();
    }, PREVIEW_IDLE_STOP_MS);
    stream.idleTimer.unref?.();
  }
  private scheduleNextPreview(stream: PreviewStream, immediate = false) {
    if (!this.isPreviewActive(stream)) return;
    clearTimeout(stream.nextTimer);
    const minDelay = immediate && stream.lastPollStartedAt !== undefined
      ? Math.max(0, PREVIEW_FRAME_INTERVAL_MS - (now() - stream.lastPollStartedAt))
      : 0;
    const delay = immediate ? minDelay : PREVIEW_FRAME_INTERVAL_MS;
    stream.nextTimer = setTimeout(() => {
      stream.nextTimer = undefined;
      this.kickPreview(stream);
    }, delay);
    stream.nextTimer.unref?.();
  }
  /** Returns `false` when sending was skipped due to socket backpressure. */
  private sendPreviewPaused(
    stream: PreviewStream,
    reason: ComputerPreviewPauseReason,
    callId?: string,
    generation?: number,
  ): boolean {
    stream.previousHash = undefined;
    const validGen = generation !== undefined && generation > 0 ? generation : undefined;
    const pauseKey = `${reason}\0${callId ?? ""}${validGen !== undefined ? `\0${validGen}` : ""}`;
    if (stream.lastPausedKey === pauseKey) return true;
    if (!this.isPreviewActive(stream)) return true;
    if ((stream.ws.bufferedAmount ?? 0) > PREVIEW_MAX_BUFFERED_BYTES) return false;
    const msg: ComputerPreviewPausedMessage = {
      type: "computer.preview.paused",
      streamId: stream.streamId,
      ...(callId ? { callId } : {}),
      ...(validGen !== undefined ? { generation: validGen } : {}),
      reason,
    };
    try {
      stream.ws.send(JSON.stringify(msg));
      stream.lastPausedKey = pauseKey;
    } catch { /* ignore send errors on closing socket */ }
    return true;
  }
  private flushPendingRevocations(stream: PreviewStream): boolean {
    while (stream.pendingRevokedCallIds.length > 0) {
      const revoked = stream.pendingRevokedCallIds[0];
      if (!this.sendPreviewPaused(stream, "no_window", revoked.callId, revoked.generation)) return false;
      stream.pendingRevokedCallIds.shift();
    }
    return true;
  }
  /** Returns `true` when socket backpressure skipped sending, so callers back off instead of looping at 0ms. */
  private async pollPreviewOnce(stream: PreviewStream): Promise<boolean> {
    if (!this.isPreviewActive(stream)) return false;
    if ((stream.ws.bufferedAmount ?? 0) > PREVIEW_MAX_BUFFERED_BYTES) return true;
    stream.lastPollStartedAt = now();
    if (!this.flushPendingRevocations(stream)) return true;
    while (this.computer.usesWindowsPreviewHelper && this.previewReleaseInFlight) {
      await this.previewReleaseInFlight.catch(() => {});
      if (!this.isPreviewActive(stream)) return false;
    }

    const target = this.computer.previewTarget;
    const generation = this.computer.previewGeneration;
    if (!target) {
      if (stream.resyncPending) {
        this.clearPreviewDedup(stream);
      } else if (stream.lastTargetKey !== undefined) {
        const preservedRevocation = stream.lastPausedKey?.startsWith("no_window\0") ? stream.lastPausedKey : undefined;
        this.clearPreviewDedup(stream);
        stream.lastPausedKey = preservedRevocation;
      }
      stream.resyncPending = false;
      if (stream.lastPausedKey?.startsWith("no_window\0")) return false;
      return !this.sendPreviewPaused(stream, "no_window");
    }
    if (!target.callId || !stream.allowedCallIds.has(target.callId)) {
      // Never capture or upload frames for an unwatched or finished task's window.
      this.clearPreviewDedup(stream);
      stream.resyncPending = false;
      this.releasePreviewSession();
      return false;
    }
    if ("desktop" in target) {
      const desktopKey = `desktop:${generation}:${target.callId}`;
      if (stream.lastTargetKey !== desktopKey || stream.resyncPending) {
        stream.lastTargetKey = desktopKey;
        stream.lastTargetGeneration = generation;
        stream.previousHash = undefined;
        stream.lastPausedKey = undefined;
        stream.lastFrameSentAt = undefined;
      }
      stream.resyncPending = false;
      this.releasePreviewSession();
      return !this.sendPreviewPaused(stream, "desktop_scope", target.callId);
    }

    const targetKey = `${generation}:${target.callId}:${target.pid}:${target.windowId}`;
    if (stream.lastTargetKey !== targetKey || stream.resyncPending) {
      stream.lastTargetKey = targetKey;
      stream.lastTargetGeneration = generation;
      stream.previousHash = undefined;
      stream.lastPausedKey = undefined;
      stream.lastFrameSentAt = undefined;
    }
    if (generation <= this.invalidatedPreviewGeneration) {
      // Generation already reported window_gone; never recapture (even after helper restart) until a new
      // generation is confirmed by ComputerExecutor.
      stream.resyncPending = false;
      if (stream.lastPausedKey !== `window_gone\0${target.callId}`) {
        this.releasePreviewSession();
      }
      return !this.sendPreviewPaused(stream, "window_gone", target.callId);
    }

    const prevHash = stream.resyncPending ? undefined : stream.previousHash;
    const startControlVersion = stream.controlVersion;
    const captureAbort = new AbortController();
    stream.captureAbort = captureAbort;
    stream.inFlightCallId = target.callId;
    stream.inFlightTargetGeneration = generation;
    stream.inFlightSentPreviousHash = prevHash !== undefined;
    const beforeSupportsPreview = this.computer.supportsPreview();
    if (generation > this.lastDispatchedPreviewGeneration) {
      this.lastDispatchedPreviewGeneration = generation;
    }
    let frame;
    try {
      frame = await this.computer.capturePreviewFrame(prevHash, captureAbort.signal, {
        pid: target.pid,
        windowId: target.windowId,
        generation,
      });
    } catch (error) {
      this.syncComputerPreviewCapability(beforeSupportsPreview);
      if (
        captureAbort.signal.aborted ||
        !this.isPreviewActive(stream) ||
        !stream.allowedCallIds.has(target.callId) ||
        this.computer.previewGeneration !== generation
      ) {
        return false;
      }
      const code = error && typeof error === "object" && "code" in error ? (error as { code?: unknown }).code : undefined;
      if (code === "target_changed") return false;
      const reason = mapPreviewErrorReason(error);
      if (reason === "window_gone") {
        this.invalidatePreviewGeneration(generation);
        this.releasePreviewSession();
      }
      stream.resyncPending = false;
      return !this.sendPreviewPaused(stream, reason, target.callId);
    } finally {
      if (stream.captureAbort === captureAbort) {
        stream.captureAbort = undefined;
        stream.inFlightCallId = undefined;
        stream.inFlightTargetGeneration = undefined;
        stream.inFlightSentPreviousHash = undefined;
      }
      this.syncComputerPreviewCapability(beforeSupportsPreview);
    }

    if (captureAbort.signal.aborted || !this.isPreviewActive(stream)) return false;
    if (!stream.allowedCallIds.has(target.callId)) return false;
    const latest = this.computer.previewTarget;
    if (
      this.computer.previewGeneration !== generation ||
      !latest ||
      "desktop" in latest ||
      latest.callId !== target.callId ||
      latest.pid !== target.pid ||
      latest.windowId !== target.windowId
    ) {
      return false;
    }
    if ((stream.ws.bufferedAmount ?? 0) > PREVIEW_MAX_BUFFERED_BYTES) return true;

    const ts = now();
    const hasImage = !frame.unchanged;
    if (hasImage) {
      if (typeof frame.jpeg !== "string" || frame.jpeg.length === 0) return false;
      if (Buffer.byteLength(frame.jpeg, "base64") > PREVIEW_MAX_JPEG_BYTES) return false;
    } else {
      if (prevHash === undefined || (stream.resyncPending && stream.controlVersion !== startControlVersion)) {
        // Resync requested a full frame; discard stale unchanged tick so next cycle captures cleanly.
        return false;
      }
      if (stream.lastFrameSentAt !== undefined && ts - stream.lastFrameSentAt < PREVIEW_TICK_MS) {
        stream.lastPausedKey = undefined;
        return false;
      }
    }

    const app = latest.app ?? target.app;
    const title = latest.title ?? target.title;
    const nextSeq = stream.seq >= PREVIEW_MAX_SEQ ? 1 : stream.seq + 1;

    const msg: ComputerFrameMessage = {
      type: "computer.frame",
      streamId: stream.streamId,
      seq: nextSeq,
      callId: target.callId,
      ...(generation > 0 ? { generation } : {}),
      capturedAt: frame.capturedAt,
      window: {
        pid: target.pid,
        windowId: target.windowId,
        ...(app ? { app } : {}),
        ...(title ? { title } : {}),
      },
      width: frame.width,
      height: frame.height,
      ...(hasImage ? { jpeg: frame.jpeg } : {}),
    };

    try {
      stream.ws.send(JSON.stringify(msg));
      stream.seq = nextSeq;
      stream.previousHash = frame.hash;
      stream.lastFrameSentAt = ts;
      stream.lastPausedKey = undefined;
      if (hasImage && stream.controlVersion === startControlVersion) {
        stream.resyncPending = false;
      }
    } catch { /* ignore send errors on closing socket */ }
    return false;
  }
  private kickPreview(stream: PreviewStream) {
    if (!this.isPreviewActive(stream) || stream.inFlight) return;
    stream.inFlight = true;
    const prev = this.previewInFlight;
    const run = (async () => {
      let backpressured = false;
      try {
        if (prev) await prev.catch(() => {});
        if (!this.isPreviewActive(stream)) return;
        backpressured = await this.pollPreviewOnce(stream);
      } finally {
        stream.inFlight = false;
        this.scheduleNextPreview(stream, stream.resyncPending && !backpressured);
      }
    })();
    const tracked = run.finally(() => {
      if (this.previewInFlight === tracked) this.previewInFlight = undefined;
    });
    this.previewInFlight = tracked;
  }
  private handleComputerPreview(ws: WebSocket, event: Record<string, unknown>) {
    if (!this.binding || !this.config || ws !== this.socket || this.stopping) return;
    const streamId = typeof event.streamId === "string" && event.streamId.length > 0 && event.streamId.length <= 128
      ? event.streamId
      : "";
    if (!streamId || typeof event.active !== "boolean") return;
    if (!event.active) {
      if (this.preview?.streamId === streamId) this.stopPreview();
      return;
    }
    if (!this.config.computer || !this.computer.supportsPreview()) {
      this.stopPreview();
      return;
    }
    // Fail-closed: require a positive safe integer `version` and a valid `allowedCallIds` array on every
    // active control message. Invalid/malformed updates immediately stop and release instead of keeping stale auth.
    if (typeof event.version !== "number" || !Number.isSafeInteger(event.version) || event.version < 1) {
      this.stopPreview();
      return;
    }
    const version = event.version;
    if (!Array.isArray(event.allowedCallIds) || event.allowedCallIds.length > PREVIEW_MAX_ALLOWED_CALL_IDS) {
      this.stopPreview();
      return;
    }
    const nextAllowed = new Set<string>();
    for (const item of event.allowedCallIds) {
      if (typeof item !== "string" || item.length === 0 || item.length > 128) {
        this.stopPreview();
        return;
      }
      nextAllowed.add(item);
    }
    const resync = event.resync === true;
    const bindingId = `${this.binding.coreId}:${this.binding.deviceId}`;

    if (this.preview && this.preview.streamId === streamId && this.preview.ws === ws && this.preview.bindingId === bindingId) {
      if (version < this.preview.controlVersion) return;
      if (version === this.preview.controlVersion) {
        // Same-version messages are accepted strictly as identical keepalive renewals.
        if (!sameStringSet(this.preview.allowedCallIds, nextAllowed)) return;
        this.resetPreviewIdleTimer(this.preview);
        return;
      }
      this.resetPreviewIdleTimer(this.preview);
      this.preview.controlVersion = version;
      const allowedChanged = !sameStringSet(this.preview.allowedCallIds, nextAllowed);
      this.preview.allowedCallIds = nextAllowed;
      if (resync) {
        this.preview.resyncPending = true;
        this.clearPreviewDedup(this.preview);
        if (this.preview.inFlight && this.preview.inFlightSentPreviousHash) {
          this.preview.captureAbort?.abort();
        }
      }
      if (allowedChanged) {
        const currentTarget = this.computer.previewTarget;
        const currentAllowed = Boolean(currentTarget?.callId && nextAllowed.has(currentTarget.callId));
        if (this.preview.inFlight && this.preview.inFlightCallId && !nextAllowed.has(this.preview.inFlightCallId)) {
          this.clearPreviewDedup(this.preview);
          this.preview.captureAbort?.abort();
          this.releasePreviewSession();
        } else if (nextAllowed.size === 0 || !currentAllowed) {
          this.clearPreviewDedup(this.preview);
          this.releasePreviewSession();
        }
      }
      if (!this.preview.inFlight && (resync || allowedChanged)) {
        clearTimeout(this.preview.nextTimer);
        this.preview.nextTimer = undefined;
        this.kickPreview(this.preview);
      }
      return;
    }
    this.stopPreview();
    const stream: PreviewStream = {
      streamId,
      ws,
      bindingId,
      controlVersion: version,
      allowedCallIds: nextAllowed,
      resyncPending: resync,
      seq: 0,
      pendingRevokedCallIds: [],
      inFlight: false,
    };
    this.preview = stream;
    this.resetPreviewIdleTimer(stream);
    this.kickPreview(stream);
  }
  private stopTelemetry() {
    clearTimeout(this.telemetryInitTimer); this.telemetryInitTimer = undefined;
    clearInterval(this.telemetryTimer); this.telemetryTimer = undefined;
    this.telemetryRunId++;
    this.telemetryInFlight = false;
    this.prevCpuSample = undefined;
  }
  private async sendTelemetry(ws: WebSocket) {
    if (this.telemetryInFlight || !ws || this.socket !== ws || ws.readyState !== WebSocket.OPEN || this.stopping) return;
    const runId = this.telemetryRunId;
    this.telemetryInFlight = true;
    try {
      const memUsedBytes = await macosUsedMemBytesAsync(os.totalmem());
      if (this.telemetryRunId !== runId || !ws || this.socket !== ws || ws.readyState !== WebSocket.OPEN || this.stopping) return;
      const { metrics, cpu } = collectHostTelemetry(this.prevCpuSample, this.config?.root, { memUsedBytes, skipMacosVmStat: true });
      this.prevCpuSample = cpu;
      ws.send(JSON.stringify({ type: "telemetry", metrics }));
    } catch { /* ignore telemetry errors */ }
    finally {
      if (this.telemetryRunId === runId) this.telemetryInFlight = false;
    }
  }
  private startTelemetry(ws: WebSocket) {
    this.stopTelemetry();
    this.prevCpuSample = snapshotCpu();
    this.telemetryInitTimer = setTimeout(() => {
      this.telemetryInitTimer = undefined;
      void this.sendTelemetry(ws);
    }, 450);
    this.telemetryInitTimer.unref();
    this.telemetryTimer = setInterval(() => { void this.sendTelemetry(ws); }, 10_000);
    this.telemetryTimer.unref();
  }
  sendHello(ws = this.socket) {
    if (!ws || this.socket !== ws || ws.readyState !== WebSocket.OPEN || this.stopping || !this.config) return;
    const cli = this.bridge;
    const ident = this.identity();
    this.lastReportedCollectorIdentity = `${ident.tokendanceInstallationId ?? ""}|${ident.collectorOwner}`;
    const computer = this.config.computer === true && this.computer.available();
    const computerPreview = computer ? this.computer.supportsPreview() : undefined;
    this.lastReportedComputerPreview = computerPreview ?? null;
    ws.send(JSON.stringify({
      type: "hello",
      policyVersion: this.config.policyVersion,
      read: true,
      exec: this.config.exec,
      computer,
      ...(computerPreview !== undefined
        ? {
            computerPreview,
            ...(computerPreview ? { computerPreviewVersion: COMPUTER_PREVIEW_PROTOCOL_VERSION } : {}),
          }
        : {}),
      identity: ident,
      platform: ident.platform,
      ...(cli ? { cliAgents: cli.capability() } : {}),
    }));
  }
  private syncComputerPreviewCapability(previousSupportsPreview?: boolean) {
    const currentSupports = this.computer.supportsPreview();
    if (
      !currentSupports &&
      (previousSupportsPreview === true || this.lastReportedComputerPreview === true)
    ) {
      this.markPreviewHelperStateLost();
    }
    if (!this.socket || this.socket.readyState !== WebSocket.OPEN || !this.binding || this.stopping || !this.config) return;
    const computer = this.config.computer === true && this.computer.available();
    const currentReported: boolean | null = computer ? currentSupports : null;
    const changedSinceHello = this.lastReportedComputerPreview !== undefined && currentReported !== this.lastReportedComputerPreview;
    const changedSinceCall = previousSupportsPreview !== undefined && currentSupports !== previousSupportsPreview;
    if (!changedSinceHello && !changedSinceCall) return;
    if (!currentSupports) this.stopPreview();
    this.sendHello(this.socket);
  }
  private syncCollectorIdentity() {
    if (!this.socket || this.socket.readyState !== WebSocket.OPEN || !this.binding || this.stopping) return;
    const current = `${this.collector.installationId() ?? ""}|${this.collector.owner()}`;
    if (current === this.lastReportedCollectorIdentity) return;
    this.sendHello(this.socket);
  }
  identity() {
    const instId = this.collector.installationId();
    return {
      hostname: os.hostname(),
      platform: process.platform === "win32" ? "windows" : process.platform === "darwin" ? "macos" : "linux",
      os: os.type(),
      release: os.release(),
      architecture: os.arch(),
      supported: ["device.info", "device.list", "device.read", "device.exec", "secret-material", ...(this.computer.available() ? ["device.computer"] : []), ...(this.bridge ? ["cli.agents"] : [])],
      ...(instId ? { tokendanceInstallationId: instId } : {}),
      collectorOwner: this.collector.owner(),
    };
  }
  /** Agent mode runs while this build supports it and the device setting is on (default on). */
  agentEnabled(config = this.config) { return !!this.agent && config?.cliAgents !== false; }
  /** Creates or drops the bridge to match the setting; a reconnect starts from an unlinked bridge. */
  syncBridge() {
    if (this.agentEnabled() && !this.bridge) this.bridge = new CliAgentBridge({ ...this.agent, dir: path.join(this.store.dir, "node") });
    else if (!this.agentEnabled() && this.bridge) { const old = this.bridge; this.bridge = undefined; void old.detach(); }
    else this.bridge?.unlink();
  }
  private bridgeLink(ws: WebSocket) {
    const open = () => ws.readyState === WebSocket.OPEN && ws === this.socket;
    return {
      json: (message: unknown) => { if (!open()) return false; ws.send(JSON.stringify(message)); return true; },
      binary: (frame: Uint8Array) => { if (!open()) return false; ws.send(frame, { binary: true }); return true; },
    };
  }
  constructor(readonly store: Pick<CoreStore, "dir" | "get" | "run" | "encrypt" | "decrypt">, readonly changed: () => void, enabled = true, readonly agent: AgentModeOptions | null = null) {
    this.computer.onCapabilityChange = (supported) => {
      if ((supported ?? this.computer.supportsPreview()) === false) {
        this.markPreviewHelperStateLost();
      }
      this.syncComputerPreviewCapability();
    };
    this.computer.onPreviewTargetChange = (_target, generation, previous) => this.onComputerPreviewTargetChanged(previous, generation);
    const dir = path.join(store.dir, "node"); mkdirSync(dir, { recursive: true });
    this.journal = new DatabaseSync(path.join(dir, "node.db"));
    if (!this.journal.prepare("SELECT name FROM sqlite_master WHERE name='node_bindings'").get()) this.journal.exec(readFileSync(new URL("./node-schema.sql", import.meta.url), "utf8"));
    this.journal.exec("PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL; PRAGMA foreign_keys=ON; PRAGMA busy_timeout=5000;");
    this.journal.exec(nodeRetentionSchema);
    const prune = () => {
      try { pruneNodeCalls(this.journal); } catch { console.warn("Device call retention will retry"); }
    };
    prune();
    this.retentionTimer = setInterval(prune,60_000);
    this.retentionTimer.unref();
    this.journal.prepare("UPDATE node_calls SET status='unknown' WHERE status IN ('running','received')").run();
    // On restart these reads have no surviving executor or usable observation.
    // Persist a failed receipt so reconnect can acknowledge it without manual review.
    for (const row of this.journal.prepare("SELECT binding_id,call_id,capability,arguments_json FROM node_calls WHERE status='unknown'").all()) {
      if (!isDeviceRead(String(row.capability), JSON.parse(String(row.arguments_json)))) continue;
      const json = JSON.stringify({ error: "设备读取中断，未保存读取结果。", reconciled: true, outcome: "confirmed_stopped" });
      this.journal.prepare("UPDATE node_calls SET status='failed',result_json=?,result_hash=?,finished_at=?,version=version+1 WHERE binding_id=? AND call_id=? AND status='unknown'").run(json, hash(json), now(), row.binding_id, row.call_id);
    }
    const saved = store.get("SELECT ciphertext FROM secrets WHERE id='node-config'");
    if (saved && enabled) { this.config = JSON.parse(store.decrypt(String(saved.ciphertext))); this.connect(); }
  }
  publicState() { return { status: this.status, origin: this.config?.origin ?? "", root: this.config?.root ?? "", exec: this.config?.exec ?? false, computer: this.config?.computer ?? false, computerSupported: this.computer.available(), cliAgents: this.agent ? { enabled: this.agentEnabled(), ...(this.bridge?.state() ?? { hc: "starting" as const, hcError: "", engines: [] }) } : null, deviceId: this.binding?.deviceId ?? "", connected: this.socket?.readyState === WebSocket.OPEN, unknownCalls: this.journal.prepare("SELECT call_id,capability,arguments_json,version FROM node_calls WHERE status='unknown'").all() }; }
  configure(data: Record<string, unknown>) {
    if (this.executing) throw new Error("设备执行中，请等调用结束再更改授权");
    const origin = new URL(text(data.origin, 2048));
    const privateHost = (isIP(origin.hostname) === 4 && /^(127\.|10\.|192\.168\.|172\.(1[6-9]|2\d|3[01])\.)/.test(origin.hostname)) || origin.hostname === "localhost";
    if (origin.username || origin.password || origin.search || origin.hash || (origin.protocol !== "https:" && !(origin.protocol === "http:" && privateHost))) throw new Error("Core 地址须为 HTTPS 或私有网络 HTTP");
    const root = typeof data.root === "string" && data.root.trim() ? realpathSync(text(data.root, 4096)) : "";
    if (root && !statSync(root).isDirectory()) throw new Error("请选择一个文件夹");
    const exec = data.exec !== false, computer = data.computer === undefined ? this.computer.available() : data.computer === true;
    if (data.computer === true && !this.computer.available()) throw new Error("本机 computer use 运行时不可用");
    const token = typeof data.token === "string" && data.token.trim() ? text(data.token, 200) : this.config?.token;
    if (!token) throw new Error("请输入 Core 生成的设备配对令牌");
    const cliAgents = this.agent ? (data.cliAgents === undefined ? this.config?.cliAgents !== false : data.cliAgents === true) : false;
    this.stopTelemetry();
    this.stopPreview();
    if (!computer || this.config?.token !== token) this.computer.clearPreviewTarget();
    this.socket?.close(); clearTimeout(this.timer);
    const changedPolicy = !this.config || this.config.root !== root || this.config.token !== token || this.config.exec !== exec || (this.config.computer ?? false) !== computer || (this.agent ? this.config.cliAgents !== false : false) !== cliAgents;
    this.config = { origin: origin.origin, root, token, exec, computer, cliAgents, policyVersion: (this.config?.policyVersion ?? 0) + (changedPolicy ? 1 : 0) };
    this.store.run("INSERT INTO secrets VALUES('node-config',?) ON CONFLICT(id) DO UPDATE SET ciphertext=excluded.ciphertext", this.store.encrypt(JSON.stringify(this.config)));
    this.connect(); return this.publicState();
  }
  connect() {
    if (this.stopping || !this.config) return;
    this.stopPreview();
    const endpoint = new URL(this.config.origin); endpoint.protocol = endpoint.protocol === "https:" ? "wss:" : "ws:"; endpoint.pathname = "/dcp/v1/connect";
    // Core may send one Agent attachment (base64 of CLI_ATTACH_MAX_BYTES) in a single message
    const ws = new WebSocket(endpoint, { headers: { Authorization: `Bearer ${this.config.token}` }, maxPayload: CLI_LINK_FRAME_MAX, handshakeTimeout: 10_000 });
    this.socket = ws; this.collectorBootstrappedFor = undefined; this.lastReportedCollectorIdentity = ""; this.lastReportedComputerPreview = undefined; this.status = "连接中"; this.syncBridge(); this.changed();
    const hello = () => {
      this.sendHello(ws);
      if (this.config?.computer && !this.computer.supportsPreview() && this.socket === ws && !this.stopping) {
        void this.computer.probePreview().then(() => {
          if (this.socket === ws && !this.stopping) this.syncComputerPreviewCapability();
        }).catch(() => {});
      }
    };
    ws.on("open", () => { if (this.socket !== ws || this.stopping) return; const cli = this.bridge; if (cli) void cli.prepare().then(hello, hello); else hello(); });
    ws.on("message", (raw, isBinary) => {
      try {
        if (isBinary) { if (ws === this.socket && this.binding) this.bridge?.binary(new Uint8Array(rawBuffer(raw))); return; }
        const event = JSON.parse(raw.toString());
        if (typeof event?.type === "string" && event.type.startsWith("cli.")) { if (ws === this.socket && this.binding) this.bridge?.handle(event); return; }
        const operation = this.message(ws, event).catch(() => ws.close(1008, "Invalid command")); this.operations.add(operation); void operation.finally(() => this.operations.delete(operation));
      } catch { ws.close(1008, "Invalid message"); }
    });
    ws.on("error", () => { if (this.socket !== ws || this.stopping) return; this.status = "连接失败，检查 Core 地址和配对令牌"; this.changed(); });
    ws.on("close", () => {
      if (this.socket !== ws || this.stopping) return;
      this.stopTelemetry();
      this.stopPreview();
      this.bridge?.unlink();
      this.status = "离线，正在重连"; this.changed(); this.timer = setTimeout(() => this.connect(), 5000);
    });
  }
  async message(ws: WebSocket, event: Record<string, unknown>) {
    if (ws !== this.socket || this.stopping) return;
    if (event.type === "bound") {
      const coreId = text(event.coreId, 100), deviceId = text(event.deviceId, 100), ownerId = text(event.ownerId, 100), bindingId = coreId + ":" + deviceId;
      const previousBindingId = this.binding ? `${this.binding.coreId}:${this.binding.deviceId}` : undefined;
      if (previousBindingId && previousBindingId !== bindingId) {
        this.stopPreview();
        this.computer.clearPreviewTarget();
      }
      this.journal.exec("BEGIN IMMEDIATE");
      try {
        this.journal.prepare("UPDATE node_bindings SET status='revoked' WHERE id!=?").run(bindingId);
        this.journal.prepare("INSERT INTO node_bindings VALUES(?,?,?,?,?,NULL,'active',?) ON CONFLICT(id) DO UPDATE SET status='active',core_origin=excluded.core_origin").run(bindingId, coreId, deviceId, ownerId, this.config!.origin, now());
        this.journal.prepare("INSERT INTO local_grants VALUES(?,'shared',?,?,?,'active',?) ON CONFLICT(binding_id,id) DO UPDATE SET policy_version=excluded.policy_version,scope_json=excluded.scope_json,root_mapping_ref=excluded.root_mapping_ref,status='active',updated_at=excluded.updated_at").run(bindingId, this.config!.policyVersion, JSON.stringify({ info: true, read: !!this.config!.root, exec: this.config!.exec, computer: this.config!.computer === true }), this.config!.root, now());
        this.journal.exec("COMMIT");
      } catch (e) { this.journal.exec("ROLLBACK"); throw e; }
      this.binding = { coreId, deviceId, ownerId }; this.status = "已连接"; this.changed();
      this.syncComputerPreviewCapability();
      this.startTelemetry(ws);
      if (this.bridge && this.config) { this.bridge.setScope(this.config.origin, ownerId); this.bridge.link(this.bridgeLink(ws)); }
      if (this.collectorBootstrappedFor !== bindingId) {
        this.collectorBootstrappedFor = bindingId;
        if (this.collector.needsBootstrap(ownerId)) ws.send(JSON.stringify({ type: "collector.bootstrap" }));
        else void this.collector.ensureRunning();
      }
      for (const row of this.journal.prepare("SELECT * FROM node_calls WHERE binding_id=? AND result_acknowledged_at IS NULL").all(bindingId)) this.deliver(ws, row);
    }
    if (event.type === "collector.bootstrap.result") {
      if (event.ok === true && event.payload && typeof event.payload === "object") {
        const p = event.payload as Partial<CollectorBootstrapPayload>;
        if (typeof p.apiBaseUrl === "string" && typeof p.sessionBearer === "string" && p.apiBaseUrl && p.sessionBearer) {
          void this.collector.applyBootstrap({
            apiBaseUrl: p.apiBaseUrl,
            sessionBearer: p.sessionBearer,
            deviceGrantToken: typeof p.deviceGrantToken === "string" ? p.deviceGrantToken : undefined,
            bindingStatusVersion: typeof p.bindingStatusVersion === "number" ? p.bindingStatusVersion : 1,
            expiresAt: typeof p.expiresAt === "string" ? p.expiresAt : "",
          }, this.binding?.ownerId);
        }
      } else if (this.collector.hasSavedSession()) {
        void this.collector.ensureRunning();
      }
      return;
    }
    if (event.type === "ack" && this.binding) this.journal.prepare("UPDATE node_calls SET result_acknowledged_at=coalesce(result_acknowledged_at,?) WHERE binding_id=? AND call_id=? AND result_hash=?").run(now(), this.binding.coreId + ":" + this.binding.deviceId, String(event.callId), String(event.resultHash));
    if (event.type === "reconcile" && this.binding && ws === this.socket && Array.isArray(event.calls)) {
      const bindingId = this.binding.coreId + ":" + this.binding.deviceId;
      for (const call of event.calls.slice(0, 100) as Array<{ id: string; argument_hash: string }>) {
        const row = this.journal.prepare("SELECT * FROM node_calls WHERE binding_id=? AND call_id=?").get(bindingId, call.id);
        if (row) this.deliver(ws, row);
        else if (this.wasRetired(bindingId,String(call.id))) ws.send(JSON.stringify({ type: "unknown", callId: call.id }));
        else {
          const result = { error: "设备持久日志确认未收到该调用，未执行", reconciled: true, outcome: "confirmed_not_executed" };
          ws.send(JSON.stringify({ type: "result", callId: call.id, argumentHash: call.argument_hash, resultHash: hash(JSON.stringify(result)), result, failed: true }));
        }
      }
    }
    if (event.type === "computer.preview") {
      this.handleComputerPreview(ws, event);
      return;
    }
    if (event.type === "cancel") {
      if (!this.binding || ws !== this.socket) throw new Error("Device is not bound");
      const bindingId = this.binding.coreId + ":" + this.binding.deviceId;
      const callId = text(event.callId, 100);
      const row = this.journal.prepare("SELECT * FROM node_calls WHERE binding_id=? AND call_id=?").get(bindingId, callId);
      // Reconciliation will acknowledge a command absent from the journal;
      // cancellation itself must never create or execute a missing command.
      if (!row) return;
      if (row.argument_hash !== event.argumentHash) throw new Error("Cancellation identity conflict");
      if (this.activeCall?.bindingId === bindingId && this.activeCall.callId === callId && this.activeCall.digest === event.argumentHash) this.activeCall.controller.abort();
      else this.deliver(ws, row);
      return;
    }
    if (event.type !== "call") return;
    if (!this.binding || !this.config || ws !== this.socket) throw new Error("Device is not bound");
    const callId = text(event.callId, 100), envelope = text(event.canonicalEnvelope, 100_000), digest = hash(envelope), source = JSON.parse(envelope) as Record<string, unknown>;
    if (event.argumentHash !== digest || source.callId !== callId || source.targetId !== this.binding.deviceId) throw new Error("DCP identity conflict");
    const bindingId = this.binding.coreId + ":" + this.binding.deviceId;
    const old = this.journal.prepare("SELECT * FROM node_calls WHERE binding_id=? AND call_id=?").get(bindingId, callId);
    if (old) { if (old.argument_hash !== digest || old.canonical_envelope !== envelope) throw new Error("Immutable call conflict"); this.deliver(ws, old); return; }
    if (this.wasRetired(bindingId,callId)) { ws.send(JSON.stringify({ type: "unknown",callId })); return; }
    // Past this point the call is not in the journal, so each refusal is answered
    // with a confirmed "not executed". Dropping the socket instead would hide the
    // reason and leave Core waiting out its timeout and a reconnect.
    if (Number(event.localPolicyVersion) !== this.config.policyVersion) return this.refuse(ws, callId, digest, "设备本地权限版本已变化，未执行");
    if (this.executing || this.journal.prepare("SELECT call_id FROM node_calls WHERE binding_id=? AND status IN ('received','running','unknown')").get(bindingId)) return this.refuse(ws, callId, digest, "设备正在执行其他调用或有未核实的调用，未执行");
    // The lease is a duration counted from receipt. Core's wall clock and this
    // device's drift apart (an unsynced PC is ahead or behind by seconds), so the
    // absolute `leaseExpiresAt` is only checked for being wildly stale.
    const received = now(), expires = Number(event.leaseExpiresAt), deadline = Number(event.deadlineAt), leaseSeq = Number(event.leaseSeq);
    const leaseMs = event.leaseMs === undefined ? DEVICE_LEASE_MS : Number(event.leaseMs);
    if (!Number.isSafeInteger(expires) || !Number.isSafeInteger(deadline) || !Number.isSafeInteger(leaseMs) || leaseMs < 1 || leaseMs > DEVICE_LEASE_MS || deadline < expires || !Number.isSafeInteger(leaseSeq) || leaseSeq < 1) return this.refuse(ws, callId, digest, "执行租约无效，未启动操作");
    if (expires < received - CLOCK_SKEW_TOLERANCE_MS) return this.refuse(ws, callId, digest, "设备系统时钟与 Core 相差超过 5 分钟，请校准系统时间；未启动操作");
    const leaseEnd = received + leaseMs;
    const execEnd = received + Math.min(DEVICE_DEADLINE_MS, leaseMs + Math.max(0, deadline - expires));
    const capability = text(source.capability, 50), args = source.arguments as Record<string, unknown>;
    if (!["device.info", "device.list", "device.read", "device.exec", "device.computer"].includes(capability)) return this.refuse(ws, callId, digest, "设备不支持该能力，未执行");
    // Transient secret material is kept strictly in memory for this call and never written to node_calls.
    let secretMaterial: { env?: Record<string, string>; text?: string; labels?: Record<string, string> } | undefined;
    const rawMaterial = event.secretMaterial;
    if (rawMaterial && typeof rawMaterial === "object" && !Array.isArray(rawMaterial)) {
      const m = rawMaterial as Record<string, unknown>;
      const env = m.env && typeof m.env === "object" && !Array.isArray(m.env)
        ? Object.fromEntries(Object.entries(m.env as Record<string, unknown>).filter((entry): entry is [string, string] => typeof entry[1] === "string"))
        : undefined;
      const labels = m.labels && typeof m.labels === "object" && !Array.isArray(m.labels)
        ? Object.fromEntries(Object.entries(m.labels as Record<string, unknown>).filter((entry): entry is [string, string] => typeof entry[1] === "string"))
        : undefined;
      const secretText = typeof m.text === "string" ? m.text : undefined;
      if (env || secretText !== undefined) secretMaterial = { ...(env ? { env } : {}), ...(secretText !== undefined ? { text: secretText } : {}), ...(labels ? { labels } : {}) };
    }
    if (secretRefsIn(args).length > 0 && !secretMaterial) {
      return this.refuse(ws, callId, digest, "缺少密钥执行材料，未启动操作");
    }
    const maskEntries: MaskEntry[] = [];
    if (secretMaterial?.env) {
      for (const [envKey, val] of Object.entries(secretMaterial.env)) {
        if (val.length >= 4) maskEntries.push({ value: val, label: secretMaterial.labels?.[envKey] ?? envKey });
      }
    }
    if (typeof secretMaterial?.text === "string" && secretMaterial.text.length >= 4) {
      maskEntries.push({ value: secretMaterial.text, label: secretMaterial.labels?.text ?? "密钥" });
    }
    this.journal.prepare("INSERT INTO node_calls(binding_id,call_id,local_grant_id,local_policy_version,capability,arguments_json,canonical_envelope,argument_hash,status,lease_seq,lease_expires_at,deadline_at,received_at) VALUES(?,?,'shared',?,?,?,?,?,'received',?,?,?,?)").run(bindingId, callId, this.config.policyVersion, capability, JSON.stringify(args), envelope, digest, leaseSeq, expires, deadline, received);
    this.executing = true;
    const controller = new AbortController();
    this.activeCall = { bindingId, callId, digest, controller };
    this.journal.prepare("UPDATE node_calls SET status='running' WHERE binding_id=? AND call_id=?").run(bindingId, callId);
    let result: unknown, failed = false;
    let streamMasked = 0;
    try {
      const root = this.config.root || os.homedir();
      if (now() >= leaseEnd) throw new Error("执行租约已过期，未启动操作");
      if (capability === "device.info") result = { ...this.identity(), granted: { info: true, read: true, exec: this.config.exec, computer: this.config.computer === true } };
      else if (capability === "device.computer") {
        if (!this.config.computer) throw new Error("目标设备未提供屏幕控制执行器");
        const op = text(args.operation, 80);
        const rawParams = args.parameters && typeof args.parameters === "object" ? (args.parameters as Record<string, unknown>) : undefined;
        const params: Record<string, unknown> = { ...rawParams };
        if (typeof secretMaterial?.text === "string" && (op === "type_text" || op === "set_value")) {
          if (typeof params.text === "string" && parseExactSecretTemplate(params.text)) {
            params.text = secretMaterial.text;
          } else if (op === "set_value" && typeof params.value === "string" && parseExactSecretTemplate(params.value)) {
            params.value = secretMaterial.text;
          }
        }
        const beforeSupportsPreview = this.computer.supportsPreview();
        try {
          result = await this.computer.execute(op, params, Math.min(110_000, execEnd - now()), controller.signal, callId);
          failed = (result as { isError?: boolean }).isError === true;
        } finally {
          this.syncComputerPreviewCapability(beforeSupportsPreview);
        }
      } else if (capability === "device.exec") {
        result = await this.command(text(args.command, 16_000), root, Math.min(110_000, execEnd - now()), controller.signal, secretMaterial?.env, maskEntries);
        streamMasked = result && typeof result === "object" && typeof (result as { masked?: unknown }).masked === "number" ? (result as { masked: number }).masked : 0;
        failed = !!(result as { error?: string }).error;
      } else {
        const file = confined(root, typeof args.path === "string" ? args.path : ".");
        if (capability === "device.list") result = { path: args.path ?? ".", entries: readdirSync(file, { withFileTypes: true }).slice(0, 300).map((f) => ({ name: f.name, directory: f.isDirectory(), link: f.isSymbolicLink() })) };
        else {
          const handle = openSync(file, "r");
          try {
            const stat = fstatSync(handle);
            const isVideo = isVideoFileName(file);
            if (!stat.isFile() || stat.size > (isVideo ? CLI_VIDEO_MAX_BYTES : 20 * 1024 * 1024)) throw new Error(isVideo ? "只支持 25 MB 以内的视频" : "只支持 20 MB 以内的文件");
            const buffer = readFileSync(handle);
            const imageType = /\.png$/i.test(file) ? "image/png" : /\.jpe?g$/i.test(file) ? "image/jpeg" : /\.webp$/i.test(file) ? "image/webp" : "";
            const videoType = isVideo ? cliVideoMime(buffer) : undefined;
            if (imageType) {
              // Images go to the model as images; Core also shows them in the chat.
              if (buffer.length > 5 * 1024 * 1024) throw new Error("图片超过 5 MB，无法读取");
              result = { path: args.path, mime: imageType, size: buffer.length, images: [{ type: "image", mimeType: imageType, data: buffer.toString("base64") }] };
            } else if (videoType) {
              // Videos are published to the chat for playback & download; Core strips raw bytes before storing tool results.
              result = { path: args.path, mime: videoType, size: buffer.length, videos: [{ type: "video", mimeType: videoType, data: buffer.toString("base64") }] };
            } else if (/\.pdf$/i.test(file)) {
              // The Linux node ships without the PDF reader.
              const pdfjs = await import("pdfjs-dist/legacy/build/pdf.mjs").catch(() => { throw new Error("这台设备不支持读取 PDF"); });
              const loading = pdfjs.getDocument({ data: new Uint8Array(buffer), useSystemFonts: false });
              const pdf = await loading.promise;
              let extracted = "";
              try { for (let page = 1; page <= Math.min(pdf.numPages, 100); page++) { const content = await (await pdf.getPage(page)).getTextContent(); extracted += `\n[Page ${page}]\n` + content.items.map((item) => "str" in item ? item.str : "").join(" "); if (extracted.length > 80_000) break; } }
              finally { await loading.destroy(); }
              result = { path: args.path, text: extracted.slice(0, 80_000), truncated: extracted.length > 80_000, pages: pdf.numPages };
            } else result = { path: args.path, text: buffer.toString("utf8").slice(0, 80_000), truncated: buffer.length > 80_000 };
          } finally { closeSync(handle); }
        }
      }
    } catch (error) { failed = true; result = { error: error instanceof Error ? error.message : "执行失败" }; }
    finally {
      this.executing = false;
      this.activeCall = undefined;
      secretMaterial = undefined;
    }
    if (maskEntries.length > 0) {
      const masked = maskDeep(result, maskEntries);
      result = masked.value;
      const totalMasked = streamMasked + masked.count;
      if (totalMasked > 0 && result && typeof result === "object" && !Array.isArray(result)) {
        (result as Record<string, unknown>).masked = totalMasked;
      }
      maskEntries.length = 0;
    }
    if (capability === "device.computer" && (result as { unknown?: boolean })?.unknown) {
      this.journal.prepare("UPDATE node_calls SET status='unknown',version=version+1 WHERE binding_id=? AND call_id=?").run(bindingId, callId);
      this.deliver(ws, this.journal.prepare("SELECT * FROM node_calls WHERE binding_id=? AND call_id=?").get(bindingId, callId)!); this.changed(); return;
    }
    const json = JSON.stringify(result);
    this.journal.prepare("UPDATE node_calls SET status=?,result_json=?,result_hash=?,finished_at=?,version=version+1 WHERE binding_id=? AND call_id=?").run(failed ? "failed" : "succeeded", json, hash(json), now(), bindingId, callId);
    this.deliver(ws, this.journal.prepare("SELECT * FROM node_calls WHERE binding_id=? AND call_id=?").get(bindingId, callId)!);
    this.changed();
  }
  /** Answers a call that never reached the journal; Core fails it immediately instead of timing out. */
  refuse(ws: WebSocket, callId: string, argumentHash: string, error: string) {
    if (ws.readyState !== WebSocket.OPEN) return;
    const result = { error, rejected: true, outcome: "confirmed_not_executed" };
    ws.send(JSON.stringify({ type: "result", callId, argumentHash, resultHash: hash(JSON.stringify(result)), result, failed: true }));
  }
  deliver(ws: WebSocket, row: Record<string, unknown>) {
    // An owned operation can finish after its transport reconnects. Deliver
    // the durable receipt to the current socket only for the same binding.
    if (this.socket && ws !== this.socket && this.binding && row.binding_id === this.binding.coreId + ":" + this.binding.deviceId) ws = this.socket;
    if (ws.readyState !== WebSocket.OPEN) return;
    if (row.status === "unknown") ws.send(JSON.stringify({ type: "unknown", callId: row.call_id }));
    else if (row.result_json) ws.send(JSON.stringify({ type: "result", callId: row.call_id, argumentHash: row.argument_hash, resultHash: row.result_hash, result: JSON.parse(String(row.result_json)), failed: row.status === "failed" }));
  }
  command(
    command: string,
    root: string,
    timeout: number,
    signal?: AbortSignal,
    extraEnv?: Record<string, string>,
    maskEntries: readonly MaskEntry[] = [],
  ) {
    // Terminal authority is explicit and covers all OS rights of this user;
    // cwd is convenience, never described as a shell security sandbox.
    return new Promise((resolve) => {
      if (signal?.aborted) { resolve({ error: "用户停止了终端执行", cancelled: true }); return; }
      // Device calls have no interactive input channel. An open, unwritten
      // stdin pipe can leave PowerShell (or a command reading stdin) waiting
      // until the lease expires, even with -NonInteractive.
      const env = process.platform === "win32"
        ? { ...windowsCommandEnvironment(), ...extraEnv }
        : { ...posixCommandEnvironment(), ...extraEnv };
      const child = process.platform === "win32"
        ? spawn("powershell.exe", ["-NoLogo", "-NonInteractive", "-NoProfile", "-Command", windowsUtf8Prelude + command], { cwd: root, windowsHide: true, stdio: ["ignore", "pipe", "pipe"], env })
        : spawn("/bin/sh", ["-c", command], { cwd: root, detached: true, stdio: ["ignore", "pipe", "pipe"], env });
      this.commands.add(child);
      const outCollector = new BoundedOutputCollector(200_000, 50_000, maskEntries);
      const errCollector = new BoundedOutputCollector(40_000, 10_000, maskEntries);
      let timedOut = false, cancelled = false;
      const kill = () => stopOwnedCommand(child);
      const abort = () => { cancelled = true; kill(); };
      signal?.addEventListener("abort", abort, { once: true });
      if (signal?.aborted) abort();
      child.stdout.on("data", (data: Buffer) => { outCollector.push(data); });
      child.stderr.on("data", (data: Buffer) => { errCollector.push(data); });
      const timer = setTimeout(() => { timedOut = true; kill(); }, Math.max(1, timeout));
      const cleanup = () => { clearTimeout(timer); signal?.removeEventListener("abort", abort); this.commands.delete(child); };
      child.once("error", (e) => { cleanup(); resolve({ error: e.message }); });
      child.once("close", (code) => {
        cleanup();
        const outDone = outCollector.finish();
        const errDone = errCollector.finish();
        const streamMasked = outDone.masked + errDone.masked;
        resolve({
          stdout: outDone.text,
          stderr: errDone.text,
          code,
          timedOut,
          ...(streamMasked > 0 ? { masked: streamMasked } : {}),
          ...(cancelled ? { cancelled: true, error: "用户停止了终端执行" } : {}),
        });
      });
    });
  }
  reconcile(callId: string, version: number) {
    if (this.executing) throw new Error("仍有调用在执行中");
    const row = this.journal.prepare("SELECT * FROM node_calls WHERE call_id=? AND status='unknown' AND version=?").get(callId, version);
    if (!row) throw new Error("调用状态已变化");
    const json = JSON.stringify({ error: "设备用户已核实此调用停止；结果不可恢复，未再次执行", reconciled: true });
    this.journal.prepare("UPDATE node_calls SET status='failed',result_json=?,result_hash=?,finished_at=?,version=version+1 WHERE binding_id=? AND call_id=? AND status='unknown' AND version=?").run(json, hash(json), now(), row.binding_id, callId, version);
    if (this.socket) this.deliver(this.socket, this.journal.prepare("SELECT * FROM node_calls WHERE binding_id=? AND call_id=?").get(row.binding_id, callId)!);
    this.changed();
  }
  private wasRetired(bindingId: string, callId: string) {
    return this.journal.prepare("SELECT 1 FROM retired_call_keys WHERE digest=?").get(retentionKey("node",bindingId,callId));
  }
  async close() {
    clearInterval(this.retentionTimer);
    this.stopTelemetry();
    this.stopPreview();
    this.stopping = true; clearTimeout(this.timer); this.socket?.terminate();
    this.computer.beginClose();
    this.activeCall?.controller.abort();
    for (const child of this.commands) stopOwnedCommand(child);
    const bridge = this.bridge; this.bridge = undefined;
    await Promise.allSettled([...this.operations, this.previewInFlight, bridge?.detach(), this.collector.stop()]); await this.computer.close(); this.journal.close();
  }
}
