import { spawn } from "node:child_process";
import { createHash, timingSafeEqual } from "node:crypto";
import { existsSync, lstatSync, readFileSync, realpathSync } from "node:fs";
import path from "node:path";
import { frameResult, hasFrameCaptureCapability, validateFrameCaptureParams } from "./computer-native.ts";
const PROBE_TIMEOUT_MS = 4_000;
const FRAME_CAPTURE_TIMEOUT_MS = 5_000;
const RELEASE_TIMEOUT_MS = 1_500;
const CANCEL_WATCHDOG_MS = 2_000;
const SHUTDOWN_GRACE_MS = 500;
const REPROBE_BASE_DELAY_MS = 1_000;
const REPROBE_MAX_DELAY_MS = 30_000;
const MAX_LINE_BUFFER_BYTES = 16 * 1024 * 1024;
const SHA256_HEX_PATTERN = /^[0-9a-f]{64}$/i;
const MINIMAL_ENV_KEYS = ["SYSTEMROOT", "SystemRoot", "WINDIR", "windir", "SYSTEMDRIVE", "SystemDrive", "TEMP", "TMP", "LOCALAPPDATA", "APPDATA"];
function minimalWindowsPreviewEnv(source = process.env) {
    const out = {};
    for (const key of MINIMAL_ENV_KEYS) {
        const val = source[key];
        if (typeof val === "string" && val.length > 0)
            out[key] = val;
    }
    return out;
}
function normalizeSha256Hex(value) {
    if (typeof value !== "string")
        return undefined;
    const trimmed = value.trim().toLowerCase();
    return SHA256_HEX_PATTERN.test(trimmed) ? trimmed : undefined;
}
function embeddedBuildSha256() {
    // `typeof` avoids ReferenceError when running unbundled under Node `--experimental-strip-types` or vitest.
    if (typeof __NEXBOT_WIN_PREVIEW_SHA256__ !== "string")
        return undefined;
    return normalizeSha256Hex(__NEXBOT_WIN_PREVIEW_SHA256__);
}
/**
 * Resolves the trusted expected SHA-256 digest for `nex-computer-preview.exe`:
 * 1. Explicit option (`expectedSha256`)
 * 2. Digest embedded into `client-node.js` by `scripts/build-client-executor.mjs`
 * 3. `preview-helper-manifest.json` in the executor root (outside `computer-native/`)
 */
export function resolveExpectedWindowsPreviewSha256(binary, options) {
    if (options?.expectedSha256 !== undefined) {
        return normalizeSha256Hex(options.expectedSha256);
    }
    const embedded = embeddedBuildSha256();
    if (embedded)
        return embedded;
    const manifestPath = options?.manifestPath ?? path.resolve(path.dirname(binary), "..", "preview-helper-manifest.json");
    if (!existsSync(manifestPath))
        return undefined;
    try {
        const stat = lstatSync(manifestPath);
        if (stat.isSymbolicLink() || !stat.isFile())
            return undefined;
        const real = realpathSync(manifestPath);
        const resolved = path.resolve(manifestPath);
        if (process.platform === "win32" ? real.toLowerCase() !== resolved.toLowerCase() : real !== resolved) {
            return undefined;
        }
        const parsed = JSON.parse(readFileSync(real, "utf8"));
        return normalizeSha256Hex(parsed?.sha256);
    }
    catch {
        return undefined;
    }
}
function verifyHelperBinary(binary, expectedSha256) {
    if (!binary || binary.includes("\0") || !path.isAbsolute(binary)) {
        throw Object.assign(new Error("Windows preview helper path must be absolute"), { code: "unsupported" });
    }
    const resolved = path.resolve(binary);
    let stat;
    try {
        stat = lstatSync(resolved);
    }
    catch {
        throw Object.assign(new Error("Windows preview helper binary not found"), { code: "unsupported" });
    }
    if (stat.isSymbolicLink() || !stat.isFile()) {
        throw Object.assign(new Error("Windows preview helper must be a regular file"), { code: "unsupported" });
    }
    let real;
    try {
        real = realpathSync(resolved);
    }
    catch {
        throw Object.assign(new Error("Windows preview helper path cannot be resolved"), { code: "unsupported" });
    }
    const samePath = process.platform === "win32" ? real.toLowerCase() === resolved.toLowerCase() : real === resolved;
    if (!samePath) {
        throw Object.assign(new Error("Windows preview helper path traverses a symlink or reparse point"), { code: "unsupported" });
    }
    const expected = normalizeSha256Hex(expectedSha256);
    if (!expected) {
        throw Object.assign(new Error("Windows preview helper SHA-256 digest is missing"), { code: "unsupported" });
    }
    const actual = createHash("sha256").update(readFileSync(real)).digest("hex").toLowerCase();
    const actualBuf = Buffer.from(actual, "hex");
    const expectedBuf = Buffer.from(expected, "hex");
    if (actualBuf.byteLength !== expectedBuf.byteLength || !timingSafeEqual(actualBuf, expectedBuf)) {
        throw Object.assign(new Error("Windows preview helper SHA-256 digest mismatch"), { code: "unsupported" });
    }
    return real;
}
function isWindowsPreviewSupportedPing(result) {
    if (!hasFrameCaptureCapability(result))
        return false;
    const record = result;
    if (!Array.isArray(record.capabilities) || !record.capabilities.includes("release"))
        return false;
    if (record.platform !== undefined && record.platform !== "windows")
        return false;
    if (record.backend !== undefined && record.backend !== "wgc")
        return false;
    return true;
}
/**
 * Isolated stdio NDJSON client for `nex-computer-preview.exe` (Windows Graphics Capture helper).
 *
 * Control/input stays on CUA 0.68.0. This helper is strictly read-only, runs hidden with a minimal
 * environment and private stdio pipes, verifies regular-file path + SHA-256 before launch, allows at
 * most one in-flight capture, supports explicit `release` to drop WGC sessions when idle/stopped,
 * discards late replies, watches cancelled requests, and recycles on hang/crash without affecting CUA.
 */
export class WindowsComputerPreviewDriver {
    binary;
    probeTimeoutMs;
    frameCaptureTimeoutMs;
    releaseTimeoutMs;
    cancelWatchdogMs;
    shutdownGraceMs;
    reprobeBaseDelayMs;
    reprobeMaxDelayMs;
    onCapabilityChange;
    expectedSha256;
    manifestPath;
    spawnImpl;
    customEnv;
    stopped = new AbortController();
    pending = new Map();
    cancelWatchdogs = new Map();
    closingChannels = new Set();
    channel;
    opening;
    probing;
    reprobeTimer;
    consecutiveFailures = 0;
    nextProbeAt = 0;
    previewSupported = false;
    inFlightCapture = false;
    nextId = 0;
    constructor(target, options = {}) {
        this.binary = target.binary;
        this.probeTimeoutMs = Math.max(1, options.probeTimeoutMs ?? PROBE_TIMEOUT_MS);
        this.frameCaptureTimeoutMs = Math.max(1, options.frameCaptureTimeoutMs ?? FRAME_CAPTURE_TIMEOUT_MS);
        this.releaseTimeoutMs = Math.max(1, options.releaseTimeoutMs ?? RELEASE_TIMEOUT_MS);
        this.cancelWatchdogMs = Math.max(1, options.cancelWatchdogMs ?? CANCEL_WATCHDOG_MS);
        this.shutdownGraceMs = Math.max(0, options.shutdownGraceMs ?? SHUTDOWN_GRACE_MS);
        this.reprobeBaseDelayMs = Math.max(0, options.reprobeBaseDelayMs ?? REPROBE_BASE_DELAY_MS);
        this.reprobeMaxDelayMs = Math.max(this.reprobeBaseDelayMs, options.reprobeMaxDelayMs ?? REPROBE_MAX_DELAY_MS);
        this.onCapabilityChange = options.onCapabilityChange;
        this.expectedSha256 = options.expectedSha256;
        this.manifestPath = options.manifestPath;
        this.spawnImpl = options.spawnImpl ?? spawn;
        this.customEnv = options.env;
    }
    get supportsPreview() {
        return this.previewSupported && !this.stopped.signal.aborted;
    }
    setPreviewSupported(supported) {
        if (this.previewSupported === supported)
            return;
        this.previewSupported = supported;
        this.onCapabilityChange?.(supported);
    }
    clearCancelWatchdog(id) {
        const timer = this.cancelWatchdogs.get(id);
        if (!timer)
            return;
        clearTimeout(timer);
        this.cancelWatchdogs.delete(id);
    }
    clearAllCancelWatchdogs() {
        for (const timer of this.cancelWatchdogs.values())
            clearTimeout(timer);
        this.cancelWatchdogs.clear();
    }
    armCancelWatchdog(id, channel) {
        this.clearCancelWatchdog(id);
        const timer = setTimeout(() => {
            this.cancelWatchdogs.delete(id);
            if (this.channel === channel && !this.stopped.signal.aborted) {
                this.disconnect(new Error("Windows preview helper hung after cancel"), true, true);
            }
        }, this.cancelWatchdogMs);
        timer.unref?.();
        this.cancelWatchdogs.set(id, timer);
    }
    clearReprobeTimer() {
        if (!this.reprobeTimer)
            return;
        clearTimeout(this.reprobeTimer);
        this.reprobeTimer = undefined;
    }
    scheduleReprobe() {
        if (this.stopped.signal.aborted || this.reprobeTimer || this.reprobeBaseDelayMs <= 0)
            return;
        const exp = Math.min(this.consecutiveFailures, 6);
        const delay = Math.min(this.reprobeMaxDelayMs, this.reprobeBaseDelayMs * (2 ** exp));
        this.consecutiveFailures += 1;
        this.nextProbeAt = Date.now() + delay;
        this.reprobeTimer = setTimeout(() => {
            this.reprobeTimer = undefined;
            if (!this.stopped.signal.aborted && !this.channel && !this.opening) {
                void this.probe({ force: true });
            }
        }, delay);
        this.reprobeTimer.unref?.();
    }
    createChannel(child) {
        let finished = child.exitCode !== null || child.signalCode !== null;
        let killTimer;
        let resolveExited;
        const exited = new Promise((resolve) => { resolveExited = resolve; });
        const killChild = () => {
            if (finished || child.exitCode !== null || child.signalCode !== null)
                return;
            try {
                child.kill("SIGKILL");
            }
            catch {
                try {
                    child.kill();
                }
                catch { /* ignore already-exited child */ }
            }
        };
        let handle;
        const markFinished = () => {
            if (finished)
                return;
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
                }
                catch { /* ignore write errors on closing stdin */ }
            }
            try {
                child.stdin.end();
            }
            catch { /* ignore */ }
            try {
                child.stdout.destroy();
            }
            catch { /* ignore */ }
            if (finished || child.exitCode !== null || child.signalCode !== null) {
                markFinished();
                return;
            }
            child.unref();
            this.closingChannels.add(handle);
            if (immediate || this.shutdownGraceMs <= 0) {
                killChild();
            }
            else if (!killTimer) {
                killTimer = setTimeout(() => {
                    killTimer = undefined;
                    killChild();
                }, this.shutdownGraceMs);
                killTimer.unref?.();
            }
        };
        handle = { child, input: child.stdin, output: child.stdout, exited, close };
        if (finished) {
            resolveExited();
        }
        else {
            child.once("exit", markFinished);
            child.once("error", markFinished);
        }
        return handle;
    }
    attach(channel) {
        this.channel = channel;
        const disconnect = () => {
            if (this.channel === channel) {
                this.disconnect(new Error("Windows preview helper disconnected"), false, !this.opening);
            }
        };
        channel.input.on("error", disconnect);
        channel.output.on("error", disconnect);
        channel.output.once("end", disconnect);
        channel.output.once("close", disconnect);
        channel.child.once("error", disconnect);
        channel.child.once("exit", disconnect);
        let buffer = "";
        channel.output.setEncoding("utf8").on("data", (chunk) => {
            if (this.channel !== channel)
                return;
            let start = buffer.length;
            buffer += chunk;
            let newline;
            while ((newline = buffer.indexOf("\n", start)) !== -1) {
                const line = buffer.slice(0, newline);
                buffer = buffer.slice(newline + 1);
                start = 0;
                if (!line.trim())
                    continue;
                try {
                    const parsed = JSON.parse(line);
                    if (typeof parsed.id !== "number")
                        continue;
                    this.clearCancelWatchdog(parsed.id);
                    const pending = this.pending.get(parsed.id);
                    if (!pending)
                        continue; // Cancelled, timed out, or late reply.
                    this.pending.delete(parsed.id);
                    if (parsed.error) {
                        const code = typeof parsed.error.code === "string" ? parsed.error.code : "capture_failed";
                        const message = typeof parsed.error.message === "string" ? parsed.error.message : "Windows preview helper error";
                        pending.reject(Object.assign(new Error(message), { code }));
                    }
                    else if (parsed.result === undefined) {
                        pending.reject(Object.assign(new Error("Invalid Windows preview helper response"), { code: "internal_error" }));
                    }
                    else {
                        pending.resolve(parsed.result);
                    }
                }
                catch {
                    disconnect();
                    return;
                }
            }
            if (buffer.length > MAX_LINE_BUFFER_BYTES)
                disconnect();
        });
    }
    disconnect(error, immediate = false, allowReprobe = false) {
        const channel = this.channel;
        this.channel = undefined;
        this.clearAllCancelWatchdogs();
        this.setPreviewSupported(false);
        for (const pending of this.pending.values())
            pending.reject(error);
        this.pending.clear();
        channel?.close(immediate);
        if (allowReprobe && !this.stopped.signal.aborted) {
            this.scheduleReprobe();
        }
    }
    sendCancel(targetId, channel) {
        if (this.stopped.signal.aborted || this.channel !== channel)
            return;
        try {
            channel.input.write(JSON.stringify({ id: ++this.nextId, method: "cancel", params: { id: targetId } }) + "\n");
            this.armCancelWatchdog(targetId, channel);
        }
        catch {
            this.disconnect(new Error("Windows preview helper cancel write failed"), true, true);
        }
    }
    async ensureConnected() {
        if (this.stopped.signal.aborted)
            throw new Error("Windows preview helper is closed");
        if (this.opening) {
            await this.opening;
            if (this.channel)
                return;
        }
        if (this.channel)
            return;
        this.opening = this.open().finally(() => { this.opening = undefined; });
        return this.opening;
    }
    async open() {
        this.clearReprobeTimer();
        const signal = AbortSignal.any([this.stopped.signal, AbortSignal.timeout(this.probeTimeoutMs)]);
        try {
            const expected = resolveExpectedWindowsPreviewSha256(this.binary, {
                expectedSha256: this.expectedSha256,
                manifestPath: this.manifestPath,
            });
            const resolvedBinary = verifyHelperBinary(this.binary, expected);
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
            if (!supported) {
                this.disconnect(new Error("Windows preview helper does not support WGC frame/capture"), false, false);
                throw Object.assign(new Error("Windows preview helper unsupported"), { code: "unsupported" });
            }
            this.consecutiveFailures = 0;
            this.nextProbeAt = 0;
            this.setPreviewSupported(true);
        }
        catch (error) {
            const code = error && typeof error === "object" && "code" in error ? error.code : undefined;
            this.disconnect(new Error("Windows preview helper startup failed"), true, code !== "unsupported");
            throw error;
        }
    }
    sendRequest(method, params, signal, explicitChannel) {
        if (signal.aborted)
            return Promise.reject(Object.assign(new Error("Windows preview request aborted"), { code: "user_aborted" }));
        let id;
        let sentChannel;
        let abort;
        return new Promise((resolve, reject) => {
            abort = () => {
                const reason = signal.reason;
                const isTimeout = reason?.name === "TimeoutError";
                if (id !== undefined) {
                    this.pending.delete(id);
                    if (method === "frame/capture" && sentChannel) {
                        if (isTimeout) {
                            // Timeout path recycles immediately below; still send best-effort cancel first.
                            try {
                                sentChannel.input.write(JSON.stringify({ id: ++this.nextId, method: "cancel", params: { id } }) + "\n");
                            }
                            catch { /* ignore */ }
                        }
                        else {
                            this.sendCancel(id, sentChannel);
                        }
                    }
                }
                reject(Object.assign(new Error(isTimeout ? `Windows preview ${method} timed out` : "Windows preview request aborted"), { code: isTimeout ? "timeout" : "user_aborted" }));
            };
            signal.addEventListener("abort", abort, { once: true });
            const send = () => {
                if (signal.aborted)
                    return;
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
                }
                catch {
                    this.pending.delete(id);
                    reject(Object.assign(new Error("Windows preview helper write failed"), { code: "capture_failed" }));
                }
            };
            if (explicitChannel)
                send();
            else
                void this.ensureConnected().then(send).catch(reject);
        }).finally(() => {
            signal.removeEventListener("abort", abort);
            if (id !== undefined)
                this.pending.delete(id);
        });
    }
    async probe(options) {
        if (this.stopped.signal.aborted)
            return false;
        if (this.probing)
            return this.probing;
        if (!options?.force && this.nextProbeAt > Date.now()) {
            return this.supportsPreview;
        }
        this.probing = (async () => {
            try {
                await this.ensureConnected();
                return this.supportsPreview;
            }
            catch {
                this.setPreviewSupported(false);
                return false;
            }
        })().finally(() => { this.probing = undefined; });
        return this.probing;
    }
    /**
     * Explicitly releases the helper's WGC session, frame pool, and staging texture even when idle.
     * Returns whether release was affirmatively confirmed and whether the helper's current generation
     * was invalidated (e.g. `Closed` before release, or the helper failed/timed out and was recycled).
     */
    async release() {
        if (this.stopped.signal.aborted)
            return { released: false, invalidated: true };
        if (this.opening) {
            await this.opening.catch(() => { });
        }
        const channel = this.channel;
        if (!channel)
            return { released: false, invalidated: false };
        try {
            const signal = AbortSignal.any([this.stopped.signal, AbortSignal.timeout(this.releaseTimeoutMs)]);
            const reply = await this.sendRequest("release", {}, signal, channel);
            if (!reply || typeof reply !== "object" || Array.isArray(reply) || reply.released !== true) {
                throw new Error("Windows preview helper did not confirm release");
            }
            const invalidatedRaw = reply.invalidated;
            if (invalidatedRaw !== undefined && typeof invalidatedRaw !== "boolean") {
                throw new Error("Windows preview helper returned invalid release invalidation flag");
            }
            return { released: true, invalidated: invalidatedRaw === true };
        }
        catch {
            if (this.channel === channel) {
                this.disconnect(new Error("Windows preview helper release failed"), true, true);
            }
            return { released: false, invalidated: true };
        }
    }
    async captureFrame(params) {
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
        }
        catch (error) {
            const code = error && typeof error === "object" && "code" in error ? error.code : undefined;
            if (code === "timeout") {
                // Recycle only the stuck helper process; CUA stays untouched.
                this.disconnect(new Error("Windows preview helper recycled after timeout"), true, true);
            }
            else if (code === "method_not_found") {
                this.disconnect(new Error("Windows preview helper unsupported"), false, false);
                throw Object.assign(new Error("Windows preview helper does not support frame/capture"), { code: "unsupported" });
            }
            throw error;
        }
        finally {
            this.inFlightCapture = false;
        }
    }
    beginShutdown() {
        this.stopped.abort();
        this.clearReprobeTimer();
        this.disconnect(new Error("Windows preview helper is closed"), false, false);
    }
    async shutdown() {
        this.beginShutdown();
        await this.opening?.catch(() => { });
        await this.probing?.catch(() => { });
        const pending = Array.from(this.closingChannels);
        if (pending.length === 0)
            return;
        let capTimer;
        try {
            await Promise.race([
                Promise.allSettled(pending.map((ch) => ch.exited)),
                new Promise((resolve) => {
                    capTimer = setTimeout(resolve, this.shutdownGraceMs + 500);
                }),
            ]);
        }
        finally {
            clearTimeout(capTimer);
        }
    }
}
