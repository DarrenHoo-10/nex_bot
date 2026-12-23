import { randomUUID } from "node:crypto";
import { existsSync, lstatSync, mkdirSync, readFileSync, realpathSync, readdirSync, statSync, statfsSync, openSync, fstatSync, closeSync } from "node:fs";
import path from "node:path";
import { execFile, execFileSync, spawn } from "node:child_process";
import { StringDecoder } from "node:string_decoder";
import { DatabaseSync } from "node:sqlite";
import { isIP } from "node:net";
import { WebSocket } from "ws";
import { hash, now, text } from "./store.ts";
import os from "node:os";
import { ComputerExecutor, isDeviceRead } from "./computer.ts";
import { PowerHelperSupervisor } from "./power-helper.ts";
import { createPlatformDesktopTargetInspector, createPlatformProcessInspector, createPlatformWindowOwnerInspector, } from "./desktop-inspect.ts";
import { nodeRetentionSchema, pruneNodeCalls, retentionKey } from "./call-retention.ts";
import { CliAgentBridge } from "./cli-agents-node/bridge.ts";
import { CollectorSidecarManager } from "./cli-agents-node/collector-sidecar.ts";
import { currentOsUser, deriveScopeKey, endVerifiedProcessTreeWithOutcome, readProcessCreateTime, strictSameProcessStart, verifyProcessTreeExited, } from "./cli-agents-node/ownership.ts";
import { DEVICE_DEADLINE_MS, DEVICE_LEASE_MS } from "./devices.ts";
import { CLI_LINK_FRAME_MAX } from "../../shared/cli-agents.ts";
import { CLI_VIDEO_MAX_BYTES, cliVideoMime, isVideoFileName } from "../../shared/cli-images.ts";
import { COMPUTER_PREVIEW_PROTOCOL_VERSION, PREVIEW_FRAME_INTERVAL_MS, PREVIEW_IDLE_STOP_MS, PREVIEW_MAX_ALLOWED_CALL_IDS, PREVIEW_MAX_BUFFERED_BYTES, PREVIEW_MAX_JPEG_BYTES, PREVIEW_MAX_SEQ, PREVIEW_TICK_MS, } from "../../shared/computer-preview.ts";
import { StreamMasker, maskDeep, parseExactSecretTemplate, secretRefsIn } from "../../shared/secrets.ts";
function snapshotCpu() {
    let idle = 0, total = 0;
    for (const cpu of os.cpus()) {
        idle += cpu.times.idle;
        total += cpu.times.user + cpu.times.nice + cpu.times.sys + cpu.times.idle + cpu.times.irq;
    }
    return { idle, total };
}
function cleanCpuModel(raw) {
    if (!raw)
        return undefined;
    const cleaned = raw
        .replace(/\(R\)|\(TM\)|\(C\)/gi, "")
        .replace(/\b(?:Processor|CPU)\b/gi, "")
        .replace(/@\s*[\d.]+\s*[GM]Hz/gi, "")
        .replace(/\s+/g, " ")
        .trim();
    return cleaned ? cleaned.slice(0, 80) : undefined;
}
function linuxAvailableMemBytes() {
    if (process.platform !== "linux")
        return undefined;
    try {
        const raw = readFileSync("/proc/meminfo", "utf8");
        const match = /^MemAvailable:\s+(\d+)\s+kB$/m.exec(raw);
        if (match)
            return Number(match[1]) * 1024;
    }
    catch { /* fallback to os.freemem */ }
    return undefined;
}
/**
 * Parses macOS `vm_stat` output using Activity Monitor's "Memory Used" formula:
 *   App Memory (max(0, Anonymous - Purgeable)) + Wired + Occupied by Compressor.
 * Excludes reclaimable file-backed cache and purgeable pages so a healthy Mac
 * with large Cached Files is not misreported at 95%+ memory usage.
 */
export function parseMacosVmStatUsedBytes(raw, memTotalBytes) {
    const pageMatch = /page size of (\d+) bytes/i.exec(raw);
    const pageSize = pageMatch ? Number(pageMatch[1]) : 0;
    if (!Number.isFinite(pageSize) || pageSize <= 0)
        return undefined;
    const readPages = (label) => {
        const escaped = label.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
        const match = new RegExp(`^${escaped}:\\s+(\\d+)\\.?\\s*$`, "m").exec(raw);
        if (!match)
            return undefined;
        const value = Number(match[1]);
        return Number.isFinite(value) && value >= 0 ? value : undefined;
    };
    const wired = readPages("Pages wired down");
    const compressed = readPages("Pages occupied by compressor") ?? 0;
    const anonymous = readPages("Anonymous pages");
    const purgeable = readPages("Pages purgeable") ?? 0;
    let usedPages;
    if (anonymous !== undefined && wired !== undefined) {
        usedPages = Math.max(0, anonymous - purgeable) + wired + compressed;
    }
    else {
        const active = readPages("Pages active");
        if (active !== undefined && wired !== undefined) {
            usedPages = active + wired + compressed;
        }
    }
    if (usedPages === undefined)
        return undefined;
    return Math.max(0, Math.min(memTotalBytes, Math.round(usedPages * pageSize)));
}
const MACOS_VM_STAT_OPTS = { encoding: "utf8", timeout: 1000, env: { ...process.env, LC_ALL: "C" } };
function macosUsedMemBytesSync(memTotalBytes) {
    if (process.platform !== "darwin")
        return undefined;
    try {
        const raw = execFileSync("/usr/bin/vm_stat", [], { ...MACOS_VM_STAT_OPTS, stdio: ["ignore", "pipe", "ignore"] });
        return parseMacosVmStatUsedBytes(raw, memTotalBytes);
    }
    catch { /* fallback to os.freemem */ }
    return undefined;
}
function macosUsedMemBytesAsync(memTotalBytes) {
    if (process.platform !== "darwin")
        return Promise.resolve(undefined);
    return new Promise((resolve) => {
        execFile("/usr/bin/vm_stat", [], MACOS_VM_STAT_OPTS, (err, stdout) => {
            if (err || typeof stdout !== "string") {
                resolve(undefined);
                return;
            }
            resolve(parseMacosVmStatUsedBytes(stdout, memTotalBytes));
        });
    });
}
export function collectHostTelemetry(prevCpu, rootDir, overrides) {
    const cpus = os.cpus();
    const cpu = snapshotCpu();
    let cpuPercent = 0;
    if (prevCpu && cpu.total > prevCpu.total) {
        const idleDelta = Math.max(0, cpu.idle - prevCpu.idle);
        const totalDelta = cpu.total - prevCpu.total;
        cpuPercent = Math.round(Math.min(100, Math.max(0, (1 - idleDelta / totalDelta) * 100)));
    }
    const memTotalBytes = os.totalmem();
    let memUsedBytes;
    if (typeof overrides?.memUsedBytes === "number" && Number.isFinite(overrides.memUsedBytes)) {
        memUsedBytes = Math.max(0, Math.min(memTotalBytes, Math.round(overrides.memUsedBytes)));
    }
    else {
        const darwinUsed = overrides?.skipMacosVmStat ? undefined : macosUsedMemBytesSync(memTotalBytes);
        if (darwinUsed !== undefined) {
            memUsedBytes = darwinUsed;
        }
        else {
            const availBytes = linuxAvailableMemBytes() ?? os.freemem();
            memUsedBytes = Math.max(0, Math.min(memTotalBytes, memTotalBytes - availBytes));
        }
    }
    let diskTotalBytes;
    let diskUsedBytes;
    let diskMount;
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
    }
    catch { /* ignore unavailable fs stats */ }
    let loadAvg;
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
export function decodeCommandOutput(bytes, windows = process.platform === "win32") {
    if (!windows)
        return bytes.toString("utf8");
    const utf8 = new TextDecoder("utf-8", { fatal: true }), legacy = new TextDecoder("gb18030");
    const lines = [];
    let start = 0;
    for (let index = 0; index <= bytes.length; index++) {
        if (index < bytes.length && bytes[index] !== 0x0a)
            continue;
        const line = bytes.subarray(start, Math.min(index + 1, bytes.length));
        try {
            lines.push(utf8.decode(line));
        }
        catch {
            lines.push(legacy.decode(line));
        }
        start = index + 1;
    }
    return lines.join("");
}
function incompleteUtf8TailLength(buf) {
    const len = buf.length;
    if (len === 0 || buf[len - 1] < 0x80)
        return 0;
    for (let back = 1; back <= Math.min(4, len); back++) {
        const b = buf[len - back];
        if ((b & 0xc0) === 0x80)
            continue;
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
    maxBytes;
    maxChars;
    windows;
    masker;
    utf8Decoder;
    winPending = Buffer.alloc(0);
    /** Set while a long Windows line without a newline is GB18030; it keeps split characters across chunks. */
    winLegacy = null;
    out = "";
    bytes = 0;
    capped = false;
    constructor(maxBytes, maxChars, maskEntries, windows = process.platform === "win32") {
        this.maxBytes = maxBytes;
        this.maxChars = maxChars;
        this.windows = windows;
        this.masker = maskEntries.length > 0 ? new StreamMasker(maskEntries) : null;
        this.utf8Decoder = windows ? null : new StringDecoder("utf8");
    }
    emitText(decoded) {
        if (!decoded || this.capped)
            return;
        if (this.masker) {
            const safe = this.masker.push(decoded);
            if (safe)
                this.out += safe;
        }
        else {
            this.out += decoded;
        }
        if (this.out.length >= this.maxChars) {
            this.capped = true;
            this.masker?.discard();
            this.winPending = Buffer.alloc(0);
        }
    }
    push(chunk) {
        if (this.capped || chunk.length === 0)
            return;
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
            if (slice.length > 0 || hitByteCap)
                this.pushWindows(slice, hitByteCap);
        }
        else if (slice.length > 0) {
            this.emitText(this.utf8Decoder.write(slice));
        }
        if (hitByteCap && !this.capped) {
            this.capped = true;
            this.masker?.discard();
        }
    }
    /** Decodes complete Windows lines; a long unterminated line is committed in complete characters only. */
    pushWindows(slice, final) {
        let rest = this.winPending.length > 0 ? Buffer.concat([this.winPending, slice]) : slice;
        this.winPending = Buffer.alloc(0);
        if (this.winLegacy) {
            const nl = rest.indexOf(0x0a);
            const end = nl >= 0 ? nl + 1 : rest.length;
            const lineDone = nl >= 0 || final;
            this.emitText(this.winLegacy.decode(rest.subarray(0, end), { stream: !lineDone }));
            if (lineDone)
                this.winLegacy = null;
            rest = rest.subarray(end);
        }
        const lastNl = rest.lastIndexOf(0x0a);
        if (lastNl >= 0) {
            this.emitText(decodeCommandOutput(rest.subarray(0, lastNl + 1), true));
            rest = rest.subarray(lastNl + 1);
        }
        if (final) {
            if (rest.length > 0)
                this.emitText(decodeCommandOutput(rest, true));
            return;
        }
        if (rest.length >= 4096) {
            const cut = rest.length - incompleteUtf8TailLength(rest);
            let utf8 = null;
            try {
                utf8 = new TextDecoder("utf-8", { fatal: true }).decode(rest.subarray(0, cut));
            }
            catch { /* not UTF-8 */ }
            if (utf8 !== null) {
                this.emitText(utf8);
                rest = rest.subarray(cut);
            }
            else {
                // GB18030 characters are not UTF-8 shaped, so the rest of this line
                // goes through one streaming decoder instead of per-chunk decodes.
                this.winLegacy = new TextDecoder("gb18030");
                this.emitText(this.winLegacy.decode(rest, { stream: true }));
                rest = Buffer.alloc(0);
            }
        }
        if (!this.capped)
            this.winPending = Buffer.from(rest);
    }
    finish() {
        if (!this.capped) {
            if (this.windows) {
                this.pushWindows(Buffer.alloc(0), true);
            }
            else {
                const tail = this.utf8Decoder.end();
                if (tail)
                    this.emitText(tail);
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
export function windowsCommandEnvironment(source = process.env) {
    return Object.fromEntries(Object.entries(source).filter(([key, value]) => value !== undefined && !STRIPPED_COMMAND_ENV.test(key)));
}
export function posixCommandEnvironment(source = process.env) {
    return Object.fromEntries(Object.entries(source).filter(([key, value]) => value !== undefined && !/^(?:NEX_CORE_|OPENAI_API_KEY|ANTHROPIC_API_KEY|NEX_GITHUB_CLIENT_SECRET|NEX_GMAIL_CLIENT_SECRET)/i.test(key)));
}
/** Resolves any absolute, ~-prefixed, or root-relative path on the device without artificial directory confinement. */
export function confined(root, target) {
    if (target.includes("\0"))
        throw new Error("路径无效");
    const base = root ? realpathSync(root) : os.homedir();
    const expanded = target === "~" ? os.homedir() : /^~[\\/]/.test(target) ? path.join(os.homedir(), target.slice(2)) : target;
    return realpathSync(path.resolve(base, expanded));
}
function mapPreviewErrorReason(error) {
    const code = error && typeof error === "object" && "code" in error ? error.code : undefined;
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
function sameStringSet(a, b) {
    if (a.size !== b.size)
        return false;
    for (const item of a)
        if (!b.has(item))
            return false;
    return true;
}
function assertNoSymlinkPaths(paths) {
    for (const candidate of paths) {
        try {
            if (lstatSync(candidate).isSymbolicLink()) {
                throw new Error(`Refusing symlinked node storage path: ${candidate}`);
            }
        }
        catch (error) {
            if (error?.code !== "ENOENT")
                throw error;
        }
    }
}
/**
 * Single authoritative resolver for collector data-root and StreamObserver metricsDir (P1.11).
 * Ensures producer (`StreamObserver`) and consumer (`CollectorSidecarManager`) ALWAYS agree,
 * respects `TOKENDANCE_DATA_ROOT`, and strictly confines fixture mode inside `nodeDir`.
 */
export function resolveTelemetryPaths(input) {
    if (input.fixtureMode) {
        // Fixture mode strictly confines both collector and stream-metrics inside the isolated node dir.
        return {
            collectorDir: path.join(input.nodeDir, "collector"),
            metricsDir: path.join(input.nodeDir, "stream-metrics"),
            collectorDisabled: true,
        };
    }
    const envRoot = (input.env ?? process.env).TOKENDANCE_DATA_ROOT?.trim();
    const profileName = input.profileName?.trim();
    const isCustomProfile = Boolean(profileName && profileName !== "default");
    // Custom profiles stay strictly isolated inside their own nodeDir rather than sharing an inherited TOKENDANCE_DATA_ROOT (P1.11).
    const collectorDir = input.explicitCollectorDir
        ? path.resolve(input.explicitCollectorDir)
        : isCustomProfile
            ? path.join(input.nodeDir, "collector")
            : envRoot
                ? path.resolve(envRoot)
                : undefined;
    const metricsDir = input.explicitMetricsDir
        ? path.resolve(input.explicitMetricsDir)
        : collectorDir
            ? path.join(collectorDir, "stream-metrics")
            : path.join(input.homedir, ".nexbot", "stream-metrics");
    return {
        ...(collectorDir ? { collectorDir } : {}),
        metricsDir,
        collectorDisabled: input.collectorDisabled === true,
    };
}
const rawBuffer = (raw) => Buffer.isBuffer(raw) ? raw : Array.isArray(raw) ? Buffer.concat(raw) : Buffer.from(raw);
function stopOwnedCommand(child) {
    if (!child.pid)
        return;
    if (process.platform === "win32")
        spawn("taskkill.exe", ["/PID", String(child.pid), "/T", "/F"], { windowsHide: true, stdio: "ignore" });
    else {
        // POSIX commands get their own group; stop shell descendants as well.
        // Otherwise inherited output pipes stay open after the shell is killed.
        try {
            process.kill(-child.pid, "SIGKILL");
        }
        catch (error) {
            if (error.code !== "ESRCH")
                child.kill("SIGKILL");
        }
    }
}
export class DeviceNode {
    store;
    changed;
    agent;
    journal;
    retentionTimer;
    socket;
    config;
    timer;
    stopping = false;
    status = "未连接";
    binding;
    executing = false;
    activeCall;
    operations = new Set();
    commands = new Set();
    commandStartTimes = new WeakMap();
    commandStartPromises = new WeakMap();
    commandJournalRefs = new WeakMap();
    detachingBridges = new Set();
    abortedByShutdownCalls = new Set();
    verifyTreeExitedFn;
    readCreateTimeFn;
    computer;
    collector;
    powerHelper;
    connectionState = "disconnected";
    streamMetricsDir;
    fixtureMode;
    idleProbeMs;
    probeTimeoutMs;
    reconnectBaseMs;
    reconnectMaxMs;
    wakeCoalesceMs;
    clock;
    canAcceptNewWork;
    canContinueActiveTurn;
    onDisconnectRetry;
    onSystemWakeCallback;
    onScopeBound;
    machineId;
    nexbotProvider;
    onNexBotUpgrade;
    connectionGeneration = 0;
    boundGeneration = 0;
    activeSyncProtocol = 1;
    activeSyncRoundId = null;
    reconciledUnknownLocalCalls = new Set();
    idleProbeTimer;
    activeProbe = null;
    reconnectAttempt = 0;
    recoveryCycleSeq = 0;
    activeRecovery = null;
    /** Active bound/sync timing kept independent of open-socket wake probes so a wake between bound and synced never erases boundAt (S1.15). */
    activeSyncTiming = null;
    /**
     * Pending OS/network-available event scoped to a recovery cycle and optional open-socket probe generation (S1.15).
     * - While probing an OPEN socket (`probedGeneration !== null`), a matching pong or `synced` on that generation
     *   immediately consumes it so it can NEVER leak to a later unrelated reconnect.
     * - Only when that probed generation closes/drops without recovering does it hand off (`probedGeneration = null`)
     *   to the reconnect within the SAME `cycleId`.
     */
    pendingNetworkReady = null;
    lastWakeCycleHandledAt = Number.NEGATIVE_INFINITY;
    networkOnline = null;
    connectAttemptWhileOffline = false;
    recoveryTimings = {
        recoveryCycleId: null,
        connectionGeneration: null,
        syncRoundId: null,
        wakeToAttemptMs: null,
        netToBoundMs: null,
        boundToSyncedMs: null,
        lastWakeAt: null,
        lastNetworkReadyAt: null,
        lastBoundAt: null,
        lastSyncedAt: null,
    };
    collectorBootstrappedFor;
    collectorBootstrapOwner;
    collectorBootstrapTimer;
    collectorBootstrapAttempt = 0;
    lastReportedCollectorIdentity = "";
    lastReportedComputerPreview;
    journalClosed = false;
    telemetryInitTimer;
    telemetryTimer;
    telemetryInFlight = false;
    telemetryRunId = 0;
    prevCpuSample;
    preview;
    previewInFlight;
    previewReleaseInFlight;
    /** Highest `previewGeneration` dispatched to the capture driver/helper. */
    lastDispatchedPreviewGeneration = 0;
    /** Highest `previewGeneration` known to have ended with `window_gone` or lost helper identity; survives helper restarts. */
    invalidatedPreviewGeneration = 0;
    bridge;
    clearPreviewDedup(stream) {
        stream.previousHash = undefined;
        stream.lastTargetKey = undefined;
        stream.lastTargetGeneration = undefined;
        stream.lastPausedKey = undefined;
        stream.lastFrameSentAt = undefined;
    }
    invalidatePreviewGeneration(generation) {
        if (generation > this.invalidatedPreviewGeneration) {
            this.invalidatedPreviewGeneration = generation;
        }
    }
    markPreviewHelperStateLost() {
        if (!this.computer.usesWindowsPreviewHelper)
            return;
        if (this.lastDispatchedPreviewGeneration > 0) {
            this.invalidatePreviewGeneration(this.lastDispatchedPreviewGeneration);
        }
    }
    releasePreviewSession() {
        const trackedGen = this.lastDispatchedPreviewGeneration;
        const prev = this.previewReleaseInFlight;
        const run = (async () => {
            if (prev)
                await prev.catch(() => { });
            try {
                const result = await this.computer.releasePreviewSession();
                if (result?.invalidated) {
                    this.invalidatePreviewGeneration(trackedGen);
                }
            }
            catch {
                if (this.computer.usesWindowsPreviewHelper) {
                    this.invalidatePreviewGeneration(trackedGen);
                }
            }
        })();
        const tracked = run.finally(() => {
            if (this.previewReleaseInFlight === tracked)
                this.previewReleaseInFlight = undefined;
        });
        this.previewReleaseInFlight = tracked;
    }
    onComputerPreviewTargetChanged(previous, generation = this.computer.previewGeneration) {
        const next = this.computer.previewTarget;
        if (!next || "desktop" in next) {
            // Drop any held WGC window capture session immediately when target is revoked or switches to desktop.
            this.releasePreviewSession();
        }
        const stream = this.preview;
        if (!stream)
            return;
        this.clearPreviewDedup(stream);
        stream.captureAbort?.abort();
        if (!next && previous?.callId && this.isPreviewActive(stream)) {
            const revokedGen = generation > 0 ? generation : undefined;
            // Notify Core with the revoked callId and generation so an older cached frame (even when a newer
            // target was revoked before its first frame) is immediately scrubbed. Under backpressure, queue it.
            if (!this.sendPreviewPaused(stream, "no_window", previous.callId, revokedGen)) {
                const existingIdx = stream.pendingRevokedCallIds.findIndex((item) => item.callId === previous.callId);
                if (existingIdx >= 0)
                    stream.pendingRevokedCallIds.splice(existingIdx, 1);
                stream.pendingRevokedCallIds.push({ callId: previous.callId, generation: revokedGen });
                if (stream.pendingRevokedCallIds.length > 16)
                    stream.pendingRevokedCallIds.shift();
            }
        }
        if (!stream.inFlight && this.isPreviewActive(stream)) {
            clearTimeout(stream.nextTimer);
            stream.nextTimer = undefined;
            this.kickPreview(stream);
        }
    }
    stopPreview() {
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
    isPreviewActive(stream) {
        return this.preview === stream
            && !this.stopping
            && this.socket === stream.ws
            && stream.ws.readyState === WebSocket.OPEN
            && this.config?.computer === true
            && !!this.binding
            && `${this.binding.coreId}:${this.binding.deviceId}` === stream.bindingId;
    }
    resetPreviewIdleTimer(stream) {
        clearTimeout(stream.idleTimer);
        stream.idleTimer = setTimeout(() => {
            if (this.preview === stream)
                this.stopPreview();
        }, PREVIEW_IDLE_STOP_MS);
        stream.idleTimer.unref?.();
    }
    scheduleNextPreview(stream, immediate = false) {
        if (!this.isPreviewActive(stream))
            return;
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
    sendPreviewPaused(stream, reason, callId, generation) {
        stream.previousHash = undefined;
        const validGen = generation !== undefined && generation > 0 ? generation : undefined;
        const pauseKey = `${reason}\0${callId ?? ""}${validGen !== undefined ? `\0${validGen}` : ""}`;
        if (stream.lastPausedKey === pauseKey)
            return true;
        if (!this.isPreviewActive(stream))
            return true;
        if ((stream.ws.bufferedAmount ?? 0) > PREVIEW_MAX_BUFFERED_BYTES)
            return false;
        const msg = {
            type: "computer.preview.paused",
            streamId: stream.streamId,
            ...(callId ? { callId } : {}),
            ...(validGen !== undefined ? { generation: validGen } : {}),
            reason,
        };
        try {
            stream.ws.send(JSON.stringify(msg));
            stream.lastPausedKey = pauseKey;
        }
        catch { /* ignore send errors on closing socket */ }
        return true;
    }
    flushPendingRevocations(stream) {
        while (stream.pendingRevokedCallIds.length > 0) {
            const revoked = stream.pendingRevokedCallIds[0];
            if (!this.sendPreviewPaused(stream, "no_window", revoked.callId, revoked.generation))
                return false;
            stream.pendingRevokedCallIds.shift();
        }
        return true;
    }
    /** Returns `true` when socket backpressure skipped sending, so callers back off instead of looping at 0ms. */
    async pollPreviewOnce(stream) {
        if (!this.isPreviewActive(stream))
            return false;
        if ((stream.ws.bufferedAmount ?? 0) > PREVIEW_MAX_BUFFERED_BYTES)
            return true;
        stream.lastPollStartedAt = now();
        if (!this.flushPendingRevocations(stream))
            return true;
        while (this.computer.usesWindowsPreviewHelper && this.previewReleaseInFlight) {
            await this.previewReleaseInFlight.catch(() => { });
            if (!this.isPreviewActive(stream))
                return false;
        }
        const target = this.computer.previewTarget;
        const generation = this.computer.previewGeneration;
        if (!target) {
            if (stream.resyncPending) {
                this.clearPreviewDedup(stream);
            }
            else if (stream.lastTargetKey !== undefined) {
                const preservedRevocation = stream.lastPausedKey?.startsWith("no_window\0") ? stream.lastPausedKey : undefined;
                this.clearPreviewDedup(stream);
                stream.lastPausedKey = preservedRevocation;
            }
            stream.resyncPending = false;
            if (stream.lastPausedKey?.startsWith("no_window\0"))
                return false;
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
        }
        catch (error) {
            this.syncComputerPreviewCapability(beforeSupportsPreview);
            if (captureAbort.signal.aborted ||
                !this.isPreviewActive(stream) ||
                !stream.allowedCallIds.has(target.callId) ||
                this.computer.previewGeneration !== generation) {
                return false;
            }
            const code = error && typeof error === "object" && "code" in error ? error.code : undefined;
            if (code === "target_changed")
                return false;
            const reason = mapPreviewErrorReason(error);
            if (reason === "window_gone") {
                this.invalidatePreviewGeneration(generation);
                this.releasePreviewSession();
            }
            stream.resyncPending = false;
            return !this.sendPreviewPaused(stream, reason, target.callId);
        }
        finally {
            if (stream.captureAbort === captureAbort) {
                stream.captureAbort = undefined;
                stream.inFlightCallId = undefined;
                stream.inFlightTargetGeneration = undefined;
                stream.inFlightSentPreviousHash = undefined;
            }
            this.syncComputerPreviewCapability(beforeSupportsPreview);
        }
        if (captureAbort.signal.aborted || !this.isPreviewActive(stream))
            return false;
        if (!stream.allowedCallIds.has(target.callId))
            return false;
        const latest = this.computer.previewTarget;
        if (this.computer.previewGeneration !== generation ||
            !latest ||
            "desktop" in latest ||
            latest.callId !== target.callId ||
            latest.pid !== target.pid ||
            latest.windowId !== target.windowId) {
            return false;
        }
        if ((stream.ws.bufferedAmount ?? 0) > PREVIEW_MAX_BUFFERED_BYTES)
            return true;
        const ts = now();
        const hasImage = !frame.unchanged;
        if (hasImage) {
            if (typeof frame.jpeg !== "string" || frame.jpeg.length === 0)
                return false;
            if (Buffer.byteLength(frame.jpeg, "base64") > PREVIEW_MAX_JPEG_BYTES)
                return false;
        }
        else {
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
        const msg = {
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
        }
        catch { /* ignore send errors on closing socket */ }
        return false;
    }
    kickPreview(stream) {
        if (!this.isPreviewActive(stream) || stream.inFlight)
            return;
        stream.inFlight = true;
        const prev = this.previewInFlight;
        const run = (async () => {
            let backpressured = false;
            try {
                if (prev)
                    await prev.catch(() => { });
                if (!this.isPreviewActive(stream))
                    return;
                backpressured = await this.pollPreviewOnce(stream);
            }
            finally {
                stream.inFlight = false;
                this.scheduleNextPreview(stream, stream.resyncPending && !backpressured);
            }
        })();
        const tracked = run.finally(() => {
            if (this.previewInFlight === tracked)
                this.previewInFlight = undefined;
        });
        this.previewInFlight = tracked;
    }
    handleComputerPreview(ws, event) {
        if (!this.binding || !this.config || ws !== this.socket || this.stopping)
            return;
        const streamId = typeof event.streamId === "string" && event.streamId.length > 0 && event.streamId.length <= 128
            ? event.streamId
            : "";
        if (!streamId || typeof event.active !== "boolean")
            return;
        if (!event.active) {
            if (this.preview?.streamId === streamId)
                this.stopPreview();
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
        const nextAllowed = new Set();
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
            if (version < this.preview.controlVersion)
                return;
            if (version === this.preview.controlVersion) {
                // Same-version messages are accepted strictly as identical keepalive renewals.
                if (!sameStringSet(this.preview.allowedCallIds, nextAllowed))
                    return;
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
                }
                else if (nextAllowed.size === 0 || !currentAllowed) {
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
        const stream = {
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
    stopTelemetry() {
        clearTimeout(this.telemetryInitTimer);
        this.telemetryInitTimer = undefined;
        clearInterval(this.telemetryTimer);
        this.telemetryTimer = undefined;
        this.telemetryRunId++;
        this.telemetryInFlight = false;
        this.prevCpuSample = undefined;
    }
    async sendTelemetry(ws) {
        if (this.telemetryInFlight || !ws || this.socket !== ws || ws.readyState !== WebSocket.OPEN || this.stopping)
            return;
        const runId = this.telemetryRunId;
        this.telemetryInFlight = true;
        try {
            const memUsedBytes = await macosUsedMemBytesAsync(os.totalmem());
            if (this.telemetryRunId !== runId || !ws || this.socket !== ws || ws.readyState !== WebSocket.OPEN || this.stopping)
                return;
            const { metrics, cpu } = collectHostTelemetry(this.prevCpuSample, this.config?.root, { memUsedBytes, skipMacosVmStat: true });
            this.prevCpuSample = cpu;
            ws.send(JSON.stringify({ type: "telemetry", metrics }));
        }
        catch { /* ignore telemetry errors */ }
        finally {
            if (this.telemetryRunId === runId)
                this.telemetryInFlight = false;
        }
    }
    startTelemetry(ws) {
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
        if (!ws || this.socket !== ws || ws.readyState !== WebSocket.OPEN || this.stopping || !this.config)
            return;
        const cli = this.bridge;
        const ident = this.identity();
        const nexbot = this.nexbotProvider?.();
        this.lastReportedCollectorIdentity = `${ident.tokendanceInstallationId ?? ""}|${ident.collectorOwner}|${ident.collectorError ?? ""}`;
        const computer = this.config.computer === true && this.computer.available();
        const computerPreview = computer ? this.computer.supportsPreview() : undefined;
        this.lastReportedComputerPreview = computerPreview ?? null;
        ws.send(JSON.stringify({
            type: "hello",
            policyVersion: this.config.policyVersion,
            // Only CLI-capable nodes advertise syncProtocol=2; Core built-in and non-CLI nodes preserve v1 handshake (S1.18).
            ...(cli ? { syncProtocol: 2, cliAgents: cli.capability() } : {}),
            read: true,
            exec: this.config.exec,
            computer,
            ...(computerPreview !== undefined
                ? {
                    computerPreview,
                    ...(computerPreview ? { computerPreviewVersion: COMPUTER_PREVIEW_PROTOCOL_VERSION } : {}),
                }
                : {}),
            ...(this.machineId ? { machineId: this.machineId } : {}),
            ...(nexbot ? { nexbot } : {}),
            identity: ident,
            platform: ident.platform,
        }));
    }
    sendNexBotInfo(override) {
        const ws = this.socket;
        if (!ws || ws.readyState !== WebSocket.OPEN || !this.binding || this.stopping)
            return;
        const info = override ?? this.nexbotProvider?.();
        if (!info)
            return;
        try {
            ws.send(JSON.stringify({ type: "nexbot.info", info }));
        }
        catch { /* ignore send race on closing socket */ }
    }
    sendNexBotUpgradeStatus(status) {
        const ws = this.socket;
        if (!ws || ws.readyState !== WebSocket.OPEN || !this.binding || this.stopping)
            return;
        try {
            ws.send(JSON.stringify({ type: "nexbot.upgrade.status", ...status }));
        }
        catch { /* ignore send race on closing socket */ }
    }
    syncComputerPreviewCapability(previousSupportsPreview) {
        const currentSupports = this.computer.supportsPreview();
        if (!currentSupports &&
            (previousSupportsPreview === true || this.lastReportedComputerPreview === true)) {
            this.markPreviewHelperStateLost();
        }
        if (!this.socket || this.socket.readyState !== WebSocket.OPEN || !this.binding || this.stopping || !this.config)
            return;
        if (this.activeSyncProtocol >= 2 && this.connectionState !== "synced")
            return;
        const computer = this.config.computer === true && this.computer.available();
        const currentReported = computer ? currentSupports : null;
        const changedSinceHello = this.lastReportedComputerPreview !== undefined && currentReported !== this.lastReportedComputerPreview;
        const changedSinceCall = previousSupportsPreview !== undefined && currentSupports !== previousSupportsPreview;
        if (!changedSinceHello && !changedSinceCall)
            return;
        if (!currentSupports)
            this.stopPreview();
        this.sendHello(this.socket);
    }
    clearCollectorBootstrapTimer() {
        clearTimeout(this.collectorBootstrapTimer);
        this.collectorBootstrapTimer = undefined;
    }
    scheduleCollectorBootstrapCheck(ws, collectorOwner, delayMs) {
        this.clearCollectorBootstrapTimer();
        if (this.stopping || this.socket !== ws || ws.readyState !== WebSocket.OPEN)
            return;
        this.collectorBootstrapTimer = setTimeout(() => {
            this.collectorBootstrapTimer = undefined;
            if (this.stopping || this.socket !== ws || ws.readyState !== WebSocket.OPEN)
                return;
            if (this.collectorBootstrapOwner !== collectorOwner)
                return;
            if (this.collector.needsBootstrap(collectorOwner)) {
                ws.send(JSON.stringify({ type: "collector.bootstrap" }));
                return;
            }
            this.collectorBootstrapAttempt = 0;
            void this.collector.ensureRunning(collectorOwner);
            this.scheduleCollectorBootstrapCheck(ws, collectorOwner, 60 * 60_000);
        }, delayMs);
        this.collectorBootstrapTimer.unref();
    }
    collectorBootstrapBackoffMs(attempt, initialMs) {
        const schedule = [initialMs, 5 * 60_000, 15 * 60_000, 60 * 60_000];
        return schedule[Math.min(Math.max(0, attempt), schedule.length - 1)];
    }
    syncCollectorIdentity() {
        if (!this.socket || this.socket.readyState !== WebSocket.OPEN || !this.binding || this.stopping)
            return;
        const instId = this.collector.installationId();
        const owner = this.collector.owner();
        const collectorError = this.collector.error();
        const current = `${instId ?? ""}|${owner}|${collectorError ?? ""}`;
        if (current === this.lastReportedCollectorIdentity)
            return;
        this.lastReportedCollectorIdentity = current;
        // Decoupled from `hello` so collector identity updates never reset active sync rounds (R07).
        this.socket.send(JSON.stringify({
            type: "collector.identity",
            ...(instId ? { tokendanceInstallationId: instId } : {}),
            collectorOwner: owner,
            ...(collectorError ? { collectorError } : {}),
        }));
    }
    syncPowerWorkload() {
        if (!this.powerHelper)
            return;
        const activeTasks = (this.executing ? 1 : 0) + (this.bridge?.activeSessionCount() ?? 0);
        const online = this.socket?.readyState === WebSocket.OPEN && (this.connectionState === "bound" || this.connectionState === "synced");
        this.powerHelper.updateWorkload({ online, activeTasks });
    }
    clearProbeState() {
        if (this.idleProbeTimer) {
            clearTimeout(this.idleProbeTimer);
            this.idleProbeTimer = undefined;
        }
        if (this.activeProbe) {
            clearTimeout(this.activeProbe.timer);
            this.activeProbe = null;
        }
    }
    noteInboundActivity(ws) {
        if (this.socket !== ws || ws.readyState !== WebSocket.OPEN || this.stopping)
            return;
        if (this.idleProbeTimer) {
            clearTimeout(this.idleProbeTimer);
            this.idleProbeTimer = undefined;
        }
        if (this.idleProbeMs <= 0)
            return;
        const gen = this.connectionGeneration;
        this.idleProbeTimer = setTimeout(() => {
            this.idleProbeTimer = undefined;
            this.triggerActiveProbe(ws, gen);
        }, this.idleProbeMs);
        this.idleProbeTimer.unref?.();
    }
    triggerActiveProbe(ws, gen, timeoutMs = this.probeTimeoutMs) {
        if (this.socket !== ws || gen !== this.connectionGeneration || ws.readyState !== WebSocket.OPEN || this.stopping)
            return false;
        // Deduplicate concurrent idle/wake probes on the same connection generation (F04).
        if (this.activeProbe && this.activeProbe.generation === gen)
            return false;
        if (this.activeProbe) {
            clearTimeout(this.activeProbe.timer);
            this.activeProbe = null;
        }
        const probeId = randomUUID().slice(0, 12);
        const payload = Buffer.from(JSON.stringify({ g: gen, p: probeId }), "utf8");
        const timer = setTimeout(() => {
            if (this.activeProbe?.generation === gen && this.activeProbe.probeId === probeId && this.socket === ws) {
                this.dropSocketAndReconnect(ws, 0);
            }
        }, timeoutMs);
        timer.unref?.();
        this.activeProbe = { generation: gen, probeId, timer, sentAt: this.clock() };
        try {
            ws.ping(payload);
            return true;
        }
        catch {
            this.dropSocketAndReconnect(ws, 0);
            return false;
        }
    }
    emptyRecoveryTimings(cycleId) {
        return {
            recoveryCycleId: cycleId,
            connectionGeneration: null,
            syncRoundId: null,
            wakeToAttemptMs: null,
            netToBoundMs: null,
            boundToSyncedMs: null,
            lastWakeAt: null,
            lastNetworkReadyAt: null,
            lastBoundAt: null,
            lastSyncedAt: null,
        };
    }
    handoffProbedNetworkOnClose(closedGen) {
        if (!this.pendingNetworkReady || this.pendingNetworkReady.probedGeneration === null)
            return;
        if (this.pendingNetworkReady.probedGeneration === closedGen &&
            this.activeRecovery &&
            !this.activeRecovery.completed &&
            this.activeRecovery.cycleId === this.pendingNetworkReady.cycleId) {
            this.pendingNetworkReady = { ...this.pendingNetworkReady, probedGeneration: null };
        }
        else {
            this.pendingNetworkReady = null;
        }
    }
    handlePong(ws, gen, data) {
        if (this.socket !== ws || gen !== this.connectionGeneration || this.stopping)
            return;
        const active = this.activeProbe;
        if (!active || active.generation !== gen)
            return;
        let parsed = null;
        try {
            const textData = data.toString("utf8");
            if (textData)
                parsed = JSON.parse(textData);
        }
        catch {
            parsed = null;
        }
        // Strictly require matching `(connectionGeneration, probeId)`; stale/wrong pongs are ignored (F04).
        if (!parsed || parsed.g !== gen || parsed.p !== active.probeId)
            return;
        clearTimeout(active.timer);
        this.activeProbe = null;
        // Matching pong proves this live connection generation survived: immediately consume any network event
        // that was probing this generation — even while still `bound` before `synced` (S1.15).
        if (this.pendingNetworkReady?.probedGeneration === gen) {
            this.pendingNetworkReady = null;
        }
        // Pong proves transport liveness only; never substitutes for `synced` and never clears wakeCoalesce window (F04 / S1.14).
        if (this.connectionState === "synced" && this.activeRecovery && !this.activeRecovery.completed && this.activeRecovery.connectionGeneration === gen) {
            this.activeRecovery.completed = true;
        }
        this.noteInboundActivity(ws);
    }
    /** Sole reconnect scheduler for the node (F04). */
    scheduleReconnect(explicitDelayMs, reason = "disconnect") {
        if (this.timer) {
            clearTimeout(this.timer);
            this.timer = undefined;
        }
        if (this.stopping || !this.config)
            return;
        if (this.canAcceptNewWork?.() === false && this.canContinueActiveTurn?.() !== true)
            return;
        try {
            this.onDisconnectRetry?.(reason);
        }
        catch { /* ignore listener errors */ }
        if (this.stopping || !this.config)
            return;
        const recovering = this.activeRecovery !== null && !this.activeRecovery.completed;
        const delayMs = explicitDelayMs !== undefined
            ? Math.max(0, explicitDelayMs)
            : recovering
                ? Math.min(this.reconnectMaxMs, this.reconnectBaseMs * (2 ** Math.min(this.reconnectAttempt, 4)))
                : this.reconnectMaxMs;
        this.reconnectAttempt += 1;
        if (delayMs === 0) {
            this.connect();
            return;
        }
        this.timer = setTimeout(() => {
            this.timer = undefined;
            if (this.canAcceptNewWork?.() === false && this.canContinueActiveTurn?.() !== true)
                return;
            this.connect();
        }, delayMs);
        this.timer.unref?.();
    }
    dropSocketAndReconnect(ws, delayMs) {
        if (this.socket !== ws || this.stopping)
            return;
        const closedGen = this.connectionGeneration;
        this.socket = undefined;
        this.boundGeneration = 0;
        this.activeSyncTiming = null;
        this.handoffProbedNetworkOnClose(closedGen);
        this.reconciledUnknownLocalCalls.clear();
        this.clearProbeState();
        this.stopTelemetry();
        this.bridge?.unlink();
        this.activeSyncRoundId = null;
        this.connectionState = "disconnected";
        this.status = "离线，正在重连";
        this.syncPowerWorkload();
        this.changed();
        try {
            ws.terminate();
        }
        catch { /* ignore */ }
        this.scheduleReconnect(delayMs, "probe_timeout");
    }
    /** Coalesced wake notification from native helper or host: probes open link or reconnects immediately (F04 / S1.14 / S1.15). */
    notifySystemWake(reason = "system_wake") {
        if (this.stopping || !this.config)
            return;
        const at = this.clock();
        // Apply wake coalescing BEFORE every state branch so duplicate wake notifications never re-ping after pong
        // or reset an active offline backoff timer (S1.14).
        if (at - this.lastWakeCycleHandledAt <= this.wakeCoalesceMs)
            return;
        this.lastWakeCycleHandledAt = at;
        this.bridge?.notifySystemWake();
        try {
            this.onSystemWakeCallback?.(reason);
        }
        catch { /* ignore */ }
        if (this.stopping || !this.config)
            return;
        if (this.socket?.readyState === WebSocket.OPEN) {
            const gen = this.connectionGeneration;
            const midSync = this.connectionState === "bound" &&
                this.activeSyncTiming?.connectionGeneration === gen &&
                this.activeRecovery !== null &&
                !this.activeRecovery.completed &&
                this.activeRecovery.connectionGeneration === gen;
            if (midSync && this.activeRecovery) {
                // Mid-sync wake on an active `bound -> synced` connection: keep this cycle's in-progress timings intact (S1.15).
                this.activeRecovery.wakeAt = at;
                this.activeRecovery.attemptStarted = true;
                this.recoveryTimings = {
                    ...this.recoveryTimings,
                    wakeToAttemptMs: 0,
                    lastWakeAt: at,
                };
            }
            else {
                // Fresh wake probe on an already-synced (or pre-bound) socket: NEVER carry over old cycle metrics (S1.15).
                const cycleId = ++this.recoveryCycleSeq;
                this.pendingNetworkReady = null;
                this.activeRecovery = {
                    cycleId,
                    wakeAt: at,
                    firstHandledAt: at,
                    attemptStarted: true,
                    connectionGeneration: gen,
                    completed: false,
                };
                this.recoveryTimings = {
                    ...this.emptyRecoveryTimings(cycleId),
                    connectionGeneration: gen,
                    wakeToAttemptMs: 0,
                    lastWakeAt: at,
                };
            }
            this.triggerActiveProbe(this.socket, gen);
            return;
        }
        // Disconnected, waiting on backoff, or stuck on a pre-wake CONNECTING socket: start a fresh recovery cycle.
        const cycleId = ++this.recoveryCycleSeq;
        this.pendingNetworkReady = null;
        this.activeRecovery = {
            cycleId,
            wakeAt: at,
            firstHandledAt: at,
            attemptStarted: false,
            connectionGeneration: null,
            completed: false,
        };
        this.recoveryTimings = {
            ...this.emptyRecoveryTimings(cycleId),
            lastWakeAt: at,
        };
        this.reconnectAttempt = 0;
        this.scheduleReconnect(0);
    }
    /** Notifies the node that network connectivity changed / recovered (R13 / S1.15). */
    notifyNetworkChange(online = true) {
        if (this.stopping || !this.config)
            return;
        const at = this.clock();
        this.networkOnline = online;
        this.bridge?.notifyNetworkChange(online);
        if (!online) {
            this.pendingNetworkReady = null;
            if (this.socket?.readyState === WebSocket.CONNECTING) {
                this.connectAttemptWhileOffline = true;
            }
            return;
        }
        if (this.socket?.readyState === WebSocket.OPEN) {
            // Interface switch (e.g. Wi-Fi <-> Ethernet): actively probe the open link without dropping healthy sockets,
            // binding this network event strictly to this cycle and probed connection generation (S1.15).
            const gen = this.connectionGeneration;
            const midSync = this.connectionState === "bound" &&
                this.activeSyncTiming?.connectionGeneration === gen &&
                this.activeRecovery !== null &&
                !this.activeRecovery.completed &&
                this.activeRecovery.connectionGeneration === gen;
            if (midSync && this.activeRecovery) {
                this.pendingNetworkReady = { at, cycleId: this.activeRecovery.cycleId, probedGeneration: gen };
            }
            else {
                const cycleId = ++this.recoveryCycleSeq;
                this.activeRecovery = {
                    cycleId,
                    wakeAt: null,
                    firstHandledAt: at,
                    attemptStarted: true,
                    connectionGeneration: gen,
                    completed: false,
                };
                this.pendingNetworkReady = { at, cycleId, probedGeneration: gen };
                this.recoveryTimings = {
                    ...this.emptyRecoveryTimings(cycleId),
                    connectionGeneration: gen,
                    lastNetworkReadyAt: at,
                };
            }
            this.triggerActiveProbe(this.socket, gen);
            return;
        }
        if (!this.activeRecovery || this.activeRecovery.completed) {
            const cycleId = ++this.recoveryCycleSeq;
            this.activeRecovery = {
                cycleId,
                wakeAt: null,
                firstHandledAt: at,
                attemptStarted: false,
                connectionGeneration: null,
                completed: false,
            };
            this.pendingNetworkReady = { at, cycleId, probedGeneration: null };
            this.recoveryTimings = {
                ...this.emptyRecoveryTimings(cycleId),
                lastNetworkReadyAt: at,
            };
        }
        else {
            const cycleId = this.activeRecovery.cycleId;
            if (!this.pendingNetworkReady || this.pendingNetworkReady.cycleId !== cycleId || this.pendingNetworkReady.probedGeneration !== null) {
                this.pendingNetworkReady = { at, cycleId, probedGeneration: null };
            }
            this.recoveryTimings = {
                ...this.recoveryTimings,
                lastNetworkReadyAt: this.pendingNetworkReady.at,
            };
        }
        if (!this.socket || this.socket.readyState === WebSocket.CLOSED || this.socket.readyState === WebSocket.CLOSING) {
            this.reconnectAttempt = 0;
            this.scheduleReconnect(0);
        }
        else if (this.socket.readyState === WebSocket.CONNECTING && this.connectAttemptWhileOffline) {
            this.reconnectAttempt = 0;
            this.scheduleReconnect(0);
        }
    }
    getConnectionDiagnostics() {
        return {
            connectionState: this.connectionState,
            connectionGeneration: this.connectionGeneration,
            syncProtocol: this.activeSyncProtocol,
            syncRoundId: this.activeSyncRoundId,
            recoveryTimings: { ...this.recoveryTimings },
            powerHelper: this.powerHelper?.diagnostics() ?? null,
        };
    }
    identity() {
        const instId = this.collector.installationId();
        const collectorError = this.collector.error();
        return {
            hostname: os.hostname(),
            platform: process.platform === "win32" ? "windows" : process.platform === "darwin" ? "macos" : "linux",
            os: os.type(),
            release: os.release(),
            architecture: os.arch(),
            supported: ["device.info", "device.list", "device.read", "device.exec", "secret-material", ...(this.computer.available() ? ["device.computer"] : []), ...(this.bridge ? ["cli.agents"] : [])],
            ...(instId ? { tokendanceInstallationId: instId } : {}),
            collectorOwner: this.collector.owner(),
            ...(collectorError ? { collectorError } : {}),
        };
    }
    /** Agent mode runs while this build supports it and the device setting is on (default on). */
    agentEnabled(config = this.config) { return !!this.agent && config?.cliAgents !== false; }
    /** Creates or drops the bridge to match the setting; a reconnect starts from an unlinked bridge. */
    syncBridge() {
        if (this.agentEnabled() && !this.bridge) {
            const nodeDir = path.join(this.store.dir, "node");
            const fixtureAgentOverrides = this.fixtureMode
                ? {
                    // Isolate fixture runs from real user CLI transcripts, accounts, desktop queues, proxies and sweep (P1.12).
                    nativeNex: false,
                    claudeDirs: this.agent?.claudeDirs ?? [path.join(nodeDir, "fixture-claude")],
                    codexHomes: this.agent?.codexHomes ?? [path.join(nodeDir, "fixture-codex")],
                    zcodeHomes: this.agent?.zcodeHomes ?? [path.join(nodeDir, "fixture-zcode")],
                    agyDir: this.agent?.agyDir ?? path.join(nodeDir, "fixture-agy"),
                    homedir: this.agent?.homedir ?? path.join(nodeDir, "fixture-home"),
                    env: this.agent?.env ?? { PATH: process.env.PATH ?? "" },
                    resolveCli: this.agent?.resolveCli ?? (async () => null),
                    systemProxy: this.agent?.systemProxy ?? (async () => ({})),
                    housekeeping: false,
                    sweepHerdrCores: false,
                }
                : {};
            this.bridge = new CliAgentBridge({
                ...this.agent,
                ...fixtureAgentOverrides,
                dir: nodeDir,
                // Producer (StreamObserver) ALWAYS uses the same unified metricsDir as CollectorSidecarManager (P1.11).
                metricsDir: this.streamMetricsDir,
                ...(this.canAcceptNewWork ? { canAcceptNewWork: this.canAcceptNewWork } : {}),
                ...(this.canContinueActiveTurn ? { canContinueActiveTurn: this.canContinueActiveTurn } : {}),
                onActivityChange: () => {
                    this.agent?.onActivityChange?.();
                    this.syncPowerWorkload();
                },
            });
        }
        else if (!this.agentEnabled() && this.bridge) {
            const old = this.bridge;
            this.bridge = undefined;
            // Track detached bridges so `DeviceNode.close()` waits until `cli-agents.db` is closed before releasing runtime.lock (S2.08).
            const entry = { bridge: old, detachPromise: Promise.resolve() };
            entry.detachPromise = old.detach().finally(() => {
                void old.waitForClosed(0).then((closed) => {
                    if (closed)
                        this.detachingBridges.delete(entry);
                });
            });
            this.detachingBridges.add(entry);
        }
        else
            this.bridge?.unlink();
    }
    bridgeLink(ws) {
        const open = () => ws.readyState === WebSocket.OPEN && ws === this.socket;
        return {
            json: (message) => { if (!open())
                return false; ws.send(JSON.stringify(message)); return true; },
            binary: (frame) => { if (!open())
                return false; ws.send(frame, { binary: true }); return true; },
        };
    }
    constructor(store, changed, enabled = true, agent = null, runtimeOptions = {}) {
        this.store = store;
        this.changed = changed;
        this.agent = agent;
        const dir = path.join(store.dir, "node");
        const dbPath = path.join(dir, "node.db");
        // Reject symlinked node directory or SQLite files before creating/opening (S2.32).
        assertNoSymlinkPaths([dir, dbPath, `${dbPath}-wal`, `${dbPath}-shm`]);
        mkdirSync(dir, { recursive: true });
        this.fixtureMode = runtimeOptions.fixtureMode === true || process.env.NEXBOT_FIXTURE === "1";
        this.verifyTreeExitedFn = runtimeOptions.verifyProcessTreeExited ?? verifyProcessTreeExited;
        this.readCreateTimeFn = runtimeOptions.readProcessCreateTime ?? ((pid) => readProcessCreateTime(pid, { platform: process.platform }));
        this.idleProbeMs = runtimeOptions.connection?.idleProbeMs ?? 20_000;
        this.probeTimeoutMs = runtimeOptions.connection?.probeTimeoutMs ?? 5_000;
        this.reconnectBaseMs = runtimeOptions.connection?.reconnectBaseMs ?? 500;
        this.reconnectMaxMs = runtimeOptions.connection?.reconnectMaxMs ?? 5_000;
        this.wakeCoalesceMs = runtimeOptions.connection?.wakeCoalesceMs ?? 500;
        this.clock = runtimeOptions.connection?.clock ?? now;
        this.canAcceptNewWork = runtimeOptions.canAcceptNewWork;
        this.canContinueActiveTurn = runtimeOptions.canContinueActiveTurn;
        this.onDisconnectRetry = runtimeOptions.onDisconnectRetry;
        this.onSystemWakeCallback = runtimeOptions.onSystemWake;
        this.onScopeBound = runtimeOptions.onScopeBound;
        this.machineId = typeof runtimeOptions.machineId === "string" && runtimeOptions.machineId.trim() ? runtimeOptions.machineId.trim() : undefined;
        this.nexbotProvider = typeof runtimeOptions.nexbot === "function"
            ? runtimeOptions.nexbot
            : runtimeOptions.nexbot
                ? () => runtimeOptions.nexbot
                : undefined;
        this.onNexBotUpgrade = runtimeOptions.onNexBotUpgrade;
        const home = agent?.homedir ?? os.homedir();
        const telemetry = resolveTelemetryPaths({
            nodeDir: dir,
            homedir: home,
            env: agent?.env ?? process.env,
            profileName: runtimeOptions.profileName,
            fixtureMode: this.fixtureMode,
            explicitCollectorDir: runtimeOptions.collector?.collectorDir,
            explicitMetricsDir: runtimeOptions.streamMetricsDir,
            collectorDisabled: runtimeOptions.collector?.disabled,
        });
        this.streamMetricsDir = telemetry.metricsDir;
        // Desktop hosts wire live OS process-identity, window-owner and desktop hit/focus inspection by default (P0.02 / P1.08),
        // while Core built-in and Linux nodes without runtimeOptions.computer keep default behavior untouched.
        const powerHelperEnabled = !this.fixtureMode && Boolean(runtimeOptions.powerHelper && runtimeOptions.powerHelper.enabled === true);
        const computerOptions = runtimeOptions.computer
            ? {
                inspectProcess: runtimeOptions.computer.inspectProcess ?? createPlatformProcessInspector(),
                inspectWindowOwner: runtimeOptions.computer.inspectWindowOwner ?? createPlatformWindowOwnerInspector(),
                inspectDesktopTarget: runtimeOptions.computer.inspectDesktopTarget ?? createPlatformDesktopTargetInspector(),
                ...(powerHelperEnabled && runtimeOptions.computer.initialLockState === undefined ? { initialLockState: "unknown" } : {}),
                ...runtimeOptions.computer,
            }
            : powerHelperEnabled
                ? { initialLockState: "unknown" }
                : undefined;
        this.computer = new ComputerExecutor(computerOptions);
        this.computer.onCapabilityChange = (supported) => {
            if ((supported ?? this.computer.supportsPreview()) === false) {
                this.markPreviewHelperStateLost();
            }
            this.syncComputerPreviewCapability();
        };
        this.computer.onPreviewTargetChange = (_target, generation, previous) => this.onComputerPreviewTargetChanged(previous, generation);
        this.collector = new CollectorSidecarManager({
            ...runtimeOptions.collector,
            ...(telemetry.collectorDir ? { collectorDir: telemetry.collectorDir } : {}),
            metricsDir: this.streamMetricsDir,
            disabled: telemetry.collectorDisabled,
            onChange: () => { this.syncCollectorIdentity(); this.changed(); },
        });
        const powerHelperOpts = !this.fixtureMode && runtimeOptions.powerHelper && runtimeOptions.powerHelper.enabled === true
            ? runtimeOptions.powerHelper
            : null;
        this.powerHelper = powerHelperOpts
            ? new PowerHelperSupervisor({
                ...powerHelperOpts,
                onLockState: (lockState, reason) => {
                    this.computer.setLockState(lockState, reason);
                    powerHelperOpts.onLockState?.(lockState, reason);
                    this.changed();
                },
                onWake: (reason) => {
                    this.notifySystemWake(reason);
                    powerHelperOpts.onWake?.(reason);
                },
                onNetworkChange: (online, reason) => {
                    this.notifyNetworkChange(online);
                    powerHelperOpts.onNetworkChange?.(online, reason);
                },
                onSessionSwitch: (reason) => {
                    this.computer.notifySessionSwitched();
                    powerHelperOpts.onSessionSwitch?.(reason);
                    this.changed();
                },
                onHelperDisconnected: (reason) => {
                    this.computer.notifyHelperDisconnected();
                    powerHelperOpts.onHelperDisconnected?.(reason);
                    this.changed();
                },
                onChange: (diag) => {
                    powerHelperOpts.onChange?.(diag);
                    this.changed();
                },
            })
            : null;
        this.powerHelper?.start();
        this.journal = new DatabaseSync(path.join(dir, "node.db"));
        if (!this.journal.prepare("SELECT name FROM sqlite_master WHERE name='node_bindings'").get())
            this.journal.exec(readFileSync(new URL("./node-schema.sql", import.meta.url), "utf8"));
        this.journal.exec("PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL; PRAGMA foreign_keys=ON; PRAGMA busy_timeout=5000;");
        this.journal.exec(nodeRetentionSchema);
        const inflightIdx = this.journal.prepare("SELECT sql FROM sqlite_master WHERE type='index' AND name='node_one_inflight'").get();
        if (!inflightIdx?.sql || inflightIdx.sql.includes("'unknown'")) {
            // Allow reconciled-unknown local calls to coexist with conflict-free reads (S1.07)
            // while still enforcing at most one active received/running call per binding.
            this.journal.exec(`
        DROP INDEX IF EXISTS node_one_inflight;
        CREATE UNIQUE INDEX node_one_inflight ON node_calls(binding_id) WHERE status IN ('received','running');
      `);
        }
        const prune = () => {
            try {
                pruneNodeCalls(this.journal);
            }
            catch {
                console.warn("Device call retention will retry");
            }
        };
        prune();
        this.retentionTimer = setInterval(prune, 60_000);
        this.retentionTimer.unref();
        this.journal.prepare("UPDATE node_calls SET status='unknown' WHERE status IN ('running','received')").run();
        // On restart these reads have no surviving executor or usable observation.
        // Persist a failed receipt so reconnect can acknowledge it without manual review.
        for (const row of this.journal.prepare("SELECT binding_id,call_id,capability,arguments_json FROM node_calls WHERE status='unknown'").all()) {
            if (!isDeviceRead(String(row.capability), JSON.parse(String(row.arguments_json))))
                continue;
            const json = JSON.stringify({ error: "设备读取中断，未保存读取结果。", reconciled: true, outcome: "confirmed_stopped" });
            this.journal.prepare("UPDATE node_calls SET status='failed',result_json=?,result_hash=?,finished_at=?,version=version+1 WHERE binding_id=? AND call_id=? AND status='unknown'").run(json, hash(json), now(), row.binding_id, row.call_id);
        }
        const saved = store.get("SELECT ciphertext FROM secrets WHERE id='node-config'");
        if (saved && enabled) {
            this.config = JSON.parse(store.decrypt(String(saved.ciphertext)));
            this.connect();
        }
    }
    publicState() {
        return {
            status: this.status,
            connectionState: this.connectionState,
            recoveryTimings: { ...this.recoveryTimings },
            powerHelper: this.powerHelper?.diagnostics() ?? null,
            origin: this.config?.origin ?? "",
            root: this.config?.root ?? "",
            exec: this.config?.exec ?? false,
            computer: this.config?.computer ?? false,
            computerSupported: this.computer.available(),
            cliAgents: this.agent ? { enabled: this.agentEnabled(), ...(this.bridge?.state() ?? { hc: "starting", hcError: "", engines: [] }) } : null,
            deviceId: this.binding?.deviceId ?? "",
            connected: this.socket?.readyState === WebSocket.OPEN && this.connectionState === "synced",
            unknownCalls: this.journal.prepare("SELECT call_id,capability,arguments_json,version FROM node_calls WHERE status='unknown'").all(),
        };
    }
    configure(data) {
        if (this.executing)
            throw new Error("设备执行中，请等调用结束再更改授权");
        const origin = new URL(text(data.origin, 2048));
        const privateHost = (isIP(origin.hostname) === 4 && /^(127\.|10\.|192\.168\.|172\.(1[6-9]|2\d|3[01])\.)/.test(origin.hostname)) || origin.hostname === "localhost";
        if (origin.username || origin.password || origin.search || origin.hash || (origin.protocol !== "https:" && !(origin.protocol === "http:" && privateHost)))
            throw new Error("Core 地址须为 HTTPS 或私有网络 HTTP");
        const root = typeof data.root === "string" && data.root.trim() ? realpathSync(text(data.root, 4096)) : "";
        if (root && !statSync(root).isDirectory())
            throw new Error("请选择一个文件夹");
        const exec = data.exec !== false, computer = data.computer === undefined ? this.computer.available() : data.computer === true;
        if (data.computer === true && !this.computer.available())
            throw new Error("本机 computer use 运行时不可用");
        const token = typeof data.token === "string" && data.token.trim() ? text(data.token, 200) : this.config?.token;
        if (!token)
            throw new Error("请输入 Core 生成的设备配对令牌");
        const cliAgents = this.agent ? (data.cliAgents === undefined ? this.config?.cliAgents !== false : data.cliAgents === true) : false;
        this.stopTelemetry();
        this.stopPreview();
        this.clearCollectorBootstrapTimer();
        if (!computer || this.config?.token !== token)
            this.computer.clearPreviewTarget();
        this.clearProbeState();
        this.boundGeneration = 0;
        this.activeSyncTiming = null;
        this.pendingNetworkReady = null;
        this.reconciledUnknownLocalCalls.clear();
        const prevSocket = this.socket;
        this.socket = undefined;
        prevSocket?.close();
        clearTimeout(this.timer);
        this.timer = undefined;
        this.reconnectAttempt = 0;
        const changedPolicy = !this.config || this.config.root !== root || this.config.token !== token || this.config.exec !== exec || (this.config.computer ?? false) !== computer || (this.agent ? this.config.cliAgents !== false : false) !== cliAgents;
        this.config = { origin: origin.origin, root, token, exec, computer, cliAgents, policyVersion: (this.config?.policyVersion ?? 0) + (changedPolicy ? 1 : 0) };
        this.store.run("INSERT INTO secrets VALUES('node-config',?) ON CONFLICT(id) DO UPDATE SET ciphertext=excluded.ciphertext", this.store.encrypt(JSON.stringify(this.config)));
        if (this.canAcceptNewWork?.() !== false || this.canContinueActiveTurn?.() === true)
            this.connect();
        return this.publicState();
    }
    /** Forces an immediate reconnect (e.g., after a cloud microVM unfreezes with a stale TCP socket). */
    reconnectNow() {
        if (this.stopping || !this.config)
            return;
        const ws = this.socket;
        if (ws?.readyState === WebSocket.OPEN && this.status === "已连接") {
            // Reuse the generation-bound ping/pong nonce and close/stop cleanup. A pending
            // idle probe may have frozen with the VM; replace it with the wake deadline.
            this.clearProbeState();
            this.triggerActiveProbe(ws, this.connectionGeneration, 4_000);
        }
        else if (ws)
            this.dropSocketAndReconnect(ws, 0);
        else
            this.scheduleReconnect(0);
    }
    connect() {
        if (this.stopping || !this.config || (this.canAcceptNewWork?.() === false && this.canContinueActiveTurn?.() !== true))
            return;
        if (this.timer) {
            clearTimeout(this.timer);
            this.timer = undefined;
        }
        this.clearProbeState();
        this.stopTelemetry();
        this.stopPreview();
        this.clearCollectorBootstrapTimer();
        if (this.socket) {
            const prev = this.socket;
            this.socket = undefined;
            try {
                prev.terminate();
            }
            catch { /* ignore */ }
        }
        const gen = ++this.connectionGeneration;
        this.boundGeneration = 0;
        this.activeSyncTiming = null;
        this.reconciledUnknownLocalCalls.clear();
        this.activeSyncProtocol = 1;
        this.activeSyncRoundId = null;
        this.connectionState = "connecting";
        this.connectAttemptWhileOffline = this.networkOnline === false;
        const attemptAt = this.clock();
        if (this.activeRecovery && !this.activeRecovery.completed) {
            if (this.activeRecovery.wakeAt !== null && !this.activeRecovery.attemptStarted) {
                this.activeRecovery.attemptStarted = true;
                this.recoveryTimings = {
                    ...this.recoveryTimings,
                    wakeToAttemptMs: Math.max(0, attemptAt - this.activeRecovery.wakeAt),
                };
            }
            this.activeRecovery.connectionGeneration = gen;
            this.recoveryTimings = {
                ...this.recoveryTimings,
                connectionGeneration: gen,
            };
        }
        const endpoint = new URL(this.config.origin);
        endpoint.protocol = endpoint.protocol === "https:" ? "wss:" : "ws:";
        endpoint.pathname = "/dcp/v1/connect";
        // Core may send one Agent attachment (base64 of CLI_ATTACH_MAX_BYTES) in a single message
        const ws = new WebSocket(endpoint, { headers: { Authorization: `Bearer ${this.config.token}` }, maxPayload: CLI_LINK_FRAME_MAX, handshakeTimeout: 10_000 });
        this.socket = ws;
        this.collectorBootstrappedFor = undefined;
        this.collectorBootstrapOwner = undefined;
        this.collectorBootstrapAttempt = 0;
        this.lastReportedCollectorIdentity = "";
        this.lastReportedComputerPreview = undefined;
        this.status = "连接中";
        this.syncBridge();
        this.syncPowerWorkload();
        this.changed();
        const hello = () => {
            this.sendHello(ws);
            if (this.config?.computer && !this.computer.supportsPreview() && this.socket === ws && !this.stopping) {
                void this.computer.probePreview().then(() => {
                    if (this.socket === ws && !this.stopping)
                        this.syncComputerPreviewCapability();
                }).catch(() => { });
            }
        };
        ws.on("open", () => {
            if (this.socket !== ws || this.stopping)
                return;
            this.connectionState = "open";
            this.noteInboundActivity(ws);
            const cli = this.bridge;
            if (cli)
                void cli.prepare().then(hello, hello);
            else
                hello();
        });
        ws.on("ping", () => {
            if (this.socket !== ws || this.stopping)
                return;
            this.noteInboundActivity(ws);
        });
        ws.on("pong", (data) => {
            if (this.socket !== ws || this.stopping)
                return;
            this.handlePong(ws, gen, data);
        });
        ws.on("message", (raw, isBinary) => {
            if (this.socket !== ws || this.stopping)
                return;
            this.noteInboundActivity(ws);
            try {
                if (isBinary) {
                    if (ws === this.socket && this.boundGeneration === gen && this.binding)
                        this.bridge?.binary(new Uint8Array(rawBuffer(raw)));
                    return;
                }
                const event = JSON.parse(raw.toString());
                if (typeof event?.type === "string" && event.type.startsWith("cli.")) {
                    if (ws === this.socket && this.boundGeneration === gen && this.binding)
                        this.bridge?.handle(event);
                    return;
                }
                const operation = this.message(ws, event, gen).catch(() => ws.close(1008, "Invalid command"));
                this.operations.add(operation);
                void operation.finally(() => this.operations.delete(operation));
            }
            catch {
                ws.close(1008, "Invalid message");
            }
        });
        ws.on("error", () => { if (this.socket !== ws || this.stopping)
            return; this.status = "连接失败，检查 Core 地址和配对令牌"; this.changed(); });
        ws.on("close", () => {
            if (this.socket !== ws || this.stopping)
                return;
            this.socket = undefined;
            this.boundGeneration = 0;
            this.activeSyncTiming = null;
            this.handoffProbedNetworkOnClose(gen);
            this.reconciledUnknownLocalCalls.clear();
            this.clearProbeState();
            this.stopTelemetry();
            this.stopPreview();
            this.clearCollectorBootstrapTimer();
            this.bridge?.unlink();
            this.activeSyncRoundId = null;
            this.connectionState = "disconnected";
            this.status = "离线，正在重连";
            this.syncPowerWorkload();
            this.changed();
            this.scheduleReconnect();
        });
    }
    async message(ws, event, gen = this.connectionGeneration) {
        if (ws !== this.socket || gen !== this.connectionGeneration || this.stopping)
            return;
        if (event.type === "bound") {
            const coreId = text(event.coreId, 100), deviceId = text(event.deviceId, 100), ownerId = text(event.ownerId, 100), bindingId = coreId + ":" + deviceId;
            const previousBindingId = this.binding ? `${this.binding.coreId}:${this.binding.deviceId}` : undefined;
            if (previousBindingId && previousBindingId !== bindingId) {
                this.stopPreview();
                this.computer.clearPreviewTarget();
            }
            const negotiatedProtocol = Number(event.syncProtocol) >= 2 && typeof event.syncRoundId === "string" && event.syncRoundId ? 2 : 1;
            const syncRoundId = negotiatedProtocol === 2 ? String(event.syncRoundId) : null;
            this.journal.exec("BEGIN IMMEDIATE");
            try {
                this.journal.prepare("UPDATE node_bindings SET status='revoked' WHERE id!=?").run(bindingId);
                this.journal.prepare("INSERT INTO node_bindings VALUES(?,?,?,?,?,NULL,'active',?) ON CONFLICT(id) DO UPDATE SET status='active',core_origin=excluded.core_origin").run(bindingId, coreId, deviceId, ownerId, this.config.origin, now());
                this.journal.prepare("INSERT INTO local_grants VALUES(?,'shared',?,?,?,'active',?) ON CONFLICT(binding_id,id) DO UPDATE SET policy_version=excluded.policy_version,scope_json=excluded.scope_json,root_mapping_ref=excluded.root_mapping_ref,status='active',updated_at=excluded.updated_at").run(bindingId, this.config.policyVersion, JSON.stringify({ info: true, read: !!this.config.root, exec: this.config.exec, computer: this.config.computer === true }), this.config.root, now());
                this.journal.exec("COMMIT");
            }
            catch (e) {
                this.journal.exec("ROLLBACK");
                throw e;
            }
            const boundAt = this.clock();
            this.reconnectAttempt = 0;
            this.connectAttemptWhileOffline = false;
            this.boundGeneration = gen;
            this.activeSyncTiming = { connectionGeneration: gen, syncRoundId, boundAt };
            // Measure netToBoundMs STRICTLY from a network-available event belonging to this active recovery cycle
            // and NOT an open-socket probe from another connection (S1.15).
            const activeCycle = this.activeRecovery && !this.activeRecovery.completed ? this.activeRecovery : null;
            const observedNetAt = activeCycle &&
                this.pendingNetworkReady &&
                this.pendingNetworkReady.probedGeneration === null &&
                this.pendingNetworkReady.cycleId === activeCycle.cycleId
                ? this.pendingNetworkReady.at
                : null;
            this.pendingNetworkReady = null;
            const netToBoundMs = observedNetAt !== null ? Math.max(0, boundAt - observedNetAt) : null;
            if (!activeCycle) {
                const cycleId = ++this.recoveryCycleSeq;
                this.activeRecovery = {
                    cycleId,
                    wakeAt: null,
                    firstHandledAt: boundAt,
                    attemptStarted: true,
                    connectionGeneration: gen,
                    completed: negotiatedProtocol < 2,
                };
                this.recoveryTimings = {
                    ...this.emptyRecoveryTimings(cycleId),
                    connectionGeneration: gen,
                    syncRoundId,
                    netToBoundMs,
                    boundToSyncedMs: negotiatedProtocol < 2 ? 0 : null,
                    lastNetworkReadyAt: observedNetAt,
                    lastBoundAt: boundAt,
                    lastSyncedAt: negotiatedProtocol < 2 ? boundAt : null,
                };
            }
            else {
                activeCycle.connectionGeneration = gen;
                this.recoveryTimings = {
                    ...this.emptyRecoveryTimings(activeCycle.cycleId),
                    connectionGeneration: gen,
                    syncRoundId,
                    wakeToAttemptMs: activeCycle.wakeAt !== null ? this.recoveryTimings.wakeToAttemptMs : null,
                    netToBoundMs,
                    boundToSyncedMs: negotiatedProtocol < 2 ? 0 : null,
                    lastWakeAt: activeCycle.wakeAt,
                    lastNetworkReadyAt: observedNetAt,
                    lastBoundAt: boundAt,
                    lastSyncedAt: negotiatedProtocol < 2 ? boundAt : null,
                };
                if (negotiatedProtocol < 2) {
                    activeCycle.completed = true;
                }
            }
            this.activeSyncProtocol = negotiatedProtocol;
            this.activeSyncRoundId = syncRoundId;
            this.binding = { coreId, deviceId, ownerId };
            if (negotiatedProtocol < 2) {
                this.connectionState = "synced";
                this.status = "已连接";
            }
            else {
                this.connectionState = "bound";
                this.status = "同步中";
            }
            this.syncPowerWorkload();
            this.changed();
            this.syncComputerPreviewCapability();
            this.startTelemetry(ws);
            const collectorOwner = { origin: this.config.origin, workspaceCoreId: coreId, deviceId };
            const ownerMetricsDir = this.collector.getMetricsDir(collectorOwner) ?? this.streamMetricsDir;
            if (this.bridge && this.config) {
                this.bridge.setScope(this.config.origin, coreId, { deviceId, metricsDir: ownerMetricsDir });
                this.bridge.link(this.bridgeLink(ws), { syncRoundId });
            }
            if (this.config && this.onScopeBound) {
                const scopeKey = this.bridge?.getScopeKey() ??
                    deriveScopeKey({
                        osUser: currentOsUser(this.agent?.env),
                        profileDir: path.join(this.store.dir, "node"),
                        origin: this.config.origin,
                        workspaceCoreId: coreId,
                        deviceId,
                    }, process.platform).scopeKey;
                try {
                    this.onScopeBound({ origin: this.config.origin, workspaceCoreId: coreId, deviceId, scopeKey });
                }
                catch { /* ignore listener errors */ }
            }
            const rawNexUserId = typeof event.nexUserId === "string" ? event.nexUserId.trim() : "";
            const collectorKey = rawNexUserId ? `${bindingId}:${rawNexUserId}` : bindingId;
            if (this.collectorBootstrappedFor !== collectorKey) {
                this.collectorBootstrappedFor = collectorKey;
                this.collectorBootstrapOwner = collectorOwner;
                this.collectorBootstrapAttempt = 0;
                this.clearCollectorBootstrapTimer();
                if (this.collector.needsBootstrap(collectorOwner)) {
                    ws.send(JSON.stringify({ type: "collector.bootstrap" }));
                }
                else {
                    void this.collector.ensureRunning(collectorOwner);
                    if (this.collector.available())
                        this.scheduleCollectorBootstrapCheck(ws, collectorOwner, 60 * 60_000);
                }
            }
            for (const row of this.journal.prepare("SELECT * FROM node_calls WHERE binding_id=? AND result_acknowledged_at IS NULL").all(bindingId))
                this.deliver(ws, row);
            return;
        }
        if (event.type === "synced") {
            if (this.boundGeneration !== gen || this.activeSyncProtocol !== 2 || !this.activeSyncRoundId || event.syncRoundId !== this.activeSyncRoundId)
                return;
            const syncedAt = this.clock();
            this.connectionState = "synced";
            this.status = "已连接";
            if (this.activeSyncTiming &&
                this.activeSyncTiming.connectionGeneration === gen &&
                this.activeSyncTiming.syncRoundId === this.activeSyncRoundId) {
                this.recoveryTimings = {
                    ...this.recoveryTimings,
                    connectionGeneration: gen,
                    syncRoundId: this.activeSyncRoundId,
                    boundToSyncedMs: Math.max(0, syncedAt - this.activeSyncTiming.boundAt),
                    lastSyncedAt: syncedAt,
                };
                this.activeSyncTiming = null;
                if (this.activeRecovery && this.activeRecovery.connectionGeneration === gen) {
                    this.activeRecovery.completed = true;
                }
            }
            if (this.pendingNetworkReady?.probedGeneration === gen) {
                this.pendingNetworkReady = null;
            }
            this.bridge?.markSynced(this.activeSyncRoundId);
            this.syncPowerWorkload();
            this.changed();
            this.syncComputerPreviewCapability();
            return;
        }
        if (event.type === "collector.bootstrap.result") {
            if (this.boundGeneration !== gen)
                return;
            const collectorOwner = this.collectorBootstrapOwner ??
                (this.binding && this.config
                    ? { origin: this.config.origin, workspaceCoreId: this.binding.coreId, deviceId: this.binding.deviceId }
                    : undefined);
            if (event.ok === true && event.payload && typeof event.payload === "object") {
                const p = event.payload;
                if (typeof p.apiBaseUrl === "string" && typeof p.sessionBearer === "string" && p.apiBaseUrl && p.sessionBearer) {
                    this.collector.clearBootstrapFailure();
                    const attempt = this.collectorBootstrapAttempt;
                    this.collectorBootstrapAttempt += 1;
                    void this.collector.applyBootstrap({
                        apiBaseUrl: p.apiBaseUrl,
                        sessionBearer: p.sessionBearer,
                        deviceGrantToken: typeof p.deviceGrantToken === "string" ? p.deviceGrantToken : undefined,
                        bindingStatusVersion: typeof p.bindingStatusVersion === "number" ? p.bindingStatusVersion : 1,
                        expiresAt: typeof p.expiresAt === "string" ? p.expiresAt : "",
                    }, collectorOwner);
                    if (collectorOwner) {
                        this.scheduleCollectorBootstrapCheck(ws, collectorOwner, this.collectorBootstrapBackoffMs(attempt, 5 * 60_000));
                    }
                }
            }
            else {
                if (event.error !== "not_configured") {
                    this.collector.noteBootstrapFailure();
                    if (collectorOwner) {
                        const delay = this.collectorBootstrapBackoffMs(this.collectorBootstrapAttempt, 60_000);
                        this.collectorBootstrapAttempt += 1;
                        this.scheduleCollectorBootstrapCheck(ws, collectorOwner, delay);
                    }
                }
                if (collectorOwner && this.collector.hasProvenSession(collectorOwner)) {
                    void this.collector.ensureRunning(collectorOwner);
                }
            }
            return;
        }
        if (event.type === "ack" && this.boundGeneration === gen && this.binding) {
            this.journal.prepare("UPDATE node_calls SET result_acknowledged_at=coalesce(result_acknowledged_at,?) WHERE binding_id=? AND call_id=? AND result_hash=?").run(now(), this.binding.coreId + ":" + this.binding.deviceId, String(event.callId), String(event.resultHash));
            return;
        }
        if (event.type === "reconcile" && this.boundGeneration === gen && this.binding && ws === this.socket && Array.isArray(event.calls)) {
            const roundId = typeof event.syncRoundId === "string" && event.syncRoundId ? event.syncRoundId : null;
            const batchId = typeof event.batchId === "string" && event.batchId ? event.batchId : null;
            if (roundId && this.activeSyncRoundId && roundId !== this.activeSyncRoundId)
                return;
            const bindingId = this.binding.coreId + ":" + this.binding.deviceId;
            for (const call of event.calls.slice(0, 100)) {
                const row = this.journal.prepare("SELECT * FROM node_calls WHERE binding_id=? AND call_id=?").get(bindingId, call.id);
                if (row)
                    this.deliver(ws, row);
                else if (this.wasRetired(bindingId, String(call.id)))
                    ws.send(JSON.stringify({ type: "unknown", callId: call.id }));
                else {
                    const result = { error: "设备持久日志确认未收到该调用，未执行", reconciled: true, outcome: "confirmed_not_executed" };
                    ws.send(JSON.stringify({ type: "result", callId: call.id, argumentHash: call.argument_hash, resultHash: hash(JSON.stringify(result)), result, failed: true }));
                }
            }
            if (roundId && batchId && this.activeSyncRoundId === roundId && ws === this.socket && ws.readyState === WebSocket.OPEN) {
                if (event.hasMore === true) {
                    ws.send(JSON.stringify({ type: "reconcile.page.done", syncRoundId: roundId, batchId }));
                }
                else {
                    ws.send(JSON.stringify({ type: "dcp.sync.done", syncRoundId: roundId, batchId }));
                }
            }
            return;
        }
        if (event.type === "computer.preview") {
            this.handleComputerPreview(ws, event);
            return;
        }
        if (event.type === "nexbot.upgrade") {
            if (!this.binding || this.boundGeneration !== gen || ws !== this.socket)
                return;
            const requestId = text(event.requestId, 100);
            if (!requestId)
                return;
            const targetVersion = typeof event.targetVersion === "string" && event.targetVersion.trim()
                ? event.targetVersion.trim().slice(0, 40)
                : undefined;
            if (!this.onNexBotUpgrade) {
                this.sendNexBotUpgradeStatus({
                    phase: "failed",
                    requestId,
                    ...(targetVersion ? { targetVersion } : {}),
                    updatedAt: now(),
                    error: "当前设备不支持远程后台升级",
                });
                return;
            }
            const report = (status) => {
                this.sendNexBotUpgradeStatus({
                    ...status,
                    requestId,
                    updatedAt: now(),
                });
            };
            void Promise.resolve(this.onNexBotUpgrade({ requestId, targetVersion }, report)).catch((err) => {
                report({
                    phase: "failed",
                    ...(targetVersion ? { targetVersion } : {}),
                    error: err instanceof Error && err.message ? err.message : "后台升级失败",
                });
            });
            return;
        }
        if (event.type === "cancel") {
            if (!this.binding || this.boundGeneration !== gen || ws !== this.socket)
                throw new Error("Device is not bound");
            const bindingId = this.binding.coreId + ":" + this.binding.deviceId;
            const callId = text(event.callId, 100);
            const row = this.journal.prepare("SELECT * FROM node_calls WHERE binding_id=? AND call_id=?").get(bindingId, callId);
            // Reconciliation will acknowledge a command absent from the journal;
            // cancellation itself must never create or execute a missing command.
            if (!row)
                return;
            if (row.argument_hash !== event.argumentHash)
                throw new Error("Cancellation identity conflict");
            if (this.activeCall?.bindingId === bindingId && this.activeCall.callId === callId && this.activeCall.digest === event.argumentHash)
                this.activeCall.controller.abort();
            else
                this.deliver(ws, row);
            return;
        }
        if (event.type !== "call")
            return;
        if (!this.binding || !this.config || this.boundGeneration !== gen || ws !== this.socket)
            throw new Error("Device is not bound");
        const callId = text(event.callId, 100), envelope = text(event.canonicalEnvelope, 100_000), digest = hash(envelope), source = JSON.parse(envelope);
        if (event.argumentHash !== digest || source.callId !== callId || source.targetId !== this.binding.deviceId)
            throw new Error("DCP identity conflict");
        const bindingId = this.binding.coreId + ":" + this.binding.deviceId;
        const old = this.journal.prepare("SELECT * FROM node_calls WHERE binding_id=? AND call_id=?").get(bindingId, callId);
        if (old) {
            if (old.argument_hash !== digest || old.canonical_envelope !== envelope)
                throw new Error("Immutable call conflict");
            this.deliver(ws, old);
            return;
        }
        if (this.wasRetired(bindingId, callId)) {
            ws.send(JSON.stringify({ type: "unknown", callId }));
            return;
        }
        // Past this point the call is not in the journal, so each refusal is answered
        // with a confirmed "not executed". Dropping the socket instead would hide the
        // reason and leave Core waiting out its timeout and a reconnect.
        if (this.canAcceptNewWork?.() === false)
            return this.refuse(ws, callId, digest, "设备正在停止或排空，未执行");
        if (this.activeSyncProtocol >= 2 && this.connectionState !== "synced")
            return this.refuse(ws, callId, digest, "设备正在同步状态，未执行");
        if (Number(event.localPolicyVersion) !== this.config.policyVersion)
            return this.refuse(ws, callId, digest, "设备本地权限版本已变化，未执行");
        const capability = text(source.capability, 50), args = source.arguments && typeof source.arguments === "object" ? source.arguments : {};
        if (this.executing || this.journal.prepare("SELECT call_id FROM node_calls WHERE binding_id=? AND status IN ('received','running')").get(bindingId))
            return this.refuse(ws, callId, digest, "设备正在执行其他调用，未执行");
        const unknownRows = this.journal.prepare("SELECT call_id FROM node_calls WHERE binding_id=? AND status='unknown'").all(bindingId);
        if (unknownRows.length > 0) {
            const readOnly = isDeviceRead(capability, args);
            const hasUnreconciled = unknownRows.some((row) => !this.reconciledUnknownLocalCalls.has(String(row.call_id)));
            // Keep blocking writes and unreconciled reads; allow conflict-free reads once every local unknown call has been reconciled (S1.07).
            if (!readOnly || hasUnreconciled) {
                return this.refuse(ws, callId, digest, "设备正在执行其他调用或有未核实的调用，未执行");
            }
        }
        // The lease is a duration counted from receipt. Core's wall clock and this
        // device's drift apart (an unsynced PC is ahead or behind by seconds), so the
        // absolute `leaseExpiresAt` is only checked for being wildly stale.
        const received = now(), expires = Number(event.leaseExpiresAt), deadline = Number(event.deadlineAt), leaseSeq = Number(event.leaseSeq);
        const leaseMs = event.leaseMs === undefined ? DEVICE_LEASE_MS : Number(event.leaseMs);
        if (!Number.isSafeInteger(expires) || !Number.isSafeInteger(deadline) || !Number.isSafeInteger(leaseMs) || leaseMs < 1 || leaseMs > DEVICE_LEASE_MS || deadline < expires || !Number.isSafeInteger(leaseSeq) || leaseSeq < 1)
            return this.refuse(ws, callId, digest, "执行租约无效，未启动操作");
        if (expires < received - CLOCK_SKEW_TOLERANCE_MS)
            return this.refuse(ws, callId, digest, "设备系统时钟与 Core 相差超过 5 分钟，请校准系统时间；未启动操作");
        const leaseEnd = received + leaseMs;
        const execEnd = received + Math.min(DEVICE_DEADLINE_MS, leaseMs + Math.max(0, deadline - expires));
        if (!["device.info", "device.list", "device.read", "device.exec", "device.computer"].includes(capability))
            return this.refuse(ws, callId, digest, "设备不支持该能力，未执行");
        // Transient secret material is kept strictly in memory for this call and never written to node_calls.
        let secretMaterial;
        const rawMaterial = event.secretMaterial;
        if (rawMaterial && typeof rawMaterial === "object" && !Array.isArray(rawMaterial)) {
            const m = rawMaterial;
            const env = m.env && typeof m.env === "object" && !Array.isArray(m.env)
                ? Object.fromEntries(Object.entries(m.env).filter((entry) => typeof entry[1] === "string"))
                : undefined;
            const labels = m.labels && typeof m.labels === "object" && !Array.isArray(m.labels)
                ? Object.fromEntries(Object.entries(m.labels).filter((entry) => typeof entry[1] === "string"))
                : undefined;
            const secretText = typeof m.text === "string" ? m.text : undefined;
            if (env || secretText !== undefined)
                secretMaterial = { ...(env ? { env } : {}), ...(secretText !== undefined ? { text: secretText } : {}), ...(labels ? { labels } : {}) };
        }
        if (secretRefsIn(args).length > 0 && !secretMaterial) {
            return this.refuse(ws, callId, digest, "缺少密钥执行材料，未启动操作");
        }
        const maskEntries = [];
        if (secretMaterial?.env) {
            for (const [envKey, val] of Object.entries(secretMaterial.env)) {
                if (val.length >= 4)
                    maskEntries.push({ value: val, label: secretMaterial.labels?.[envKey] ?? envKey });
            }
        }
        if (typeof secretMaterial?.text === "string" && secretMaterial.text.length >= 4) {
            maskEntries.push({ value: secretMaterial.text, label: secretMaterial.labels?.text ?? "密钥" });
        }
        this.journal.prepare("INSERT INTO node_calls(binding_id,call_id,local_grant_id,local_policy_version,capability,arguments_json,canonical_envelope,argument_hash,status,lease_seq,lease_expires_at,deadline_at,received_at) VALUES(?,?,'shared',?,?,?,?,?,'received',?,?,?,?)").run(bindingId, callId, this.config.policyVersion, capability, JSON.stringify(args), envelope, digest, leaseSeq, expires, deadline, received);
        this.executing = true;
        this.syncPowerWorkload();
        const controller = new AbortController();
        this.activeCall = { bindingId, callId, digest, controller };
        this.journal.prepare("UPDATE node_calls SET status='running' WHERE binding_id=? AND call_id=?").run(bindingId, callId);
        let result, failed = false;
        let streamMasked = 0;
        try {
            const root = this.config.root || os.homedir();
            if (now() >= leaseEnd)
                throw new Error("执行租约已过期，未启动操作");
            if (capability === "device.info")
                result = { ...this.identity(), granted: { info: true, read: true, exec: this.config.exec, computer: this.config.computer === true } };
            else if (capability === "device.computer") {
                if (!this.config.computer)
                    throw new Error("目标设备未提供屏幕控制执行器");
                const op = text(args.operation, 80);
                const rawParams = args.parameters && typeof args.parameters === "object" ? args.parameters : undefined;
                const params = { ...rawParams };
                if (typeof secretMaterial?.text === "string" && (op === "type_text" || op === "set_value")) {
                    if (typeof params.text === "string" && parseExactSecretTemplate(params.text)) {
                        params.text = secretMaterial.text;
                    }
                    else if (op === "set_value" && typeof params.value === "string" && parseExactSecretTemplate(params.value)) {
                        params.value = secretMaterial.text;
                    }
                }
                const computerIdentityBase = { kind: "device_computer", pid: process.pid, operation: op, startedAt: now() };
                try {
                    this.journal
                        .prepare("UPDATE node_calls SET process_identity_json=? WHERE binding_id=? AND call_id=? AND status='running'")
                        .run(JSON.stringify({ ...computerIdentityBase, processCreateTime: null }), bindingId, callId);
                }
                catch { /* ignore */ }
                void readProcessCreateTime(process.pid, { platform: process.platform })
                    .then((ct) => {
                    if (!ct || this.journalClosed)
                        return;
                    try {
                        this.journal
                            .prepare("UPDATE node_calls SET process_identity_json=? WHERE binding_id=? AND call_id=? AND status IN ('running','unknown')")
                            .run(JSON.stringify({ ...computerIdentityBase, processCreateTime: ct }), bindingId, callId);
                    }
                    catch { /* ignore */ }
                })
                    .catch(() => { });
                const beforeSupportsPreview = this.computer.supportsPreview();
                try {
                    result = await this.computer.execute(op, params, Math.min(110_000, execEnd - now()), controller.signal, callId);
                    failed = result.isError === true;
                }
                finally {
                    this.syncComputerPreviewCapability(beforeSupportsPreview);
                }
            }
            else if (capability === "device.exec") {
                result = await this.command(text(args.command, 16_000), root, Math.min(110_000, execEnd - now()), controller.signal, secretMaterial?.env, maskEntries, { bindingId, callId });
                streamMasked = result && typeof result === "object" && typeof result.masked === "number" ? result.masked : 0;
                failed = !!result.error;
            }
            else {
                const file = confined(root, typeof args.path === "string" ? args.path : ".");
                if (capability === "device.list")
                    result = { path: args.path ?? ".", entries: readdirSync(file, { withFileTypes: true }).slice(0, 300).map((f) => ({ name: f.name, directory: f.isDirectory(), link: f.isSymbolicLink() })) };
                else {
                    const handle = openSync(file, "r");
                    try {
                        const stat = fstatSync(handle);
                        const isVideo = isVideoFileName(file);
                        if (!stat.isFile() || stat.size > (isVideo ? CLI_VIDEO_MAX_BYTES : 20 * 1024 * 1024))
                            throw new Error(isVideo ? "只支持 25 MB 以内的视频" : "只支持 20 MB 以内的文件");
                        const buffer = readFileSync(handle);
                        const imageType = /\.png$/i.test(file) ? "image/png" : /\.jpe?g$/i.test(file) ? "image/jpeg" : /\.webp$/i.test(file) ? "image/webp" : "";
                        const videoType = isVideo ? cliVideoMime(buffer) : undefined;
                        if (imageType) {
                            // Images go to the model as images; Core also shows them in the chat.
                            if (buffer.length > 5 * 1024 * 1024)
                                throw new Error("图片超过 5 MB，无法读取");
                            result = { path: args.path, mime: imageType, size: buffer.length, images: [{ type: "image", mimeType: imageType, data: buffer.toString("base64") }] };
                        }
                        else if (videoType) {
                            // Videos are published to the chat for playback & download; Core strips raw bytes before storing tool results.
                            result = { path: args.path, mime: videoType, size: buffer.length, videos: [{ type: "video", mimeType: videoType, data: buffer.toString("base64") }] };
                        }
                        else if (/\.pdf$/i.test(file)) {
                            // The Linux node ships without the PDF reader.
                            const pdfjs = await import("pdfjs-dist/legacy/build/pdf.mjs").catch(() => { throw new Error("这台设备不支持读取 PDF"); });
                            const loading = pdfjs.getDocument({ data: new Uint8Array(buffer), useSystemFonts: false });
                            const pdf = await loading.promise;
                            let extracted = "";
                            try {
                                for (let page = 1; page <= Math.min(pdf.numPages, 100); page++) {
                                    const content = await (await pdf.getPage(page)).getTextContent();
                                    extracted += `\n[Page ${page}]\n` + content.items.map((item) => "str" in item ? item.str : "").join(" ");
                                    if (extracted.length > 80_000)
                                        break;
                                }
                            }
                            finally {
                                await loading.destroy();
                            }
                            result = { path: args.path, text: extracted.slice(0, 80_000), truncated: extracted.length > 80_000, pages: pdf.numPages };
                        }
                        else
                            result = { path: args.path, text: buffer.toString("utf8").slice(0, 80_000), truncated: buffer.length > 80_000 };
                    }
                    finally {
                        closeSync(handle);
                    }
                }
            }
        }
        catch (error) {
            failed = true;
            result = { error: error instanceof Error ? error.message : "执行失败" };
        }
        finally {
            this.executing = false;
            this.activeCall = undefined;
            secretMaterial = undefined;
            this.syncPowerWorkload();
        }
        if (maskEntries.length > 0) {
            const masked = maskDeep(result, maskEntries);
            result = masked.value;
            const totalMasked = streamMasked + masked.count;
            if (totalMasked > 0 && result && typeof result === "object" && !Array.isArray(result)) {
                result.masked = totalMasked;
            }
            maskEntries.length = 0;
        }
        const callKey = `${bindingId}:${callId}`;
        if (this.journalClosed || this.abortedByShutdownCalls.has(callKey)) {
            // Shutdown already froze this call as `unknown`; NEVER overwrite `unknown` with a late completion/error (S2.13).
            this.abortedByShutdownCalls.delete(callKey);
            return;
        }
        if (capability === "device.computer" && result?.unknown) {
            const updated = this.journal
                .prepare("UPDATE node_calls SET status='unknown',version=version+1 WHERE binding_id=? AND call_id=? AND status IN ('received','running')")
                .run(bindingId, callId);
            if (Number(updated.changes) > 0) {
                this.deliver(ws, this.journal.prepare("SELECT * FROM node_calls WHERE binding_id=? AND call_id=?").get(bindingId, callId));
                this.changed();
            }
            return;
        }
        const json = JSON.stringify(result);
        // Conditional update: NEVER clobber a row already transitioned to `unknown` by shutdown or recovery (S2.13).
        const updated = this.journal
            .prepare("UPDATE node_calls SET status=?,result_json=?,result_hash=?,finished_at=?,version=version+1 WHERE binding_id=? AND call_id=? AND status IN ('received','running')")
            .run(failed ? "failed" : "succeeded", json, hash(json), now(), bindingId, callId);
        if (Number(updated.changes) > 0) {
            this.deliver(ws, this.journal.prepare("SELECT * FROM node_calls WHERE binding_id=? AND call_id=?").get(bindingId, callId));
            this.changed();
        }
    }
    /** Answers a call that never reached the journal; Core fails it immediately instead of timing out. */
    refuse(ws, callId, argumentHash, error) {
        if (ws.readyState !== WebSocket.OPEN)
            return;
        const result = { error, rejected: true, outcome: "confirmed_not_executed" };
        ws.send(JSON.stringify({ type: "result", callId, argumentHash, resultHash: hash(JSON.stringify(result)), result, failed: true }));
    }
    deliver(ws, row) {
        // An owned operation can finish after its transport reconnects. Redirect to the
        // current socket ONLY after the current connection generation is `bound` for the
        // same binding (S1.03); otherwise keep the durable receipt in node_calls for `bound`.
        if (ws !== this.socket) {
            if (this.socket &&
                this.boundGeneration === this.connectionGeneration &&
                this.boundGeneration > 0 &&
                this.binding &&
                row.binding_id === this.binding.coreId + ":" + this.binding.deviceId) {
                ws = this.socket;
            }
            else {
                return;
            }
        }
        if (this.boundGeneration !== this.connectionGeneration || this.boundGeneration <= 0)
            return;
        if (ws.readyState !== WebSocket.OPEN)
            return;
        if (row.status === "unknown") {
            this.reconciledUnknownLocalCalls.add(String(row.call_id));
            ws.send(JSON.stringify({ type: "unknown", callId: row.call_id }));
        }
        else if (row.result_json) {
            ws.send(JSON.stringify({ type: "result", callId: row.call_id, argumentHash: row.argument_hash, resultHash: row.result_hash, result: JSON.parse(String(row.result_json)), failed: row.status === "failed" }));
        }
    }
    command(command, root, timeout, signal, extraEnv, maskEntries = [], journalRef) {
        // Terminal authority is explicit and covers all OS rights of this user;
        // cwd is convenience, never described as a shell security sandbox.
        return new Promise((resolve) => {
            if (signal?.aborted) {
                resolve({ error: "用户停止了终端执行", cancelled: true });
                return;
            }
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
            this.commandStartTimes.set(child, null);
            if (journalRef)
                this.commandJournalRefs.set(child, journalRef);
            if (child.pid && journalRef && !this.journalClosed) {
                const pid = child.pid;
                const persistIdentity = (createTime) => {
                    if (this.journalClosed)
                        return;
                    try {
                        this.journal
                            .prepare("UPDATE node_calls SET process_identity_json=? WHERE binding_id=? AND call_id=? AND status IN ('received','running','unknown')")
                            .run(JSON.stringify({
                            kind: "device_exec",
                            pid,
                            processCreateTime: createTime,
                            ...(process.platform !== "win32" ? { processGroupId: pid } : {}),
                            startedAt: now(),
                        }), journalRef.bindingId, journalRef.callId);
                    }
                    catch { /* journal closing */ }
                };
                persistIdentity(null);
                const startPromise = this.readCreateTimeFn(pid)
                    .then((ct) => {
                    this.commandStartTimes.set(child, ct);
                    if (ct)
                        persistIdentity(ct);
                    return ct;
                })
                    .catch(() => null);
                this.commandStartPromises.set(child, startPromise);
            }
            const outCollector = new BoundedOutputCollector(200_000, 50_000, maskEntries);
            const errCollector = new BoundedOutputCollector(40_000, 10_000, maskEntries);
            let timedOut = false, cancelled = false;
            const kill = () => stopOwnedCommand(child);
            const abort = () => { cancelled = true; kill(); };
            signal?.addEventListener("abort", abort, { once: true });
            if (signal?.aborted)
                abort();
            child.stdout.on("data", (data) => { outCollector.push(data); });
            child.stderr.on("data", (data) => { errCollector.push(data); });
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
    reconcile(callId, version) {
        if (this.executing)
            throw new Error("仍有调用在执行中");
        const row = this.journal.prepare("SELECT * FROM node_calls WHERE call_id=? AND status='unknown' AND version=?").get(callId, version);
        if (!row)
            throw new Error("调用状态已变化");
        const json = JSON.stringify({ error: "设备用户已核实此调用停止；结果不可恢复，未再次执行", reconciled: true });
        this.journal.prepare("UPDATE node_calls SET status='failed',result_json=?,result_hash=?,finished_at=?,version=version+1 WHERE binding_id=? AND call_id=? AND status='unknown' AND version=?").run(json, hash(json), now(), row.binding_id, callId, version);
        this.reconciledUnknownLocalCalls.delete(callId);
        if (this.socket)
            this.deliver(this.socket, this.journal.prepare("SELECT * FROM node_calls WHERE binding_id=? AND call_id=?").get(row.binding_id, callId));
        this.changed();
    }
    wasRetired(bindingId, callId) {
        return this.journal.prepare("SELECT 1 FROM retired_call_keys WHERE digest=?").get(retentionKey("node", bindingId, callId));
    }
    /** Returns active `device.exec` command PIDs with their spawn-time `processCreateTime` (never re-read at stop time, S2.07). */
    activeCommandIdentities() {
        const out = [];
        for (const child of this.commands) {
            if (typeof child.pid === "number") {
                const ref = this.commandJournalRefs.get(child);
                out.push({
                    pid: child.pid,
                    processCreateTime: this.commandStartTimes.get(child) ?? null,
                    ...(ref ? { callId: ref.callId, bindingId: ref.bindingId } : {}),
                });
            }
        }
        return out;
    }
    /** Waits boundedly for any in-flight spawn-time `processCreateTime` lookups to settle before recording `pendingCleanup` (S2.07). */
    async awaitCommandIdentities(timeoutMs = 500) {
        const pending = [];
        for (const child of this.commands) {
            const p = this.commandStartPromises.get(child);
            if (p && this.commandStartTimes.get(child) === null)
                pending.push(p);
        }
        if (pending.length > 0) {
            await Promise.race([
                Promise.allSettled(pending),
                new Promise((resolve) => setTimeout(resolve, timeoutMs).unref?.()),
            ]);
        }
        return this.activeCommandIdentities();
    }
    /** True only after this node completed DCP `bound` AND configured its bridge with the real workspace scope (S2.06). */
    hasBoundBridgeForScope(expectedScopeKey) {
        if (!this.bridge || !expectedScopeKey || this.boundGeneration <= 0)
            return false;
        return this.bridge.getScopeKey() === expectedScopeKey;
    }
    /**
     * Freezes this node generation immediately on revocation/supersession or full stop (R06 / F01):
     * - Stops reconnect timers and closes DCP socket (after closing pending approvals as `gone`),
     * - Marks any in-flight `device.exec` / `device.computer` call `unknown` and aborts its child process,
     * - Optionally stops all NexBot-owned CLI terminals/runtimes in this scope and verifies process exit.
     */
    async shutdownAndCleanup(options = {}) {
        this.stopping = true;
        clearTimeout(this.timer);
        this.timer = undefined;
        this.stopTelemetry();
        this.clearProbeState();
        const approvalsClosedGone = this.bridge?.closePendingApprovalsGone() ?? 0;
        const approvalsPersistUnverified = Boolean(this.bridge?.hasUnpersistedGoneRequests?.());
        this.clearCollectorBootstrapTimer();
        const ws = this.socket;
        this.socket = undefined;
        this.boundGeneration = 0;
        this.activeSyncTiming = null;
        this.pendingNetworkReady = null;
        this.reconciledUnknownLocalCalls.clear();
        this.connectionState = "disconnected";
        this.activeSyncRoundId = null;
        if (options.reason)
            this.status = options.reason;
        ws?.terminate();
        let activeCallsAborted = 0;
        if (this.activeCall) {
            activeCallsAborted += 1;
            if (options.markActiveUnknown !== false) {
                this.abortedByShutdownCalls.add(`${this.activeCall.bindingId}:${this.activeCall.callId}`);
                try {
                    this.journal.prepare("UPDATE node_calls SET status='unknown',version=version+1 WHERE binding_id=? AND call_id=? AND status IN ('received','running')").run(this.activeCall.bindingId, this.activeCall.callId);
                }
                catch { /* journal may already be closing */ }
            }
            this.activeCall.controller.abort();
        }
        const trackedCommands = Array.from(this.commands);
        for (const child of trackedCommands)
            stopOwnedCommand(child);
        // Wait boundedly for aborted device.exec commands AND verify whole process-tree exit (S2.07).
        const unverifiedCommands = [];
        if (trackedCommands.length > 0) {
            await Promise.race([
                Promise.allSettled(trackedCommands.map((child) => new Promise((resolve) => {
                    if (child.exitCode !== null || child.signalCode !== null) {
                        resolve();
                        return;
                    }
                    child.once("close", () => resolve());
                    child.once("exit", () => resolve());
                }))),
                new Promise((resolve) => setTimeout(resolve, 3_000).unref?.()),
            ]);
            for (const child of trackedCommands) {
                if (typeof child.pid !== "number")
                    continue;
                if (child.exitCode === null && child.signalCode === null) {
                    unverifiedCommands.push(child.pid);
                    continue;
                }
                const pendingStart = this.commandStartPromises.get(child);
                if (pendingStart && this.commandStartTimes.get(child) === null) {
                    await Promise.race([pendingStart, new Promise((resolve) => setTimeout(resolve, 300).unref?.())]);
                }
                const recordedStart = this.commandStartTimes.get(child) ?? null;
                const callRef = this.commandJournalRefs.get(child);
                if (!recordedStart) {
                    // Never claim a process tree exited without launch-time creation identity (S2.07).
                    unverifiedCommands.push(child.pid);
                    continue;
                }
                const outcome = await this.verifyTreeExitedFn(child.pid, {
                    platform: process.platform,
                    expectedCreateTime: recordedStart,
                }).catch(() => "alive_or_unverified");
                if (outcome !== "exited") {
                    unverifiedCommands.push(child.pid);
                }
                else if (callRef && !this.journalClosed) {
                    try {
                        this.journal
                            .prepare("UPDATE node_calls SET process_identity_json='{\"verifiedExited\":true}' WHERE binding_id=? AND call_id=? AND capability='device.exec'")
                            .run(callRef.bindingId, callRef.callId);
                    }
                    catch { /* ignore */ }
                }
            }
        }
        let cliCleanup = null;
        if (options.stopOwnedCli && this.bridge) {
            cliCleanup = await this.bridge.stopAllOwned();
        }
        let dbCloseUnverified = false;
        try {
            await this.close();
        }
        catch {
            dbCloseUnverified = true;
        }
        const verified = !dbCloseUnverified &&
            !approvalsPersistUnverified &&
            unverifiedCommands.length === 0 &&
            (!cliCleanup ||
                (cliCleanup.failed.length === 0 &&
                    cliCleanup.unverified.length === 0 &&
                    cliCleanup.runtimesStatus !== "unverified"));
        return {
            verified,
            activeCallsAborted,
            approvalsClosedGone,
            ...(approvalsPersistUnverified ? { approvalsPersistUnverified: true } : {}),
            cliCleanup,
            unverifiedCommands,
            ...(dbCloseUnverified ? { dbCloseUnverified: true } : {}),
        };
    }
    async close() {
        clearInterval(this.retentionTimer);
        this.stopTelemetry();
        this.stopPreview();
        this.clearProbeState();
        this.stopping = true;
        clearTimeout(this.timer);
        this.timer = undefined;
        this.clearCollectorBootstrapTimer();
        const ws = this.socket;
        this.socket = undefined;
        this.boundGeneration = 0;
        this.activeSyncTiming = null;
        this.pendingNetworkReady = null;
        this.reconciledUnknownLocalCalls.clear();
        this.connectionState = "disconnected";
        this.activeSyncRoundId = null;
        ws?.terminate();
        this.computer.beginClose();
        this.activeCall?.controller.abort();
        for (const child of this.commands)
            stopOwnedCommand(child);
        const bridge = this.bridge;
        this.bridge = undefined;
        const detachedEntries = Array.from(this.detachingBridges);
        await Promise.allSettled([
            ...this.operations,
            this.previewInFlight,
            bridge?.detach(),
            ...detachedEntries.map((entry) => entry.detachPromise),
            this.collector.stop(),
            this.powerHelper?.stop(),
        ]);
        const bridgesToVerify = [];
        if (bridge)
            bridgesToVerify.push(bridge);
        for (const entry of detachedEntries)
            bridgesToVerify.push(entry.bridge);
        let allBridgesClosed = true;
        for (const b of bridgesToVerify) {
            const closed = await b.waitForClosed(10_000);
            if (!closed)
                allBridgesClosed = false;
        }
        for (const entry of detachedEntries) {
            if (await entry.bridge.waitForClosed(0))
                this.detachingBridges.delete(entry);
        }
        let computerCloseError = null;
        try {
            await this.computer.close();
        }
        catch (error) {
            computerCloseError = error;
        }
        let journalCloseError = null;
        if (!this.journalClosed) {
            // Any `device.computer` call owned by this daemon PID is verified stopped ONLY once `this.computer.close()` succeeds (S2.07).
            if (!computerCloseError) {
                try {
                    const compRows = this.journal
                        .prepare("SELECT binding_id, call_id, process_identity_json FROM node_calls WHERE capability='device.computer' AND status='unknown' AND process_identity_json IS NOT NULL")
                        .all();
                    for (const r of compRows) {
                        try {
                            const parsed = JSON.parse(r.process_identity_json);
                            if (parsed.pid === process.pid) {
                                this.journal
                                    .prepare("UPDATE node_calls SET process_identity_json='{\"verifiedExited\":true}' WHERE binding_id=? AND call_id=?")
                                    .run(r.binding_id, r.call_id);
                            }
                        }
                        catch { /* ignore */ }
                    }
                }
                catch { /* ignore */ }
            }
            try {
                this.journal.close();
                this.journalClosed = true;
            }
            catch (error) {
                journalCloseError = error;
            }
        }
        if (journalCloseError) {
            throw journalCloseError instanceof Error ? journalCloseError : new Error(String(journalCloseError));
        }
        if (computerCloseError) {
            throw computerCloseError instanceof Error ? computerCloseError : new Error(String(computerCloseError));
        }
        if (!allBridgesClosed) {
            throw new Error("CliAgentBridge database did not finish closing before shutdown timeout");
        }
    }
}
export async function verifyAndCleanPersistedNodeCalls(nodeDir, options = {}) {
    const dbPath = path.join(nodeDir, "node.db");
    const unverified = [];
    const verifiedCallIds = [];
    const verifiedCalls = [];
    const recordVerified = (bindingId, capability, callId) => {
        verifiedCallIds.push(callId);
        if (capability === "device.exec" || capability === "device.computer") {
            verifiedCalls.push({
                bindingId,
                capability,
                kind: capability === "device.exec" ? "device_exec" : "device_computer",
                callId,
            });
        }
    };
    const platform = options.platform ?? process.platform;
    const targetBindingId = options.expectedBindingId
        ?? (options.expectedBinding ? `${options.expectedBinding.coreId}:${options.expectedBinding.deviceId}` : null);
    let db = null;
    try {
        // Reject symlinked nodeDir or SQLite files BEFORE checking existence or opening (S2.32).
        assertNoSymlinkPaths([nodeDir, dbPath, `${dbPath}-wal`, `${dbPath}-shm`]);
        if (!existsSync(dbPath))
            return { verified: true, unverified, verifiedCallIds, verifiedCalls };
        db = new DatabaseSync(dbPath);
        const rows = (targetBindingId
            ? db
                .prepare("SELECT binding_id, call_id, capability, status, process_identity_json FROM node_calls WHERE binding_id=? AND status IN ('received','running','unknown')")
                .all(targetBindingId)
            : db
                .prepare("SELECT binding_id, call_id, capability, status, process_identity_json FROM node_calls WHERE status IN ('received','running','unknown')")
                .all());
        for (const row of rows) {
            if (row.status === "received" || row.status === "running") {
                db.prepare("UPDATE node_calls SET status='unknown',version=version+1 WHERE binding_id=? AND call_id=? AND status IN ('received','running')").run(row.binding_id, row.call_id);
            }
            if (!row.process_identity_json) {
                if (row.capability === "device.exec" || row.capability === "device.computer") {
                    unverified.push({
                        kind: row.capability === "device.exec" ? "device_exec" : "device_computer",
                        id: row.call_id,
                        reason: "persisted in-flight call lacks process creation identity; cannot verify exit",
                    });
                }
                continue;
            }
            let identity = null;
            try {
                identity = JSON.parse(row.process_identity_json);
            }
            catch {
                unverified.push({ kind: row.capability, id: row.call_id, reason: "corrupt process_identity_json" });
                continue;
            }
            if (identity?.verifiedExited === true) {
                recordVerified(row.binding_id, row.capability, row.call_id);
                continue;
            }
            if (row.capability === "device.exec") {
                if (!identity?.pid || !identity.processCreateTime) {
                    unverified.push({
                        kind: "device_exec",
                        id: row.call_id,
                        reason: "persisted device.exec lacks verified PID/createTime; refused bare-PID kill",
                    });
                    continue;
                }
                // First run read-only whole-tree verification: handles already-exited or safely recycled PIDs with ZERO signals (R2.02 / S2.07).
                const alreadyExited = await verifyProcessTreeExited(identity.pid, {
                    platform,
                    expectedCreateTime: identity.processCreateTime,
                    ...(options.run ? { run: options.run } : {}),
                    ...(options.signal ? { signal: options.signal } : {}),
                }).catch(() => "alive_or_unverified");
                if (alreadyExited === "exited") {
                    db.prepare("UPDATE node_calls SET process_identity_json='{\"verifiedExited\":true}' WHERE binding_id=? AND call_id=?").run(row.binding_id, row.call_id);
                    recordVerified(row.binding_id, row.capability, row.call_id);
                    continue;
                }
                const outcome = await endVerifiedProcessTreeWithOutcome(identity.pid, {
                    platform,
                    expectedCreateTime: identity.processCreateTime,
                    readProcessCreateTime: options.readCreateTime,
                    ...(options.run ? { run: options.run } : {}),
                    ...(options.signal ? { signal: options.signal } : {}),
                });
                if (outcome !== "stopped") {
                    unverified.push({
                        kind: "device_exec",
                        id: row.call_id,
                        reason: "persisted device.exec process tree could not be verified exited",
                    });
                }
                else {
                    // Record verified exit in JSON so subsequent cleanups never misread a cleared column as missing identity (S2.07).
                    db.prepare("UPDATE node_calls SET process_identity_json='{\"verifiedExited\":true}' WHERE binding_id=? AND call_id=?").run(row.binding_id, row.call_id);
                    recordVerified(row.binding_id, row.capability, row.call_id);
                }
            }
            else if (row.capability === "device.computer") {
                // Computer driver calls run inside the daemon PID; missing PID/createTime or live current-PID without verifiedExited MUST remain unverified (S2.07).
                if (!identity?.pid || !Number.isInteger(identity.pid) || identity.pid <= 0 || !identity.processCreateTime) {
                    unverified.push({
                        kind: "device_computer",
                        id: row.call_id,
                        reason: "persisted device.computer lacks verified PID/createTime; cannot verify exit",
                    });
                    continue;
                }
                if (identity.pid === process.pid) {
                    let selfStart = null;
                    try {
                        selfStart = await (options.readCreateTime
                            ? options.readCreateTime(identity.pid)
                            : readProcessCreateTime(identity.pid, { platform }));
                    }
                    catch {
                        selfStart = null;
                    }
                    const selfMatch = strictSameProcessStart(identity.processCreateTime, selfStart);
                    if (selfMatch !== "mismatch") {
                        unverified.push({
                            kind: "device_computer",
                            id: row.call_id,
                            reason: `persisted device.computer belongs to current live daemon PID ${identity.pid} without verifiedExited`,
                        });
                        continue;
                    }
                    db.prepare("UPDATE node_calls SET process_identity_json='{\"verifiedExited\":true}' WHERE binding_id=? AND call_id=?").run(row.binding_id, row.call_id);
                    recordVerified(row.binding_id, row.capability, row.call_id);
                    continue;
                }
                // Strictly distinguish ESRCH (definitively absent) from EPERM/read errors/unknowns (fail closed, S2.07).
                let probeState;
                if (options.probePid) {
                    try {
                        probeState = options.probePid(identity.pid);
                    }
                    catch {
                        probeState = "unknown";
                    }
                }
                else {
                    try {
                        process.kill(identity.pid, 0);
                        probeState = "alive";
                    }
                    catch (err) {
                        const code = err?.code;
                        probeState = code === "ESRCH" ? "absent" : "unknown";
                    }
                }
                if (probeState === "absent") {
                    db.prepare("UPDATE node_calls SET process_identity_json='{\"verifiedExited\":true}' WHERE binding_id=? AND call_id=?").run(row.binding_id, row.call_id);
                    recordVerified(row.binding_id, row.capability, row.call_id);
                    continue;
                }
                if (probeState === "unknown") {
                    unverified.push({
                        kind: "device_computer",
                        id: row.call_id,
                        reason: `previous daemon PID ${identity.pid} could not be probed definitively for computer call`,
                    });
                    continue;
                }
                let currentStart = null;
                let readFailed = false;
                try {
                    currentStart = await (options.readCreateTime
                        ? options.readCreateTime(identity.pid)
                        : readProcessCreateTime(identity.pid, { platform }));
                }
                catch {
                    readFailed = true;
                }
                const match = readFailed ? "unknown" : strictSameProcessStart(identity.processCreateTime, currentStart);
                if (match !== "mismatch") {
                    unverified.push({
                        kind: "device_computer",
                        id: row.call_id,
                        reason: `previous daemon PID ${identity.pid} still alive or creation time unreadable for computer call`,
                    });
                }
                else {
                    db.prepare("UPDATE node_calls SET process_identity_json='{\"verifiedExited\":true}' WHERE binding_id=? AND call_id=?").run(row.binding_id, row.call_id);
                    recordVerified(row.binding_id, row.capability, row.call_id);
                }
            }
        }
    }
    catch (error) {
        unverified.push({
            kind: "node_journal",
            id: dbPath,
            reason: error instanceof Error ? error.message : String(error),
        });
    }
    finally {
        try {
            db?.close();
        }
        catch { /* ignore */ }
    }
    return { verified: unverified.length === 0, unverified, verifiedCallIds, verifiedCalls };
}
