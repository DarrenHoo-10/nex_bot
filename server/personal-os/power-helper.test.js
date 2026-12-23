import { EventEmitter } from "node:events";
import { randomBytes } from "node:crypto";
import { existsSync, mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { PassThrough } from "node:stream";
import { afterEach, describe, expect, it } from "vitest";
import { createClientNode } from "./client-node.ts";
import { CollectorSidecarManager } from "./cli-agents-node/collector-sidecar.ts";
import { PowerHelperSupervisor, computeDesiredKeepAwake, evaluateMacLockSnapshot, } from "./power-helper.ts";
function isPathInside(parent, child) {
    const rel = path.relative(path.resolve(parent), path.resolve(child));
    return rel !== "" && !rel.startsWith("..") && !path.isAbsolute(rel);
}
const VALID_MAC_UNLOCK_EVIDENCE = evaluateMacLockSnapshot({
    currentUid: 501,
    hasSessionDict: true,
    onConsole: true,
    sessionUid: 501,
    loginDone: true,
    explicitScreenLocked: false,
    windows: [{ layer: 20, ownerPid: 200, ownerUid: 501, bundleId: "com.apple.dock" }],
    frontmostApp: {
        pid: 300,
        uid: 501,
        bundleId: "com.apple.Terminal",
        executablePath: "/Applications/Terminal.app/Contents/MacOS/Terminal",
        isActive: true,
    },
}).evidence;
class FakeHelperChild extends EventEmitter {
    stdin = new PassThrough();
    stdout = new PassThrough();
    commands = [];
    killSignals = [];
    exitCode = null;
    signalCode = null;
    killed = false;
    autoAckKeepAwake;
    ignoreSigTerm;
    constructor(options = {}) {
        super();
        this.autoAckKeepAwake = options.autoAckKeepAwake ?? true;
        this.ignoreSigTerm = options.ignoreSigTerm ?? false;
        let buf = "";
        this.stdin.setEncoding("utf8");
        this.stdin.on("data", (chunk) => {
            buf += chunk;
            let idx = buf.indexOf("\n");
            while (idx !== -1) {
                const line = buf.slice(0, idx).trim();
                buf = buf.slice(idx + 1);
                if (line) {
                    try {
                        const cmd = JSON.parse(line);
                        this.commands.push(cmd);
                        if (cmd.op === "set_keep_awake" && this.autoAckKeepAwake) {
                            this.emitJson({
                                type: "keep_awake",
                                ...(typeof cmd.id === "string" ? { id: cmd.id } : {}),
                                active: cmd.enabled === true,
                                reason: cmd.reason,
                            });
                        }
                    }
                    catch { /* ignore */ }
                }
                idx = buf.indexOf("\n");
            }
        });
    }
    emitJson(payload) {
        if (!this.stdout.writableEnded && !this.stdout.destroyed) {
            this.stdout.write(JSON.stringify(payload) + "\n");
        }
    }
    crash(code = 1) {
        if (this.exitCode !== null || this.signalCode !== null)
            return;
        this.exitCode = code;
        this.emit("exit", code, null);
    }
    kill(signal) {
        this.killed = true;
        this.killSignals.push(signal);
        if (this.ignoreSigTerm && signal !== "SIGKILL") {
            // Simulate a macOS helper whose main DispatchQueue is wedged and cannot process SIGTERM (R2.03).
            return true;
        }
        if (this.exitCode === null && this.signalCode === null) {
            this.signalCode = typeof signal === "string" ? signal : "SIGTERM";
            this.emit("exit", null, this.signalCode);
        }
        return true;
    }
}
async function until(check, timeoutMs = 4000) {
    const end = Date.now() + timeoutMs;
    while (!check()) {
        if (Date.now() > end)
            throw new Error("timed out waiting for condition");
        await new Promise((r) => setTimeout(r, 10));
    }
}
describe("Stage 1: PowerHelperSupervisor & AC/DC keep-awake / lock-state policy", () => {
    const cleanups = [];
    afterEach(async () => {
        const errors = [];
        for (const fn of cleanups.splice(0).reverse()) {
            try {
                await fn();
            }
            catch (error) {
                errors.push(error);
            }
        }
        if (errors.length === 1)
            throw errors[0];
        if (errors.length > 1)
            throw new AggregateError(errors, `Test cleanup failed with ${errors.length} errors`);
    });
    it("enforces AC/DC/low-battery keep-awake policy without requesting display wake", () => {
        expect(computeDesiredKeepAwake({ online: true, activeTasks: 0, powerSource: "ac", lowBattery: false })).toEqual({
            enabled: true,
            reason: "ac_online",
        });
        expect(computeDesiredKeepAwake({ online: false, activeTasks: 0, powerSource: "ac", lowBattery: false })).toEqual({
            enabled: false,
            reason: "offline_idle",
        });
        expect(computeDesiredKeepAwake({ online: true, activeTasks: 0, powerSource: "dc", lowBattery: false })).toEqual({
            enabled: false,
            reason: "dc_idle",
        });
        expect(computeDesiredKeepAwake({ online: true, activeTasks: 1, powerSource: "dc", lowBattery: false })).toEqual({
            enabled: true,
            reason: "dc_active_tasks",
        });
        expect(computeDesiredKeepAwake({ online: true, activeTasks: 3, powerSource: "dc", lowBattery: true })).toEqual({
            enabled: false,
            reason: "low_battery",
        });
        expect(computeDesiredKeepAwake({ online: false, activeTasks: 2, powerSource: "ac", lowBattery: false })).toEqual({
            enabled: true,
            reason: "ac_active_tasks",
        });
        expect(computeDesiredKeepAwake({ online: true, activeTasks: 0, powerSource: "unknown", lowBattery: false })).toEqual({
            enabled: true,
            reason: "online",
        });
        expect(computeDesiredKeepAwake({ online: true, activeTasks: 1, powerSource: "unknown", lowBattery: true })).toEqual({
            enabled: false,
            reason: "low_battery",
        });
    });
    it("evaluates injectable macOS lock snapshots strictly: fails closed on missing lock field without positive proof or unnamed high-layer shields (S1.02)", () => {
        const verifiedDock = {
            layer: 20,
            ownerPid: 200,
            ownerUid: 501,
            executablePath: "/System/Library/CoreServices/Dock.app/Contents/MacOS/Dock",
            bundleId: "com.apple.dock",
            ownerName: "Dock",
        };
        const verifiedFrontmost = {
            pid: 300,
            uid: 501,
            executablePath: "/Applications/Terminal.app/Contents/MacOS/Terminal",
            bundleId: "com.apple.Terminal",
            isActive: true,
        };
        const base = {
            currentUid: 501,
            hasSessionDict: true,
            onConsole: true,
            sessionUid: 501,
            loginDone: true,
            explicitScreenLocked: null,
            windows: [verifiedDock, { layer: 0, ownerPid: 300, ownerUid: 501, executablePath: verifiedFrontmost.executablePath, bundleId: verifiedFrontmost.bundleId, ownerName: "Terminal" }],
            frontmostApp: verifiedFrontmost,
        };
        // 1. Missing lock field + verified current-UID Dock + verified active non-lock frontmost app + zero shields -> unlocked
        expect(evaluateMacLockSnapshot(base).state).toBe("unlocked");
        // 2. Missing lock field with ONLY a display-named layer-0 window (no verified Dock or frontmost app) -> unknown (never trusts kCGWindowOwnerName alone!)
        expect(evaluateMacLockSnapshot({
            ...base,
            windows: [{ layer: 0, ownerPid: 999, ownerName: "Safari" }],
            frontmostApp: null,
        }).state).toBe("unknown");
        // 3. Missing lock field with Dock owned by a DIFFERENT UID -> unknown
        expect(evaluateMacLockSnapshot({
            ...base,
            windows: [{ ...verifiedDock, ownerUid: 502 }],
        }).state).toBe("unknown");
        // 4. Unnamed/unknown high-layer shield (layer >= 1000, NO ownerName/bundleId) coexisting with normal windows & verified Dock -> unknown!
        expect(evaluateMacLockSnapshot({
            ...base,
            explicitScreenLocked: false,
            windows: [...(base.windows ?? []), { layer: 1000, ownerPid: 888, ownerName: null, bundleId: null, executablePath: null }],
        }).state).toBe("unknown");
        // 5. Known screensaver / loginwindow shield -> locked
        expect(evaluateMacLockSnapshot({
            ...base,
            windows: [...(base.windows ?? []), { layer: 1000, ownerPid: 777, bundleId: "com.apple.ScreenSaver.Engine" }],
        }).state).toBe("locked");
        // 6. Disallowed frontmost app (loginwindow / SecurityAgent) when lock field is missing -> unknown
        expect(evaluateMacLockSnapshot({
            ...base,
            frontmostApp: { pid: 100, uid: 501, bundleId: "com.apple.loginwindow", executablePath: "/System/Library/CoreServices/loginwindow.app/Contents/MacOS/loginwindow", isActive: true },
        }).state).toBe("unknown");
        // 7. Fast User Switching (sessionUid !== currentUid) -> unknown
        expect(evaluateMacLockSnapshot({ ...base, sessionUid: 502, explicitScreenLocked: false }).state).toBe("unknown");
    });
    it("manages AC/DC transitions, low-battery release, lock/wake/network events, health ping/pong, crash degradation, and restart", async () => {
        const children = [];
        const locks = [];
        const wakes = [];
        const sleeps = [];
        const switches = [];
        const networks = [];
        const disconnects = [];
        const supervisor = new PowerHelperSupervisor({
            enabled: true,
            platform: "win32",
            helperPath: "/fake/nexbot-helper",
            spawnImpl: (() => {
                const child = new FakeHelperChild();
                children.push(child);
                return child;
            }),
            healthIntervalMs: 60,
            healthTimeoutMs: 60,
            restartBackoffMs: [30, 60],
            onLockState: (state, reason) => locks.push({ state, reason }),
            onWake: (reason) => wakes.push(reason),
            onSleep: (reason) => sleeps.push(reason),
            onNetworkChange: (online, reason) => networks.push({ online, reason }),
            onSessionSwitch: (reason) => switches.push(reason),
            onHelperDisconnected: (reason) => disconnects.push(reason),
        });
        cleanups.push(() => supervisor.stop());
        supervisor.updateWorkload({ online: true, activeTasks: 0 });
        supervisor.start();
        expect(children).toHaveLength(1);
        const first = children[0];
        // 1. Ready on AC while online -> enables keep-awake with command id and reports initial unlocked lock state
        first.emitJson({ type: "ready", platform: "win32", lockState: "unlocked", powerSource: "ac", lowBattery: false, batteryPercent: 100 });
        await until(() => supervisor.diagnostics().keepAwakeActive === true);
        expect(first.commands[0]).toMatchObject({ op: "set_keep_awake", enabled: true, reason: "ac_online" });
        expect(typeof first.commands[0]?.id).toBe("string");
        expect(locks[0]).toEqual({ state: "unlocked", reason: "helper_ready" });
        // 2. Switch to DC idle -> immediately disables keep-awake
        first.emitJson({ type: "power", powerSource: "dc", lowBattery: false, batteryPercent: 80 });
        await until(() => first.commands.some((c) => c.op === "set_keep_awake" && c.reason === "dc_idle"));
        expect(first.commands.at(-1)).toMatchObject({ op: "set_keep_awake", enabled: false, reason: "dc_idle" });
        await until(() => supervisor.diagnostics().keepAwakeActive === false);
        // 3. Active task starts on DC -> enables keep-awake; low battery immediately releases it
        supervisor.updateWorkload({ online: true, activeTasks: 1 });
        await until(() => first.commands.some((c) => c.op === "set_keep_awake" && c.reason === "dc_active_tasks"));
        first.emitJson({ type: "power", powerSource: "dc", lowBattery: true, batteryPercent: 15 });
        await until(() => first.commands.some((c) => c.op === "set_keep_awake" && c.reason === "low_battery"));
        expect(first.commands.at(-1)).toMatchObject({ op: "set_keep_awake", enabled: false, reason: "low_battery" });
        // 4. Lock / unlock / wake / sleep / session_switch / network events (S1.15)
        first.emitJson({ type: "lock", state: "locked", reason: "wts_session_lock" });
        first.emitJson({ type: "sleep", reason: "suspend" });
        first.emitJson({ type: "wake", reason: "resume_automatic" });
        first.emitJson({ type: "network", online: false, reason: "network_availability_changed" });
        first.emitJson({ type: "network", online: true, reason: "network_availability_changed" });
        first.emitJson({ type: "session_switch", reason: "wts_console_disconnect" });
        first.emitJson({ type: "lock", state: "unlocked", reason: "wts_session_unlock" });
        await until(() => locks.length >= 3 && wakes.length === 1 && sleeps.length === 1 && switches.length === 1 && networks.length === 2);
        expect(locks.slice(-2)).toEqual([
            { state: "locked", reason: "wts_session_lock" },
            { state: "unlocked", reason: "wts_session_unlock" },
        ]);
        expect(wakes).toEqual(["resume_automatic"]);
        expect(sleeps).toEqual(["suspend"]);
        expect(switches).toEqual(["wts_console_disconnect"]);
        expect(networks).toEqual([
            { online: false, reason: "network_availability_changed" },
            { online: true, reason: "network_availability_changed" },
        ]);
        // 5. Health ping: wrong pong id is IGNORED and times out -> degrades & restarts helper!
        await until(() => first.commands.some((c) => c.op === "ping"));
        first.emitJson({ type: "pong", id: "wrong-id" });
        await until(() => children.length >= 2);
        expect(disconnects.length).toBeGreaterThanOrEqual(1);
        expect(supervisor.diagnostics().restarts).toBeGreaterThanOrEqual(1);
        // 6. Second helper comes up healthy and responds with matching pong id
        const second = children[1];
        second.emitJson({ type: "ready", platform: "win32", lockState: "locked", powerSource: "ac", lowBattery: false, batteryPercent: 90 });
        await until(() => supervisor.diagnostics().state === "running");
        expect(supervisor.diagnostics().lockState).toBe("locked");
        await until(() => second.commands.some((c) => c.op === "ping"));
        const pingCmd = second.commands.find((c) => c.op === "ping");
        second.emitJson({ type: "pong", id: String(pingCmd.id) });
        await new Promise((r) => setTimeout(r, 30));
        expect(supervisor.diagnostics().state).toBe("running");
        // 7. Stop sends quit cleanly and stops restarts
        const countBeforeStop = children.length;
        await supervisor.stop();
        expect(second.commands.some((c) => c.op === "quit")).toBe(true);
        await new Promise((r) => setTimeout(r, 80));
        expect(children.length).toBe(countBeforeStop);
    });
    it("immediately degrades lock state on stdout EOF and absorbs async stdin write errors with a single restart (S1.11)", async () => {
        const children = [];
        const disconnects = [];
        const supervisor = new PowerHelperSupervisor({
            enabled: true,
            platform: "win32",
            helperPath: "/fake/nexbot-helper",
            healthIntervalMs: 0,
            restartBackoffMs: [40, 80],
            spawnImpl: (() => {
                const child = new FakeHelperChild();
                children.push(child);
                return child;
            }),
            onHelperDisconnected: (reason) => disconnects.push(reason),
        });
        cleanups.push(() => supervisor.stop());
        supervisor.start();
        const first = children[0];
        first.emitJson({ type: "ready", platform: "win32", lockState: "unlocked", powerSource: "ac", lowBattery: false, batteryPercent: 100 });
        await until(() => supervisor.diagnostics().lockState === "unlocked");
        // 1. Close stdout ONLY (child process still alive, healthIntervalMs=0): MUST immediately degrade to unknown & restart ONCE even when exit arrives later.
        first.stdout.end();
        await until(() => supervisor.diagnostics().lockState === "unknown" && supervisor.diagnostics().state === "degraded");
        expect(disconnects).toHaveLength(1);
        first.crash(1); // late exit after stdout EOF must NOT schedule a second restart
        await until(() => children.length === 2);
        await new Promise((r) => setTimeout(r, 60));
        expect(children).toHaveLength(2);
        expect(disconnects).toHaveLength(1);
        // 2. Async stdin write error on second helper: must NOT throw unhandled EventEmitter error, degrades & restarts once.
        const second = children[1];
        second.emitJson({ type: "ready", platform: "win32", lockState: "unlocked", powerSource: "ac", lowBattery: false, batteryPercent: 100 });
        await until(() => supervisor.diagnostics().lockState === "unlocked");
        second.stdin.write = ((_chunk, cb) => {
            queueMicrotask(() => {
                second.stdin.emit("error", new Error("EPIPE broken pipe"));
                cb?.(new Error("EPIPE broken pipe"));
            });
            return false;
        });
        supervisor.updateWorkload({ online: true, activeTasks: 1 });
        await until(() => supervisor.diagnostics().lockState === "unknown");
        second.crash(1);
        await until(() => children.length === 3);
        await new Promise((r) => setTimeout(r, 60));
        expect(children).toHaveLength(3);
        // 3. Late stdin/child error during stop() is absorbed cleanly without throwing.
        const third = children[2];
        third.emitJson({ type: "ready", platform: "win32", lockState: "unlocked", powerSource: "ac", lowBattery: false, batteryPercent: 100 });
        await until(() => supervisor.diagnostics().state === "running");
        const stopPromise = supervisor.stop();
        third.stdin.emit("error", new Error("late EPIPE during stop"));
        third.emit("error", new Error("late child error"));
        third.crash(0);
        await stopPromise;
        expect(supervisor.diagnostics().state).toBe("stopped");
    });
    it("handles lost keep-awake acks, reverse flips to DC idle, stale out-of-order acks, and failed releases without false deduplication (S1.12)", async () => {
        const children = [];
        const supervisor = new PowerHelperSupervisor({
            enabled: true,
            platform: "win32",
            helperPath: "/fake/nexbot-helper",
            healthIntervalMs: 0,
            keepAwakeAckTimeoutMs: 40,
            keepAwakeRetryMs: 80,
            maxKeepAwakeRetries: 2,
            restartBackoffMs: [30, 60],
            spawnImpl: (() => {
                const child = new FakeHelperChild({ autoAckKeepAwake: false });
                children.push(child);
                return child;
            }),
        });
        cleanups.push(() => supervisor.stop());
        supervisor.updateWorkload({ online: true, activeTasks: 0 });
        supervisor.start();
        const first = children[0];
        // 1. Enable (cmd1) ack is LOST -> ack timeout marks actual state UNKNOWN -> switch to DC idle BEFORE retry MUST send release (cmd2), NOT skip due to old confirmed=false!
        first.emitJson({ type: "ready", platform: "win32", lockState: "unlocked", powerSource: "ac", lowBattery: false, batteryPercent: 100 });
        await until(() => first.commands.filter((c) => c.op === "set_keep_awake").length === 1);
        const cmd1 = first.commands.find((c) => c.op === "set_keep_awake");
        expect(cmd1).toMatchObject({ enabled: true, reason: "ac_online" });
        // Let cmd1 ack timeout fire (40ms), BEFORE retry timer (80ms) fires!
        await new Promise((r) => setTimeout(r, 55));
        first.emitJson({ type: "power", powerSource: "dc", lowBattery: false, batteryPercent: 80 });
        await until(() => first.commands.filter((c) => c.op === "set_keep_awake").length === 2);
        const cmd2 = first.commands.filter((c) => c.op === "set_keep_awake")[1];
        expect(cmd2).toMatchObject({ enabled: false, reason: "dc_idle" });
        expect(cmd2.id).not.toBe(cmd1.id);
        // 2. Late stale ack for cmd1 arrives while cmd2 is in flight -> MUST be ignored!
        first.emitJson({ type: "keep_awake", id: cmd1.id, active: true, reason: "ac_online" });
        await new Promise((r) => setTimeout(r, 15));
        expect(supervisor.diagnostics().keepAwakeActive).toBe(false);
        // Matching ack for cmd2 confirms release cleanly!
        first.emitJson({ type: "keep_awake", id: cmd2.id, active: false, reason: "dc_idle" });
        await until(() => supervisor.diagnostics().lastError === "" && supervisor.diagnostics().keepAwakeActive === false);
        // 3. Reverse flip WHILE enable (cmd3) is still in flight -> immediately sends release (cmd4) and ignores late cmd3 ack!
        supervisor.updateWorkload({ online: true, activeTasks: 1 });
        await until(() => first.commands.filter((c) => c.op === "set_keep_awake").length === 3);
        const cmd3 = first.commands.filter((c) => c.op === "set_keep_awake")[2];
        expect(cmd3).toMatchObject({ enabled: true, reason: "dc_active_tasks" });
        supervisor.updateWorkload({ online: true, activeTasks: 0 });
        await until(() => first.commands.filter((c) => c.op === "set_keep_awake").length === 4);
        const cmd4 = first.commands.filter((c) => c.op === "set_keep_awake")[3];
        expect(cmd4).toMatchObject({ enabled: false, reason: "dc_idle" });
        first.emitJson({ type: "keep_awake", id: cmd3.id, active: true, reason: "dc_active_tasks" });
        first.emitJson({ type: "keep_awake", id: cmd4.id, active: false, reason: "dc_idle" });
        await until(() => supervisor.diagnostics().keepAwakeActive === false && supervisor.diagnostics().lastError === "");
        // 4. First apply fails -> retries -> succeeds; then low-battery release fails -> retains active=true -> retries exhaust -> restarts helper!
        first.emitJson({ type: "power", powerSource: "ac", lowBattery: false, batteryPercent: 100 });
        await until(() => first.commands.filter((c) => c.op === "set_keep_awake" && c.enabled === true).length === 3);
        const cmd5 = first.commands.filter((c) => c.op === "set_keep_awake").at(-1);
        first.emitJson({ type: "keep_awake", id: cmd5.id, active: false, reason: "ac_online", error: "PowerSetRequest failed" });
        await until(() => supervisor.diagnostics().lastError.includes("PowerSetRequest"));
        expect(supervisor.diagnostics().keepAwakeActive).toBe(false);
        await until(() => first.commands.filter((c) => c.op === "set_keep_awake").length > first.commands.indexOf(cmd5) + 1);
        const cmd6 = first.commands.filter((c) => c.op === "set_keep_awake").at(-1);
        first.emitJson({ type: "keep_awake", id: cmd6.id, active: true, reason: "ac_online" });
        await until(() => supervisor.diagnostics().keepAwakeActive === true);
        first.emitJson({ type: "power", powerSource: "dc", lowBattery: true, batteryPercent: 10 });
        await until(() => first.commands.filter((c) => c.op === "set_keep_awake" && c.reason === "low_battery").length === 1);
        const cmdRel = first.commands.filter((c) => c.op === "set_keep_awake").at(-1);
        first.emitJson({ type: "keep_awake", id: cmdRel.id, active: true, reason: "low_battery", error: "PowerClearRequest failed" });
        expect(supervisor.diagnostics().keepAwakeActive).toBe(true);
        await until(() => children.length >= 2);
        expect(supervisor.diagnostics().keepAwakeActive).toBe(false);
        expect(supervisor.diagnostics().restarts).toBeGreaterThanOrEqual(1);
    });
    it("separates unsolicited proactive low-battery keep_awake reports from numbered command confirmation across failure, timeout, and single-settlement branches (S1.12)", async () => {
        const startSupervisor = () => {
            const children = [];
            const supervisor = new PowerHelperSupervisor({
                enabled: true,
                platform: "win32",
                helperPath: "/fake/nexbot-helper",
                healthIntervalMs: 0,
                keepAwakeAckTimeoutMs: 45,
                keepAwakeRetryMs: 35,
                maxKeepAwakeRetries: 2,
                restartBackoffMs: [25, 50],
                spawnImpl: (() => {
                    const child = new FakeHelperChild({ autoAckKeepAwake: false });
                    children.push(child);
                    return child;
                }),
            });
            cleanups.push(() => supervisor.stop());
            return { supervisor, children };
        };
        // Branch A: unsolicited active=false arrives BEFORE numbered release FAILURE ack -> failure still triggers retry!
        {
            const { supervisor, children } = startSupervisor();
            supervisor.updateWorkload({ online: true, activeTasks: 1 });
            supervisor.start();
            const child = children[0];
            child.emitJson({ type: "ready", platform: "win32", lockState: "unlocked", powerSource: "ac", lowBattery: false, batteryPercent: 100 });
            await until(() => child.commands.filter((c) => c.op === "set_keep_awake").length === 1);
            const enableCmd = child.commands.find((c) => c.op === "set_keep_awake");
            child.emitJson({ type: "keep_awake", id: enableCmd.id, active: true, reason: "ac_active_tasks" });
            await until(() => supervisor.diagnostics().keepAwakeActive === true);
            // Low battery triggers numbered release command
            child.emitJson({ type: "power", powerSource: "dc", lowBattery: true, batteryPercent: 10 });
            await until(() => child.commands.filter((c) => c.op === "set_keep_awake" && c.reason === "low_battery").length === 1);
            const releaseCmd = child.commands.filter((c) => c.op === "set_keep_awake").at(-1);
            // Proactive unnumbered low-battery report arrives BEFORE numbered ack: updates observed only, does NOT settle releaseCmd!
            child.emitJson({ type: "keep_awake", active: false, reason: "low_battery" });
            await until(() => supervisor.diagnostics().keepAwakeObserved === false);
            expect(supervisor.diagnostics().keepAwakeActive).toBe(true);
            // Now numbered FAILURE ack arrives for releaseCmd -> MUST NOT be ignored; triggers retry!
            child.emitJson({ type: "keep_awake", id: releaseCmd.id, active: true, reason: "low_battery", error: "PowerClearRequest failed" });
            await until(() => supervisor.diagnostics().lastError.includes("PowerClearRequest"));
            await until(() => child.commands.filter((c) => c.op === "set_keep_awake" && c.reason === "low_battery").length >= 2);
            const retryCmd = child.commands.filter((c) => c.op === "set_keep_awake" && c.reason === "low_battery")[1];
            expect(retryCmd.id).not.toBe(releaseCmd.id);
        }
        // Branch B: unsolicited active=false arrives BEFORE numbered release ack, and numbered ack NEVER arrives -> timer STILL fires & retries!
        {
            const { supervisor, children } = startSupervisor();
            supervisor.updateWorkload({ online: true, activeTasks: 1 });
            supervisor.start();
            const child = children[0];
            child.emitJson({ type: "ready", platform: "win32", lockState: "unlocked", powerSource: "ac", lowBattery: false, batteryPercent: 100 });
            await until(() => child.commands.filter((c) => c.op === "set_keep_awake").length === 1);
            const enableCmd = child.commands.find((c) => c.op === "set_keep_awake");
            child.emitJson({ type: "keep_awake", id: enableCmd.id, active: true, reason: "ac_active_tasks" });
            await until(() => supervisor.diagnostics().keepAwakeActive === true);
            child.emitJson({ type: "power", powerSource: "dc", lowBattery: true, batteryPercent: 10 });
            await until(() => child.commands.filter((c) => c.op === "set_keep_awake" && c.reason === "low_battery").length === 1);
            const releaseCmd = child.commands.filter((c) => c.op === "set_keep_awake").at(-1);
            child.emitJson({ type: "keep_awake", active: false, reason: "low_battery" });
            await until(() => supervisor.diagnostics().keepAwakeObserved === false);
            expect(supervisor.diagnostics().keepAwakeActive).toBe(true);
            // No numbered ack arrives -> keepAwakeAckTimeoutMs expires and dispatches a fresh retry command!
            await until(() => child.commands.filter((c) => c.op === "set_keep_awake" && c.reason === "low_battery").length >= 2);
            expect(supervisor.diagnostics().lastError).toContain("timeout");
            const retryCmd = child.commands.filter((c) => c.op === "set_keep_awake" && c.reason === "low_battery")[1];
            expect(retryCmd.id).not.toBe(releaseCmd.id);
        }
        // Branch C: unsolicited active=false arrives BEFORE matching numbered SUCCESS ack -> settles strictly ONCE (duplicate ack ignored)!
        {
            const { supervisor, children } = startSupervisor();
            supervisor.updateWorkload({ online: true, activeTasks: 1 });
            supervisor.start();
            const child = children[0];
            child.emitJson({ type: "ready", platform: "win32", lockState: "unlocked", powerSource: "ac", lowBattery: false, batteryPercent: 100 });
            await until(() => child.commands.filter((c) => c.op === "set_keep_awake").length === 1);
            const enableCmd = child.commands.find((c) => c.op === "set_keep_awake");
            child.emitJson({ type: "keep_awake", id: enableCmd.id, active: true, reason: "ac_active_tasks" });
            await until(() => supervisor.diagnostics().keepAwakeActive === true);
            child.emitJson({ type: "power", powerSource: "dc", lowBattery: true, batteryPercent: 10 });
            await until(() => child.commands.filter((c) => c.op === "set_keep_awake" && c.reason === "low_battery").length === 1);
            const releaseCmd = child.commands.filter((c) => c.op === "set_keep_awake").at(-1);
            child.emitJson({ type: "keep_awake", active: false, reason: "low_battery" });
            await until(() => supervisor.diagnostics().keepAwakeObserved === false);
            expect(supervisor.diagnostics().keepAwakeActive).toBe(true);
            // Matching numbered success ack settles releaseCmd cleanly
            child.emitJson({ type: "keep_awake", id: releaseCmd.id, active: false, reason: "low_battery" });
            await until(() => supervisor.diagnostics().keepAwakeActive === false && supervisor.diagnostics().lastError === "");
            // Duplicate ack with same id (even carrying an error) MUST be ignored (settled strictly once!)
            child.emitJson({ type: "keep_awake", id: releaseCmd.id, active: true, reason: "low_battery", error: "duplicate late error" });
            await new Promise((r) => setTimeout(r, 80));
            expect(supervisor.diagnostics().keepAwakeActive).toBe(false);
            expect(supervisor.diagnostics().lastError).toBe("");
            expect(child.commands.filter((c) => c.op === "set_keep_awake" && c.reason === "low_battery")).toHaveLength(1);
        }
    });
    it("binds worker anti-App Nap & keep-awake to worker PID and immediately releases worker sleep-block on helper failure or missing binary (S1.13 / R2.02)", async () => {
        const events = [];
        const activeHandles = new Map();
        let nextHandle = 1;
        const workerActivity = {
            beginActivity(mode) {
                const handleId = nextHandle++;
                activeHandles.set(handleId, mode);
                events.push({ op: "begin", mode, handleId, pid: process.pid });
                return { handleId, pid: process.pid };
            },
            endActivity(handleId) {
                activeHandles.delete(handleId);
                events.push({ op: "end", handleId, pid: process.pid });
                return true;
            },
            activeCount() {
                return { count: activeHandles.size, pid: process.pid };
            },
        };
        const children = [];
        let binaryExists = true;
        const supervisor = new PowerHelperSupervisor({
            enabled: true,
            platform: "darwin",
            helperPath: "/fake/nexbot-mac-helper",
            existsImpl: () => binaryExists,
            healthIntervalMs: 0,
            restartBackoffMs: [30, 30],
            workerActivity,
            spawnImpl: (() => {
                const child = new FakeHelperChild();
                children.push(child);
                return child;
            }),
        });
        cleanups.push(() => supervisor.stop());
        supervisor.start();
        expect(supervisor.diagnostics().workerActivityPid).toBe(process.pid);
        expect(supervisor.diagnostics().workerAntiAppNapActive).toBe(true);
        expect(supervisor.diagnostics().workerKeepAwakeActive).toBe(false);
        // 1. Before helper is running: updating workload NEVER acquires worker keep_awake (R2.02)
        supervisor.updateWorkload({ online: true, activeTasks: 1 });
        expect(supervisor.diagnostics().workerKeepAwakeActive).toBe(false);
        expect(activeHandles.size).toBe(1);
        // 2. Helper ready on AC with verified macOS lockEvidence -> acquires worker keep_awake alongside anti_app_nap
        children[0].emitJson({ type: "ready", platform: "darwin", lockState: "unlocked", lockEvidence: VALID_MAC_UNLOCK_EVIDENCE, powerSource: "ac", lowBattery: false, batteryPercent: 100 });
        await until(() => supervisor.diagnostics().workerKeepAwakeActive === true);
        expect(activeHandles.size).toBe(2);
        // 3. Stdout EOF + helper binary goes missing -> IMMEDIATELY releases worker keep_awake (only anti_app_nap remains!)
        binaryExists = false;
        children[0].stdout.end();
        await until(() => supervisor.diagnostics().state === "unavailable");
        expect(supervisor.diagnostics().workerKeepAwakeActive).toBe(false);
        expect(supervisor.diagnostics().workerAntiAppNapActive).toBe(true);
        expect(Array.from(activeHandles.values())).toEqual(["anti_app_nap"]);
        // 4. Binary restored -> helper recovers on DC low battery -> worker STILL holds ONLY anti_app_nap (no idle sleep block!)
        binaryExists = true;
        await until(() => children.length === 2);
        children[1].emitJson({ type: "ready", platform: "darwin", lockState: "unlocked", lockEvidence: VALID_MAC_UNLOCK_EVIDENCE, powerSource: "dc", lowBattery: true, batteryPercent: 12 });
        await until(() => supervisor.diagnostics().state === "running");
        expect(supervisor.diagnostics().workerKeepAwakeActive).toBe(false);
        expect(supervisor.diagnostics().workerAntiAppNapActive).toBe(true);
        expect(Array.from(activeHandles.values())).toEqual(["anti_app_nap"]);
        // 5. Stop releases ALL worker activities cleanly
        await supervisor.stop();
        expect(activeHandles.size).toBe(0);
        expect(supervisor.diagnostics().workerAntiAppNapActive).toBe(false);
        expect(supervisor.diagnostics().workerKeepAwakeActive).toBe(false);
        expect(events.every((e) => e.pid === process.pid)).toBe(true);
    });
    it("escalates SIGTERM to SIGKILL on a stuck helper before spawning a single replacement and ignores late events from the old process (R2.03)", async () => {
        const children = [];
        const supervisor = new PowerHelperSupervisor({
            enabled: true,
            platform: "darwin",
            helperPath: "/fake/nexbot-mac-helper",
            healthIntervalMs: 35,
            healthTimeoutMs: 35,
            killTimeoutMs: 60,
            restartBackoffMs: [25, 50],
            spawnImpl: (() => {
                // First child ignores SIGTERM (wedged macOS main queue); second child behaves normally.
                const child = new FakeHelperChild({ ignoreSigTerm: children.length === 0 });
                children.push(child);
                return child;
            }),
        });
        cleanups.push(() => supervisor.stop());
        supervisor.start();
        const stuck = children[0];
        stuck.emitJson({ type: "ready", platform: "darwin", lockState: "unlocked", lockEvidence: VALID_MAC_UNLOCK_EVIDENCE, powerSource: "ac", lowBattery: false, batteryPercent: 100 });
        await until(() => supervisor.diagnostics().lockState === "unlocked");
        // Health ping fires and gets no pong -> degrades lockState immediately, sends SIGTERM, does NOT spawn duplicate yet!
        await until(() => stuck.killSignals.includes("SIGTERM"));
        expect(supervisor.diagnostics().lockState).toBe("unknown");
        expect(children).toHaveLength(1);
        // After killTimeoutMs, supervisor escalates to SIGKILL on the exact stuck child, waits for exit, then spawns ONE replacement!
        await until(() => stuck.killSignals.includes("SIGKILL") && children.length === 2);
        expect(stuck.killSignals).toEqual(["SIGTERM", "SIGKILL"]);
        expect(stuck.signalCode).toBe("SIGKILL");
        const replacement = children[1];
        replacement.emitJson({ type: "ready", platform: "darwin", lockState: "locked", powerSource: "ac", lowBattery: false, batteryPercent: 95 });
        await until(() => supervisor.diagnostics().state === "running" && supervisor.diagnostics().lockState === "locked");
        // Late events from the old process MUST NOT affect the replacement generation
        stuck.emitJson({ type: "lock", state: "unlocked", reason: "late_stale" });
        stuck.emit("error", new Error("late error from old child"));
        await new Promise((r) => setTimeout(r, 40));
        expect(children).toHaveLength(2);
        expect(supervisor.diagnostics().lockState).toBe("locked");
    });
    it("retries temporarily missing helper binaries on supported platforms until restored, and cancels on stop (S1.23)", async () => {
        const children = [];
        let binaryExists = false;
        const supervisor = new PowerHelperSupervisor({
            enabled: true,
            platform: "win32",
            helperPath: "/fake/nexbot-win-helper.exe",
            existsImpl: () => binaryExists,
            healthIntervalMs: 0,
            restartBackoffMs: [25, 25],
            spawnImpl: (() => {
                const child = new FakeHelperChild();
                children.push(child);
                return child;
            }),
        });
        cleanups.push(() => supervisor.stop());
        supervisor.start();
        expect(supervisor.diagnostics().state).toBe("unavailable");
        expect(supervisor.diagnostics().lockState).toBe("unknown");
        expect(children).toHaveLength(0);
        // Binary appears -> bounded backoff retry finds it and starts helper
        binaryExists = true;
        await until(() => children.length === 1);
        children[0].emitJson({ type: "ready", platform: "win32", lockState: "unlocked", powerSource: "ac", lowBattery: false, batteryPercent: 100 });
        await until(() => supervisor.diagnostics().state === "running" && supervisor.diagnostics().lockState === "unlocked");
        // Second supervisor: stop() while binary is still missing cancels all future retries
        let spawnedAfterStop = 0;
        let binary2Exists = false;
        const supervisor2 = new PowerHelperSupervisor({
            enabled: true,
            platform: "darwin",
            helperPath: "/fake/nexbot-mac-helper",
            existsImpl: () => binary2Exists,
            healthIntervalMs: 0,
            restartBackoffMs: [25, 25],
            spawnImpl: (() => {
                spawnedAfterStop += 1;
                return new FakeHelperChild();
            }),
        });
        supervisor2.start();
        expect(supervisor2.diagnostics().state).toBe("unavailable");
        await supervisor2.stop();
        binary2Exists = true;
        await new Promise((r) => setTimeout(r, 80));
        expect(spawnedAfterStop).toBe(0);
        // Unsupported platform (linux, helperPath=null) NEVER schedules restarts
        const linuxSupervisor = new PowerHelperSupervisor({
            enabled: true,
            platform: "linux",
            helperPath: null,
            restartBackoffMs: [20],
        });
        cleanups.push(() => linuxSupervisor.stop());
        linuxSupervisor.start();
        await new Promise((r) => setTimeout(r, 60));
        expect(linuxSupervisor.diagnostics().state).toBe("unavailable");
        expect(linuxSupervisor.diagnostics().restarts).toBe(0);
    });
    it("enforces fail-closed Windows WTS desktop write gate and requires fresh observation after unlock (S1.01)", async () => {
        const dir = mkdtempSync(path.join(os.tmpdir(), "nex-power-win-gate-"));
        cleanups.push(() => rmSync(dir, { recursive: true, force: true }));
        const lockChildren = [];
        let desktopWriteCalls = 0;
        const runtime = createClientNode(dir, randomBytes(32), () => { }, undefined, {
            autoConnect: false,
            collector: { disabled: true, collectorDir: path.join(dir, "collector") },
            streamMetricsDir: path.join(dir, "metrics"),
            computer: {
                inspectProcess: async (pid) => ({ pid, processCreateTime: "1000" }),
                inspectWindowOwner: async (windowId) => ({ pid: 99999, windowId, processCreateTime: "1000" }),
                inspectDesktopTarget: async () => ({
                    hitWindow: { pid: 99999, windowId: 42, processCreateTime: "1000" },
                    focusedWindow: { pid: 99999, windowId: 42, processCreateTime: "1000" },
                }),
            },
            powerHelper: {
                enabled: true,
                platform: "win32",
                helperPath: "/fake/nexbot-win-helper.exe",
                healthIntervalMs: 0,
                restartBackoffMs: [500],
                spawnImpl: (() => {
                    const child = new FakeHelperChild();
                    lockChildren.push(child);
                    return child;
                }),
            },
        });
        cleanups.push(() => runtime.close());
        runtime.node.computer.load = async () => ({
            async callTool(name) {
                if (name !== "get_window_state" && name !== "list_windows" && name !== "get_desktop_state") {
                    desktopWriteCalls += 1;
                }
                return {
                    text: "ok",
                    images: [],
                    rawJson: "{}",
                    isError: false,
                    ...(name === "get_window_state" ? { structuredJson: JSON.stringify({ snapshot_id: "s00000001" }) } : {}),
                };
            },
            async listToolsJson() { return '{"tools":[]}'; },
            async shutdown() { },
        });
        const target = { pid: 99999, window_id: 42 };
        expect(runtime.node.computer.getLockState()).toBe("unknown");
        // 1. Unregistered WTS reporting `unlocked` is clamped to `unknown` with ZERO desktop writes
        lockChildren[0].emitJson({ type: "ready", platform: "win32", wtsRegistered: false, lockState: "unlocked", powerSource: "ac", lowBattery: false, batteryPercent: 100 });
        await until(() => runtime.node.powerHelper?.diagnostics().state === "running");
        expect(runtime.node.computer.getLockState()).toBe("unknown");
        await expect(runtime.node.computer.execute("click", target, 1000)).rejects.toThrow("锁态");
        expect(desktopWriteCalls).toBe(0);
        // 2. Registered WTS unlock -> take observation -> lock -> late unregistered `unlocked` keeps `locked` (ZERO writes!)
        lockChildren[0].emitJson({ type: "lock", state: "unlocked", wtsRegistered: true, reason: "wts_registered_retry" });
        await until(() => runtime.node.computer.getLockState() === "unlocked");
        await runtime.node.computer.execute("get_window_state", target, 1000);
        const epochBeforeLock = runtime.node.computer.getDesktopEpoch();
        lockChildren[0].emitJson({ type: "lock", state: "locked", wtsRegistered: true, reason: "wts_session_lock" });
        await until(() => runtime.node.computer.getLockState() === "locked");
        expect(runtime.node.computer.getDesktopEpoch()).toBeGreaterThan(epochBeforeLock);
        expect(await runtime.node.computer.execute("click", target, 1000)).toMatchObject({ isError: true, errorCode: "screen_locked" });
        lockChildren[0].emitJson({ type: "lock", state: "unlocked", wtsRegistered: false, reason: "unregistered_unlock" });
        await new Promise((r) => setTimeout(r, 20));
        expect(runtime.node.computer.getLockState()).toBe("locked");
        expect(await runtime.node.computer.execute("click", target, 1000)).toMatchObject({ isError: true, errorCode: "screen_locked" });
        expect(desktopWriteCalls).toBe(0);
        // 3. Verified unlock bumps desktopEpoch and invalidates pre-lock observation -> fresh observation required before click
        const epochBeforeUnlock = runtime.node.computer.getDesktopEpoch();
        lockChildren[0].emitJson({ type: "lock", state: "unlocked", wtsRegistered: true, reason: "wts_session_unlock" });
        await until(() => runtime.node.computer.getLockState() === "unlocked");
        expect(runtime.node.computer.getDesktopEpoch()).toBeGreaterThan(epochBeforeUnlock);
        await expect(runtime.node.computer.execute("click", target, 1000)).rejects.toThrow("get_window_state");
        expect(desktopWriteCalls).toBe(0);
        await runtime.node.computer.execute("get_window_state", target, 1000);
        expect(await runtime.node.computer.execute("click", target, 1000)).toMatchObject({ isError: false });
        expect(desktopWriteCalls).toBe(1);
        // 4. Helper crash degrades immediately
        const epochBeforeCrash = runtime.node.computer.getDesktopEpoch();
        lockChildren[0].crash(1);
        await until(() => runtime.node.computer.getLockState() === "unknown");
        expect(runtime.node.computer.getDesktopEpoch()).toBeGreaterThan(epochBeforeCrash);
    });
    it("enforces fail-closed macOS lockEvidence desktop write gate across missing, malformed, late post-lock unverified unlocks, and valid re-observation (S1.02)", async () => {
        const dir = mkdtempSync(path.join(os.tmpdir(), "nex-power-mac-gate-"));
        cleanups.push(() => rmSync(dir, { recursive: true, force: true }));
        const lockChildren = [];
        let desktopWriteCalls = 0;
        const runtime = createClientNode(dir, randomBytes(32), () => { }, undefined, {
            autoConnect: false,
            collector: { disabled: true, collectorDir: path.join(dir, "collector") },
            streamMetricsDir: path.join(dir, "metrics"),
            computer: {
                inspectProcess: async (pid) => ({ pid, processCreateTime: "1000" }),
                inspectWindowOwner: async (windowId) => ({ pid: 99999, windowId, processCreateTime: "1000" }),
                inspectDesktopTarget: async () => ({
                    hitWindow: { pid: 99999, windowId: 42, processCreateTime: "1000" },
                    focusedWindow: { pid: 99999, windowId: 42, processCreateTime: "1000" },
                }),
            },
            powerHelper: {
                enabled: true,
                platform: "darwin",
                helperPath: "/fake/nexbot-mac-helper",
                healthIntervalMs: 0,
                restartBackoffMs: [500],
                spawnImpl: (() => {
                    const child = new FakeHelperChild();
                    lockChildren.push(child);
                    return child;
                }),
            },
        });
        cleanups.push(() => runtime.close());
        runtime.node.computer.load = async () => ({
            async callTool(name) {
                if (name !== "get_window_state" && name !== "list_windows" && name !== "get_desktop_state") {
                    desktopWriteCalls += 1;
                }
                return {
                    text: "ok",
                    images: [],
                    rawJson: "{}",
                    isError: false,
                    ...(name === "get_window_state" ? { structuredJson: JSON.stringify({ snapshot_id: "s00000001" }) } : {}),
                };
            },
            async listToolsJson() { return '{"tools":[]}'; },
            async shutdown() { },
        });
        const target = { pid: 99999, window_id: 42 };
        expect(runtime.node.computer.getLockState()).toBe("unknown");
        // 1. macOS `ready` claiming `unlocked` WITHOUT `lockEvidence` -> clamped to `unknown`, ZERO desktop writes!
        lockChildren[0].emitJson({ type: "ready", platform: "darwin", lockState: "unlocked", powerSource: "ac", lowBattery: false, batteryPercent: 100 });
        await until(() => runtime.node.powerHelper?.diagnostics().state === "running");
        expect(runtime.node.computer.getLockState()).toBe("unknown");
        await expect(runtime.node.computer.execute("click", target, 1000)).rejects.toThrow("锁态");
        expect(desktopWriteCalls).toBe(0);
        // 2. macOS `lock` claiming `unlocked` with MALFORMED `lockEvidence` (missing fields, wrong explicitScreenLocked type, non-object) -> stays `unknown`, ZERO writes!
        lockChildren[0].emitJson({ type: "lock", state: "unlocked", lockEvidence: { hasSessionDict: true }, reason: "malformed_partial" });
        lockChildren[0].emitJson({ type: "lock", state: "unlocked", lockEvidence: { ...VALID_MAC_UNLOCK_EVIDENCE, explicitScreenLocked: "false" }, reason: "malformed_type" });
        lockChildren[0].emitJson({ type: "lock", state: "unlocked", lockEvidence: "not-an-object", reason: "malformed_string" });
        await new Promise((r) => setTimeout(r, 20));
        expect(runtime.node.computer.getLockState()).toBe("unknown");
        await expect(runtime.node.computer.execute("click", target, 1000)).rejects.toThrow("锁态");
        expect(desktopWriteCalls).toBe(0);
        // 3. macOS `lock` claiming `unlocked` with unnamed high-layer shield (layer >= 1000) -> clamped to `unknown`, ZERO writes!
        const shieldEval = evaluateMacLockSnapshot({
            currentUid: 501,
            hasSessionDict: true,
            onConsole: true,
            sessionUid: 501,
            loginDone: true,
            explicitScreenLocked: null,
            windows: [
                { layer: 20, ownerPid: 200, ownerUid: 501, bundleId: "com.apple.dock" },
                { layer: 1000, ownerPid: 888, ownerName: null },
            ],
            frontmostApp: { pid: 300, uid: 501, bundleId: "com.apple.Terminal", executablePath: "/Applications/Terminal.app/Contents/MacOS/Terminal", isActive: true },
        });
        lockChildren[0].emitJson({ type: "lock", state: "unlocked", lockEvidence: shieldEval.evidence, reason: "shield_present" });
        await new Promise((r) => setTimeout(r, 20));
        expect(runtime.node.computer.getLockState()).toBe("unknown");
        await expect(runtime.node.computer.execute("click", target, 1000)).rejects.toThrow("锁态");
        expect(desktopWriteCalls).toBe(0);
        // 4. Valid macOS `lockEvidence` unlock -> take observation -> sleep/wake/`locked` -> `screen_locked`, ZERO writes!
        lockChildren[0].emitJson({ type: "lock", state: "unlocked", lockEvidence: VALID_MAC_UNLOCK_EVIDENCE, reason: "verified_unlock" });
        await until(() => runtime.node.computer.getLockState() === "unlocked");
        await runtime.node.computer.execute("get_window_state", target, 1000);
        const epochBeforeSleep = runtime.node.computer.getDesktopEpoch();
        lockChildren[0].emitJson({ type: "lock", state: "unknown", reason: "will_sleep" });
        lockChildren[0].emitJson({ type: "wake", reason: "did_wake" });
        lockChildren[0].emitJson({ type: "lock", state: "locked", reason: "did_wake_verified" });
        await until(() => runtime.node.computer.getLockState() === "locked");
        expect(runtime.node.computer.getDesktopEpoch()).toBeGreaterThan(epochBeforeSleep);
        expect(await runtime.node.computer.execute("click", target, 1000)).toMatchObject({ isError: true, errorCode: "screen_locked" });
        // 5. Late unverified `unlocked` after `locked` (missing, malformed, and shield-present) MUST keep `locked` with ZERO desktop writes!
        lockChildren[0].emitJson({ type: "lock", state: "unlocked", reason: "late_missing_evidence" });
        lockChildren[0].emitJson({ type: "lock", state: "unlocked", lockEvidence: { ...VALID_MAC_UNLOCK_EVIDENCE, explicitScreenLocked: 0 }, reason: "late_malformed_evidence" });
        lockChildren[0].emitJson({ type: "lock", state: "unlocked", lockEvidence: shieldEval.evidence, reason: "late_shield_evidence" });
        await new Promise((r) => setTimeout(r, 20));
        expect(runtime.node.computer.getLockState()).toBe("locked");
        expect(await runtime.node.computer.execute("click", target, 1000)).toMatchObject({ isError: true, errorCode: "screen_locked" });
        expect(desktopWriteCalls).toBe(0);
        // 6. Valid `lockEvidence` unlock bumps desktopEpoch and invalidates pre-lock observation -> fresh get_window_state required!
        const epochBeforeUnlock = runtime.node.computer.getDesktopEpoch();
        lockChildren[0].emitJson({ type: "lock", state: "unlocked", lockEvidence: VALID_MAC_UNLOCK_EVIDENCE, reason: "screen_unlocked_verified" });
        await until(() => runtime.node.computer.getLockState() === "unlocked");
        expect(runtime.node.computer.getDesktopEpoch()).toBeGreaterThan(epochBeforeUnlock);
        await expect(runtime.node.computer.execute("click", target, 1000)).rejects.toThrow("get_window_state");
        expect(desktopWriteCalls).toBe(0);
        await runtime.node.computer.execute("get_window_state", target, 1000);
        expect(await runtime.node.computer.execute("click", target, 1000)).toMatchObject({ isError: false });
        expect(desktopWriteCalls).toBe(1);
        // 7. Helper crash degrades immediately to `unknown`
        const epochBeforeCrash = runtime.node.computer.getDesktopEpoch();
        lockChildren[0].crash(1);
        await until(() => runtime.node.computer.getLockState() === "unknown");
        expect(runtime.node.computer.getDesktopEpoch()).toBeGreaterThan(epochBeforeCrash);
    });
    it("proves zero reads, probes, or writes to external TOKENDANCE_DATA_ROOT canaries with a positive control and normalized path boundaries (S1.20 / R2.05)", async () => {
        const externalSentinel = mkdtempSync(path.join(os.tmpdir(), "nex-ext-collector-sentinel-"));
        const installFile = path.join(externalSentinel, "installation-id");
        const ownerFile = path.join(externalSentinel, "collector-owner.json");
        const installCanary = "ins_external_canary_99999999\n";
        const ownerCanary = JSON.stringify({ owner: "tokendance", pid: 4242, updatedAt: 1700000000000 });
        writeFileSync(installFile, installCanary, "utf8");
        writeFileSync(ownerFile, ownerCanary, "utf8");
        const prevEnvRoot = process.env.TOKENDANCE_DATA_ROOT;
        process.env.TOKENDANCE_DATA_ROOT = externalSentinel;
        cleanups.push(() => {
            if (prevEnvRoot === undefined)
                delete process.env.TOKENDANCE_DATA_ROOT;
            else
                process.env.TOKENDANCE_DATA_ROOT = prevEnvRoot;
            rmSync(externalSentinel, { recursive: true, force: true });
        });
        // 1. Positive control: unisolated CollectorSidecarManager reading TOKENDANCE_DATA_ROOT detects `tokendance` owner,
        //    returns the canary installation-id, AND triggers `onFsAccess` on files inside `externalSentinel`!
        const positiveAccesses = [];
        const positiveCollector = new CollectorSidecarManager({
            onFsAccess: (event) => positiveAccesses.push(event),
        });
        expect(positiveCollector.owner()).toBe("tokendance");
        expect(positiveCollector.installationId()).toBe("ins_external_canary_99999999");
        expect(positiveAccesses.some((e) => e.op === "read" && isPathInside(externalSentinel, e.path))).toBe(true);
        // 2. Non-disabled isolated custom-profile DeviceNode: genuinely probes its own isolated collector dir,
        //    records ZERO accesses inside `externalSentinel`, and never returns external identity!
        const customDir = mkdtempSync(path.join(os.tmpdir(), "nex-custom-profile-node-"));
        cleanups.push(() => rmSync(customDir, { recursive: true, force: true }));
        const customAccesses = [];
        const customRuntime = createClientNode(customDir, randomBytes(32), () => { }, undefined, {
            autoConnect: false,
            profileName: "isolated-check",
            collector: {
                disabled: false,
                onFsAccess: (event) => customAccesses.push(event),
            },
        });
        cleanups.push(() => customRuntime.close());
        expect(isPathInside(customDir, customRuntime.node.collector.getCollectorDir())).toBe(true);
        expect(isPathInside(customDir, customRuntime.node.collector.getMetricsDir())).toBe(true);
        expect(customRuntime.node.collector.owner()).toBe("none");
        expect(customRuntime.node.collector.installationId()).toBeUndefined();
        expect(customRuntime.node.identity().tokendanceInstallationId).toBeUndefined();
        expect(customAccesses.length).toBeGreaterThan(0);
        expect(customAccesses.every((e) => isPathInside(customDir, e.path))).toBe(true);
        expect(customAccesses.filter((e) => isPathInside(externalSentinel, e.path))).toEqual([]);
        // 3. Fixture mode NEVER spawns powerHelper, confines all paths via `path.relative`, and performs ZERO external accesses!
        const fixtureDir = mkdtempSync(path.join(os.tmpdir(), "nex-power-fixture-"));
        cleanups.push(() => rmSync(fixtureDir, { recursive: true, force: true }));
        let fixtureSpawned = false;
        const fixtureAccesses = [];
        const fixtureRuntime = createClientNode(fixtureDir, randomBytes(32), () => { }, undefined, {
            autoConnect: false,
            fixtureMode: true,
            collector: { onFsAccess: (event) => fixtureAccesses.push(event) },
            powerHelper: {
                enabled: true,
                platform: "win32",
                helperPath: "/fake/nexbot-helper",
                spawnImpl: (() => {
                    fixtureSpawned = true;
                    return new FakeHelperChild();
                }),
            },
        });
        cleanups.push(() => fixtureRuntime.close());
        expect(fixtureRuntime.node.powerHelper).toBeNull();
        expect(fixtureSpawned).toBe(false);
        expect(fixtureRuntime.node.collector.owner()).toBe("none");
        expect(fixtureRuntime.node.collector.installationId()).toBeUndefined();
        expect(isPathInside(fixtureDir, fixtureRuntime.node.collector.getCollectorDir())).toBe(true);
        expect(isPathInside(fixtureDir, fixtureRuntime.node.collector.getMetricsDir())).toBe(true);
        expect(fixtureAccesses.filter((e) => isPathInside(externalSentinel, e.path))).toEqual([]);
        // External sentinel directory and exact canary file contents remain completely untouched!
        expect(existsSync(externalSentinel)).toBe(true);
        expect(readdirSync(externalSentinel).sort()).toEqual(["collector-owner.json", "installation-id"]);
        expect(readFileSync(installFile, "utf8")).toBe(installCanary);
        expect(readFileSync(ownerFile, "utf8")).toBe(ownerCanary);
    });
});
