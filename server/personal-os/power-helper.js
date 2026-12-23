import { spawn } from "node:child_process";
import { randomUUID } from "node:crypto";
import { existsSync } from "node:fs";
import { createRequire } from "node:module";
import path from "node:path";
import { fileURLToPath } from "node:url";
/**
 * Pure keep-awake policy shared by Windows & macOS desktop nodes (plan §4.1, §4.2, R13):
 * - NEVER requests display wake (screen turns off normally; system stays awake).
 * - AC plugged in: keep awake whenever online or running active tasks.
 * - DC battery: keep awake ONLY while active tasks > 0, and immediately release on low battery.
 * - Unknown power source (e.g. desktop PC without battery): keep awake while online or active tasks > 0 unless lowBattery is reported.
 */
export function computeDesiredKeepAwake(input) {
    if (input.lowBattery)
        return { enabled: false, reason: "low_battery" };
    const hasTasks = input.activeTasks > 0;
    if (input.powerSource === "dc") {
        return hasTasks
            ? { enabled: true, reason: "dc_active_tasks" }
            : { enabled: false, reason: "dc_idle" };
    }
    if (input.powerSource === "ac") {
        if (hasTasks)
            return { enabled: true, reason: "ac_active_tasks" };
        if (input.online)
            return { enabled: true, reason: "ac_online" };
        return { enabled: false, reason: "offline_idle" };
    }
    if (hasTasks)
        return { enabled: true, reason: "active_tasks" };
    if (input.online)
        return { enabled: true, reason: "online" };
    return { enabled: false, reason: "offline_idle" };
}
export function locatePowerHelper(platform = process.platform, baseDir = path.dirname(fileURLToPath(import.meta.url)), env = process.env) {
    const override = env.NEXBOT_POWER_HELPER_PATH?.trim();
    if (override)
        return override;
    if (platform === "win32") {
        return path.resolve(baseDir, "..", "win-helper", "nexbot-win-helper.exe");
    }
    if (platform === "darwin") {
        return path.resolve(baseDir, "..", "mac-helper", "nexbot-mac-helper");
    }
    return null;
}
export function loadMacWorkerActivity(platform = process.platform, baseDir = path.dirname(fileURLToPath(import.meta.url))) {
    if (platform !== "darwin")
        return null;
    const addonPath = path.resolve(baseDir, "..", "mac-helper", "mac-activity.node");
    if (!existsSync(addonPath))
        return null;
    try {
        const req = createRequire(import.meta.url);
        const mod = req(addonPath);
        if (mod && typeof mod.beginActivity === "function" && typeof mod.endActivity === "function") {
            return mod;
        }
    }
    catch {
        // Missing or incompatible addon degrades cleanly without crashing the worker.
    }
    return null;
}
const MAC_DISALLOWED_FRONTMOST_BUNDLES = new Set([
    "com.apple.loginwindow",
    "com.apple.ScreenSaver.Engine",
    "com.apple.LockScreen",
    "com.apple.SecurityAgent",
    "com.apple.CoreServicesUIAgent",
]);
function isMacLockOrScreensaverProcess(w) {
    if (w.bundleId === "com.apple.ScreenSaver.Engine" || w.bundleId === "com.apple.LockScreen")
        return true;
    if (w.executablePath && (w.executablePath.endsWith("/ScreenSaverEngine") || w.executablePath.endsWith("/LockScreen")))
        return true;
    if (w.ownerName === "ScreenSaverEngine" || w.ownerName === "LockScreen")
        return true;
    const isLoginWindow = w.bundleId === "com.apple.loginwindow"
        || Boolean(w.executablePath?.endsWith("/loginwindow"))
        || w.ownerName === "loginwindow";
    return isLoginWindow && w.layer >= 1000;
}
function isMacDisallowedFrontmost(front) {
    if (front.bundleId && MAC_DISALLOWED_FRONTMOST_BUNDLES.has(front.bundleId))
        return true;
    if (front.executablePath) {
        return front.executablePath.endsWith("/loginwindow")
            || front.executablePath.endsWith("/ScreenSaverEngine")
            || front.executablePath.endsWith("/LockScreen")
            || front.executablePath.endsWith("/SecurityAgent")
            || front.executablePath.endsWith("/CoreServicesUIAgent");
    }
    return false;
}
/** Pure evaluator mirroring `MacPowerHelper.swift:evaluateMacLockSnapshot` (S1.02). */
export function evaluateMacLockEvidence(evidence) {
    if (!evidence.hasSessionDict || !evidence.onConsole || !evidence.loginDone || !evidence.uidMatch) {
        return "unknown";
    }
    if (evidence.explicitScreenLocked === true || evidence.hasLockShield) {
        return "locked";
    }
    if (!evidence.windowAuditNonEmpty || evidence.hasHighLayerShield) {
        return "unknown";
    }
    if (evidence.explicitScreenLocked === false) {
        return "unlocked";
    }
    return evidence.hasVerifiedDock && evidence.hasVerifiedFrontmost ? "unlocked" : "unknown";
}
/** Pure, injectable macOS lock-state evaluator mirroring `MacPowerHelper.swift` (S1.02). */
export function evaluateMacLockSnapshot(snapshot) {
    const uidMatch = snapshot.sessionUid === snapshot.currentUid;
    let hasLockShield = false;
    let hasHighLayerShield = false;
    let hasVerifiedDock = false;
    let hasVerifiedFrontmost = false;
    if (snapshot.windows) {
        for (const win of snapshot.windows) {
            if (isMacLockOrScreensaverProcess(win)) {
                hasLockShield = true;
            }
            else if (win.layer >= 1000) {
                hasHighLayerShield = true;
            }
            const isDock = win.ownerUid === snapshot.currentUid
                && (win.bundleId === "com.apple.dock" || win.executablePath === "/System/Library/CoreServices/Dock.app/Contents/MacOS/Dock");
            if (isDock) {
                hasVerifiedDock = true;
            }
        }
    }
    if (snapshot.frontmostApp &&
        snapshot.frontmostApp.isActive &&
        snapshot.frontmostApp.uid === snapshot.currentUid &&
        Boolean(snapshot.frontmostApp.bundleId) &&
        Boolean(snapshot.frontmostApp.executablePath) &&
        !isMacDisallowedFrontmost(snapshot.frontmostApp)) {
        hasVerifiedFrontmost = true;
    }
    const evidence = {
        hasSessionDict: snapshot.hasSessionDict,
        onConsole: snapshot.onConsole,
        loginDone: snapshot.loginDone,
        uidMatch,
        explicitScreenLocked: snapshot.explicitScreenLocked ?? null,
        windowAuditNonEmpty: Boolean(snapshot.windows && snapshot.windows.length > 0),
        hasLockShield,
        hasHighLayerShield,
        hasVerifiedDock,
        hasVerifiedFrontmost,
    };
    return { state: evaluateMacLockEvidence(evidence), evidence };
}
function parseMacLockEvidence(raw) {
    if (!raw || typeof raw !== "object" || Array.isArray(raw))
        return null;
    const o = raw;
    if (typeof o.hasSessionDict !== "boolean" ||
        typeof o.onConsole !== "boolean" ||
        typeof o.loginDone !== "boolean" ||
        typeof o.uidMatch !== "boolean" ||
        typeof o.windowAuditNonEmpty !== "boolean" ||
        typeof o.hasLockShield !== "boolean" ||
        typeof o.hasHighLayerShield !== "boolean" ||
        typeof o.hasVerifiedDock !== "boolean" ||
        typeof o.hasVerifiedFrontmost !== "boolean") {
        return null;
    }
    if (o.explicitScreenLocked !== null && typeof o.explicitScreenLocked !== "boolean") {
        return null;
    }
    const explicit = o.explicitScreenLocked;
    return {
        hasSessionDict: o.hasSessionDict,
        onConsole: o.onConsole,
        loginDone: o.loginDone,
        uidMatch: o.uidMatch,
        explicitScreenLocked: explicit,
        windowAuditNonEmpty: o.windowAuditNonEmpty,
        hasLockShield: o.hasLockShield,
        hasHighLayerShield: o.hasHighLayerShield,
        hasVerifiedDock: o.hasVerifiedDock,
        hasVerifiedFrontmost: o.hasVerifiedFrontmost,
    };
}
const DEFAULT_RESTART_BACKOFF_MS = [1_000, 2_000, 5_000, 15_000, 30_000];
const MAX_LINE_BYTES = 64 * 1024;
function parseLockState(raw) {
    return raw === "locked" || raw === "unlocked" || raw === "unknown" ? raw : "unknown";
}
function parsePowerSource(raw) {
    return raw === "ac" || raw === "dc" || raw === "unknown" ? raw : "unknown";
}
function parseBatteryPercent(raw) {
    return typeof raw === "number" && Number.isFinite(raw) && raw >= 0 && raw <= 100 ? Math.round(raw) : null;
}
/**
 * Supervises the platform native keep-awake / wake / network / lock-state helper
 * (`nexbot-win-helper.exe` or `nexbot-mac-helper`) over newline-delimited JSON on stdin/stdout,
 * and manages in-process worker anti-App Nap / keep-awake activities on macOS (`mac-activity.node`, S1.13).
 *
 * Crash / pipe-EOF / timeout fault isolation (S1.11 / S1.12 / S1.23):
 * - Immediately degrades lock state to `"unknown"` via `onHelperDisconnected` so `device.computer` fails closed.
 * - Handles stdin/stdout errors and unexpected EOF without throwing unhandled EventEmitter errors.
 * - Separates desired, in-flight, and confirmed keep-awake states; retries failed apply/release and restarts on exhaustion.
 * - Retries supported-platform temporarily missing helper binaries with bounded exponential backoff until `stop()`.
 */
export class PowerHelperSupervisor {
    options;
    platform;
    spawnImpl;
    existsImpl;
    workerActivity;
    backoffSchedule;
    readyTimeoutMs;
    healthIntervalMs;
    healthTimeoutMs;
    keepAwakeAckTimeoutMs;
    keepAwakeRetryMs;
    maxKeepAwakeRetries;
    killTimeoutMs;
    healthyResetMs;
    child = null;
    terminatingChild = null;
    terminatingTimer = null;
    helperPlatform = null;
    generation = 0;
    stopped = false;
    state = "disabled";
    powerSource = "unknown";
    lowBattery = false;
    batteryPercent = null;
    lockState = "unknown";
    online = false;
    activeTasks = 0;
    keepAwakeDesired = false;
    keepAwakeReason = "offline_idle";
    /** Confirmed OS keep-awake state from numbered command acks; `null` = unknown after ack timeout / send failure (S1.12). */
    keepAwakeConfirmed = false;
    /** Latest observed OS keep-awake state (updated by both numbered acks and proactive helper reports, S1.12). */
    keepAwakeObserved = false;
    keepAwakeCmdSeq = 0;
    keepAwakeInFlight = null;
    keepAwakeRetryTimer = null;
    keepAwakeRetries = 0;
    workerBaselineHandle = null;
    workerKeepAwakeHandle = null;
    workerActivityPid = null;
    restarts = 0;
    consecutiveFailures = 0;
    lastError = "";
    buffer = "";
    pendingPingId = null;
    readyTimer = null;
    healthInterval = null;
    healthTimer = null;
    restartTimer = null;
    healthyTimer = null;
    constructor(options = {}) {
        this.options = options;
        this.platform = options.platform ?? process.platform;
        this.spawnImpl = options.spawnImpl ?? spawn;
        this.existsImpl = options.existsImpl ?? existsSync;
        this.workerActivity = options.workerActivity !== undefined
            ? options.workerActivity
            : options.enabled === true
                ? loadMacWorkerActivity(this.platform)
                : null;
        this.backoffSchedule = options.restartBackoffMs?.length ? options.restartBackoffMs : DEFAULT_RESTART_BACKOFF_MS;
        this.readyTimeoutMs = options.readyTimeoutMs ?? 5_000;
        this.healthIntervalMs = options.healthIntervalMs ?? 30_000;
        this.healthTimeoutMs = options.healthTimeoutMs ?? 5_000;
        this.keepAwakeAckTimeoutMs = options.keepAwakeAckTimeoutMs ?? 3_000;
        this.keepAwakeRetryMs = options.keepAwakeRetryMs ?? 200;
        this.maxKeepAwakeRetries = options.maxKeepAwakeRetries ?? 3;
        this.killTimeoutMs = options.killTimeoutMs ?? 500;
        this.healthyResetMs = options.healthyResetMs ?? 60_000;
    }
    diagnostics() {
        return {
            state: this.state,
            powerSource: this.powerSource,
            lowBattery: this.lowBattery,
            batteryPercent: this.batteryPercent,
            lockState: this.lockState,
            keepAwakeDesired: this.keepAwakeDesired,
            keepAwakeActive: this.keepAwakeConfirmed === true,
            keepAwakeObserved: this.keepAwakeObserved,
            keepAwakeReason: this.keepAwakeReason,
            workerActivityPid: this.workerActivityPid,
            workerAntiAppNapActive: this.workerBaselineHandle !== null,
            workerKeepAwakeActive: this.workerKeepAwakeHandle !== null,
            restarts: this.restarts,
            lastError: this.lastError,
        };
    }
    start() {
        if (this.stopped || !this.options.enabled)
            return;
        this.ensureWorkerBaselineActivity();
        if (this.child || this.terminatingChild || this.restartTimer)
            return;
        this.spawnHelper();
    }
    updateWorkload(input) {
        this.online = input.online;
        this.activeTasks = Math.max(0, Math.floor(input.activeTasks));
        this.syncKeepAwake();
    }
    ensureWorkerBaselineActivity() {
        if (!this.workerActivity || this.workerBaselineHandle !== null || this.stopped)
            return;
        try {
            const started = this.workerActivity.beginActivity("anti_app_nap", "NexBot Node worker active");
            this.workerBaselineHandle = started.handleId;
            this.workerActivityPid = started.pid;
        }
        catch {
            // Best-effort in-process activity; helper IOPMAssertion still runs independently.
        }
    }
    syncWorkerKeepAwakeActivity(enabled, reason) {
        if (!this.workerActivity || this.stopped)
            return;
        if (enabled && this.workerKeepAwakeHandle === null) {
            try {
                const started = this.workerActivity.beginActivity("keep_awake", `NexBot keep-awake (${reason})`);
                this.workerKeepAwakeHandle = started.handleId;
                this.workerActivityPid = started.pid;
            }
            catch {
                // ignore
            }
        }
        else if (!enabled && this.workerKeepAwakeHandle !== null) {
            const handle = this.workerKeepAwakeHandle;
            this.workerKeepAwakeHandle = null;
            try {
                this.workerActivity.endActivity(handle);
            }
            catch {
                // ignore
            }
        }
    }
    releaseAllWorkerActivities() {
        if (!this.workerActivity)
            return;
        if (this.workerKeepAwakeHandle !== null) {
            const handle = this.workerKeepAwakeHandle;
            this.workerKeepAwakeHandle = null;
            try {
                this.workerActivity.endActivity(handle);
            }
            catch { /* ignore */ }
        }
        if (this.workerBaselineHandle !== null) {
            const handle = this.workerBaselineHandle;
            this.workerBaselineHandle = null;
            try {
                this.workerActivity.endActivity(handle);
            }
            catch { /* ignore */ }
        }
    }
    resolveBinary() {
        if (this.options.helperPath !== undefined)
            return this.options.helperPath;
        return locatePowerHelper(this.platform);
    }
    scheduleRestart() {
        if (this.stopped || this.restartTimer)
            return;
        const idx = Math.min(this.consecutiveFailures, this.backoffSchedule.length - 1);
        const delayMs = this.backoffSchedule[idx] ?? 5_000;
        this.consecutiveFailures += 1;
        this.restarts += 1;
        this.restartTimer = setTimeout(() => {
            this.restartTimer = null;
            if (!this.stopped)
                this.spawnHelper();
        }, delayMs);
        this.restartTimer.unref?.();
    }
    resetUntrustedPowerAndWorkerKeepAwake(reason) {
        // Whenever trustworthy OS power-source readings are unavailable, release the in-process
        // idle-system-sleep-blocking activity immediately (keeping only anti-App Nap baseline, R2.02)
        // and discard stale pre-failure power readings.
        this.syncWorkerKeepAwakeActivity(false, reason);
        this.powerSource = "unknown";
        this.lowBattery = false;
        this.batteryPercent = null;
    }
    spawnHelper() {
        if (this.stopped || this.terminatingChild)
            return;
        const binary = this.resolveBinary();
        if (!binary) {
            // Unsupported platform (e.g. Linux): terminal unavailable, no restart loop.
            this.state = "unavailable";
            this.keepAwakeConfirmed = false;
            this.resetUntrustedPowerAndWorkerKeepAwake("unsupported_platform");
            this.lockState = "unknown";
            this.lastError = "unsupported platform";
            this.options.onHelperDisconnected?.("unsupported_platform");
            this.emitChange();
            return;
        }
        const needsDiskCheck = !this.options.spawnImpl || Boolean(this.options.existsImpl);
        if (needsDiskCheck && !this.existsImpl(binary)) {
            // Supported platform with temporarily missing helper binary: fail closed, release worker sleep block, and retry with backoff (S1.23 / R2.02).
            this.state = "unavailable";
            this.keepAwakeConfirmed = false;
            this.resetUntrustedPowerAndWorkerKeepAwake("helper_missing");
            this.lockState = "unknown";
            this.lastError = `power helper missing: ${binary}`;
            this.options.onHelperDisconnected?.("helper_missing");
            this.emitChange();
            this.scheduleRestart();
            return;
        }
        const gen = ++this.generation;
        this.state = "starting";
        this.helperPlatform = null;
        this.buffer = "";
        this.clearKeepAwakeTimers();
        this.keepAwakeRetries = 0;
        this.pendingPingId = null;
        this.keepAwakeConfirmed = false;
        this.keepAwakeObserved = false;
        let child;
        try {
            child = this.spawnImpl(binary, [], {
                stdio: ["pipe", "pipe", "ignore"],
                windowsHide: true,
            });
        }
        catch (error) {
            this.handleFailure(gen, `spawn failed: ${error instanceof Error ? error.message : String(error)}`);
            return;
        }
        this.child = child;
        this.emitChange();
        this.readyTimer = setTimeout(() => {
            if (this.generation !== gen || this.state !== "starting")
                return;
            this.handleFailure(gen, "helper ready timeout");
        }, this.readyTimeoutMs);
        this.readyTimer.unref?.();
        // Always attach error/EOF handlers to BOTH stdin and stdout so pipe errors never crash the host
        // and stdout EOF immediately invalidates lock state without waiting for health timeout (S1.11).
        child.stdin?.on("error", (error) => {
            if (this.generation !== gen || this.stopped)
                return;
            this.handleFailure(gen, `helper stdin error: ${error.message}`);
        });
        child.stdout?.setEncoding("utf8");
        child.stdout?.on("error", (error) => {
            if (this.generation !== gen || this.stopped)
                return;
            this.handleFailure(gen, `helper stdout error: ${error.message}`);
        });
        child.stdout?.once("end", () => {
            if (this.generation !== gen || this.stopped)
                return;
            this.handleFailure(gen, "helper stdout ended");
        });
        child.stdout?.once("close", () => {
            if (this.generation !== gen || this.stopped)
                return;
            this.handleFailure(gen, "helper stdout closed");
        });
        child.stdout?.on("data", (chunk) => {
            if (this.generation !== gen || this.stopped)
                return;
            this.buffer += chunk;
            if (this.buffer.length > MAX_LINE_BYTES) {
                this.buffer = "";
                this.handleFailure(gen, "helper stdout line overflow");
                return;
            }
            let idx = this.buffer.indexOf("\n");
            while (idx !== -1) {
                const line = this.buffer.slice(0, idx).trim();
                this.buffer = this.buffer.slice(idx + 1);
                if (line)
                    this.handleLine(gen, line);
                if (this.generation !== gen || this.stopped)
                    return;
                idx = this.buffer.indexOf("\n");
            }
        });
        child.on("error", (error) => {
            if (this.generation !== gen || this.stopped)
                return;
            this.handleFailure(gen, `helper error: ${error.message}`);
        });
        child.once("exit", (code, signal) => {
            if (this.generation !== gen || this.stopped)
                return;
            this.handleFailure(gen, `helper exited (code=${String(code)}, signal=${String(signal)})`);
        });
    }
    /**
     * Fail-closed platform lock-state verification (S1.01 / S1.02):
     * - On macOS (`darwin`), ANY `ready` or `lock` claim of `"unlocked"` MUST carry parseable `lockEvidence`
     *   that independently evaluates to `"unlocked"`. Missing, malformed, or insufficient evidence NEVER unlocks
     *   and NEVER revokes an already-`"locked"` state (stays `"locked"` if previously locked, else `"unknown"`).
     * - On Windows, `wtsRegistered === false` NEVER unlocks and NEVER revokes `"locked"`.
     */
    resolveReportedLockState(rawLock, msg, isReady) {
        const isMac = this.platform === "darwin" || this.helperPlatform === "darwin" || msg.platform === "darwin";
        const macEvidence = parseMacLockEvidence(msg.lockEvidence);
        const keepLockedOrUnknown = () => (!isReady && this.lockState === "locked" ? "locked" : "unknown");
        if (isMac) {
            if (macEvidence !== null) {
                const verified = evaluateMacLockEvidence(macEvidence);
                if (verified === "locked" || rawLock === "locked")
                    return { state: "locked" };
                if (rawLock === "unlocked") {
                    if (verified === "unlocked")
                        return { state: "unlocked" };
                    return { state: keepLockedOrUnknown(), reasonOverride: "mac_evidence_unverified" };
                }
                return { state: "unknown" };
            }
            if (rawLock === "locked")
                return { state: "locked" };
            if (rawLock === "unlocked") {
                return { state: keepLockedOrUnknown(), reasonOverride: "mac_evidence_missing" };
            }
            return { state: "unknown" };
        }
        if (msg.wtsRegistered === false && rawLock === "unlocked") {
            return { state: keepLockedOrUnknown(), reasonOverride: "wts_unregistered" };
        }
        if (macEvidence !== null) {
            const verified = evaluateMacLockEvidence(macEvidence);
            if (verified === "locked")
                return { state: "locked" };
            if (rawLock === "unlocked" && verified !== "unlocked") {
                return { state: keepLockedOrUnknown(), reasonOverride: "mac_evidence_unverified" };
            }
        }
        return { state: rawLock };
    }
    handleLine(gen, line) {
        if (this.generation !== gen || this.stopped)
            return;
        let msg;
        try {
            const parsed = JSON.parse(line);
            if (!parsed || typeof parsed !== "object" || Array.isArray(parsed))
                return;
            msg = parsed;
        }
        catch {
            return;
        }
        const type = msg.type;
        if (type === "ready") {
            this.clearReadyTimer();
            this.state = "running";
            this.helperPlatform = typeof msg.platform === "string" && msg.platform ? msg.platform : null;
            this.lastError = "";
            this.powerSource = parsePowerSource(msg.powerSource);
            this.lowBattery = msg.lowBattery === true;
            this.batteryPercent = parseBatteryPercent(msg.batteryPercent);
            const rawLock = parseLockState(msg.lockState);
            const resolved = this.resolveReportedLockState(rawLock, msg, true);
            this.lockState = resolved.state;
            this.options.onLockState?.(resolved.state, resolved.reasonOverride ?? "helper_ready");
            this.startHealthChecks(gen);
            this.scheduleHealthyReset(gen);
            this.syncKeepAwake(true);
            this.emitChange();
            return;
        }
        if (type === "lock") {
            const rawLock = parseLockState(msg.state);
            const resolved = this.resolveReportedLockState(rawLock, msg, false);
            this.lockState = resolved.state;
            this.options.onLockState?.(resolved.state, resolved.reasonOverride ?? (typeof msg.reason === "string" ? msg.reason : undefined));
            this.emitChange();
            return;
        }
        if (type === "wake") {
            this.options.onWake?.(typeof msg.reason === "string" ? msg.reason : "system_wake");
            return;
        }
        if (type === "sleep") {
            this.options.onSleep?.(typeof msg.reason === "string" ? msg.reason : "system_sleep");
            return;
        }
        if (type === "network") {
            if (typeof msg.online === "boolean") {
                this.options.onNetworkChange?.(msg.online, typeof msg.reason === "string" ? msg.reason : undefined);
            }
            return;
        }
        if (type === "session_switch") {
            this.lockState = "unknown";
            this.options.onSessionSwitch?.(typeof msg.reason === "string" ? msg.reason : "session_switch");
            this.emitChange();
            return;
        }
        if (type === "power") {
            this.powerSource = parsePowerSource(msg.powerSource);
            this.lowBattery = msg.lowBattery === true;
            this.batteryPercent = parseBatteryPercent(msg.batteryPercent);
            this.syncKeepAwake();
            this.emitChange();
            return;
        }
        if (type === "keep_awake") {
            const ackId = typeof msg.id === "string" && msg.id ? msg.id : null;
            const errMsg = typeof msg.error === "string" && msg.error ? msg.error : "";
            const active = msg.active === true;
            if (ackId !== null) {
                // Strictly ignore stale/unmatched acks; ONLY the matching current command id settles `keepAwakeInFlight` (S1.12).
                if (!this.keepAwakeInFlight || this.keepAwakeInFlight.id !== ackId) {
                    return;
                }
                this.clearKeepAwakeInFlight();
                this.keepAwakeObserved = active;
                this.keepAwakeConfirmed = active;
                if (this.keepAwakeConfirmed === this.keepAwakeDesired && !errMsg) {
                    this.keepAwakeRetries = 0;
                    this.clearKeepAwakeRetryTimer();
                    this.lastError = "";
                }
                else {
                    this.lastError = errMsg || `keep-awake mismatch (desired=${String(this.keepAwakeDesired)}, active=${String(this.keepAwakeConfirmed)})`;
                    this.scheduleKeepAwakeRetry(gen, this.lastError);
                }
                this.emitChange();
                return;
            }
            // Unsolicited proactive helper report (no command id, e.g. low-battery auto-release):
            // update observed state only; NEVER cancel or settle an active numbered command or retry timer (S1.12).
            this.keepAwakeObserved = active;
            if (!this.keepAwakeInFlight && !this.keepAwakeRetryTimer) {
                if (errMsg || active !== this.keepAwakeDesired) {
                    this.keepAwakeConfirmed = null;
                    this.lastError = errMsg || `keep-awake mismatch (desired=${String(this.keepAwakeDesired)}, active=${String(active)})`;
                    this.scheduleKeepAwakeRetry(gen, this.lastError);
                }
                else if (this.keepAwakeConfirmed !== active) {
                    this.keepAwakeConfirmed = active;
                }
            }
            this.emitChange();
            return;
        }
        if (type === "pong") {
            const id = typeof msg.id === "string" ? msg.id : null;
            if (this.pendingPingId && id === this.pendingPingId) {
                this.pendingPingId = null;
                this.clearHealthTimer();
            }
        }
    }
    syncKeepAwake(force = false) {
        const desired = computeDesiredKeepAwake({
            online: this.online,
            activeTasks: this.activeTasks,
            powerSource: this.powerSource,
            lowBattery: this.lowBattery,
        });
        const desiredChanged = desired.enabled !== this.keepAwakeDesired || desired.reason !== this.keepAwakeReason;
        this.keepAwakeDesired = desired.enabled;
        this.keepAwakeReason = desired.reason;
        if (desiredChanged) {
            this.keepAwakeRetries = 0;
            this.clearKeepAwakeRetryTimer();
        }
        if (this.state !== "running" || !this.child?.stdin?.writable) {
            // Never hold an in-process idle-system-sleep-blocking activity without a live helper power source (R2.02).
            this.syncWorkerKeepAwakeActivity(false, "helper_not_running");
            return;
        }
        this.syncWorkerKeepAwakeActivity(desired.enabled, desired.reason);
        // Skip ONLY when confirmed state is KNOWN (non-null), matches desired, and no in-flight/retry is pending (S1.12).
        if (!force && this.keepAwakeConfirmed !== null && this.keepAwakeConfirmed === desired.enabled && !this.keepAwakeInFlight && !this.keepAwakeRetryTimer) {
            return;
        }
        // Never stack identical in-flight requests.
        if (this.keepAwakeInFlight && this.keepAwakeInFlight.enabled === desired.enabled && this.keepAwakeInFlight.reason === desired.reason) {
            return;
        }
        this.sendKeepAwakeCommand(this.generation, desired.enabled, desired.reason);
    }
    sendKeepAwakeCommand(gen, enabled, reason) {
        if (this.generation !== gen || this.stopped || this.state !== "running")
            return;
        this.clearKeepAwakeInFlight();
        const cmdId = String(++this.keepAwakeCmdSeq);
        const timer = setTimeout(() => {
            if (this.generation !== gen || this.stopped)
                return;
            if (this.keepAwakeInFlight?.id !== cmdId)
                return;
            this.keepAwakeInFlight = null;
            // Actual OS state is now UNKNOWN after a lost ack; disable old-state deduplication until a fresh command is confirmed (S1.12).
            this.keepAwakeConfirmed = null;
            this.lastError = "keep-awake ack timeout";
            this.scheduleKeepAwakeRetry(gen, "keep-awake ack timeout");
            this.emitChange();
        }, this.keepAwakeAckTimeoutMs);
        timer.unref?.();
        this.keepAwakeInFlight = { id: cmdId, enabled, reason, timer };
        if (!this.sendCommand(gen, { op: "set_keep_awake", id: cmdId, enabled, reason })) {
            this.clearKeepAwakeInFlight();
            this.keepAwakeConfirmed = null;
            this.scheduleKeepAwakeRetry(gen, "keep-awake stdin write failed");
        }
    }
    scheduleKeepAwakeRetry(gen, reason) {
        if (this.generation !== gen || this.stopped || this.state !== "running")
            return;
        if (this.keepAwakeConfirmed !== null && this.keepAwakeConfirmed === this.keepAwakeDesired) {
            this.keepAwakeRetries = 0;
            this.clearKeepAwakeRetryTimer();
            return;
        }
        if (this.keepAwakeRetries >= this.maxKeepAwakeRetries) {
            this.handleFailure(gen, `keep-awake sync failed after retries: ${reason}`);
            return;
        }
        const delayMs = this.keepAwakeRetryMs * (2 ** this.keepAwakeRetries);
        this.keepAwakeRetries += 1;
        this.clearKeepAwakeRetryTimer();
        this.keepAwakeRetryTimer = setTimeout(() => {
            this.keepAwakeRetryTimer = null;
            if (this.generation !== gen || this.stopped || this.state !== "running")
                return;
            if (this.keepAwakeConfirmed !== null && this.keepAwakeConfirmed === this.keepAwakeDesired)
                return;
            this.sendKeepAwakeCommand(gen, this.keepAwakeDesired, this.keepAwakeReason);
        }, delayMs);
        this.keepAwakeRetryTimer.unref?.();
    }
    sendCommand(gen, command) {
        const stdin = this.child?.stdin;
        if (!stdin || stdin.destroyed || !stdin.writable)
            return false;
        try {
            stdin.write(JSON.stringify(command) + "\n", (err) => {
                if (err && this.generation === gen && !this.stopped) {
                    this.handleFailure(gen, `helper stdin write failed: ${err.message}`);
                }
            });
            return true;
        }
        catch {
            return false;
        }
    }
    startHealthChecks(gen) {
        this.clearHealthTimers();
        if (this.healthIntervalMs <= 0)
            return;
        this.healthInterval = setInterval(() => {
            if (this.generation !== gen || this.stopped || this.state !== "running")
                return;
            if (this.pendingPingId)
                return;
            const pingId = randomUUID().slice(0, 12);
            this.pendingPingId = pingId;
            if (!this.sendCommand(gen, { op: "ping", id: pingId })) {
                this.handleFailure(gen, "helper stdin write failed");
                return;
            }
            this.healthTimer = setTimeout(() => {
                if (this.generation !== gen || this.pendingPingId !== pingId)
                    return;
                this.handleFailure(gen, "helper health check timeout");
            }, this.healthTimeoutMs);
            this.healthTimer.unref?.();
        }, this.healthIntervalMs);
        this.healthInterval.unref?.();
    }
    scheduleHealthyReset(gen) {
        if (this.healthyTimer)
            clearTimeout(this.healthyTimer);
        this.healthyTimer = setTimeout(() => {
            if (this.generation === gen && this.state === "running") {
                this.consecutiveFailures = 0;
            }
        }, this.healthyResetMs);
        this.healthyTimer.unref?.();
    }
    terminateChildAndThen(dead, onExited) {
        if (!dead || dead.exitCode !== null || dead.signalCode !== null) {
            onExited();
            return;
        }
        this.terminatingChild = dead;
        let settled = false;
        const finish = () => {
            if (settled)
                return;
            settled = true;
            if (this.terminatingTimer) {
                clearTimeout(this.terminatingTimer);
                this.terminatingTimer = null;
            }
            if (this.terminatingChild === dead) {
                this.terminatingChild = null;
            }
            onExited();
        };
        dead.once("exit", finish);
        try {
            dead.kill("SIGTERM");
        }
        catch {
            try {
                dead.kill();
            }
            catch { /* ignore */ }
        }
        if (dead.exitCode !== null || dead.signalCode !== null) {
            finish();
            return;
        }
        // If a stuck helper (e.g. hung macOS main queue) ignores SIGTERM, escalate ONLY on this child to SIGKILL
        // and wait for exit confirmation before spawning a replacement so no duplicate IOPMAssertion leaks (R2.03).
        this.terminatingTimer = setTimeout(() => {
            this.terminatingTimer = null;
            if (settled)
                return;
            if (dead.exitCode !== null || dead.signalCode !== null) {
                finish();
                return;
            }
            try {
                dead.kill("SIGKILL");
            }
            catch {
                try {
                    dead.kill();
                }
                catch { /* ignore */ }
            }
            if (dead.exitCode !== null || dead.signalCode !== null) {
                finish();
            }
        }, this.killTimeoutMs);
        this.terminatingTimer.unref?.();
    }
    handleFailure(gen, reason) {
        if (this.generation !== gen || this.stopped)
            return;
        this.generation += 1;
        this.clearAllTimers();
        const dead = this.child;
        this.child = null;
        this.helperPlatform = null;
        this.pendingPingId = null;
        this.keepAwakeRetries = 0;
        this.keepAwakeConfirmed = false;
        this.keepAwakeObserved = false;
        this.resetUntrustedPowerAndWorkerKeepAwake(reason);
        this.lockState = "unknown";
        this.state = "degraded";
        this.lastError = reason;
        this.options.onHelperDisconnected?.(reason);
        this.emitChange();
        this.terminateChildAndThen(dead, () => {
            if (!this.stopped)
                this.scheduleRestart();
        });
    }
    clearReadyTimer() {
        if (this.readyTimer) {
            clearTimeout(this.readyTimer);
            this.readyTimer = null;
        }
    }
    clearHealthTimer() {
        if (this.healthTimer) {
            clearTimeout(this.healthTimer);
            this.healthTimer = null;
        }
    }
    clearHealthTimers() {
        if (this.healthInterval) {
            clearInterval(this.healthInterval);
            this.healthInterval = null;
        }
        this.clearHealthTimer();
    }
    clearKeepAwakeInFlight() {
        if (this.keepAwakeInFlight) {
            clearTimeout(this.keepAwakeInFlight.timer);
            this.keepAwakeInFlight = null;
        }
    }
    clearKeepAwakeRetryTimer() {
        if (this.keepAwakeRetryTimer) {
            clearTimeout(this.keepAwakeRetryTimer);
            this.keepAwakeRetryTimer = null;
        }
    }
    clearKeepAwakeTimers() {
        this.clearKeepAwakeInFlight();
        this.clearKeepAwakeRetryTimer();
    }
    clearAllTimers() {
        this.clearReadyTimer();
        this.clearHealthTimers();
        this.clearKeepAwakeTimers();
        if (this.restartTimer) {
            clearTimeout(this.restartTimer);
            this.restartTimer = null;
        }
        if (this.healthyTimer) {
            clearTimeout(this.healthyTimer);
            this.healthyTimer = null;
        }
    }
    emitChange() {
        this.options.onChange?.(this.diagnostics());
    }
    async stop() {
        if (this.stopped)
            return;
        this.stopped = true;
        this.generation += 1;
        this.clearAllTimers();
        if (this.terminatingTimer) {
            clearTimeout(this.terminatingTimer);
            this.terminatingTimer = null;
        }
        this.releaseAllWorkerActivities();
        this.state = "stopped";
        this.helperPlatform = null;
        this.keepAwakeDesired = false;
        this.keepAwakeConfirmed = false;
        this.keepAwakeObserved = false;
        const child = this.child;
        this.child = null;
        const dying = this.terminatingChild;
        this.terminatingChild = null;
        const waits = [];
        if (dying && dying.exitCode === null && dying.signalCode === null) {
            waits.push(new Promise((resolve) => {
                let done = false;
                const finish = () => { if (!done) {
                    done = true;
                    clearTimeout(t);
                    resolve();
                } };
                const t = setTimeout(finish, this.killTimeoutMs);
                t.unref?.();
                dying.once("exit", finish);
                try {
                    dying.kill("SIGKILL");
                }
                catch {
                    try {
                        dying.kill();
                    }
                    catch { /* ignore */ }
                }
                if (dying.exitCode !== null || dying.signalCode !== null)
                    finish();
            }));
        }
        if (child && child.exitCode === null && child.signalCode === null) {
            waits.push(new Promise((resolve) => {
                let done = false;
                const finish = () => {
                    if (done)
                        return;
                    done = true;
                    clearTimeout(killTimer);
                    resolve();
                };
                const killTimer = setTimeout(() => {
                    try {
                        child.kill("SIGKILL");
                    }
                    catch {
                        try {
                            child.kill();
                        }
                        catch { /* ignore */ }
                    }
                    finish();
                }, this.killTimeoutMs);
                killTimer.unref?.();
                child.once("exit", finish);
                child.once("error", finish);
                try {
                    if (child.stdin?.writable && !child.stdin.destroyed) {
                        child.stdin.write(JSON.stringify({ op: "quit" }) + "\n", () => { });
                        child.stdin.end();
                    }
                    else {
                        child.kill();
                    }
                }
                catch {
                    try {
                        child.kill();
                    }
                    catch { /* ignore */ }
                }
            }));
        }
        await Promise.all(waits);
    }
}
