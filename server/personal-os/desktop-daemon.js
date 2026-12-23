// Standalone NexBot Desktop Daemon (Windows & macOS, v4 plan Stage 2).
//
// Owns the single-writer lifecycle for one user profile:
// - Long-held `runtime.lock` BEFORE opening `node.db` / `cli-agents.db` or constructing `DeviceNode`
// - Short-held `control.lock` + `desired-state.json` (IPC-offline stop & cleanup-only recovery, F01)
// - Sole `/api/auth/refresh` token refresher with atomic `(loginGeneration, tokenVersion)` authority (R05)
// - Running device binding/revocation monitor using cross-pair unique `credentialId` (R06 / F02)
// - Four-tier OS-authenticated private IPC server (P1-01 / R11)
// - Live GUI protected-identity sync for `ComputerExecutor` (§3.2)
// - macOS in-executor TCC self-check degrading only `device.computer` (§4.2)
import { spawn } from "node:child_process";
import { createCipheriv, createDecipheriv, createHash, randomBytes } from "node:crypto";
import { existsSync, lstatSync, mkdirSync, readdirSync, readFileSync, realpathSync, renameSync, unlinkSync, watch, writeFileSync, } from "node:fs";
import { isIP } from "node:net";
import { createRequire } from "node:module";
import os from "node:os";
import path from "node:path";
import { DatabaseSync } from "node:sqlite";
import { fileURLToPath, pathToFileURL } from "node:url";
import { parseDeviceNexBotUpgradeStatus, } from "../../shared/device-telemetry.ts";
import { createClientNode } from "./client-node.ts";
import { matchesMacHandoffProbe } from "./mac-handoff-probe.ts";
import { CliAgentBridge } from "./cli-agents-node/bridge.ts";
import { currentOsUser, deriveScopeKey, endVerifiedProcessTreeWithOutcome, readProcessCreateTime } from "./cli-agents-node/ownership.ts";
import { DaemonIpcClient, DaemonIpcServer, resolveSafeUnixSocketPath, resolveWindowsPipeName, validateExplicitUnixSocketPath, } from "./daemon-ipc.ts";
import { assertProfileRootSafe, isStopDesired, isUnscopedUserStopDeadlock, needsCleanupOnly, ProfileLockManager, UNSCOPED_STOP_LEDGER_REASON, } from "./daemon-locks.ts";
import { buildRuntimeManifest, RUNTIME_MANIFEST_FILENAME, stageRuntimeAtomically, verifyRuntimeDirectory, } from "./runtime-manifest.ts";
import { verifyAndCleanPersistedNodeCalls } from "./node.ts";
import { createDpapiSafeStorage, createWindowsDpapiCodec, isDpapiEnvelope, migrateWindowsProfileToDpapi, unwrapDpapiEnvelope, wrapDpapiEnvelope, } from "./win-dpapi-migration.ts";
import { completeSwappedUpdateHandoff, connectUpdateCoordinatorIpc, executeUpdateHandoff, HANDOFF_JOURNAL_FILENAME, inspectInstallProfilesForHandoff, parseHandoffJournal, readHandoffJournalStrict, writeHandoffJournalAtomic, } from "./update-coordinator.ts";
export { assertProfileRootSafe, buildRuntimeManifest, completeSwappedUpdateHandoff, connectUpdateCoordinatorIpc, createDpapiSafeStorage, createWindowsDpapiCodec, DaemonIpcClient, DaemonIpcServer, executeUpdateHandoff, HANDOFF_JOURNAL_FILENAME, inspectInstallProfilesForHandoff, isDpapiEnvelope, isStopDesired, isUnscopedUserStopDeadlock, migrateWindowsProfileToDpapi, needsCleanupOnly, parseHandoffJournal, ProfileLockManager, readHandoffJournalStrict, readProcessCreateTime, resolveSafeUnixSocketPath, resolveWindowsPipeName, RUNTIME_MANIFEST_FILENAME, stageRuntimeAtomically, UNSCOPED_STOP_LEDGER_REASON, unwrapDpapiEnvelope, verifyRuntimeDirectory, wrapDpapiEnvelope, writeHandoffJournalAtomic, };
export const DAEMON_REFRESH_LEAD_MS = 30 * 60_000;
const REFRESH_RETRY_BACKOFF_MS = 60_000;
function isLoginHttpRejected(error) {
    const status = error?.status;
    return status === 401 || status === 403;
}
function isPrivateOrigin(origin) {
    try {
        const url = new URL(origin);
        if (url.protocol !== "http:" && url.protocol !== "https:")
            return false;
        const host = url.hostname.toLowerCase();
        if (host === "localhost" || host === "[::1]" || host === "::1")
            return true;
        if (isIP(host) === 4) {
            return /^(127\.|10\.|192\.168\.|172\.(1[6-9]|2\d|3[01])\.)/.test(host);
        }
        return false;
    }
    catch {
        return false;
    }
}
function resolveNearestExistingRealpath(targetPath) {
    const abs = path.resolve(targetPath);
    const tail = [];
    let cur = abs;
    for (;;) {
        try {
            const real = realpathSync(cur);
            return tail.length > 0 ? path.join(real, ...tail.reverse()) : real;
        }
        catch (error) {
            if (error?.code !== "ENOENT")
                throw error;
            const parent = path.dirname(cur);
            if (parent === cur)
                return abs;
            tail.push(path.basename(cur));
            cur = parent;
        }
    }
}
function assertPathContainedNoSymlink(rootDir, targetPath, options = {}) {
    const rootAbs = path.resolve(rootDir);
    const rootReal = resolveNearestExistingRealpath(rootAbs);
    try {
        if (lstatSync(rootAbs).isSymbolicLink()) {
            throw new Error(`Refusing symlink at profile root: ${rootAbs}`);
        }
    }
    catch (error) {
        if (error?.code !== "ENOENT")
            throw error;
    }
    const abs = path.resolve(targetPath);
    const relFromReal = path.relative(rootReal, abs);
    const relFromAbs = path.relative(rootAbs, abs);
    let rel;
    if (!relFromReal.startsWith("..") && !path.isAbsolute(relFromReal)) {
        rel = relFromReal;
    }
    else if (!relFromAbs.startsWith("..") && !path.isAbsolute(relFromAbs)) {
        rel = relFromAbs;
    }
    else {
        throw new Error(`Path escapes profile directory: ${targetPath}`);
    }
    if (rel === "") {
        if (!options.allowRoot)
            throw new Error(`Path escapes profile directory: ${targetPath}`);
        return;
    }
    let cur = rootReal;
    for (const part of rel.split(path.sep)) {
        cur = path.join(cur, part);
        try {
            if (lstatSync(cur).isSymbolicLink()) {
                throw new Error(`Refusing symlink inside profile directory: ${cur}`);
            }
        }
        catch (error) {
            if (error?.code !== "ENOENT")
                throw error;
        }
    }
    // If target already exists, also verify its resolved realpath stays strictly inside rootReal (handles junctions/hard ancestors).
    try {
        const targetReal = realpathSync(cur);
        const realRel = path.relative(rootReal, targetReal);
        if (realRel.startsWith("..") || path.isAbsolute(realRel)) {
            throw new Error(`Resolved path escapes profile directory: ${targetPath}`);
        }
    }
    catch (error) {
        if (error?.code !== "ENOENT")
            throw error;
    }
}
function assertWorkspaceDbPathsSafe(profileDir, folder) {
    assertPathContainedNoSymlink(profileDir, folder);
    const nodeDir = path.join(folder, "node");
    const candidates = [
        path.join(folder, "binding.bin"),
        path.join(folder, "key.bin"),
        path.join(folder, "device-secrets.db"),
        path.join(folder, "device-secrets.db-wal"),
        path.join(folder, "device-secrets.db-shm"),
        nodeDir,
        path.join(nodeDir, "node.db"),
        path.join(nodeDir, "node.db-wal"),
        path.join(nodeDir, "node.db-shm"),
        path.join(nodeDir, "cli-agents.db"),
        path.join(nodeDir, "cli-agents.db-wal"),
        path.join(nodeDir, "cli-agents.db-shm"),
    ];
    for (const candidate of candidates) {
        assertPathContainedNoSymlink(profileDir, candidate);
    }
}
function consentScope(origin, coreId, workspaceOrSessionId) {
    return createHash("sha256").update(JSON.stringify([origin, coreId, workspaceOrSessionId])).digest("hex");
}
function workspaceFolderHash(origin, coreId, workspaceId, sessionId) {
    const parts = workspaceId ? [origin, coreId, "workspace", workspaceId] : [origin, coreId, sessionId ?? ""];
    return createHash("sha256").update(JSON.stringify(parts)).digest("hex");
}
function atomicWriteBuffer(filePath, data) {
    mkdirSync(path.dirname(filePath), { recursive: true, mode: 0o700 });
    const tmp = `${filePath}.${process.pid}.${randomBytes(4).toString("hex")}.tmp`;
    try {
        writeFileSync(tmp, data, { mode: 0o600, flush: true });
        renameSync(tmp, filePath);
    }
    catch (error) {
        try {
            unlinkSync(tmp);
        }
        catch { /* ignore */ }
        throw error;
    }
}
export async function defaultCoreRequest(origin, route, body, token) {
    const response = await fetch(origin + route, {
        method: body !== undefined ? "POST" : "GET",
        headers: {
            ...(body !== undefined ? { "Content-Type": "application/json" } : {}),
            ...(token ? { Authorization: `Bearer ${token}` } : {}),
        },
        ...(body !== undefined ? { body: JSON.stringify(body) } : {}),
        redirect: "error",
        signal: AbortSignal.timeout(15_000),
    });
    let parsed = {};
    try {
        const raw = (await response.json());
        if (raw && typeof raw === "object" && !Array.isArray(raw))
            parsed = raw;
    }
    catch {
        // non-JSON proxy error
    }
    if (!response.ok) {
        throw Object.assign(new Error(typeof parsed.error === "string" ? parsed.error : `HTTP ${response.status}`), {
            status: response.status,
        });
    }
    return parsed;
}
/** Loads in-process macOS TCC self-check from `mac-activity.node` (NEVER inferring from bundle plist/env, §4.2). */
export function loadMacTccChecker(explicitAddonPath) {
    if (process.platform !== "darwin")
        return null;
    const req = createRequire(import.meta.url);
    const candidates = explicitAddonPath
        ? [explicitAddonPath]
        : [
            path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../mac-helper/mac-activity.node"),
            path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../../client-executor/mac-helper/mac-activity.node"),
        ];
    for (const candidate of candidates) {
        if (!existsSync(candidate))
            continue;
        try {
            const mod = req(candidate);
            if (typeof mod.checkTccPermissions === "function") {
                return () => {
                    const res = mod.checkTccPermissions?.();
                    if (!res)
                        return null;
                    return {
                        accessibility: res.accessibility === true,
                        screenRecording: res.screenRecording === true,
                        checkedInExecutor: true,
                    };
                };
            }
        }
        catch {
            // try next
        }
    }
    return null;
}
/** Creates an AES-256-GCM `SafeStorageLike` keyed by a 32-byte master key (macOS Keychain / tests). */
export function createAesKeySafeStorage(key) {
    if (!Buffer.isBuffer(key) || key.length !== 32) {
        throw new Error("Invalid 32-byte master key");
    }
    return {
        isEncryptionAvailable: () => true,
        encryptString(plaintext) {
            const iv = randomBytes(12);
            const cipher = createCipheriv("aes-256-gcm", key, iv);
            return Buffer.concat([iv, cipher.update(String(plaintext), "utf8"), cipher.final(), cipher.getAuthTag()]);
        },
        decryptString(bytes) {
            const buf = Buffer.from(bytes);
            const decipher = createDecipheriv("aes-256-gcm", key, buf.subarray(0, 12));
            decipher.setAuthTag(buf.subarray(-16));
            return Buffer.concat([decipher.update(buf.subarray(12, -16)), decipher.final()]).toString("utf8");
        },
    };
}
/**
 * Single-writer background Daemon owning one profile's `DeviceNode`, session refresh authority,
 * revocation monitor, desired-state ledger watcher, and 4-tier OS-authenticated private IPC.
 */
export class NexBotDesktopDaemon {
    options;
    profileDir;
    devicesDir;
    locks;
    platform;
    nowFn;
    unlinkFileFn;
    requestFn;
    createNodeFn;
    checkMacTccFn;
    tickIntervalMs;
    desiredStatePollMs;
    runtimeLock = null;
    ipc = null;
    ledgerWatcher = null;
    ledgerPollTimer = null;
    tickTimer = null;
    sessionRecord = null;
    sessionState = "logged_out";
    lastSessionVersion = { loginGeneration: 0, tokenVersion: 0 };
    sessionInvalidReason = "";
    refreshInFlight = null;
    verifyInFlight = null;
    refreshRetryAfter = 0;
    runtime = null;
    bindingFolder = null;
    bindingRecord = null;
    consentFile = null;
    consentAllowed = false;
    activeScopeKey = null;
    deviceError = "";
    deviceStatus = "未连接";
    bindingGeneration = 0;
    bindingCheckInFlight = null;
    stopInFlight = null;
    /** Scoped retry-only session retained when a logout's remote revocation is unconfirmed (NEVER leaks into another account's stop_all or resume_active, S2.19). */
    pendingLogoutRevokeTarget = null;
    connectQueue = Promise.resolve();
    sessionMutationQueue = Promise.resolve();
    closingRuntimes = new Set();
    inFlightIpcHandlers = new Set();
    dbCloseUnverified = false;
    closingPromise = null;
    hadPriorInvalidatedRuntime = false;
    carriedLiveUnverified = [];
    acceptingWork = true;
    stopCleanupCommitted = false;
    draining = false;
    handoffExiting = false;
    closed = false;
    observedCommandSeq = 0;
    selfProcessCreateTime = null;
    localBootError = null;
    offlineBootstrapPendingOnlineConfirm = false;
    macTccStatus = null;
    resolvedAgentEnv;
    agentEnvResolved = false;
    /** Deferred ledger version sync when `recordActiveScope` fails during token rotation (bound to exact session identity, retried on tick, S2.09 / S2.16). */
    pendingLedgerVersionSync = null;
    externalStopCheckInFlight = false;
    pendingExternalStopCheck = false;
    /** Protected GUI identities keyed by authenticated GUI IPC connection ID (pruned on disconnect). */
    guiIdentitiesByConn = new Map();
    /** Subscribed connections for live state/session push (`gui_trusted` gets full state + `sessionChanged`, `public_state` gets redacted state only). */
    subscribedPublic = new Set();
    subscribedGui = new Set();
    lastPublishedGuiStateJson = "";
    lastPublishedPublicStateJson = "";
    pendingRemoteUpgrade = null;
    constructor(options) {
        this.options = options;
        this.profileDir = path.resolve(options.profileDir);
        this.devicesDir = path.join(this.profileDir, "devices");
        this.platform = options.platform ?? process.platform;
        this.nowFn = options.now ?? (() => Date.now());
        this.unlinkFileFn = options.unlinkFile ?? unlinkSync;
        this.requestFn = options.request ?? defaultCoreRequest;
        this.createNodeFn = options.createNode ?? createClientNode;
        this.checkMacTccFn = options.checkMacTcc ?? (this.platform === "darwin" ? loadMacTccChecker() : null);
        this.tickIntervalMs = options.tickIntervalMs ?? 15_000;
        this.desiredStatePollMs = options.desiredStatePollMs ?? 1_000;
        this.locks = new ProfileLockManager(this.profileDir, {
            platform: this.platform,
            now: this.nowFn,
            ...options.lockEnv,
        });
    }
    get sessionFilePath() {
        return path.join(this.locks.daemonDir, "session.bin");
    }
    get legacyConnectionPath() {
        return path.join(this.profileDir, "connection.bin");
    }
    get pendingRevokesPath() {
        return path.join(this.locks.daemonDir, "pending-revokes.json");
    }
    async resolveAgentEnv() {
        if (this.options.fixtureMode)
            return undefined;
        if (this.options.agentEnv)
            return this.options.agentEnv;
        if (this.agentEnvResolved)
            return this.resolvedAgentEnv;
        if (!this.options.agentEnvPromise) {
            this.agentEnvResolved = true;
            return undefined;
        }
        try {
            this.resolvedAgentEnv = await this.options.agentEnvPromise;
        }
        catch {
            this.resolvedAgentEnv = undefined;
        }
        this.agentEnvResolved = true;
        return this.resolvedAgentEnv;
    }
    cliAgentsNodeOptions(agentEnv) {
        if (this.options.fixtureMode)
            return true;
        return agentEnv ? { env: agentEnv, nativeNex: true } : { nativeNex: true };
    }
    assertOriginAllowed(origin) {
        if (this.options.fixtureMode && !isPrivateOrigin(origin)) {
            throw new Error("Fixture mode only allows loopback or private-network Core origins");
        }
    }
    log(level, message) {
        try {
            this.options.log?.(level, `[desktop-daemon] ${message}`);
        }
        catch {
            // logging must never break daemon
        }
    }
    encryptWrite(filePath, value) {
        assertPathContainedNoSymlink(this.profileDir, filePath);
        const encrypted = this.options.safeStorage.encryptString(JSON.stringify(value));
        atomicWriteBuffer(filePath, encrypted);
    }
    decryptRead(filePath) {
        try {
            const st = lstatSync(filePath);
            if (st.isSymbolicLink())
                return null;
            assertPathContainedNoSymlink(this.profileDir, filePath);
            const plaintext = this.options.safeStorage.decryptString(readFileSync(filePath));
            return JSON.parse(plaintext);
        }
        catch {
            return null;
        }
    }
    /**
     * Acquires `runtime.lock`, inspects `desired-state.json`, executes cleanup-only mode when required (F01),
     * or starts the private OS-authenticated IPC server and resumes any valid authoritative session.
     */
    async start() {
        // Reject symlinked profile root / daemon / devices BEFORE ANY directory creation or lock write (S2.32).
        assertProfileRootSafe(this.profileDir);
        mkdirSync(this.profileDir, { recursive: true, mode: 0o700 });
        mkdirSync(this.devicesDir, { recursive: true, mode: 0o700 });
        // 1. Acquire single-writer runtime.lock BEFORE opening any DB or DeviceNode (P0-04 / F01).
        this.runtimeLock = await this.locks.acquireRuntimeLock();
        this.selfProcessCreateTime = await (this.options.lockEnv?.readProcessCreateTime
            ? this.options.lockEnv.readProcessCreateTime(process.pid)
            : readProcessCreateTime(process.pid, { platform: this.platform })).catch(() => null);
        // Fail closed if `desired-state.json` is corrupt/unreadable — NEVER reset to `active` (S2.10).
        let ledger;
        try {
            ledger = this.locks.readDesiredState();
        }
        catch (error) {
            await this.releaseAndClose();
            throw error;
        }
        this.observedCommandSeq = ledger.commandSeq;
        // 2. Cleanup-only mode when ANY stop intent has not completed verified cleanup (EVEN if pendingCleanup is empty!).
        //    If the pending stop is conditional (`stopCondition != null`) and disk `session.bin` already holds a newer or
        //    different valid session (e.g. crash right after V2 persisted while ledger still said V1, S2.09), cancel the
        //    stale conditional stop back to `active` BEFORE entering cleanup-only mode!
        if (needsCleanupOnly(ledger)) {
            const superseded = this.isStopConditionSuperseded(ledger.stopCondition, true);
            if (superseded.superseded && superseded.session) {
                const cancelled = await this.locks.cancelSupersededConditionalStop(this.runtimeLock, {
                    expectedCommandSeq: ledger.commandSeq,
                    loginGeneration: superseded.session.loginGeneration,
                    tokenVersion: superseded.session.tokenVersion,
                    reason: "cold_start_stale_conditional_stop_cancelled",
                });
                ledger = cancelled.ledger;
                this.observedCommandSeq = ledger.commandSeq;
            }
            if (needsCleanupOnly(ledger)) {
                const cleanupResult = await this.runCleanupOnly(ledger);
                if (!cleanupResult.skipped) {
                    await this.releaseAndClose();
                    return { mode: "cleanup_only", verified: cleanupResult.verified, ledger: cleanupResult.ledger };
                }
                ledger = cleanupResult.ledger;
                this.observedCommandSeq = ledger.commandSeq;
            }
        }
        // 2b. Restricted `--cleanup-only` exit gate (S3.46): NEVER fall through into normal IPC, session resume, or `enqueueConnect()`!
        //     Whether no cleanup was needed, a stale conditional stop was just cancelled, or cleanup was skipped, ALWAYS release `runtime.lock` and exit.
        if (this.options.cleanupOnly === true) {
            const verified = !needsCleanupOnly(ledger);
            await this.releaseAndClose();
            return { mode: "cleanup_only", verified, ledger };
        }
        // 3. Respect stopped_by_user / logged_out / revoked on non-interactive `--auto-relaunch` (R03).
        if (isStopDesired(ledger) && this.options.autoRelaunch === true) {
            this.sessionState = ledger.desiredState === "logged_out" ? "logged_out" : "stopped";
            await this.releaseAndClose();
            return { mode: "stopped", verified: true, ledger };
        }
        const bootedFromHandoffDrain = ledger.desiredState === "draining";
        const policy = { ...this.options.ipcPolicy };
        if (this.platform === "darwin" && bootedFromHandoffDrain && this.options.autoRelaunch && !policy.fixtureMode) {
            const parentPid = process.ppid;
            const parentCreateTime = await readProcessCreateTime(parentPid).catch(() => null);
            const createTime = this.selfProcessCreateTime;
            const appVersion = this.options.appVersion;
            if (parentCreateTime && createTime && appVersion) {
                policy.verifyMacHandoffProbe = (peer) => process.ppid === parentPid && matchesMacHandoffProbe(peer, {
                    profileDir: this.profileDir,
                    appVersion,
                    nodePath: process.execPath,
                    pid: process.pid,
                    createTime,
                    parentPid,
                    parentCreateTime,
                });
            }
        }
        // 4. Start four-tier OS-authenticated private IPC server BEFORE network connect so GUI attaches instantly.
        this.ipc = new DaemonIpcServer({
            endpoint: this.options.ipcEndpoint,
            policy,
            winIpcHelperPath: this.options.winIpcHelperPath,
            inspectSocketPeer: this.options.inspectSocketPeer,
            onRequest: (conn, op, params) => {
                if (this.closed) {
                    return Promise.reject(new Error("Daemon is closing"));
                }
                const task = Promise.resolve().then(() => this.handleIpcRequest(conn, op, params));
                this.inFlightIpcHandlers.add(task);
                // Handle both fulfillment and rejection so `.finally()` never creates a dangling unhandled rejection (R4.01).
                const cleanup = () => {
                    this.inFlightIpcHandlers.delete(task);
                };
                void task.then(cleanup, cleanup);
                return task;
            },
            onDisconnect: (conn) => {
                this.subscribedPublic.delete(conn.id);
                const hadGui = this.subscribedGui.delete(conn.id);
                this.guiIdentitiesByConn.delete(conn.id);
                if (hadGui && this.subscribedGui.size === 0) {
                    this.runtime?.node.sendNexBotInfo();
                }
            },
            log: (level, msg) => this.log(level, msg),
        });
        await this.ipc.start();
        // 5. Watch `desired-state.json` for external IPC-offline stop intents submitted under `control.lock` (F01).
        this.startDesiredStateWatcher();
        // 6. Load existing authoritative session (or migrate legacy `connection.bin` if unexpired & active).
        // Rejects `revokeOnly` credentials (S2.19) and stale credentials whose `(loginGeneration, tokenVersion)` lags the ledger (S2.16).
        if (bootedFromHandoffDrain && this.runtimeLock?.isHeld()) {
            // Transition `draining -> active` atomically under `control.lock` (stop intents always preempt, F03).
            const clearedDrain = await this.locks.setDraining(this.runtimeLock, false, "daemon_handoff_boot_active");
            ledger = clearedDrain.ledger;
            this.observedCommandSeq = ledger.commandSeq;
        }
        if (!isStopDesired(ledger)) {
            const restored = this.loadPersistedSession({
                minLoginGeneration: ledger.loginGeneration,
                minTokenVersion: ledger.tokenVersion ?? 0,
            });
            if (restored) {
                this.sessionRecord = restored;
                this.noteSessionVersion(restored.loginGeneration, restored.tokenVersion);
                this.sessionState = "active";
                if (bootedFromHandoffDrain) {
                    // On update handoff boot, verify local DBs and reclaim fixed endpoints IMMEDIATELY (offline-decoupled, F03 / R09).
                    await this.bootstrapOfflineLocalRuntime(restored);
                }
                this.enqueueConnect();
            }
            else {
                this.sessionState = "logged_out";
            }
        }
        else {
            this.sessionState = ledger.desiredState === "logged_out" ? "logged_out" : "stopped";
            this.acceptingWork = false;
        }
        // 7. Periodic tick: token refresh authority + running device binding/revocation monitor.
        this.startPeriodicTick();
        return { mode: "running", ledger };
    }
    /**
     * Cleanup-only mode (F01): runs while holding `runtime.lock` WITHOUT ever connecting DCP or opening control.
     * Even if `ledger.pendingCleanup` is empty (e.g. crashed before populating it), opens local `cli-agents.db`
     * provenance tables for the target scope and stops/verifies all NexBot-launched owned processes.
     */
    /**
     * Verifies and cleans persisted owned targets for `ledger.scopeKey` ONLY (S2.02 / S2.03 / S2.07 / S2.32):
     * - Re-derives every workspace's scope from verified `(origin, workspaceCoreId, deviceId)`.
     * - Restricts `node.db` queries/mutations strictly to `expectedBinding` (`coreId:deviceId`).
     * - NEVER stops a different account's directory or signals targets lacking verified scope proof.
     * - Fails closed (retains `unverified`) whenever the ledger expects persisted CLI/runtime targets
     *   for `targetScopeKey` but no verified workspace directory matched `targetScopeKey`.
     */
    inspectPersistedCliLaunchExit(nodeDir, bridge, scopeKey, launchId, cliDbExistedBeforeBridge) {
        if (!launchId || !scopeKey)
            return false;
        if (bridge && typeof bridge.provenanceStatus === "function") {
            // Real CliAgentBridge creates an empty DB on startup if missing: refuse claiming exit if DB was missing!
            if (!this.options.createCleanupBridge && !cliDbExistedBeforeBridge)
                return false;
            const st = bridge.provenanceStatus(launchId);
            return st.found && st.scopeKey === scopeKey && st.endedAt !== null;
        }
        if (!cliDbExistedBeforeBridge)
            return false;
        const cliDbPath = path.join(nodeDir, "cli-agents.db");
        let db = null;
        try {
            assertPathContainedNoSymlink(this.profileDir, cliDbPath);
            db = new DatabaseSync(cliDbPath, { readOnly: true });
            const row = db
                .prepare("SELECT scope_key, ended_at FROM launch_provenance WHERE launch_id=? AND origin_source='launched'")
                .get(launchId);
            return Boolean(row && row.scope_key === scopeKey && typeof row.ended_at === "number");
        }
        catch {
            return false;
        }
        finally {
            try {
                db?.close();
            }
            catch { /* ignore */ }
        }
    }
    inspectPersistedCliAddressClean(nodeDir, bridge, scopeKey, address, cliDbExistedBeforeBridge) {
        if (!address || !scopeKey)
            return false;
        if (bridge && typeof bridge.hasOpenProvenanceForAddress === "function") {
            if (!this.options.createCleanupBridge && !cliDbExistedBeforeBridge)
                return false;
            return !bridge.hasOpenProvenanceForAddress(scopeKey, address);
        }
        if (!cliDbExistedBeforeBridge) {
            // Custom cleanup bridge stubs without a real on-disk `cli-agents.db` rely on clean `stopAllOwned()`.
            return Boolean(this.options.createCleanupBridge);
        }
        const cliDbPath = path.join(nodeDir, "cli-agents.db");
        let db = null;
        try {
            assertPathContainedNoSymlink(this.profileDir, cliDbPath);
            db = new DatabaseSync(cliDbPath, { readOnly: true });
            const row = db
                .prepare("SELECT 1 AS hit FROM launch_provenance WHERE scope_key=? AND address=? AND origin_source='launched' AND ended_at IS NULL LIMIT 1")
                .get(scopeKey, address);
            return !row;
        }
        catch {
            return false;
        }
        finally {
            try {
                db?.close();
            }
            catch { /* ignore */ }
        }
    }
    async verifyPersistedScopeCleanup(ledger, options = {}) {
        const unverified = [];
        const verifiedCleanCliScopes = new Set();
        const verifiedScopeHcClean = new Set();
        const verifiedRuntimesClean = new Set();
        const stillUnverifiedCliIds = new Set();
        const verifiedExitedCliLaunches = new Set();
        const verifiedCleanCliAddresses = new Set();
        const verifiedNodeCallIds = new Set();
        const verifiedNodeCallKeys = new Set();
        const matchedBindingIds = new Set();
        let targetScopeKey = ledger.scopeKey;
        const nodeDirs = this.discoverNodeDirectories();
        if (!targetScopeKey) {
            const hintOrigin = ledger.stopCondition?.origin ??
                (ledger.clearSessionTarget?.mode === "matching" ? ledger.clearSessionTarget.origin : undefined);
            const hintSessionId = ledger.stopCondition?.sessionId ??
                (ledger.clearSessionTarget?.mode === "matching" ? ledger.clearSessionTarget.sessionId : undefined);
            if (hintSessionId && nodeDirs.every((entry) => !entry.symlinkRejected && !entry.unreadableBinding)) {
                const matches = nodeDirs.filter((entry) => entry.sessionId === hintSessionId &&
                    (!hintOrigin || entry.origin === hintOrigin) &&
                    Boolean(entry.origin && entry.workspaceCoreId && entry.deviceId));
                if (matches.length === 1) {
                    const match = matches[0];
                    targetScopeKey = deriveScopeKey({
                        osUser: currentOsUser(),
                        profileDir: match.nodeDir,
                        origin: match.origin,
                        workspaceCoreId: match.workspaceCoreId,
                        deviceId: match.deviceId,
                    }, this.platform).scopeKey;
                }
            }
        }
        let matchedTargetDirCount = 0;
        let verifiedTargetDirCount = 0;
        // Collect every carried/pending CLI launch ID & address that requires exact persisted proof (S2.03).
        const cliIdsToVerify = new Set();
        const cliAddressesToVerify = new Set();
        for (const t of ledger.pendingCleanup) {
            if (t.kind === "herdr_terminal" || t.kind === "agy" || t.kind === "zcode") {
                if (!targetScopeKey || !t.scopeKey || t.scopeKey === targetScopeKey) {
                    cliIdsToVerify.add(t.launchId || t.id);
                }
            }
        }
        for (const u of ledger.unverifiedTargets) {
            if (u.kind === "herdr_terminal" || u.kind === "agy" || u.kind === "zcode") {
                cliIdsToVerify.add(u.id);
            }
            else if (u.kind === "herdr_address") {
                cliAddressesToVerify.add(u.id);
            }
        }
        for (const e of options.extraCliTargetIds ?? []) {
            if (!targetScopeKey || !e.scopeKey || e.scopeKey === targetScopeKey) {
                if (e.kind === "herdr_address") {
                    cliAddressesToVerify.add(e.id);
                }
                else if (e.kind !== "herdr_scope" && e.kind !== "runtime_scope") {
                    cliIdsToVerify.add(e.id);
                }
            }
        }
        if (!targetScopeKey) {
            // Without a target scopeKey, refuse to sweep arbitrary workspace dirs (could belong to another account, S2.02)!
            for (const entry of nodeDirs) {
                if (entry.symlinkRejected) {
                    unverified.push({
                        kind: "scope_unverifiable",
                        id: entry.nodeDir,
                        reason: "symlink rejected in devices directory",
                    });
                }
                else if (entry.hasLocalState) {
                    unverified.push({
                        kind: "scope_unverifiable",
                        id: entry.nodeDir,
                        reason: UNSCOPED_STOP_LEDGER_REASON,
                    });
                }
            }
        }
        else {
            for (const entry of nodeDirs) {
                if (entry.symlinkRejected) {
                    unverified.push({ kind: "scope_unverifiable", id: entry.nodeDir, reason: "symlink rejected in devices directory" });
                    continue;
                }
                // Re-derive canonical scopeKey from verified binding/node.db identity (NEVER trust unverified hint alone, S2.02).
                const derivedScope = entry.origin && entry.workspaceCoreId && entry.deviceId
                    ? deriveScopeKey({
                        osUser: currentOsUser(),
                        profileDir: entry.nodeDir,
                        origin: entry.origin,
                        workspaceCoreId: entry.workspaceCoreId,
                        deviceId: entry.deviceId,
                    }, this.platform).scopeKey
                    : null;
                if (!derivedScope) {
                    // Cannot verify whether this directory belongs to targetScopeKey -> NEVER touch it, report unverified if it has DBs!
                    if (entry.unreadableBinding || entry.hasLocalState) {
                        unverified.push({
                            kind: "scope_unverifiable",
                            id: entry.nodeDir,
                            reason: "workspace binding/node.db unreadable; cannot verify ownership without risking cross-account kill",
                        });
                    }
                    continue;
                }
                if (derivedScope !== targetScopeKey) {
                    // Verified foreign account/workspace -> ZERO stops and ZERO DB writes!
                    continue;
                }
                matchedTargetDirCount += 1;
                // Bound workspace matching targetScopeKey whose `node/` directory is missing/invisible MUST fail closed (S2.02)!
                if (!entry.nodeDirExists) {
                    unverified.push({
                        kind: "scope_unverifiable",
                        id: entry.nodeDir,
                        reason: "matched target workspace binding exists on disk, but its node directory is missing or invisible",
                    });
                    continue;
                }
                const bindingId = `${entry.workspaceCoreId}:${entry.deviceId}`;
                matchedBindingIds.add(bindingId);
                // 1. ALWAYS verify & clean crash-persisted `node_calls` strictly scoped to THIS `coreId:deviceId` binding (S2.02 / S2.07).
                const nodeCallsRes = await verifyAndCleanPersistedNodeCalls(entry.nodeDir, {
                    platform: this.platform,
                    expectedBinding: { coreId: entry.workspaceCoreId, deviceId: entry.deviceId },
                    ...this.options.verifyPersistedNodeCallsOptions,
                });
                for (const callId of nodeCallsRes.verifiedCallIds) {
                    verifiedNodeCallIds.add(callId);
                }
                for (const vc of nodeCallsRes.verifiedCalls) {
                    verifiedNodeCallKeys.add(`${vc.bindingId}\0${vc.kind}\0${vc.callId}`);
                }
                for (const item of nodeCallsRes.unverified) {
                    unverified.push(item);
                }
                // 2. Verify & clean owned CLI terminals & AGY/ZCode runtimes for THIS verified scope only (S2.03 / S2.06)!
                const cliDbPath = path.join(entry.nodeDir, "cli-agents.db");
                const cliDbExistedBeforeBridge = existsSync(cliDbPath);
                const hasScopeFailureCarry = ledger.unverifiedTargets.some((u) => u.kind === "herdr_scope" ||
                    u.kind === "runtime_scope" ||
                    u.kind === "scope_unverifiable" ||
                    u.kind === "cleanup_bridge") ||
                    (options.extraCliTargetIds ?? []).some((e) => e.kind === "herdr_scope" || e.kind === "runtime_scope");
                if (options.skipCliIfCleanAndNoDb &&
                    !cliDbExistedBeforeBridge &&
                    cliIdsToVerify.size === 0 &&
                    cliAddressesToVerify.size === 0 &&
                    !hasScopeFailureCarry) {
                    verifiedTargetDirCount += 1;
                    verifiedCleanCliScopes.add(targetScopeKey);
                    verifiedScopeHcClean.add(targetScopeKey);
                    verifiedRuntimesClean.add(targetScopeKey);
                    continue;
                }
                let bridge = null;
                let bridgeErrored = false;
                let scopeHcErrored = false;
                let scopeRuntimesErrored = false;
                let hcListVerified = false;
                let runtimesVerified = false;
                try {
                    const fixtureOverrides = this.options.fixtureMode
                        ? {
                            claudeDirs: [path.join(entry.nodeDir, "fixture-claude")],
                            codexHomes: [path.join(entry.nodeDir, "fixture-codex")],
                            zcodeHomes: [path.join(entry.nodeDir, "fixture-zcode")],
                            agyDir: path.join(entry.nodeDir, "fixture-agy"),
                            homedir: path.join(entry.nodeDir, "fixture-home"),
                            env: { PATH: process.env.PATH ?? "" },
                            resolveCli: async () => null,
                            systemProxy: async () => ({}),
                        }
                        : {};
                    bridge = this.options.createCleanupBridge
                        ? this.options.createCleanupBridge(entry.nodeDir, targetScopeKey)
                        : new CliAgentBridge({
                            dir: entry.nodeDir,
                            platform: this.platform,
                            housekeeping: false,
                            sweepHerdrCores: false,
                            ...fixtureOverrides,
                        });
                    bridge.setScope(entry.origin, entry.workspaceCoreId, { deviceId: entry.deviceId });
                    const cleanupRes = await bridge.stopAllOwned();
                    hcListVerified = cleanupRes.hcListStatus === "verified";
                    runtimesVerified = cleanupRes.runtimesStatus === "verified";
                    for (const item of cleanupRes.failed) {
                        if (item.address === "runtime:agy" || item.address === "runtime:zcode") {
                            scopeRuntimesErrored = true;
                            unverified.push({ kind: "runtime_scope", id: item.address, reason: item.detail });
                            stillUnverifiedCliIds.add(item.address);
                            continue;
                        }
                        if (item.launchId && item.launchId !== item.address) {
                            unverified.push({ kind: "herdr_terminal", id: item.launchId, reason: item.detail });
                            stillUnverifiedCliIds.add(item.launchId);
                        }
                        else {
                            unverified.push({ kind: "herdr_address", id: item.address, reason: item.detail });
                        }
                        stillUnverifiedCliIds.add(item.address);
                    }
                    for (const item of cleanupRes.unverified) {
                        if (item.launchId === "scope-runtimes") {
                            scopeRuntimesErrored = true;
                            unverified.push({ kind: "runtime_scope", id: "scope-runtimes", reason: item.detail });
                            stillUnverifiedCliIds.add("scope-runtimes");
                        }
                        else if (item.launchId === "scope-hc" || item.launchId === "active-launches") {
                            scopeHcErrored = true;
                            unverified.push({ kind: "herdr_scope", id: item.launchId, reason: item.detail });
                            stillUnverifiedCliIds.add(item.launchId);
                        }
                        else if (item.launchId && item.launchId !== item.address) {
                            unverified.push({ kind: "herdr_terminal", id: item.launchId, reason: item.detail });
                            stillUnverifiedCliIds.add(item.launchId);
                            if (item.address)
                                stillUnverifiedCliIds.add(item.address);
                        }
                        else if (item.address) {
                            unverified.push({ kind: "herdr_address", id: item.address, reason: item.detail });
                            stillUnverifiedCliIds.add(item.address);
                        }
                        else {
                            scopeHcErrored = true;
                            const id = item.launchId || "unknown";
                            unverified.push({ kind: "herdr_scope", id, reason: item.detail });
                            stillUnverifiedCliIds.add(id);
                        }
                    }
                    // Check EXACT per-launch persisted exit proof BEFORE detaching/closing `bridge` (S2.03)!
                    // An empty scan from a missing or fresh `cli-agents.db` NEVER proves a previously unverified launch exited!
                    for (const launchId of cliIdsToVerify) {
                        if (stillUnverifiedCliIds.has(launchId))
                            continue;
                        if (this.inspectPersistedCliLaunchExit(entry.nodeDir, bridge, targetScopeKey, launchId, cliDbExistedBeforeBridge)) {
                            verifiedExitedCliLaunches.add(`${targetScopeKey}\0${launchId}`);
                        }
                    }
                    // NEVER mark prior `herdr_address` items clean unless `targetHc.list(...)` positively succeeded (`hcListStatus === "verified"`, S2.03)!
                    for (const addr of cliAddressesToVerify) {
                        if (!hcListVerified || scopeHcErrored || stillUnverifiedCliIds.has(addr))
                            continue;
                        if (this.inspectPersistedCliAddressClean(entry.nodeDir, bridge, targetScopeKey, addr, cliDbExistedBeforeBridge)) {
                            verifiedCleanCliAddresses.add(`${targetScopeKey}\0${addr}`);
                        }
                    }
                }
                catch (error) {
                    bridgeErrored = true;
                    scopeHcErrored = true;
                    scopeRuntimesErrored = true;
                    unverified.push({
                        kind: "cleanup_bridge",
                        id: entry.nodeDir,
                        reason: error instanceof Error ? error.message : String(error),
                    });
                }
                finally {
                    if (bridge) {
                        try {
                            await bridge.detach();
                            const closed = typeof bridge.waitForClosed === "function" ? await bridge.waitForClosed(10_000) : true;
                            if (!closed) {
                                bridgeErrored = true;
                                scopeHcErrored = true;
                                scopeRuntimesErrored = true;
                                this.dbCloseUnverified = true;
                                unverified.push({ kind: "cleanup_bridge", id: entry.nodeDir, reason: "cli-agents.db did not close cleanly" });
                            }
                        }
                        catch (closeErr) {
                            bridgeErrored = true;
                            scopeHcErrored = true;
                            scopeRuntimesErrored = true;
                            this.dbCloseUnverified = true;
                            unverified.push({
                                kind: "cleanup_bridge",
                                id: entry.nodeDir,
                                reason: closeErr instanceof Error ? closeErr.message : String(closeErr),
                            });
                        }
                    }
                }
                if (!bridgeErrored) {
                    verifiedTargetDirCount += 1;
                    verifiedCleanCliScopes.add(targetScopeKey);
                    // STRICT S2.03: ONLY positive `hcListStatus === "verified"` can clear prior `herdr_scope` / `herdr_address`!
                    if (!scopeHcErrored && hcListVerified) {
                        verifiedScopeHcClean.add(targetScopeKey);
                    }
                    // STRICT S2.03: ONLY positive `runtimesStatus === "verified"` without runtime failures can clear prior `runtime_scope`!
                    if (!scopeRuntimesErrored && runtimesVerified) {
                        verifiedRuntimesClean.add(targetScopeKey);
                    }
                }
            }
            // Known targetScopeKey with ZERO matching OR ZERO verified workspace directories on disk MUST fail closed
            // EVEN when pendingCleanup and unverifiedTargets are empty (e.g. crashed right after submitting stop intent, S2.02)!
            if (matchedTargetDirCount === 0) {
                unverified.push({
                    kind: "scope_unverifiable",
                    id: targetScopeKey,
                    reason: "no verified workspace directory matched target scopeKey on disk",
                });
            }
            else if (verifiedTargetDirCount === 0 && !unverified.some((u) => u.kind === "scope_unverifiable" || u.kind === "cleanup_bridge")) {
                unverified.push({
                    kind: "scope_unverifiable",
                    id: targetScopeKey,
                    reason: "matched target workspace directory could not be verified",
                });
            }
        }
        const isNodeCallVerifiedForMatchedBinding = (kind, callId) => {
            for (const bindingId of matchedBindingIds) {
                if (verifiedNodeCallKeys.has(`${bindingId}\0${kind}\0${callId}`))
                    return true;
            }
            return false;
        };
        // 3. Verify EVERY explicit target recorded in `ledger.pendingCleanup` (S2.02 / S2.03 / S2.07):
        //    - Verified foreign scope (`target.scopeKey !== targetScopeKey`) -> skip with ZERO signals.
        //    - Missing scope proof (`!targetScopeKey || !target.scopeKey`) -> NEVER signal; retain unverified!
        //    - Matching scope `herdr_terminal` / `agy` / `zcode` requires EXACT persisted exit proof in `cli-agents.db`!
        for (const target of ledger.pendingCleanup) {
            if (targetScopeKey && target.scopeKey && target.scopeKey !== targetScopeKey)
                continue;
            if (!targetScopeKey || !target.scopeKey) {
                unverified.push({
                    kind: target.kind,
                    id: target.id,
                    reason: "pending cleanup target lacks verified scopeKey; refused cross-scope signal",
                });
                continue;
            }
            if (target.kind === "device_exec") {
                // If `node.db` already proved this callId exited cleanly (even when spawn-time createTime was pending at record time, S2.07), settle!
                if (isNodeCallVerifiedForMatchedBinding("device_exec", target.id))
                    continue;
                if (!target.pid || !target.processCreateTime) {
                    unverified.push({
                        kind: target.kind,
                        id: target.id,
                        reason: "pending device_exec lacks verified PID/processCreateTime; refused bare-PID kill",
                    });
                    continue;
                }
                const outcome = await endVerifiedProcessTreeWithOutcome(target.pid, {
                    platform: this.platform,
                    expectedCreateTime: target.processCreateTime,
                });
                if (outcome !== "stopped") {
                    unverified.push({
                        kind: target.kind,
                        id: target.id,
                        reason: `device_exec PID ${target.pid} process tree could not be verified exited`,
                    });
                }
                else {
                    verifiedNodeCallIds.add(target.id);
                    verifiedNodeCallIds.add(String(target.pid));
                    for (const bindingId of matchedBindingIds) {
                        verifiedNodeCallKeys.add(`${bindingId}\0device_exec\0${target.id}`);
                    }
                }
            }
            else if (target.kind === "device_computer") {
                if (isNodeCallVerifiedForMatchedBinding("device_computer", target.id))
                    continue;
                unverified.push({
                    kind: target.kind,
                    id: target.id,
                    reason: "missing persisted exit proof in node.db for pending device_computer target",
                });
            }
            else {
                const targetId = target.launchId || target.address || target.id;
                const provenExited = verifiedTargetDirCount > 0 &&
                    verifiedCleanCliScopes.has(targetScopeKey) &&
                    !stillUnverifiedCliIds.has(targetId) &&
                    verifiedExitedCliLaunches.has(`${targetScopeKey}\0${targetId}`);
                if (!provenExited) {
                    if (!unverified.some((u) => u.kind === target.kind && u.id === targetId)) {
                        unverified.push({
                            kind: target.kind,
                            id: targetId,
                            reason: verifiedTargetDirCount === 0
                                ? "no verified workspace directory matched target scopeKey to prove persisted target exit"
                                : "missing persisted exit proof in cli-agents.db for pending CLI target",
                        });
                    }
                }
            }
        }
        // 4. Reconcile prior `ledger.unverifiedTargets`: NEVER drop prior unverified items unless exact persisted evidence proves exit (S2.02 / S2.03 / S2.07).
        for (const prior of ledger.unverifiedTargets) {
            if (unverified.some((u) => u.kind === prior.kind && u.id === prior.id))
                continue;
            if (prior.kind === "herdr_terminal" || prior.kind === "agy" || prior.kind === "zcode") {
                if (targetScopeKey &&
                    verifiedTargetDirCount > 0 &&
                    verifiedCleanCliScopes.has(targetScopeKey) &&
                    !stillUnverifiedCliIds.has(prior.id) &&
                    verifiedExitedCliLaunches.has(`${targetScopeKey}\0${prior.id}`)) {
                    continue;
                }
                unverified.push({
                    kind: prior.kind,
                    id: prior.id,
                    reason: verifiedTargetDirCount === 0
                        ? "target scope workspace directory missing; cannot verify previously unverified CLI target"
                        : "missing persisted exit proof in cli-agents.db for previously unverified CLI target",
                });
            }
            else if (prior.kind === "herdr_address") {
                if (targetScopeKey &&
                    verifiedTargetDirCount > 0 &&
                    verifiedScopeHcClean.has(targetScopeKey) &&
                    !stillUnverifiedCliIds.has(prior.id) &&
                    verifiedCleanCliAddresses.has(`${targetScopeKey}\0${prior.id}`)) {
                    continue;
                }
                unverified.push({
                    kind: prior.kind,
                    id: prior.id,
                    reason: verifiedTargetDirCount === 0
                        ? "target scope workspace directory missing; cannot verify previously failed terminal address"
                        : "terminal address cleanup not yet verified clean in herdr-core / cli-agents.db",
                });
            }
            else if (prior.kind === "herdr_scope") {
                if (targetScopeKey &&
                    verifiedTargetDirCount > 0 &&
                    verifiedScopeHcClean.has(targetScopeKey) &&
                    !stillUnverifiedCliIds.has(prior.id)) {
                    continue;
                }
                unverified.push(prior);
            }
            else if (prior.kind === "runtime_scope") {
                if (targetScopeKey &&
                    verifiedTargetDirCount > 0 &&
                    verifiedRuntimesClean.has(targetScopeKey) &&
                    !stillUnverifiedCliIds.has(prior.id)) {
                    continue;
                }
                unverified.push(prior);
            }
            else if (prior.kind === "device_exec" || prior.kind === "device_computer") {
                if (isNodeCallVerifiedForMatchedBinding(prior.kind, prior.id))
                    continue;
                unverified.push({
                    kind: prior.kind,
                    id: prior.id,
                    reason: verifiedTargetDirCount === 0
                        ? `target scope workspace directory missing; cannot verify previously unverified ${prior.kind} target`
                        : prior.reason,
                });
            }
            else if (prior.kind === "scope_unverifiable" || prior.kind === "cleanup_bridge") {
                if (!targetScopeKey || verifiedTargetDirCount === 0 || !verifiedScopeHcClean.has(targetScopeKey)) {
                    unverified.push(prior);
                }
            }
            else if (prior.kind === "session_clear") {
                // Always carry prior `session_clear` forward; ONLY an explicit verified `"cleared"` or `"missing"`
                // result from `applyClearSessionTargetUnderRuntimeLock` / `deleteSessionIfMatchingUnderRuntimeLock`
                // under `runtime.lock` may resolve and remove it (S2.21)!
                unverified.push(prior);
            }
            else {
                unverified.push(prior);
            }
        }
        return {
            unverified,
            verifiedCleanCliScopes,
            verifiedScopeHcClean,
            verifiedRuntimesClean,
            stillUnverifiedCliIds,
            verifiedExitedCliLaunches,
            verifiedCleanCliAddresses,
            verifiedNodeCallIds,
            verifiedNodeCallKeys,
        };
    }
    /**
     * Dedicated disk reader for cleanup/session-clear verification (S2.21 / S2.19):
     * - Reads `daemon/session.bin` directly from disk WITHOUT rejecting expired (`expiresAt <= now`) or `revokeOnly` records.
     * - Strictly distinguishes `"missing"` (`ENOENT`), `"present"`, and `"read_failed"` (symlink/permission/decrypt/schema error).
     */
    readDiskSessionForClear() {
        const file = this.sessionFilePath;
        try {
            assertPathContainedNoSymlink(this.profileDir, file);
        }
        catch (error) {
            return { status: "read_failed", reason: error instanceof Error ? error.message : String(error) };
        }
        let st;
        try {
            st = lstatSync(file);
        }
        catch (error) {
            if (error?.code === "ENOENT") {
                return { status: "missing" };
            }
            return { status: "read_failed", reason: error instanceof Error ? error.message : String(error) };
        }
        if (st.isSymbolicLink() || !st.isFile()) {
            return { status: "read_failed", reason: "session.bin is a symlink or non-file" };
        }
        let bytes;
        try {
            bytes = readFileSync(file);
        }
        catch (error) {
            return { status: "read_failed", reason: error instanceof Error ? error.message : String(error) };
        }
        let parsed;
        try {
            const plaintext = this.options.safeStorage.decryptString(bytes);
            parsed = JSON.parse(plaintext);
        }
        catch (error) {
            return {
                status: "read_failed",
                reason: `session.bin decrypt/parse failed: ${error instanceof Error ? error.message : String(error)}`,
            };
        }
        if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) {
            return { status: "read_failed", reason: "session.bin payload is not an object" };
        }
        const r = parsed;
        if (r.version !== 1 ||
            typeof r.origin !== "string" ||
            typeof r.coreId !== "string" ||
            typeof r.sessionId !== "string" ||
            typeof r.loginGeneration !== "number" ||
            !Number.isInteger(r.loginGeneration) ||
            r.loginGeneration < 0 ||
            typeof r.tokenVersion !== "number" ||
            !Number.isInteger(r.tokenVersion) ||
            r.tokenVersion < 0) {
            return { status: "read_failed", reason: "session.bin schema is invalid" };
        }
        return { status: "present", record: r };
    }
    /**
     * Dedicated disk reader for legacy `connection.bin` during cleanup/session-clear verification (S2.21):
     * - Reads `connection.bin` strictly read-only WITHOUT migrating/writing `session.bin` and WITHOUT rejecting
     *   expired (`expiresAt <= now`) records.
     * - Strictly distinguishes `"missing"` (`ENOENT`), `"present"`, and `"read_failed"` (symlink/permission/decrypt/schema error).
     */
    readLegacyConnectionForClear() {
        const file = this.legacyConnectionPath;
        try {
            assertPathContainedNoSymlink(this.profileDir, file);
        }
        catch (error) {
            return { status: "read_failed", reason: error instanceof Error ? error.message : String(error) };
        }
        let st;
        try {
            st = lstatSync(file);
        }
        catch (error) {
            if (error?.code === "ENOENT") {
                return { status: "missing" };
            }
            return { status: "read_failed", reason: error instanceof Error ? error.message : String(error) };
        }
        if (st.isSymbolicLink() || !st.isFile()) {
            return { status: "read_failed", reason: "connection.bin is a symlink or non-file" };
        }
        let bytes;
        try {
            bytes = readFileSync(file);
        }
        catch (error) {
            return { status: "read_failed", reason: error instanceof Error ? error.message : String(error) };
        }
        let parsed;
        try {
            const plaintext = this.options.safeStorage.decryptString(bytes);
            parsed = JSON.parse(plaintext);
        }
        catch (error) {
            return {
                status: "read_failed",
                reason: `connection.bin decrypt/parse failed: ${error instanceof Error ? error.message : String(error)}`,
            };
        }
        if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) {
            return { status: "read_failed", reason: "connection.bin payload is not an object" };
        }
        const r = parsed;
        if (typeof r.origin !== "string" || typeof r.coreId !== "string" || typeof r.sessionId !== "string") {
            return { status: "read_failed", reason: "connection.bin schema is invalid" };
        }
        if (r.loginGeneration !== undefined &&
            (typeof r.loginGeneration !== "number" || !Number.isInteger(r.loginGeneration) || r.loginGeneration < 0)) {
            return { status: "read_failed", reason: "connection.bin loginGeneration is invalid" };
        }
        if (r.tokenVersion !== undefined &&
            (typeof r.tokenVersion !== "number" || !Number.isInteger(r.tokenVersion) || r.tokenVersion < 0)) {
            return { status: "read_failed", reason: "connection.bin tokenVersion is invalid" };
        }
        return {
            status: "present",
            record: {
                origin: r.origin,
                coreId: r.coreId,
                sessionId: r.sessionId,
                ...(typeof r.token === "string" && r.token ? { token: r.token } : {}),
                ...(typeof r.name === "string" && r.name ? { name: r.name } : {}),
                ...(typeof r.account === "string" ? { account: r.account } : {}),
                ...(typeof r.expiresAt === "number" ? { expiresAt: r.expiresAt } : {}),
                ...(typeof r.loginGeneration === "number" ? { loginGeneration: r.loginGeneration } : {}),
                ...(typeof r.tokenVersion === "number" ? { tokenVersion: r.tokenVersion } : {}),
            },
        };
    }
    static legacyMatchesTarget(legacy, target) {
        if (target.origin && legacy.origin !== target.origin)
            return false;
        if (target.coreId && legacy.coreId !== target.coreId)
            return false;
        if (target.sessionId && legacy.sessionId !== target.sessionId)
            return false;
        if (typeof legacy.loginGeneration === "number" &&
            typeof target.loginGeneration === "number" &&
            legacy.loginGeneration !== target.loginGeneration) {
            return false;
        }
        if (typeof legacy.tokenVersion === "number" &&
            typeof target.tokenVersion === "number" &&
            legacy.tokenVersion !== target.tokenVersion) {
            return false;
        }
        return true;
    }
    legacyRecordToReadOnlySession(rec) {
        if (!rec.token)
            return null;
        if (this.options.fixtureMode && !isPrivateOrigin(rec.origin))
            return null;
        return {
            version: 1,
            loginGeneration: typeof rec.loginGeneration === "number" && rec.loginGeneration >= 1 ? rec.loginGeneration : 1,
            tokenVersion: typeof rec.tokenVersion === "number" && rec.tokenVersion >= 1 ? rec.tokenVersion : 1,
            sessionId: rec.sessionId,
            coreId: rec.coreId,
            origin: rec.origin,
            name: rec.name || os.hostname() || "此电脑",
            ...(rec.account ? { account: rec.account } : {}),
            token: rec.token,
            expiresAt: typeof rec.expiresAt === "number" ? rec.expiresAt : 0,
            refreshCeiling: 0,
            updatedAt: this.nowFn(),
        };
    }
    clearLegacyIfMatchingUnderRuntimeLock(target) {
        const legacy = this.readLegacyConnectionForClear();
        if (legacy.status === "missing")
            return { status: "missing" };
        if (legacy.status === "read_failed")
            return { status: "read_failed", reason: legacy.reason };
        if (!NexBotDesktopDaemon.legacyMatchesTarget(legacy.record, target)) {
            return { status: "mismatch" };
        }
        const delLegacy = this.unlinkFileStrict(this.legacyConnectionPath);
        if (!delLegacy.ok) {
            return { status: "delete_failed", reason: delLegacy.reason };
        }
        return { status: "cleared" };
    }
    unlinkFileStrict(filePath) {
        try {
            assertPathContainedNoSymlink(this.profileDir, filePath);
            this.unlinkFileFn(filePath);
            return { ok: true };
        }
        catch (error) {
            if (error?.code === "ENOENT") {
                return { ok: true };
            }
            return { ok: false, reason: error instanceof Error ? error.message : String(error) };
        }
    }
    static sameSessionRecord(a, b) {
        return (a.origin === b.origin &&
            a.coreId === b.coreId &&
            a.sessionId === b.sessionId &&
            a.loginGeneration === b.loginGeneration &&
            a.tokenVersion === b.tokenVersion);
    }
    /**
     * Conditionally deletes `daemon/session.bin` AND legacy `connection.bin` strictly while holding `runtime.lock` (S2.09 / S2.21):
     * - Directly compares against the on-disk record (including expired records!) using EXACT equality on
     *   `(origin, coreId, sessionId, loginGeneration, tokenVersion)` — NEVER `<=` and NEVER preferring memory over disk!
     * - When `session.bin` is missing (`ENOENT`), STILL inspects & conditionally deletes `connection.bin` so a stale
     *   legacy file can NEVER survive to be revived by `loadPersistedSession` on restart or `resume_active`!
     * - Distinguishes `"missing"`, `"mismatch"`, `"cleared"`, `"read_failed"`, and `"delete_failed"` so failures
     *   surface to callers (`verified: false`) and retain `clearSessionTarget` for retry.
     */
    applyClearSessionTargetUnderRuntimeLock(target) {
        if (!target)
            return { status: "missing" };
        if (!this.runtimeLock?.isHeld()) {
            return { status: "delete_failed", reason: "runtime.lock is not held" };
        }
        if (target.mode === "all") {
            const delMain = this.unlinkFileStrict(this.sessionFilePath);
            if (!delMain.ok) {
                return { status: "delete_failed", reason: delMain.reason };
            }
            const delLegacy = this.unlinkFileStrict(this.legacyConnectionPath);
            if (!delLegacy.ok) {
                return { status: "delete_failed", reason: delLegacy.reason };
            }
            this.sessionRecord = null;
            this.pendingLogoutRevokeTarget = null;
            return { status: "cleared" };
        }
        const disk = this.readDiskSessionForClear();
        if (disk.status === "read_failed") {
            return { status: "read_failed", reason: disk.reason };
        }
        if (disk.status === "missing") {
            const legacyRes = this.clearLegacyIfMatchingUnderRuntimeLock(target);
            if (legacyRes.status === "read_failed" || legacyRes.status === "delete_failed" || legacyRes.status === "mismatch") {
                return legacyRes;
            }
            if (this.sessionRecord &&
                (!target.origin || this.sessionRecord.origin === target.origin) &&
                (!target.coreId || this.sessionRecord.coreId === target.coreId) &&
                (!target.sessionId || this.sessionRecord.sessionId === target.sessionId) &&
                (typeof target.loginGeneration !== "number" || this.sessionRecord.loginGeneration === target.loginGeneration) &&
                (typeof target.tokenVersion !== "number" || this.sessionRecord.tokenVersion === target.tokenVersion)) {
                this.sessionRecord = null;
            }
            if (this.pendingLogoutRevokeTarget &&
                (!target.origin || this.pendingLogoutRevokeTarget.origin === target.origin) &&
                (!target.coreId || this.pendingLogoutRevokeTarget.coreId === target.coreId) &&
                (!target.sessionId || this.pendingLogoutRevokeTarget.sessionId === target.sessionId) &&
                (typeof target.loginGeneration !== "number" || this.pendingLogoutRevokeTarget.loginGeneration === target.loginGeneration) &&
                (typeof target.tokenVersion !== "number" || this.pendingLogoutRevokeTarget.tokenVersion === target.tokenVersion)) {
                this.pendingLogoutRevokeTarget = null;
            }
            return legacyRes.status === "cleared" ? { status: "cleared" } : { status: "missing" };
        }
        const persisted = disk.record;
        const exactMatch = (!target.origin || persisted.origin === target.origin) &&
            (!target.coreId || persisted.coreId === target.coreId) &&
            (!target.sessionId || persisted.sessionId === target.sessionId) &&
            (typeof target.loginGeneration !== "number" || persisted.loginGeneration === target.loginGeneration) &&
            (typeof target.tokenVersion !== "number" || persisted.tokenVersion === target.tokenVersion);
        if (!exactMatch) {
            return { status: "mismatch" };
        }
        const delMain = this.unlinkFileStrict(this.sessionFilePath);
        if (!delMain.ok) {
            return { status: "delete_failed", reason: delMain.reason };
        }
        const legacyRes = this.clearLegacyIfMatchingUnderRuntimeLock(target);
        if (legacyRes.status === "read_failed" || legacyRes.status === "delete_failed") {
            return legacyRes;
        }
        if (this.sessionRecord && NexBotDesktopDaemon.sameSessionRecord(this.sessionRecord, persisted)) {
            this.sessionRecord = null;
        }
        if (this.pendingLogoutRevokeTarget &&
            NexBotDesktopDaemon.sameSessionRecord(this.pendingLogoutRevokeTarget, persisted)) {
            this.pendingLogoutRevokeTarget = null;
        }
        return { status: "cleared" };
    }
    /** Deletes `session.bin` & matching legacy `connection.bin` after confirmed logout ONLY if disk still belongs to `target` (NEVER touches B, S2.19 / S2.21). */
    deleteSessionIfMatchingUnderRuntimeLock(target) {
        if (!this.runtimeLock?.isHeld()) {
            return { status: "delete_failed", reason: "runtime.lock is not held" };
        }
        const disk = this.readDiskSessionForClear();
        if (disk.status === "read_failed") {
            return { status: "read_failed", reason: disk.reason };
        }
        if (disk.status === "present" && !NexBotDesktopDaemon.sameSessionRecord(disk.record, target)) {
            return { status: "mismatch" };
        }
        if (disk.status === "present") {
            const delMain = this.unlinkFileStrict(this.sessionFilePath);
            if (!delMain.ok)
                return { status: "delete_failed", reason: delMain.reason };
        }
        const legacyRes = this.clearLegacyIfMatchingUnderRuntimeLock(target);
        if (legacyRes.status === "read_failed" || legacyRes.status === "delete_failed") {
            return legacyRes;
        }
        if (disk.status === "missing" && legacyRes.status === "mismatch") {
            return { status: "mismatch" };
        }
        if (this.sessionRecord && NexBotDesktopDaemon.sameSessionRecord(this.sessionRecord, target)) {
            this.sessionRecord = null;
        }
        if (this.pendingLogoutRevokeTarget && NexBotDesktopDaemon.sameSessionRecord(this.pendingLogoutRevokeTarget, target)) {
            this.pendingLogoutRevokeTarget = null;
        }
        return disk.status === "missing" && legacyRes.status === "missing" ? { status: "missing" } : { status: "cleared" };
    }
    resolveSessionClearUnverified(unverified, targetId = "session.bin") {
        for (let i = unverified.length - 1; i >= 0; i -= 1) {
            if (unverified[i]?.kind === "session_clear" && unverified[i]?.id === targetId) {
                unverified.splice(i, 1);
            }
        }
        if (this.carriedLiveUnverified.length > 0) {
            this.carriedLiveUnverified = this.carriedLiveUnverified.filter((c) => !(c.item.kind === "session_clear" && c.item.id === targetId));
        }
    }
    upsertSessionClearUnverified(unverified, reason, targetId = "session.bin") {
        const idx = unverified.findIndex((u) => u.kind === "session_clear" && u.id === targetId);
        if (idx >= 0) {
            unverified[idx] = { kind: "session_clear", id: targetId, reason };
        }
        else {
            unverified.push({ kind: "session_clear", id: targetId, reason });
        }
    }
    /**
     * Reconciles a `runtime.lock`-held disk session clear outcome against `unverified` (and `carriedLiveUnverified`) (S2.21):
     * - `"cleared"` (with optional legacy unlink ok) or `"missing"` -> explicitly removes prior `session_clear`!
     * - `"read_failed"` or `"delete_failed"` -> upserts `session_clear` so caller retains `clearSessionTarget` & `verified: false`!
     * - `"mismatch"` -> NEVER deletes disk file; keeps `session_clear` unverified when a prior failed `session_clear`
     *   already existed (never silently settling a failed clear on identity divergence), while leaving first-time
     *   protective mismatch preservation verified!
     */
    reconcileSessionClearOutcome(unverified, outcome, options) {
        const targetId = options.targetId ?? "session.bin";
        if (outcome.status === "cleared" || outcome.status === "missing") {
            this.resolveSessionClearUnverified(unverified, targetId);
            return { settled: true };
        }
        if (outcome.status === "read_failed" || outcome.status === "delete_failed") {
            this.upsertSessionClearUnverified(unverified, outcome.reason, targetId);
            return { settled: false };
        }
        // `outcome.status === "mismatch"`
        if (options.hadPriorSessionClear) {
            this.upsertSessionClearUnverified(unverified, "session/connection identity mismatch while reconciling prior session_clear", targetId);
            return { settled: false };
        }
        return { settled: true };
    }
    /** Persists `{ ...target, revokeOnly: true }` ONLY if disk is missing or still belongs to `target` (NEVER overwrites B, S2.19). */
    persistRevokeOnlyIfMatchingUnderRuntimeLock(target) {
        if (!this.runtimeLock?.isHeld())
            return false;
        const disk = this.readDiskSessionForClear();
        if (disk.status === "present" && !NexBotDesktopDaemon.sameSessionRecord(disk.record, target)) {
            return false;
        }
        if (disk.status === "read_failed") {
            return false;
        }
        if (this.sessionRecord && !NexBotDesktopDaemon.sameSessionRecord(this.sessionRecord, target)) {
            return false;
        }
        const retryRecord = { ...target, revokeOnly: true };
        this.persistSession(retryRecord);
        this.pendingLogoutRevokeTarget = retryRecord;
        if (this.sessionRecord && NexBotDesktopDaemon.sameSessionRecord(this.sessionRecord, target)) {
            this.sessionRecord = null;
        }
        return true;
    }
    async runCleanupOnly(ledger) {
        if (!this.runtimeLock)
            throw new Error("runtime.lock is required for cleanup-only mode");
        const targetSeq = ledger.commandSeq;
        // Pre-stop conditional check BEFORE freezing acceptingWork or touching runtime/tasks (S2.09)!
        const superseded = this.isStopConditionSuperseded(ledger.stopCondition, true);
        if (superseded.superseded && superseded.session) {
            const cancelled = await this.locks.cancelSupersededConditionalStop(this.runtimeLock, {
                expectedCommandSeq: targetSeq,
                loginGeneration: superseded.session.loginGeneration,
                tokenVersion: superseded.session.tokenVersion,
                reason: "cleanup_only_stale_conditional_stop_cancelled",
            });
            if (cancelled.cancelled) {
                return {
                    stage: "skipped_session_mismatch",
                    verified: false,
                    skipped: true,
                    reason: "session_mismatch",
                    commandSeq: cancelled.ledger.commandSeq,
                    unverifiedTargets: [],
                    ledger: cancelled.ledger,
                    session: this.getSessionSnapshot(),
                };
            }
            ledger = cancelled.ledger;
        }
        const effectiveTargetSeq = ledger.commandSeq;
        this.acceptingWork = false;
        this.pendingLedgerVersionSync = null;
        const inProg = await this.locks.recordCleanupProgress(this.runtimeLock, effectiveTargetSeq, {
            phase: "in_progress",
            reason: "cleanup_only_started",
        });
        if (inProg.superseded && !isStopDesired(inProg.ledger)) {
            this.acceptingWork = true;
            return {
                stage: "skipped_session_mismatch",
                verified: false,
                skipped: true,
                reason: "superseded_by_active_state",
                commandSeq: inProg.ledger.commandSeq,
                unverifiedTargets: [],
                ledger: inProg.ledger,
                session: this.getSessionSnapshot(),
            };
        }
        const effectiveLedger = inProg.ledger;
        const { unverified } = await this.verifyPersistedScopeCleanup(effectiveLedger);
        const hadPriorSessionClear = effectiveLedger.unverifiedTargets.some((u) => u.kind === "session_clear" && u.id === "session.bin");
        // Perform conditional self-revoke on logout if we have an authenticated session + local binding credentialId.
        let revoked;
        let revokeStatus;
        let failedRevokeDeviceIds;
        let failedRevokeReasons;
        let logoutClearSessionTarget = null;
        if (effectiveLedger.targetStopState === "logged_out") {
            const diskSession = this.readDiskSessionForClear();
            const legacyDisk = diskSession.status === "missing" ? this.readLegacyConnectionForClear() : null;
            const legacyMatchesClearTarget = legacyDisk?.status === "present" &&
                (!effectiveLedger.clearSessionTarget ||
                    effectiveLedger.clearSessionTarget.mode === "all" ||
                    NexBotDesktopDaemon.legacyMatchesTarget(legacyDisk.record, effectiveLedger.clearSessionTarget));
            const session = diskSession.status === "present"
                ? diskSession.record
                : legacyMatchesClearTarget && legacyDisk?.status === "present"
                    ? this.legacyRecordToReadOnlySession(legacyDisk.record)
                    : null;
            const condMatchesSession = session !== null &&
                (!effectiveLedger.stopCondition ||
                    ((!effectiveLedger.stopCondition.origin || session.origin === effectiveLedger.stopCondition.origin) &&
                        (!effectiveLedger.stopCondition.coreId || session.coreId === effectiveLedger.stopCondition.coreId) &&
                        (!effectiveLedger.stopCondition.sessionId || session.sessionId === effectiveLedger.stopCondition.sessionId) &&
                        session.loginGeneration <= effectiveLedger.stopCondition.loginGeneration &&
                        (session.loginGeneration < effectiveLedger.stopCondition.loginGeneration ||
                            session.tokenVersion <= effectiveLedger.stopCondition.tokenVersion)));
            if (session && condMatchesSession) {
                this.noteSessionVersion(session.loginGeneration, session.tokenVersion);
                const revokeOutcome = await this.reconcileLogoutRevocation(session);
                revoked = revokeOutcome.allConfirmed;
                revokeStatus = revokeOutcome.status;
                failedRevokeDeviceIds = revokeOutcome.failedDeviceIds;
                failedRevokeReasons = revokeOutcome.failedReasons;
                const exactClearTarget = effectiveLedger.clearSessionTarget ?? {
                    mode: "matching",
                    origin: session.origin,
                    coreId: session.coreId,
                    sessionId: session.sessionId,
                    loginGeneration: session.loginGeneration,
                    tokenVersion: session.tokenVersion,
                };
                if (revokeOutcome.allConfirmed) {
                    const delRes = effectiveLedger.clearSessionTarget
                        ? this.applyClearSessionTargetUnderRuntimeLock(effectiveLedger.clearSessionTarget)
                        : this.deleteSessionIfMatchingUnderRuntimeLock(session);
                    const reconciled = this.reconcileSessionClearOutcome(unverified, delRes, {
                        hadPriorSessionClear,
                    });
                    if (!reconciled.settled) {
                        logoutClearSessionTarget = exactClearTarget;
                    }
                }
                else {
                    // Retain strictly as `revokeOnly: true` ONLY if `session.bin` already existed and still belongs to `session` (S2.19 / S2.21).
                    if (diskSession.status === "present") {
                        this.persistRevokeOnlyIfMatchingUnderRuntimeLock(session);
                    }
                    if (effectiveLedger.clearSessionTarget || hadPriorSessionClear) {
                        logoutClearSessionTarget = effectiveLedger.clearSessionTarget ?? exactClearTarget;
                        this.upsertSessionClearUnverified(unverified, "awaiting confirmed remote revoke before clearing session.bin");
                    }
                }
            }
            else if (diskSession.status === "read_failed") {
                revoked = false;
                revokeStatus = "unconfirmed";
                failedRevokeDeviceIds = ["session.bin"];
                failedRevokeReasons = { "session.bin": diskSession.reason };
                this.upsertSessionClearUnverified(unverified, diskSession.reason);
                logoutClearSessionTarget = effectiveLedger.clearSessionTarget ?? null;
            }
            else if (legacyDisk?.status === "read_failed") {
                revoked = false;
                revokeStatus = "unconfirmed";
                failedRevokeDeviceIds = ["connection.bin"];
                failedRevokeReasons = { "connection.bin": legacyDisk.reason };
                this.upsertSessionClearUnverified(unverified, legacyDisk.reason);
                logoutClearSessionTarget = effectiveLedger.clearSessionTarget ?? null;
            }
            else {
                // Without a matching session token, NEVER report `revoked: true` if pending revokes or local bindings remain unconfirmed or unreadable (S2.19 / R5.01)!
                const pendingRead = this.readPendingRevokesStrict();
                const discovered = this.discoverNodeDirectories();
                const existingBindings = discovered.filter((d) => Boolean(d.deviceId || d.unreadableBinding || d.symlinkRejected));
                if (!pendingRead.ok || pendingRead.entries.length > 0 || existingBindings.length > 0) {
                    revoked = false;
                    revokeStatus = "unconfirmed";
                    failedRevokeDeviceIds = Array.from(new Set([
                        ...(!pendingRead.ok ? ["pending-revokes"] : pendingRead.entries.map((e) => e.deviceId)),
                        ...existingBindings.map((d) => d.deviceId || path.basename(path.dirname(d.nodeDir)) || "binding").filter(Boolean),
                    ]));
                    failedRevokeReasons = Object.fromEntries(failedRevokeDeviceIds.map((id) => [
                        id,
                        id === "pending-revokes" && !pendingRead.ok ? pendingRead.error : "no_session_for_remote_revoke",
                    ]));
                }
                else {
                    revoked = true;
                    revokeStatus = "confirmed";
                    failedRevokeDeviceIds = [];
                    failedRevokeReasons = {};
                }
                // Reconcile any persisted `clearSessionTarget` carried from an earlier logout `session.bin` / `connection.bin` unlink failure (S2.21)!
                if (effectiveLedger.clearSessionTarget) {
                    const clearRes = this.applyClearSessionTargetUnderRuntimeLock(effectiveLedger.clearSessionTarget);
                    const reconciled = this.reconcileSessionClearOutcome(unverified, clearRes, {
                        hadPriorSessionClear,
                    });
                    if (!reconciled.settled) {
                        logoutClearSessionTarget = effectiveLedger.clearSessionTarget;
                    }
                }
            }
        }
        else if (effectiveLedger.clearSessionTarget) {
            const clearRes = this.applyClearSessionTargetUnderRuntimeLock(effectiveLedger.clearSessionTarget);
            this.reconcileSessionClearOutcome(unverified, clearRes, {
                hadPriorSessionClear,
            });
        }
        const verified = unverified.length === 0 && !this.dbCloseUnverified;
        const recorded = await this.locks.recordCleanupProgress(this.runtimeLock, effectiveTargetSeq, {
            phase: verified ? "verified" : "partial_unknown",
            unverifiedTargets: unverified,
            ...(!verified && logoutClearSessionTarget ? { clearSessionTarget: logoutClearSessionTarget } : {}),
            reason: verified ? "cleanup_only_verified" : "cleanup_only_partial_unknown",
        });
        return {
            stage: recorded.stage,
            verified: verified && !recorded.superseded,
            commandSeq: effectiveTargetSeq,
            unverifiedTargets: unverified,
            ledger: recorded.ledger,
            session: this.getSessionSnapshot(),
            ...(revoked !== undefined
                ? {
                    revoked,
                    revokeStatus,
                    failedRevokeDeviceIds,
                    ...(failedRevokeReasons && Object.keys(failedRevokeReasons).length > 0 ? { failedRevokeReasons } : {}),
                }
                : {}),
        };
    }
    discoverNodeDirectories() {
        const out = [];
        let devicesStat;
        try {
            devicesStat = lstatSync(this.devicesDir);
        }
        catch (error) {
            if (error?.code === "ENOENT")
                return out;
            out.push({
                nodeDir: this.devicesDir,
                nodeDirExists: false,
                scopeKeyHint: null,
                origin: null,
                workspaceCoreId: null,
                deviceId: null,
                sessionId: null,
                unreadableBinding: true,
                hasLocalState: true,
                symlinkRejected: false,
            });
            return out;
        }
        if (devicesStat.isSymbolicLink() || !devicesStat.isDirectory()) {
            out.push({
                nodeDir: this.devicesDir,
                nodeDirExists: false,
                scopeKeyHint: null,
                origin: null,
                workspaceCoreId: null,
                deviceId: null,
                sessionId: null,
                unreadableBinding: true,
                hasLocalState: true,
                symlinkRejected: devicesStat.isSymbolicLink(),
            });
            return out;
        }
        let dirEntries;
        try {
            dirEntries = readdirSync(this.devicesDir);
        }
        catch {
            out.push({
                nodeDir: this.devicesDir,
                nodeDirExists: false,
                scopeKeyHint: null,
                origin: null,
                workspaceCoreId: null,
                deviceId: null,
                sessionId: null,
                unreadableBinding: true,
                hasLocalState: true,
                symlinkRejected: false,
            });
            return out;
        }
        for (const entry of dirEntries) {
            const folder = path.join(this.devicesDir, entry);
            let folderStat;
            try {
                folderStat = lstatSync(folder);
            }
            catch {
                continue;
            }
            if (folderStat.isSymbolicLink()) {
                out.push({
                    nodeDir: folder,
                    nodeDirExists: false,
                    scopeKeyHint: null,
                    origin: null,
                    workspaceCoreId: null,
                    deviceId: null,
                    sessionId: null,
                    unreadableBinding: true,
                    hasLocalState: true,
                    symlinkRejected: true,
                });
                continue;
            }
            if (!folderStat.isDirectory())
                continue;
            const nodeDir = path.join(folder, "node");
            try {
                assertWorkspaceDbPathsSafe(this.profileDir, folder);
            }
            catch {
                out.push({
                    nodeDir,
                    nodeDirExists: false,
                    scopeKeyHint: null,
                    origin: null,
                    workspaceCoreId: null,
                    deviceId: null,
                    sessionId: null,
                    unreadableBinding: true,
                    hasLocalState: true,
                    symlinkRejected: true,
                });
                continue;
            }
            const nodeDirExists = existsSync(nodeDir);
            const bindingPath = path.join(folder, "binding.bin");
            const bindingExists = existsSync(bindingPath);
            if (!nodeDirExists && !bindingExists)
                continue;
            const binding = this.decryptRead(bindingPath);
            const unreadableBinding = bindingExists && binding === null;
            const hasLocalState = nodeDirExists && (existsSync(path.join(nodeDir, "cli-agents.db")) || existsSync(path.join(nodeDir, "node.db")));
            let origin = binding?.origin ?? null;
            let workspaceCoreId = binding?.workspaceCoreId ?? null;
            let deviceId = binding?.deviceId ?? null;
            if (!origin || !workspaceCoreId || !deviceId) {
                const nodeDbPath = path.join(nodeDir, "node.db");
                if (nodeDirExists && existsSync(nodeDbPath)) {
                    let db = null;
                    try {
                        db = new DatabaseSync(nodeDbPath, { readOnly: true });
                        const row = db
                            .prepare("SELECT core_origin, core_id, device_id FROM node_bindings ORDER BY CASE WHEN status = 'active' THEN 0 ELSE 1 END, created_at DESC LIMIT 1")
                            .get();
                        if (row) {
                            if (!origin && typeof row.core_origin === "string" && row.core_origin)
                                origin = row.core_origin;
                            if (!workspaceCoreId && typeof row.core_id === "string" && row.core_id)
                                workspaceCoreId = row.core_id;
                            if (!deviceId && typeof row.device_id === "string" && row.device_id)
                                deviceId = row.device_id;
                        }
                    }
                    catch {
                        // unreadable legacy DB — keep null so caller treats scope as unverifiable
                    }
                    finally {
                        try {
                            db?.close();
                        }
                        catch { /* ignore */ }
                    }
                }
            }
            out.push({
                nodeDir,
                nodeDirExists,
                scopeKeyHint: binding?.scopeKey ?? null,
                origin,
                workspaceCoreId,
                deviceId,
                sessionId: binding?.sessionId ?? null,
                unreadableBinding,
                hasLocalState,
                symlinkRejected: false,
            });
        }
        return out;
    }
    pendingRevokeKey(e) {
        return `${e.origin}\0${e.deviceId}\0${e.expectedCredentialId ?? ""}`;
    }
    /**
     * Strict reader for `pending-revokes.json` (R5.01):
     * - ONLY `ENOENT` returns `{ ok: true, entries: [] }`.
     * - Symlink, non-file, read error, corrupt JSON, non-array, or invalid item returns `{ ok: false, error }`
     *   and NEVER silently coerces to `[]`!
     */
    readPendingRevokesStrict() {
        const file = this.pendingRevokesPath;
        try {
            assertPathContainedNoSymlink(this.profileDir, file);
        }
        catch (error) {
            return { ok: false, error: error instanceof Error ? error.message : String(error) };
        }
        let st;
        try {
            st = lstatSync(file);
        }
        catch (error) {
            if (error?.code === "ENOENT") {
                return { ok: true, entries: [] };
            }
            return { ok: false, error: error instanceof Error ? error.message : String(error) };
        }
        if (st.isSymbolicLink() || !st.isFile()) {
            return { ok: false, error: "pending-revokes.json is a symlink or non-file" };
        }
        let raw;
        try {
            raw = readFileSync(file, "utf8");
        }
        catch (error) {
            return { ok: false, error: error instanceof Error ? error.message : String(error) };
        }
        let parsed;
        try {
            parsed = JSON.parse(raw);
        }
        catch (error) {
            return {
                ok: false,
                error: `corrupt pending-revokes.json: ${error instanceof Error ? error.message : String(error)}`,
            };
        }
        if (!Array.isArray(parsed)) {
            return { ok: false, error: "pending-revokes.json must be a JSON array" };
        }
        const entries = [];
        for (const e of parsed) {
            if (!e ||
                typeof e !== "object" ||
                Array.isArray(e) ||
                typeof e.origin !== "string" ||
                typeof e.deviceId !== "string") {
                return { ok: false, error: "pending-revokes.json contains an invalid entry" };
            }
            entries.push(e);
        }
        return { ok: true, entries };
    }
    writePendingRevokesStrict(list) {
        const file = this.pendingRevokesPath;
        try {
            assertPathContainedNoSymlink(this.profileDir, file);
            if (list.length === 0) {
                try {
                    this.unlinkFileFn(file);
                }
                catch (error) {
                    if (error?.code !== "ENOENT") {
                        throw error;
                    }
                }
            }
            else {
                // NEVER truncate unconfirmed pending revokes by count (S2.19)!
                atomicWriteBuffer(file, Buffer.from(JSON.stringify(list, null, 2), "utf8"));
            }
            return { ok: true };
        }
        catch (error) {
            return { ok: false, error: error instanceof Error ? error.message : String(error) };
        }
    }
    async recordPendingRevoke(item) {
        try {
            return await this.locks.withControlLock(() => {
                const readRes = this.readPendingRevokesStrict();
                if (!readRes.ok) {
                    // NEVER overwrite or wipe a corrupt/unreadable pending-revokes.json (R5.01)!
                    return { ok: false, error: readRes.error };
                }
                const list = readRes.entries;
                if (!list.some((e) => e.origin === item.origin && e.deviceId === item.deviceId && e.expectedCredentialId === item.expectedCredentialId)) {
                    list.push({ ...item, recordedAt: this.nowFn() });
                }
                return this.writePendingRevokesStrict(list);
            });
        }
        catch (error) {
            return { ok: false, error: error instanceof Error ? error.message : String(error) };
        }
    }
    /**
     * Consumes persisted conditional pending revokes (`pending-revokes.json`) on authenticated startup/tick/logout (S2.19 / R5.01).
     * STRICTLY requires `expectedCredentialId` and matching `(origin, coreId)` so another account's pending revoke
     * or a newer pairing for the same deviceId is NEVER touched, merges deletions under `control.lock`, and NEVER
     * falls back to an empty list or deletes the file when re-reading or locking fails!
     */
    async flushPendingRevokes(session) {
        const initialRead = this.readPendingRevokesStrict();
        const settledKeys = new Set();
        if (!initialRead.ok) {
            return { ok: false, settledKeys, error: initialRead.error };
        }
        const snapshot = initialRead.entries;
        if (snapshot.length === 0)
            return { ok: true, settledKeys };
        for (const entry of snapshot) {
            if (entry.origin !== session.origin || !entry.expectedCredentialId)
                continue;
            if (entry.coreId && entry.coreId !== session.coreId)
                continue;
            try {
                const res = await this.requestFn(session.origin, "/api/devices/revoke", {
                    id: entry.deviceId,
                    selfRevoke: true,
                    expectedCredentialId: entry.expectedCredentialId,
                }, session.token);
                const settled = res?.revoked === true ||
                    res?.reason === "already_revoked" ||
                    res?.reason === "credential_mismatch";
                if (settled) {
                    settledKeys.add(this.pendingRevokeKey(entry));
                }
            }
            catch {
                // Keep entry for next retry
            }
        }
        if (settledKeys.size === 0)
            return { ok: true, settledKeys };
        try {
            const mergeRes = await this.locks.withControlLock(() => {
                const latestRead = this.readPendingRevokesStrict();
                if (!latestRead.ok) {
                    // CRITICAL (R5.01): NEVER fall back to [] or unlink the file when re-read fails under control.lock!
                    return { ok: false, error: latestRead.error };
                }
                const remaining = latestRead.entries.filter((entry) => !settledKeys.has(this.pendingRevokeKey(entry)));
                return this.writePendingRevokesStrict(remaining);
            });
            if (!mergeRes.ok) {
                return { ok: false, settledKeys, error: mergeRes.error };
            }
            return { ok: true, settledKeys };
        }
        catch (error) {
            return {
                ok: false,
                settledKeys,
                error: error instanceof Error ? error.message : String(error),
            };
        }
    }
    async reconcileLogoutRevocation(session) {
        const revokeRes = await this.revokeBindingsConditionally(session);
        const flushed = await this.flushPendingRevokes(session);
        // Reconcile same-round replay consistently ONLY when `flushPendingRevokes` durably persisted its merge (`flushed.ok`, R4.03 / R5.01)!
        const unresolvedFailures = revokeRes.failedItems.filter((f) => !(flushed.ok && f.pendingKey && flushed.settledKeys.has(f.pendingKey)));
        const pendingRead = this.readPendingRevokesStrict();
        const remainingPending = pendingRead.ok
            ? pendingRead.entries.filter((e) => e.origin === session.origin && (!e.coreId || e.coreId === session.coreId))
            : [];
        const failedDeviceIds = Array.from(new Set([
            ...unresolvedFailures.map((f) => f.deviceId),
            ...remainingPending.map((e) => e.deviceId),
            ...(!flushed.ok || !pendingRead.ok ? ["pending-revokes"] : []),
        ]));
        const failedReasons = {};
        for (const f of unresolvedFailures) {
            failedReasons[f.deviceId] = f.reason;
        }
        for (const p of remainingPending) {
            if (!failedReasons[p.deviceId])
                failedReasons[p.deviceId] = "pending_revoke_unconfirmed";
        }
        if (!flushed.ok) {
            failedReasons["pending-revokes"] = flushed.error ?? "pending_revokes_flush_failed";
        }
        else if (!pendingRead.ok) {
            failedReasons["pending-revokes"] = pendingRead.error;
        }
        const allConfirmed = flushed.ok && pendingRead.ok && failedDeviceIds.length === 0;
        const status = !allConfirmed
            ? "unconfirmed"
            : revokeRes.sawAlreadyInvalid
                ? "credential_already_invalid"
                : "confirmed";
        return { allConfirmed, status, failedDeviceIds, failedReasons };
    }
    async revokeBindingsConditionally(session) {
        const failedDeviceIds = [];
        const failedReasons = {};
        const failedItems = [];
        let sawAlreadyInvalid = false;
        let devicesStat;
        try {
            devicesStat = lstatSync(this.devicesDir);
        }
        catch (error) {
            if (error?.code === "ENOENT") {
                return { allConfirmed: true, sawAlreadyInvalid: false, status: "confirmed", failedDeviceIds, failedReasons, failedItems };
            }
            const reason = error instanceof Error ? error.message : String(error);
            failedDeviceIds.push("devices_dir");
            failedReasons["devices_dir"] = reason;
            failedItems.push({ deviceId: "devices_dir", reason });
            return { allConfirmed: false, sawAlreadyInvalid: false, status: "unconfirmed", failedDeviceIds, failedReasons, failedItems };
        }
        if (devicesStat.isSymbolicLink() || !devicesStat.isDirectory()) {
            const reason = "devices directory is a symlink or non-directory";
            failedDeviceIds.push("devices_dir");
            failedReasons["devices_dir"] = reason;
            failedItems.push({ deviceId: "devices_dir", reason });
            return { allConfirmed: false, sawAlreadyInvalid: false, status: "unconfirmed", failedDeviceIds, failedReasons, failedItems };
        }
        let entries;
        try {
            entries = readdirSync(this.devicesDir);
        }
        catch (error) {
            const reason = error instanceof Error ? error.message : String(error);
            failedDeviceIds.push("devices_dir");
            failedReasons["devices_dir"] = reason;
            failedItems.push({ deviceId: "devices_dir", reason });
            return { allConfirmed: false, sawAlreadyInvalid: false, status: "unconfirmed", failedDeviceIds, failedReasons, failedItems };
        }
        for (const entry of entries) {
            const folderPath = path.join(this.devicesDir, entry);
            let folderStat;
            try {
                folderStat = lstatSync(folderPath);
            }
            catch (error) {
                if (error?.code === "ENOENT")
                    continue;
                const reason = error instanceof Error ? error.message : String(error);
                failedDeviceIds.push(entry);
                failedReasons[entry] = reason;
                failedItems.push({ deviceId: entry, reason });
                continue;
            }
            if (folderStat.isSymbolicLink()) {
                failedDeviceIds.push(entry);
                failedReasons[entry] = "symlink_workspace_dir";
                failedItems.push({ deviceId: entry, reason: "symlink_workspace_dir" });
                continue;
            }
            if (!folderStat.isDirectory())
                continue;
            const bindingPath = path.join(folderPath, "binding.bin");
            let bindingStat;
            try {
                bindingStat = lstatSync(bindingPath);
            }
            catch (error) {
                if (error?.code === "ENOENT")
                    continue;
                const reason = error instanceof Error ? error.message : String(error);
                failedDeviceIds.push(entry);
                failedReasons[entry] = reason;
                failedItems.push({ deviceId: entry, reason });
                continue;
            }
            if (bindingStat.isSymbolicLink() || !bindingStat.isFile()) {
                failedDeviceIds.push(entry);
                failedReasons[entry] = "unreadable_binding";
                failedItems.push({ deviceId: entry, reason: "unreadable_binding" });
                continue;
            }
            const binding = this.decryptRead(bindingPath);
            if (!binding?.deviceId) {
                // An existing `binding.bin` that fails decrypt/JSON/schema MUST fail closed — NEVER silently skip (R5.01)!
                failedDeviceIds.push(entry);
                failedReasons[entry] = "unreadable_binding";
                failedItems.push({ deviceId: entry, reason: "unreadable_binding" });
                continue;
            }
            if (binding.origin && binding.origin !== session.origin)
                continue;
            if (binding.sessionId && binding.sessionId !== session.sessionId)
                continue;
            if (!binding.credentialId && !binding.token) {
                // Missing credential proof cannot be confirmed revoked without risking unconditional revocation (S2.19).
                failedDeviceIds.push(binding.deviceId);
                failedReasons[binding.deviceId] = "missing_credential_proof";
                failedItems.push({ deviceId: binding.deviceId, reason: "missing_credential_proof" });
                continue;
            }
            try {
                const res = await this.requestFn(session.origin, "/api/devices/revoke", {
                    id: binding.deviceId,
                    selfRevoke: true,
                    ...(binding.credentialId ? { expectedCredentialId: binding.credentialId } : { deviceToken: binding.token }),
                }, session.token);
                if (res?.revoked === true) {
                    continue;
                }
                if (res?.reason === "already_revoked" || res?.reason === "credential_mismatch") {
                    sawAlreadyInvalid = true;
                    continue;
                }
                // HTTP 200 with `revoked: false` (e.g. `proof_required` / unknown reason) is NOT confirmed revoked (S2.19)!
                const reason = typeof res?.reason === "string" && res.reason ? res.reason : "revoke_unconfirmed";
                failedDeviceIds.push(binding.deviceId);
                failedReasons[binding.deviceId] = reason;
                let pendingKey;
                if (binding.credentialId) {
                    const item = {
                        origin: session.origin,
                        deviceId: binding.deviceId,
                        expectedCredentialId: binding.credentialId,
                        coreId: session.coreId,
                        sessionId: session.sessionId,
                        loginGeneration: session.loginGeneration,
                    };
                    const recRes = await this.recordPendingRevoke(item);
                    if (recRes.ok) {
                        pendingKey = this.pendingRevokeKey(item);
                    }
                    else {
                        failedReasons[binding.deviceId] = `${reason} (pending_record_failed: ${recRes.error})`;
                    }
                }
                failedItems.push({ deviceId: binding.deviceId, reason: failedReasons[binding.deviceId], ...(pendingKey ? { pendingKey } : {}) });
            }
            catch (error) {
                const reason = error instanceof Error ? error.message : String(error);
                failedDeviceIds.push(binding.deviceId);
                failedReasons[binding.deviceId] = reason;
                let pendingKey;
                // Record durable non-secret pending revoke so failure is observable and retried conditionally (S2.19 / R5.01).
                if (binding.credentialId) {
                    const item = {
                        origin: session.origin,
                        deviceId: binding.deviceId,
                        expectedCredentialId: binding.credentialId,
                        coreId: session.coreId,
                        sessionId: session.sessionId,
                        loginGeneration: session.loginGeneration,
                    };
                    const recRes = await this.recordPendingRevoke(item);
                    if (recRes.ok) {
                        pendingKey = this.pendingRevokeKey(item);
                    }
                    else {
                        failedReasons[binding.deviceId] = `${reason} (pending_record_failed: ${recRes.error})`;
                    }
                }
                failedItems.push({ deviceId: binding.deviceId, reason: failedReasons[binding.deviceId], ...(pendingKey ? { pendingKey } : {}) });
            }
        }
        const allConfirmed = failedDeviceIds.length === 0;
        const status = !allConfirmed ? "unconfirmed" : sawAlreadyInvalid ? "credential_already_invalid" : "confirmed";
        return { allConfirmed, sawAlreadyInvalid, status, failedDeviceIds, failedReasons, failedItems };
    }
    // -- Authoritative session persistence & single refresher (R05 / S2.17) -------------------
    inspectAuthoritativeSessionFile() {
        try {
            const st = lstatSync(this.sessionFilePath);
            return !st.isSymbolicLink() && st.isFile() ? "present" : "unreadable";
        }
        catch (error) {
            return error?.code === "ENOENT" ? "missing" : "unreadable";
        }
    }
    loadPersistedSession(options = {}) {
        // Once `daemon/session.bin` exists OR cannot be safely inspected (`unreadable`), NEVER fall back to `connection.bin` (S2.17)!
        const authFileStatus = this.inspectAuthoritativeSessionFile();
        if (authFileStatus === "unreadable")
            return null;
        if (authFileStatus === "present") {
            const direct = this.decryptRead(this.sessionFilePath);
            if (direct &&
                direct.version === 1 &&
                typeof direct.loginGeneration === "number" &&
                Number.isInteger(direct.loginGeneration) &&
                direct.loginGeneration >= 1 &&
                typeof direct.tokenVersion === "number" &&
                Number.isInteger(direct.tokenVersion) &&
                direct.tokenVersion >= 1 &&
                typeof direct.token === "string" &&
                direct.token &&
                typeof direct.origin === "string" &&
                (!this.options.fixtureMode || isPrivateOrigin(direct.origin)) &&
                typeof direct.sessionId === "string" &&
                typeof direct.coreId === "string" &&
                typeof direct.expiresAt === "number" &&
                direct.expiresAt > this.nowFn()) {
                // Retry-only logout credentials MUST NEVER be revived for active use or `resume_active` (S2.19)!
                if (!options.includeRevokeOnly && direct.revokeOnly === true) {
                    return null;
                }
                // Reject older-generation OR same-generation older-tokenVersion credentials left behind by a crash (S2.16)!
                if (typeof options.minLoginGeneration === "number" && options.minLoginGeneration > 0) {
                    if (direct.loginGeneration < options.minLoginGeneration) {
                        return null;
                    }
                    if (direct.loginGeneration === options.minLoginGeneration &&
                        typeof options.minTokenVersion === "number" &&
                        options.minTokenVersion > 0 &&
                        direct.tokenVersion < options.minTokenVersion) {
                        return null;
                    }
                }
                return direct;
            }
            return null;
        }
        // One-time import from legacy `connection.bin` (never revives expired logins or non-private fixture origins, S2.17 / S2.32).
        const legacy = this.decryptRead(this.legacyConnectionPath);
        if (legacy &&
            typeof legacy.token === "string" &&
            legacy.token &&
            typeof legacy.origin === "string" &&
            (!this.options.fixtureMode || isPrivateOrigin(legacy.origin)) &&
            typeof legacy.sessionId === "string" &&
            typeof legacy.coreId === "string" &&
            typeof legacy.expiresAt === "number" &&
            legacy.expiresAt > this.nowFn()) {
            const ledgerRes = this.locks.tryReadDesiredState();
            if (!ledgerRes.ok)
                return null;
            const baseGen = ledgerRes.ledger.loginGeneration;
            const baseVer = ledgerRes.ledger.tokenVersion ?? 0;
            const optGen = typeof options.minLoginGeneration === "number" ? options.minLoginGeneration : 0;
            const optVer = typeof options.minTokenVersion === "number" ? options.minTokenVersion : 0;
            const requiredGen = Math.max(baseGen, optGen);
            const requiredVer = requiredGen === baseGen && requiredGen === optGen
                ? Math.max(baseVer, optVer)
                : requiredGen === optGen
                    ? optVer
                    : baseVer;
            const legacyGen = typeof legacy.loginGeneration === "number" && Number.isInteger(legacy.loginGeneration) && legacy.loginGeneration >= 1
                ? legacy.loginGeneration
                : 0;
            const legacyVer = typeof legacy.tokenVersion === "number" && Number.isInteger(legacy.tokenVersion) && legacy.tokenVersion >= 1
                ? legacy.tokenVersion
                : 1;
            let migratedGen;
            if (requiredGen === 0) {
                // True first-time migration before any authoritative ledger generation history exists.
                migratedGen = Math.max(1, legacyGen);
            }
            else {
                // CRITICAL (S2.16): Once authoritative version history exists (`requiredGen > 0`), NEVER elevate an
                // unversioned or older `connection.bin` to `baseGen`! Require explicit provenance matching the floor.
                if (legacyGen < requiredGen)
                    return null;
                if (legacyGen === requiredGen && requiredVer > 0 && legacyVer < requiredVer)
                    return null;
                migratedGen = legacyGen;
            }
            const migrated = {
                version: 1,
                loginGeneration: migratedGen,
                tokenVersion: legacyVer,
                sessionId: legacy.sessionId,
                coreId: legacy.coreId,
                origin: legacy.origin,
                name: typeof legacy.name === "string" && legacy.name ? legacy.name : os.hostname() || "此电脑",
                ...(typeof legacy.account === "string" ? { account: legacy.account } : {}),
                token: legacy.token,
                expiresAt: legacy.expiresAt,
                refreshCeiling: 0,
                updatedAt: this.nowFn(),
            };
            this.encryptWrite(this.sessionFilePath, migrated);
            return migrated;
        }
        return null;
    }
    /** Sole atomic write to `daemon/session.bin` (no dual-write race with legacy `connection.bin`, S2.17). */
    persistSession(record) {
        this.encryptWrite(this.sessionFilePath, record);
    }
    deletePersistedSession() {
        for (const file of [this.sessionFilePath, this.legacyConnectionPath]) {
            try {
                if (existsSync(file))
                    this.unlinkFileFn(file);
            }
            catch { /* ignore */ }
        }
    }
    peekHasPersistedSession() {
        const ledgerRes = this.locks.tryReadDesiredState();
        if (!ledgerRes.ok)
            return false;
        const minGen = ledgerRes.ledger.loginGeneration;
        const minVer = ledgerRes.ledger.tokenVersion ?? 0;
        if (this.sessionRecord &&
            this.sessionRecord.revokeOnly !== true &&
            this.sessionRecord.expiresAt > this.nowFn() &&
            (minGen <= 0 ||
                this.sessionRecord.loginGeneration > minGen ||
                (this.sessionRecord.loginGeneration === minGen && this.sessionRecord.tokenVersion >= minVer))) {
            return true;
        }
        return this.loadPersistedSession({ minLoginGeneration: minGen, minTokenVersion: minVer }) !== null;
    }
    noteSessionVersion(loginGeneration, tokenVersion) {
        if (!Number.isInteger(loginGeneration) || loginGeneration < 0)
            return;
        const normalizedVer = Number.isInteger(tokenVersion) && tokenVersion >= 0 ? tokenVersion : 0;
        if (loginGeneration > this.lastSessionVersion.loginGeneration ||
            (loginGeneration === this.lastSessionVersion.loginGeneration &&
                normalizedVer > this.lastSessionVersion.tokenVersion)) {
            this.lastSessionVersion = { loginGeneration, tokenVersion: normalizedVer };
        }
    }
    resolveMonotonicVersion(rec, ledger) {
        const candidates = [this.lastSessionVersion];
        if (rec) {
            candidates.push({ loginGeneration: rec.loginGeneration, tokenVersion: rec.tokenVersion });
        }
        if (ledger) {
            candidates.push({
                loginGeneration: ledger.loginGeneration,
                tokenVersion: ledger.tokenVersion ?? 0,
            });
        }
        let best = { loginGeneration: 0, tokenVersion: 0 };
        for (const c of candidates) {
            if (c.loginGeneration > best.loginGeneration ||
                (c.loginGeneration === best.loginGeneration && c.tokenVersion > best.tokenVersion)) {
                best = { loginGeneration: c.loginGeneration, tokenVersion: c.tokenVersion };
            }
        }
        return best;
    }
    getSessionSnapshot() {
        const rec = this.sessionRecord;
        const authStatus = this.inspectAuthoritativeSessionFile();
        const hasAuthFile = authStatus !== "missing";
        if (!rec || this.sessionState !== "active") {
            const ledgerRes = this.locks.tryReadDesiredState();
            // Preserve exact ordered-pair `(loginGeneration, tokenVersion)` on `logged_out`/`invalidated`/`stopped`
            // so GUI's monotonic snapshot guard accepts verified logout instead of rejecting `tokenVersion: 0` (R6.02)!
            const best = this.resolveMonotonicVersion(rec, ledgerRes.ok ? ledgerRes.ledger : null);
            return {
                state: this.sessionState,
                loginGeneration: best.loginGeneration,
                tokenVersion: best.tokenVersion,
                refreshing: this.refreshInFlight !== null,
                hasAuthoritativeSessionFile: hasAuthFile,
                authoritativeSessionStatus: authStatus,
                hasPersistedSession: this.sessionState === "stopped" ? this.peekHasPersistedSession() : false,
                ...(this.sessionInvalidReason ? { reason: this.sessionInvalidReason } : {}),
            };
        }
        return {
            state: "active",
            loginGeneration: rec.loginGeneration,
            tokenVersion: rec.tokenVersion,
            refreshing: this.refreshInFlight !== null,
            hasAuthoritativeSessionFile: hasAuthFile,
            authoritativeSessionStatus: authStatus,
            hasPersistedSession: true,
            sessionId: rec.sessionId,
            coreId: rec.coreId,
            origin: rec.origin,
            name: rec.name,
            token: rec.token,
            expiresAt: rec.expiresAt,
        };
    }
    broadcastSessionChanged() {
        if (!this.ipc)
            return;
        const snap = this.getSessionSnapshot();
        this.ipc.broadcast("sessionChanged", snap, (conn) => conn.tier === "gui_trusted" && this.subscribedGui.has(conn.id));
    }
    /** Sole `/api/auth/refresh` executor for the entire desktop client (R05). */
    async refreshSessionIfNeeded(force = false) {
        if (this.refreshInFlight) {
            await this.refreshInFlight;
            return;
        }
        const current = this.sessionRecord;
        if (!current || this.sessionState !== "active" || this.closed || !this.acceptingWork)
            return;
        const nowMs = this.nowFn();
        if (!force) {
            if (current.expiresAt - nowMs > DAEMON_REFRESH_LEAD_MS)
                return;
            if (current.refreshCeiling > 0 && current.expiresAt <= current.refreshCeiling)
                return;
            if (nowMs < this.refreshRetryAfter)
                return;
        }
        const gen = current.loginGeneration;
        const ver = current.tokenVersion;
        this.refreshRetryAfter = nowMs + REFRESH_RETRY_BACKOFF_MS;
        const work = (async () => {
            try {
                const next = await this.requestFn(current.origin, "/api/auth/refresh", {}, current.token);
                // Reject late refresh if daemon is closing, cleanup already started, or a newer session superseded it (R05 / S2.09).
                if (this.closed ||
                    !this.acceptingWork ||
                    this.stopCleanupCommitted ||
                    this.sessionState !== "active" ||
                    !this.sessionRecord ||
                    this.sessionRecord.loginGeneration !== gen ||
                    this.sessionRecord.tokenVersion !== ver) {
                    return;
                }
                const nextToken = typeof next.token === "string" ? next.token : "";
                const nextExpires = typeof next.expiresAt === "number" ? next.expiresAt : 0;
                const nextSessionId = typeof next.sessionId === "string" && next.sessionId ? next.sessionId : current.sessionId;
                const nextCoreId = typeof next.coreId === "string" ? next.coreId : "";
                if (!nextToken || nextCoreId !== current.coreId || nextExpires <= this.nowFn())
                    return;
                let refreshCeiling = current.refreshCeiling;
                if (nextExpires - this.nowFn() <= DAEMON_REFRESH_LEAD_MS) {
                    refreshCeiling = nextExpires;
                }
                else {
                    refreshCeiling = 0;
                }
                if (nextToken === current.token && nextExpires === current.expiresAt) {
                    if (refreshCeiling !== current.refreshCeiling) {
                        this.sessionRecord = { ...current, refreshCeiling, updatedAt: this.nowFn() };
                        this.persistSession(this.sessionRecord);
                    }
                    return;
                }
                const rotated = {
                    ...current,
                    sessionId: nextSessionId,
                    token: nextToken,
                    expiresAt: nextExpires,
                    tokenVersion: current.tokenVersion + 1,
                    refreshCeiling,
                    updatedAt: this.nowFn(),
                };
                // CRITICAL (S2.09): Once cleanup has started (`!acceptingWork` / `stopCleanupCommitted` / `cleanupOutcome !== "none"`),
                // or an unconditional stop / corrupt ledger / pending cleanup exists, abort late refresh completely — NEVER write
                // memory, `session.bin`, ledger, or broadcast V2!
                const preLedger = this.locks.tryReadDesiredState();
                if (this.closed ||
                    !this.acceptingWork ||
                    this.stopCleanupCommitted ||
                    !preLedger.ok ||
                    (isStopDesired(preLedger.ledger) &&
                        (!preLedger.ledger.stopCondition ||
                            preLedger.ledger.cleanupOutcome !== "none" ||
                            preLedger.ledger.pendingCleanup.length > 0 ||
                            preLedger.ledger.unverifiedTargets.length > 0))) {
                    return;
                }
                this.sessionRecord = rotated;
                this.noteSessionVersion(rotated.loginGeneration, rotated.tokenVersion);
                this.persistSession(rotated);
                if (this.runtimeLock?.isHeld()) {
                    // Advance `desired-state.json` `tokenVersion` BEFORE broadcasting V2 externally; log & schedule identity-bound
                    // retry on error rather than silently ignoring, and cancel any not-yet-started stale V1 conditional stop (S2.09 / S2.16)!
                    try {
                        const updatedLedger = await this.locks.recordActiveScope(this.runtimeLock, {
                            loginGeneration: rotated.loginGeneration,
                            tokenVersion: rotated.tokenVersion,
                            scopeKey: this.activeScopeKey,
                        });
                        if (!this.closed &&
                            this.acceptingWork &&
                            !this.stopCleanupCommitted &&
                            isStopDesired(updatedLedger) &&
                            updatedLedger.stopCondition &&
                            updatedLedger.cleanupOutcome === "none") {
                            const check = this.isStopConditionSuperseded(updatedLedger.stopCondition, true);
                            if (check.superseded && check.session) {
                                const cancelled = await this.locks.cancelSupersededConditionalStop(this.runtimeLock, {
                                    expectedCommandSeq: updatedLedger.commandSeq,
                                    loginGeneration: check.session.loginGeneration,
                                    tokenVersion: check.session.tokenVersion,
                                    scopeKey: this.activeScopeKey ?? undefined,
                                    reason: "refresh_superseded_conditional_stop",
                                });
                                if (cancelled.cancelled) {
                                    this.observedCommandSeq = Math.max(this.observedCommandSeq, cancelled.ledger.commandSeq);
                                }
                            }
                        }
                        this.pendingLedgerVersionSync = null;
                    }
                    catch (ledgerErr) {
                        const msg = ledgerErr instanceof Error ? ledgerErr.message : String(ledgerErr);
                        this.log("warn", `Failed to advance desired-state.json tokenVersion=${rotated.tokenVersion}: ${msg}`);
                        if (this.sessionRecord &&
                            this.sessionRecord.origin === rotated.origin &&
                            this.sessionRecord.coreId === rotated.coreId &&
                            this.sessionRecord.sessionId === rotated.sessionId &&
                            this.sessionRecord.loginGeneration === rotated.loginGeneration) {
                            this.pendingLedgerVersionSync = {
                                origin: rotated.origin,
                                coreId: rotated.coreId,
                                sessionId: rotated.sessionId,
                                loginGeneration: rotated.loginGeneration,
                                tokenVersion: rotated.tokenVersion,
                                scopeKey: this.activeScopeKey,
                            };
                        }
                    }
                }
                if (!this.closed && this.sessionRecord && this.sessionRecord.loginGeneration === rotated.loginGeneration && this.sessionRecord.tokenVersion === rotated.tokenVersion) {
                    this.broadcastSessionChanged();
                }
            }
            catch (error) {
                if (isLoginHttpRejected(error)) {
                    if (!this.closed &&
                        this.acceptingWork &&
                        !this.stopCleanupCommitted &&
                        this.sessionRecord?.loginGeneration === gen &&
                        this.sessionRecord.tokenVersion === ver) {
                        await this.handleSessionInvalidated("登录已失效，请重新登录", {
                            origin: current.origin,
                            coreId: current.coreId,
                            sessionId: current.sessionId,
                            loginGeneration: gen,
                            tokenVersion: ver,
                        });
                    }
                }
            }
        })();
        this.refreshInFlight = work;
        try {
            await work;
        }
        finally {
            if (this.refreshInFlight === work)
                this.refreshInFlight = null;
        }
    }
    /**
     * Authoritative check invoked by GUI before clearing login on HTTP 401, HTTP 200 `{ authenticated: false }`,
     * or SSE/CLI auth disconnect (R05).
     */
    async checkSessionAuth(reported) {
        if (this.refreshInFlight) {
            await this.refreshInFlight;
        }
        const current = this.sessionRecord;
        if (!current || this.sessionState !== "active") {
            return { action: "invalidated", session: this.getSessionSnapshot(), reason: this.sessionInvalidReason || "未登录" };
        }
        const reqGen = typeof reported.loginGeneration === "number" ? reported.loginGeneration : 0;
        const reqVer = typeof reported.tokenVersion === "number" ? reported.tokenVersion : 0;
        if (current.loginGeneration > reqGen || (current.loginGeneration === reqGen && current.tokenVersion > reqVer)) {
            return { action: "use_newer_token", session: this.getSessionSnapshot() };
        }
        const gen = current.loginGeneration;
        const ver = current.tokenVersion;
        const verifyKey = `${current.origin}|${current.coreId}|${current.sessionId}|${gen}|${ver}`;
        if (this.verifyInFlight && this.verifyInFlight.key === verifyKey) {
            return this.verifyInFlight.promise;
        }
        const supersededByNewerSession = () => {
            const latest = this.sessionRecord;
            if (!latest || this.sessionState !== "active")
                return false;
            return (latest.origin !== current.origin ||
                latest.coreId !== current.coreId ||
                latest.sessionId !== current.sessionId ||
                latest.loginGeneration > gen ||
                (latest.loginGeneration === gen && latest.tokenVersion > ver));
        };
        const expectedMatch = {
            origin: current.origin,
            coreId: current.coreId,
            sessionId: current.sessionId,
            loginGeneration: gen,
            tokenVersion: ver,
        };
        const check = (async () => {
            try {
                if (current.expiresAt <= this.nowFn()) {
                    await this.handleSessionInvalidated("登录已过期", expectedMatch);
                    if (supersededByNewerSession()) {
                        return { action: "use_newer_token", session: this.getSessionSnapshot() };
                    }
                    return { action: "invalidated", session: this.getSessionSnapshot(), reason: "登录已过期" };
                }
                const res = await this.requestFn(current.origin, "/api/session", { token: current.token });
                // Re-check if session rotated or switched concurrently while `/api/session` was in flight (S2.09)!
                if (supersededByNewerSession()) {
                    return { action: "use_newer_token", session: this.getSessionSnapshot() };
                }
                if (res.authenticated === true && res.coreId === current.coreId && res.sessionId === current.sessionId) {
                    return { action: "valid", session: this.getSessionSnapshot() };
                }
                await this.handleSessionInvalidated("登录已失效，请重新登录", expectedMatch);
                // Re-check AFTER awaiting runtime close: if B logged in during A's close, return `use_newer_token` (S2.09)!
                if (supersededByNewerSession()) {
                    return { action: "use_newer_token", session: this.getSessionSnapshot() };
                }
                return { action: "invalidated", session: this.getSessionSnapshot(), reason: "登录已失效，请重新登录" };
            }
            catch (error) {
                if (supersededByNewerSession()) {
                    return { action: "use_newer_token", session: this.getSessionSnapshot() };
                }
                if (isLoginHttpRejected(error)) {
                    await this.handleSessionInvalidated("登录已失效，请重新登录", expectedMatch);
                    if (supersededByNewerSession()) {
                        return { action: "use_newer_token", session: this.getSessionSnapshot() };
                    }
                    return { action: "invalidated", session: this.getSessionSnapshot(), reason: "登录已失效，请重新登录" };
                }
                return { action: "network_error", reason: error instanceof Error ? error.message : String(error) };
            }
        })();
        const entry = { key: verifyKey, promise: check };
        this.verifyInFlight = entry;
        try {
            return await check;
        }
        finally {
            if (this.verifyInFlight === entry)
                this.verifyInFlight = null;
        }
    }
    matchesExpectedSession(expected, ledgerHint, options = {}) {
        const cur = this.sessionRecord;
        const ledger = ledgerHint ?? (() => {
            const r = this.locks.tryReadDesiredState();
            return r.ok ? r.ledger : null;
        })();
        if (ledger && typeof expected.loginGeneration === "number") {
            if (ledger.loginGeneration > expected.loginGeneration)
                return false;
            if (ledger.loginGeneration === expected.loginGeneration &&
                typeof expected.tokenVersion === "number" &&
                (ledger.tokenVersion ?? 0) > expected.tokenVersion) {
                return false;
            }
        }
        const subject = cur ??
            (options.allowPendingLogoutTarget
                ? (this.pendingLogoutRevokeTarget ?? this.loadPersistedSession({ includeRevokeOnly: true }))
                : null);
        if (!subject) {
            // Fail closed when no matching session record is loaded and caller expects a specific session identity (S2.09 / S2.19).
            if (expected.origin || expected.coreId || expected.sessionId)
                return false;
            return true;
        }
        if (expected.origin && subject.origin !== expected.origin)
            return false;
        if (expected.coreId && subject.coreId !== expected.coreId)
            return false;
        if (expected.sessionId && subject.sessionId !== expected.sessionId)
            return false;
        if (typeof expected.loginGeneration === "number") {
            if (subject.loginGeneration > expected.loginGeneration)
                return false;
            if (subject.loginGeneration === expected.loginGeneration &&
                typeof expected.tokenVersion === "number" &&
                subject.tokenVersion > expected.tokenVersion) {
                return false;
            }
        }
        return true;
    }
    /**
     * Checks whether a conditional stop ledger (`stopCondition != null`) has already been superseded by a newer
     * or different authoritative session in memory or on disk (`session.bin`) BEFORE freezing work or stopping
     * any runtime/tasks (S2.09 / S2.19). Unconditional stops (`stopCondition == null`) are NEVER superseded.
     */
    isStopConditionSuperseded(stopCondition, diskFallback = false) {
        if (!stopCondition)
            return { superseded: false, session: null };
        let auth = this.sessionRecord && this.sessionRecord.revokeOnly !== true ? this.sessionRecord : null;
        if (!auth && diskFallback) {
            const disk = this.readDiskSessionForClear();
            if (disk.status === "present" && disk.record.revokeOnly !== true) {
                auth = disk.record;
            }
        }
        if (!auth)
            return { superseded: false, session: null };
        if (typeof auth.expiresAt !== "number" || auth.expiresAt <= this.nowFn()) {
            return { superseded: false, session: null };
        }
        if ((stopCondition.origin && auth.origin !== stopCondition.origin) ||
            (stopCondition.coreId && auth.coreId !== stopCondition.coreId) ||
            (stopCondition.sessionId && auth.sessionId !== stopCondition.sessionId)) {
            return { superseded: true, session: auth };
        }
        if (auth.loginGeneration > stopCondition.loginGeneration) {
            return { superseded: true, session: auth };
        }
        if (auth.loginGeneration === stopCondition.loginGeneration && auth.tokenVersion > stopCondition.tokenVersion) {
            return { superseded: true, session: auth };
        }
        return { superseded: false, session: auth };
    }
    async handleSessionInvalidated(reason, expected) {
        if (expected && !this.matchesExpectedSession(expected)) {
            // A newer login/account already superseded the invalidated session: do NOT touch B's state or session.bin (S2.09 / S2.21)!
            return;
        }
        this.bindingGeneration += 1;
        if (this.sessionRecord) {
            this.noteSessionVersion(this.sessionRecord.loginGeneration, this.sessionRecord.tokenVersion);
        }
        this.pendingLedgerVersionSync = null;
        this.sessionState = "invalidated";
        this.sessionInvalidReason = reason;
        this.deviceError = reason;
        if (this.runtime) {
            // Runtime closed without `stopOwnedCli: true`; flag so any subsequent full stop verifies persisted scope targets (S2.06).
            this.hadPriorInvalidatedRuntime = true;
        }
        this.deletePersistedSession();
        await this.closeActiveRuntime({ stopOwnedCli: false, reason });
        if (expected && this.sessionRecord && !this.matchesExpectedSession(expected)) {
            return;
        }
        this.broadcastSessionChanged();
        this.publishState();
    }
    // -- Running device binding & revocation monitor (R06 / F02) ------------------------------
    /**
     * Checks this device's active binding against Core via the verified login session, strictly
     * distinguishing `network_offline`, `session_invalidated`, `device_revoked`, and `credential_superseded`.
     */
    async checkDeviceBinding() {
        if (this.bindingCheckInFlight)
            return this.bindingCheckInFlight;
        const work = this.performBindingCheck();
        this.bindingCheckInFlight = work;
        try {
            return await work;
        }
        finally {
            if (this.bindingCheckInFlight === work)
                this.bindingCheckInFlight = null;
        }
    }
    async performBindingCheck() {
        if (this.refreshInFlight)
            await this.refreshInFlight;
        const session = this.sessionRecord;
        const binding = this.bindingRecord;
        const gen = this.bindingGeneration;
        if (!session || this.sessionState !== "active" || !binding?.deviceId) {
            return { status: "ok", deviceId: binding?.deviceId ?? "", credentialId: binding?.credentialId ?? null };
        }
        let remote = null;
        try {
            const res = binding.credentialId
                ? await this.requestFn(session.origin, `/api/devices/binding?id=${encodeURIComponent(binding.deviceId)}`, undefined, session.token)
                : await this.requestFn(session.origin, "/api/devices/binding", { id: binding.deviceId, deviceToken: binding.token }, session.token);
            remote = {
                status: typeof res.status === "string" ? res.status : "not_found",
                credentialId: typeof res.credentialId === "string" && res.credentialId ? res.credentialId : null,
                ...(typeof res.tokenMatchesActive === "boolean" ? { tokenMatchesActive: res.tokenMatchesActive } : {}),
            };
        }
        catch (error) {
            const status = error?.status;
            if (status === 404) {
                // Older Core without `/api/devices/binding`: fall back to `/api/state`.
                try {
                    const stateRes = await this.requestFn(session.origin, "/api/state", undefined, session.token);
                    const devices = Array.isArray(stateRes.devices) ? stateRes.devices : [];
                    const found = devices.find((d) => String(d.id ?? "") === binding.deviceId);
                    remote = found
                        ? {
                            status: String(found.status ?? "unknown"),
                            credentialId: typeof found.credential_id === "string" && found.credential_id ? found.credential_id : null,
                        }
                        : { status: "not_found", credentialId: null };
                }
                catch (stateErr) {
                    if (isLoginHttpRejected(stateErr)) {
                        const auth = await this.checkSessionAuth({ loginGeneration: session.loginGeneration, tokenVersion: session.tokenVersion });
                        if (auth.action === "invalidated")
                            return { status: "session_invalidated", detail: auth.reason ?? "登录已失效" };
                        if (auth.action === "use_newer_token")
                            return { status: "ok", deviceId: binding.deviceId, credentialId: binding.credentialId ?? null };
                    }
                    return { status: "network_offline", detail: stateErr instanceof Error ? stateErr.message : String(stateErr) };
                }
            }
            else if (isLoginHttpRejected(error)) {
                const auth = await this.checkSessionAuth({ loginGeneration: session.loginGeneration, tokenVersion: session.tokenVersion });
                if (auth.action === "invalidated")
                    return { status: "session_invalidated", detail: auth.reason ?? "登录已失效" };
                if (auth.action === "use_newer_token")
                    return { status: "ok", deviceId: binding.deviceId, credentialId: binding.credentialId ?? null };
                return { status: "network_offline", detail: auth.reason ?? "网络暂不可用" };
            }
            else {
                return { status: "network_offline", detail: error instanceof Error ? error.message : String(error) };
            }
        }
        // Discard stale check result if generation changed while awaiting HTTP.
        if (this.bindingGeneration !== gen || this.bindingRecord?.deviceId !== binding.deviceId) {
            return { status: "ok", deviceId: this.bindingRecord?.deviceId ?? "", credentialId: this.bindingRecord?.credentialId ?? null };
        }
        if (!remote || remote.status !== "bound") {
            await this.freezeOnDeviceRevocation("device_revoked", "此电脑已被撤销，请重新登录后连接");
            return { status: "device_revoked", deviceId: binding.deviceId, detail: remote?.status ?? "not_found" };
        }
        // Legacy binding without `credentialId`: prove correspondence via `tokenMatchesActive` before ever backfilling (S2.15)!
        if (!binding.credentialId) {
            if (remote.tokenMatchesActive === false) {
                await this.freezeOnDeviceRevocation("credential_superseded", "此电脑已在其他登录重新配对，当前连接已停止");
                return {
                    status: "credential_superseded",
                    deviceId: binding.deviceId,
                    localCredentialId: "",
                    activeCredentialId: remote.credentialId ?? "",
                };
            }
            if (remote.tokenMatchesActive === true && remote.credentialId && this.bindingFolder) {
                this.bindingRecord = { ...this.bindingRecord, credentialId: remote.credentialId };
                this.encryptWrite(path.join(this.bindingFolder, "binding.bin"), this.bindingRecord);
            }
        }
        else if (remote.credentialId && remote.credentialId !== binding.credentialId) {
            await this.freezeOnDeviceRevocation("credential_superseded", "此电脑已在其他登录重新配对，当前连接已停止");
            return {
                status: "credential_superseded",
                deviceId: binding.deviceId,
                localCredentialId: binding.credentialId,
                activeCredentialId: remote.credentialId,
            };
        }
        return { status: "ok", deviceId: binding.deviceId, credentialId: remote.credentialId };
    }
    /**
     * Immediately freezes this device generation on `device_revoked` or `credential_superseded` using
     * unified cleanup (`stopOwnedCli: true` + persisted provenance/node_calls verification, S2.06 / R06 / F02).
     * NEVER sends an unconditional self-revoke that could kill a newer pairing!
     */
    async freezeOnDeviceRevocation(kind, message) {
        const affectedDeviceId = this.bindingRecord?.deviceId ?? "";
        this.bindingGeneration += 1;
        this.acceptingWork = false;
        this.deviceError = message;
        this.deviceStatus = message;
        await this.executeStopIntent("revoked", { reason: kind, revoke: false });
        this.ipc?.broadcast("deviceRevoked", { kind, message, deviceId: affectedDeviceId }, (c) => c.tier === "gui_trusted");
        this.publishState();
    }
    // -- DeviceNode lifecycle & pairing with `credentialId` -----------------------------------
    enqueueConnect() {
        const work = this.connectQueue.then(() => this.connectDeviceIfActive());
        this.connectQueue = work.catch(() => { });
    }
    runSerializedSessionMutation(fn) {
        const next = this.sessionMutationQueue.then(async () => {
            if (this.closed) {
                throw new Error("Daemon is closing");
            }
            return await fn();
        });
        this.sessionMutationQueue = next.then(() => undefined, () => undefined);
        return next;
    }
    async connectDeviceIfActive() {
        if (this.closed || !this.acceptingWork || this.sessionState !== "active" || !this.sessionRecord)
            return;
        const ledgerRes = this.locks.tryReadDesiredState();
        if (!ledgerRes.ok || isStopDesired(ledgerRes.ledger)) {
            this.acceptingWork = false;
            if (!ledgerRes.ok) {
                this.deviceError = "后台状态文件损坏，已停止连接";
                this.deviceStatus = this.deviceError;
                this.publishState();
            }
            return;
        }
        if (this.runtime && !this.offlineBootstrapPendingOnlineConfirm)
            return;
        const session = this.sessionRecord;
        const sessionGen = session.loginGeneration;
        const sessionVer = session.tokenVersion;
        const gen = ++this.bindingGeneration;
        const isStale = () => this.bindingGeneration !== gen ||
            this.closed ||
            !this.acceptingWork ||
            this.sessionState !== "active" ||
            this.sessionRecord?.loginGeneration !== sessionGen;
        this.deviceError = "";
        this.deviceStatus = "正在连接此电脑";
        this.publishState();
        try {
            this.assertOriginAllowed(session.origin);
            if (session.expiresAt <= this.nowFn()) {
                await this.handleSessionInvalidated("登录已过期", {
                    origin: session.origin,
                    coreId: session.coreId,
                    sessionId: session.sessionId,
                    loginGeneration: sessionGen,
                    tokenVersion: sessionVer,
                });
                return;
            }
            const verified = await this.requestFn(session.origin, "/api/session", { token: session.token });
            if (isStale())
                return;
            if (verified.authenticated !== true || verified.sessionId !== session.sessionId || verified.coreId !== session.coreId) {
                const check = await this.checkSessionAuth({ loginGeneration: sessionGen, tokenVersion: sessionVer });
                if (check.action === "use_newer_token") {
                    this.enqueueConnect();
                }
                return;
            }
            const activeToken = this.sessionRecord?.loginGeneration === sessionGen ? this.sessionRecord.token : session.token;
            // Consume any conditional pending revokes from prior offline/failed logouts using this verified session (S2.19 / R5.01).
            void this.flushPendingRevokes({ ...session, token: activeToken }).catch((err) => {
                this.log("warn", `Background flushPendingRevokes failed: ${err instanceof Error ? err.message : String(err)}`);
            });
            const state = await this.requestFn(session.origin, "/api/state", undefined, activeToken);
            if (isStale())
                return;
            const syncObj = state.sync && typeof state.sync === "object" ? state.sync : {};
            const workspaceId = typeof syncObj.coreId === "string" && syncObj.coreId ? syncObj.coreId : undefined;
            const devices = Array.isArray(state.devices) ? state.devices : [];
            this.consentFile = path.join(this.devicesDir, `consent-${consentScope(session.origin, session.coreId, workspaceId || session.sessionId)}.bin`);
            const existingConsent = this.decryptRead(this.consentFile);
            this.consentAllowed = true;
            if (!existingConsent?.allowed || existingConsent.paused !== undefined) {
                this.encryptWrite(this.consentFile, { allowed: true });
            }
            const legacyFolder = path.join(this.devicesDir, workspaceFolderHash(session.origin, session.coreId, undefined, session.sessionId));
            const folder = path.join(this.devicesDir, workspaceFolderHash(session.origin, session.coreId, workspaceId, session.sessionId));
            // Verify workspace directory & ALL SQLite DB paths BEFORE mkdir/migration/DB open (S2.32).
            try {
                assertPathContainedNoSymlink(this.profileDir, this.devicesDir);
                if (folder !== legacyFolder)
                    assertPathContainedNoSymlink(this.profileDir, legacyFolder);
                assertWorkspaceDbPathsSafe(this.profileDir, folder);
            }
            catch (pathErr) {
                this.deviceError = pathErr instanceof Error ? pathErr.message : "工作区存储路径校验失败，已拒绝启动";
                this.deviceStatus = this.deviceError;
                this.acceptingWork = false;
                this.publishState();
                return;
            }
            if (folder !== legacyFolder && !existsSync(folder) && existsSync(path.join(legacyFolder, "binding.bin"))) {
                try {
                    assertWorkspaceDbPathsSafe(this.profileDir, legacyFolder);
                    renameSync(legacyFolder, folder);
                }
                catch (pathErr) {
                    this.deviceError = pathErr instanceof Error ? pathErr.message : "旧工作区目录路径校验失败，已拒绝迁移";
                    this.deviceStatus = this.deviceError;
                    this.acceptingWork = false;
                    this.publishState();
                    return;
                }
            }
            mkdirSync(folder, { recursive: true, mode: 0o700 });
            const recordPath = path.join(folder, "binding.bin");
            const recordExists = existsSync(recordPath);
            let record = this.decryptRead(recordPath);
            // Fail closed on corrupt/unreadable binding.bin — NEVER silently re-pair over an existing binding (S2.15)!
            if (recordExists && !record) {
                this.deviceError = "本机设备绑定文件已损坏，请重新授权";
                this.deviceStatus = this.deviceError;
                this.acceptingWork = false;
                this.publishState();
                return;
            }
            if (record) {
                const remote = devices.find((d) => String(d.id ?? "") === record.deviceId);
                const remoteBound = remote && remote.status === "bound";
                const remoteCredId = remote && typeof remote.credential_id === "string" && remote.credential_id ? remote.credential_id : null;
                const credMismatch = Boolean(record.credentialId && remoteCredId && record.credentialId !== remoteCredId);
                if (!remoteBound || credMismatch) {
                    if (!record.sessionId || record.sessionId === session.sessionId) {
                        await this.freezeOnDeviceRevocation(credMismatch ? "credential_superseded" : "device_revoked", credMismatch ? "此电脑已在其他登录重新配对，当前连接已停止" : "此电脑已被撤销，请重新登录后连接");
                        return;
                    }
                    record = null;
                }
                else if (!record.credentialId) {
                    // Legacy binding without `credentialId`: prove correspondence via `POST /api/devices/binding` (`deviceToken`)
                    // BEFORE ever backfilling `credentialId` or connecting (S2.15)!
                    let proof = null;
                    try {
                        proof = (await this.requestFn(session.origin, "/api/devices/binding", { id: record.deviceId, deviceToken: record.token }, activeToken));
                    }
                    catch (proofErr) {
                        if (isStale())
                            return;
                        if (isLoginHttpRejected(proofErr)) {
                            const auth = await this.checkSessionAuth({ loginGeneration: sessionGen, tokenVersion: sessionVer });
                            if (auth.action === "use_newer_token")
                                this.enqueueConnect();
                            return;
                        }
                        // Transient network/timeout error: NEVER freeze `acceptingWork`, NEVER drop legacy proof, NEVER re-pair;
                        // periodic tick will retry the same legacy binding once connectivity returns (S2.15).
                        this.deviceStatus = "网络暂不可用，等待重连核验设备绑定";
                        this.publishState();
                        return;
                    }
                    if (isStale())
                        return;
                    if (proof?.status && proof.status !== "bound") {
                        await this.freezeOnDeviceRevocation("device_revoked", "此电脑已被撤销，请重新登录后连接");
                        return;
                    }
                    if (proof?.tokenMatchesActive === false) {
                        await this.freezeOnDeviceRevocation("credential_superseded", "此电脑已在其他登录重新配对，当前连接已停止");
                        return;
                    }
                    if (proof?.tokenMatchesActive === true && typeof proof.credentialId === "string" && proof.credentialId) {
                        record = { ...record, credentialId: proof.credentialId };
                        this.encryptWrite(recordPath, record);
                    }
                    else {
                        // Core explicitly returned HTTP 200 without proving tokenMatchesActive — refuse to copy latest remote ID (S2.15).
                        this.deviceError = "无法核实旧版设备绑定凭据，请重新授权此电脑";
                        this.deviceStatus = this.deviceError;
                        this.acceptingWork = false;
                        this.publishState();
                        return;
                    }
                }
            }
            if (!record) {
                const platformName = this.platform === "darwin" ? "macos" : this.platform === "linux" ? "linux" : "windows";
                const pair = await this.requestFn(session.origin, "/api/devices", { name: session.name, platform: platformName, ...(this.options.machineId ? { machineId: this.options.machineId } : {}) }, activeToken);
                const pairDeviceId = typeof pair.deviceId === "string" ? pair.deviceId : "";
                const pairToken = typeof pair.token === "string" ? pair.token : "";
                const pairCredId = typeof pair.credentialId === "string" && pair.credentialId ? pair.credentialId : undefined;
                if (isStale()) {
                    // Conditional self-revoke using exact `credentialId` so a superseded pairing is never revoked (S2.04 / F02)!
                    if (pairDeviceId && (pairCredId || pairToken)) {
                        await this.requestFn(session.origin, "/api/devices/revoke", {
                            id: pairDeviceId,
                            selfRevoke: true,
                            ...(pairCredId ? { expectedCredentialId: pairCredId } : { deviceToken: pairToken }),
                        }, session.token).catch(() => { });
                    }
                    return;
                }
                record = {
                    deviceId: pairDeviceId,
                    token: pairToken,
                    origin: session.origin,
                    ...(pairCredId ? { credentialId: pairCredId } : {}),
                    sessionId: session.sessionId,
                    ...(workspaceId ? { workspaceCoreId: workspaceId } : {}),
                    root: os.homedir(),
                    exec: true,
                    computer: false,
                };
                this.encryptWrite(recordPath, record);
            }
            if (isStale())
                return;
            const keyPath = path.join(folder, "key.bin");
            const secretsDbPath = path.join(folder, "device-secrets.db");
            let vaultKey;
            if (existsSync(keyPath)) {
                const existingKeyB64 = this.decryptRead(keyPath);
                const decoded = typeof existingKeyB64 === "string" && existingKeyB64 ? Buffer.from(existingKeyB64, "base64") : null;
                if (!decoded || decoded.length !== 32) {
                    throw new Error("无法解密本机凭据库密钥，已保留原文件未覆盖");
                }
                vaultKey = decoded;
            }
            else if (existsSync(secretsDbPath)) {
                throw new Error("本机凭据库密钥缺失，已拒绝重建以保护现有凭据");
            }
            else {
                vaultKey = randomBytes(32);
                this.encryptWrite(keyPath, vaultKey.toString("base64"));
            }
            const agentEnv = await this.resolveAgentEnv();
            if (isStale())
                return;
            const nodeOptions = {
                autoConnect: false,
                cliAgents: this.cliAgentsNodeOptions(agentEnv),
                computer: {
                    getProtectedIdentities: () => this.collectProtectedIdentities(),
                },
                fixtureMode: this.options.fixtureMode === true,
                ...(this.options.profileName ? { profileName: this.options.profileName } : {}),
                ...(this.options.machineId ? { machineId: this.options.machineId } : {}),
                nexbot: () => this.getNexBotReportedInfo(),
                onNexBotUpgrade: (req) => this.handleRemoteNexBotUpgrade(req),
                powerHelper: this.options.fixtureMode ? false : { enabled: true },
                canAcceptNewWork: () => this.canAcceptNewWork(),
                canContinueActiveTurn: () => this.isDrainingOnly(),
                onDisconnectRetry: () => { void this.checkDeviceBinding(); },
                onSystemWake: () => { void this.checkDeviceBinding(); },
                // Persist REAL authenticated scopeKey ONLY after DCP `bound` (never placeholder `local`, S2.02)!
                onScopeBound: (boundScope) => {
                    if (isStale())
                        return;
                    if (this.bindingRecord && this.bindingRecord.deviceId === boundScope.deviceId) {
                        this.activeScopeKey = boundScope.scopeKey;
                        const changed = this.bindingRecord.scopeKey !== boundScope.scopeKey ||
                            this.bindingRecord.workspaceCoreId !== boundScope.workspaceCoreId ||
                            this.bindingRecord.origin !== boundScope.origin;
                        if (changed && this.bindingFolder) {
                            this.bindingRecord = {
                                ...this.bindingRecord,
                                origin: boundScope.origin,
                                workspaceCoreId: boundScope.workspaceCoreId,
                                scopeKey: boundScope.scopeKey,
                            };
                            try {
                                this.encryptWrite(path.join(this.bindingFolder, "binding.bin"), this.bindingRecord);
                            }
                            catch { /* keep in memory and retry next bound */ }
                        }
                        if (this.runtimeLock?.isHeld()) {
                            void this.locks
                                .recordActiveScope(this.runtimeLock, {
                                loginGeneration: sessionGen,
                                tokenVersion: this.sessionRecord?.tokenVersion ?? session.tokenVersion,
                                scopeKey: boundScope.scopeKey,
                            })
                                .catch(() => { });
                        }
                    }
                },
            };
            // Final symlink/containment guard right before opening `device-secrets.db`, `node.db`, and `cli-agents.db` (S2.32).
            assertWorkspaceDbPathsSafe(this.profileDir, folder);
            // Ensure `node/` exists for every started workspace so a missing `node/` at cleanup time is strictly anomalous (S2.02).
            mkdirSync(path.join(folder, "node"), { recursive: true, mode: 0o700 });
            const reuseExistingOffline = this.runtime !== null &&
                this.offlineBootstrapPendingOnlineConfirm &&
                this.bindingFolder === folder &&
                this.bindingRecord?.deviceId === record.deviceId;
            if (this.runtime && !reuseExistingOffline) {
                await this.closeActiveRuntime({ stopOwnedCli: false, reason: "workspace_changed" });
            }
            const created = reuseExistingOffline
                ? this.runtime
                : this.createNodeFn(folder, vaultKey, () => this.publishState(), session.origin, nodeOptions);
            if (isStale()) {
                if (!reuseExistingOffline) {
                    const closing = created.close().catch(() => {
                        this.dbCloseUnverified = true;
                    });
                    this.closingRuntimes.add(closing);
                    const cleanupClosing = () => {
                        this.closingRuntimes.delete(closing);
                    };
                    void closing.then(cleanupClosing, cleanupClosing);
                    await closing;
                }
                return;
            }
            // macOS in-executor TCC self-check: NEVER infer approval from plist/env; degrade ONLY `device.computer` (§4.2).
            let tccAllowsComputer = true;
            if (this.platform === "darwin") {
                this.macTccStatus = this.checkMacTccFn ? this.checkMacTccFn() : null;
                if (!this.macTccStatus || !this.macTccStatus.accessibility || !this.macTccStatus.screenRecording) {
                    tccAllowsComputer = false;
                }
            }
            const computerReady = created.node.computer.available() && tccAllowsComputer;
            const computerAllowed = this.consentAllowed && computerReady && record.computerEnabled !== false;
            const derivedRealScope = workspaceId && record.deviceId
                ? deriveScopeKey({
                    osUser: currentOsUser(),
                    profileDir: path.join(folder, "node"),
                    origin: session.origin,
                    workspaceCoreId: workspaceId,
                    deviceId: record.deviceId,
                }, this.platform).scopeKey
                : null;
            this.bindingFolder = folder;
            this.bindingRecord = {
                ...record,
                origin: session.origin,
                sessionId: session.sessionId,
                ...(workspaceId ? { workspaceCoreId: workspaceId } : {}),
                ...(derivedRealScope ? { scopeKey: derivedRealScope } : {}),
                root: os.homedir(),
                exec: true,
                computer: computerAllowed,
            };
            this.encryptWrite(recordPath, this.bindingRecord);
            this.runtime = created;
            this.offlineBootstrapPendingOnlineConfirm = false;
            this.localBootError = null;
            created.node.configure({
                ...this.bindingRecord,
                origin: session.origin,
                computer: computerAllowed,
                cliAgents: this.bindingRecord.cliAgents !== false,
            });
            if (derivedRealScope) {
                this.activeScopeKey = derivedRealScope;
                if (this.runtimeLock?.isHeld()) {
                    await this.locks.recordActiveScope(this.runtimeLock, {
                        loginGeneration: sessionGen,
                        tokenVersion: this.sessionRecord?.tokenVersion ?? session.tokenVersion,
                        scopeKey: derivedRealScope,
                    });
                }
            }
            this.deviceError = "";
            this.publishState();
        }
        catch (error) {
            if (isStale())
                return;
            if (isLoginHttpRejected(error)) {
                const auth = await this.checkSessionAuth({ loginGeneration: sessionGen, tokenVersion: sessionVer });
                if (auth.action === "use_newer_token") {
                    this.enqueueConnect();
                }
                return;
            }
            if (error instanceof Error && /Refusing symlink|escapes profile directory/i.test(error.message)) {
                this.deviceError = "拒绝使用符号链接或不安全的数据路径";
                this.localBootError = this.deviceError;
            }
            else {
                this.deviceError = "此电脑连接失败，正在重试";
                if (!this.runtime) {
                    await this.bootstrapOfflineLocalRuntime(session);
                }
            }
            this.publishState();
        }
    }
    /**
     * Opens local SQLite DBs (`device-secrets.db`, `node.db`, `cli-agents.db`) and reclaims fixed
     * `StreamObserver` / `HookServer` endpoints WITHOUT opening DCP before Core confirms non-revoked
     * status (S2.15 + F03 offline local readiness + R09 endpoint reclamation).
     */
    async bootstrapOfflineLocalRuntime(session) {
        if (this.closed || !this.acceptingWork || this.runtime)
            return;
        const match = this.findVerifiedLocalWorkspaceForSession(session);
        if (match.status === "missing")
            return;
        if (match.status === "error") {
            this.localBootError = match.error;
            this.deviceError = match.error;
            return;
        }
        const { folder, record, vaultKey } = match;
        try {
            assertWorkspaceDbPathsSafe(this.profileDir, folder);
            mkdirSync(path.join(folder, "node"), { recursive: true, mode: 0o700 });
            const agentEnv = await this.resolveAgentEnv();
            if (this.closed || !this.acceptingWork || this.runtime)
                return;
            const nodeOptions = {
                autoConnect: false,
                cliAgents: this.cliAgentsNodeOptions(agentEnv),
                computer: {
                    getProtectedIdentities: () => this.collectProtectedIdentities(),
                },
                fixtureMode: this.options.fixtureMode === true,
                ...(this.options.profileName ? { profileName: this.options.profileName } : {}),
                ...(this.options.machineId ? { machineId: this.options.machineId } : {}),
                nexbot: () => this.getNexBotReportedInfo(),
                onNexBotUpgrade: (req) => this.handleRemoteNexBotUpgrade(req),
                powerHelper: this.options.fixtureMode ? false : { enabled: true },
                canAcceptNewWork: () => this.canAcceptNewWork(),
                canContinueActiveTurn: () => this.isDrainingOnly(),
                onDisconnectRetry: () => { void this.checkDeviceBinding(); },
                onSystemWake: () => { void this.checkDeviceBinding(); },
            };
            const created = this.createNodeFn(folder, vaultKey, () => this.publishState(), session.origin, nodeOptions);
            if (this.closed || !this.acceptingWork) {
                await created.close().catch(() => { this.dbCloseUnverified = true; });
                return;
            }
            this.bindingFolder = folder;
            this.bindingRecord = record;
            if (record.scopeKey)
                this.activeScopeKey = record.scopeKey;
            this.runtime = created;
            this.offlineBootstrapPendingOnlineConfirm = true;
            this.localBootError = null;
            // Ensure bridge exists & reclaims persisted `relay.json` / `hook-http.json` / pipe immediately even while offline (R09).
            if (record.cliAgents !== false) {
                created.node.syncBridge?.();
                const bridge = created.node.bridge;
                if (bridge) {
                    if (record.origin && record.workspaceCoreId && record.deviceId) {
                        bridge.setScope(record.origin, record.workspaceCoreId, { deviceId: record.deviceId });
                    }
                    if (typeof bridge.ensureEndpointsReclaimed === "function") {
                        await bridge.ensureEndpointsReclaimed().catch(() => null);
                    }
                }
            }
        }
        catch (error) {
            this.localBootError = error instanceof Error ? error.message : String(error);
            this.deviceError = this.localBootError;
        }
    }
    findVerifiedLocalWorkspaceForSession(session) {
        if (!existsSync(this.devicesDir))
            return { status: "missing" };
        let entries;
        try {
            entries = readdirSync(this.devicesDir);
        }
        catch (error) {
            return { status: "error", error: `无法读取设备工作区目录: ${error instanceof Error ? error.message : String(error)}` };
        }
        for (const name of entries) {
            const folder = path.join(this.devicesDir, name);
            try {
                const st = lstatSync(folder);
                if (st.isSymbolicLink() || !st.isDirectory())
                    continue;
            }
            catch {
                continue;
            }
            const recordPath = path.join(folder, "binding.bin");
            if (!existsSync(recordPath))
                continue;
            const record = this.decryptRead(recordPath);
            if (!record) {
                return { status: "error", error: "本机设备绑定文件已损坏，无法本地就绪" };
            }
            // Require verified `credentialId` and matching origin so legacy unverified bindings still wait for Core proof (S2.15).
            if (!record.credentialId || record.origin !== session.origin)
                continue;
            if (record.sessionId && record.sessionId !== session.sessionId)
                continue;
            const keyPath = path.join(folder, "key.bin");
            if (!existsSync(keyPath)) {
                if (existsSync(path.join(folder, "device-secrets.db"))) {
                    return { status: "error", error: "本机凭据库密钥缺失，无法本地就绪" };
                }
                continue;
            }
            const keyB64 = this.decryptRead(keyPath);
            const vaultKey = typeof keyB64 === "string" && keyB64 ? Buffer.from(keyB64, "base64") : null;
            if (!vaultKey || vaultKey.length !== 32) {
                return { status: "error", error: "无法解密本机凭据库密钥，无法本地就绪" };
            }
            return { status: "found", folder, record, vaultKey };
        }
        return { status: "missing" };
    }
    /** True ONLY when draining for an update handoff (NOT stopping/closed/corrupt), allowing active turns to finish (R09). */
    isDrainingOnly() {
        if (this.closed || !this.acceptingWork || !this.draining || this.handoffExiting)
            return false;
        const ledgerRes = this.locks.tryReadDesiredState();
        if (!ledgerRes.ok || isStopDesired(ledgerRes.ledger))
            return false;
        return true;
    }
    getEndpointReclamationStatus() {
        const bridge = this.runtime?.node.bridge;
        if (bridge && typeof bridge.endpointStatus === "function") {
            return bridge.endpointStatus();
        }
        return {
            streamObserver: {
                enabled: false,
                listening: false,
                expectedPort: null,
                actualPort: null,
                expectedAddress: null,
                actualAddress: null,
                reclaimed: true,
                hasPersistedRoutes: false,
            },
            hookServer: null,
            hasLiveHerdrTerminals: false,
            allReclaimed: true,
        };
    }
    isLocalReady(ledgerRes) {
        if (this.closed || this.handoffExiting || !this.runtimeLock?.isHeld() || !this.ipc)
            return false;
        if (!ledgerRes.ok || isStopDesired(ledgerRes.ledger))
            return false;
        if (this.localBootError)
            return false;
        return true;
    }
    collectProtectedIdentities() {
        const out = [
            { pid: process.pid, executablePath: process.execPath, label: "desktop-daemon" },
        ];
        for (const entries of this.guiIdentitiesByConn.values()) {
            for (const entry of entries)
                out.push(entry);
        }
        return out;
    }
    /**
     * Synchronous gate consulted BEFORE accepting any new DCP call or mutating CLI op (F01 / S2.10).
     * Reads `desired-state.json` directly so even an IPC-offline stop written via `control.lock`
     * (or a corrupt/unreadable ledger) immediately freezes new work intake!
     */
    canAcceptNewWork() {
        if (this.closed || !this.acceptingWork || this.draining)
            return false;
        const ledgerRes = this.locks.tryReadDesiredState();
        if (!ledgerRes.ok) {
            // Fail closed on corrupt/unreadable desired-state.json (S2.10).
            this.acceptingWork = false;
            return false;
        }
        const ledger = ledgerRes.ledger;
        if (isStopDesired(ledger)) {
            // Pre-freeze conditional check: ONLY a not-yet-started, clean conditional stop originating from `active`
            // may avoid freezing V2 work (S2.09 / R6.01)!
            const cancellableToActive = ledger.stopCondition != null &&
                ledger.cleanupOutcome === "none" &&
                ledger.pendingCleanup.length === 0 &&
                ledger.unverifiedTargets.length === 0 &&
                (!ledger.cancelRestore || ledger.cancelRestore.desiredState === "active");
            if (cancellableToActive && this.isStopConditionSuperseded(ledger.stopCondition, true).superseded) {
                if (ledger.commandSeq > this.observedCommandSeq && !this.stopInFlight) {
                    void this.handleExternalStopLedger(ledger);
                }
                return true;
            }
            this.acceptingWork = false;
            if (ledger.commandSeq > this.observedCommandSeq || !this.stopInFlight) {
                void this.handleExternalStopLedger(ledger);
            }
            return false;
        }
        return true;
    }
    // -- Desired-state watcher & stop execution (F01 / R03) -----------------------------------
    startDesiredStateWatcher() {
        const checkLedger = () => {
            if (this.closed || this.stopInFlight)
                return;
            const ledgerRes = this.locks.tryReadDesiredState();
            if (!ledgerRes.ok) {
                this.acceptingWork = false;
                this.log("error", `desired-state.json unreadable/corrupt; froze intake: ${ledgerRes.error}`);
                return;
            }
            const ledger = ledgerRes.ledger;
            if (isStopDesired(ledger) && (ledger.commandSeq > this.observedCommandSeq || needsCleanupOnly(ledger))) {
                void this.handleExternalStopLedger(ledger);
            }
        };
        try {
            // On Windows, libuv aborts (`!_wcsnicmp(filename, dir, dirlen)`) if `fs.watch` is given an 8.3 short path
            // (such as `C:\Users\ADMINI~1\...` from `os.tmpdir()`); resolve via `realpathSync.native` first.
            const watchDir = typeof realpathSync.native === "function" ? realpathSync.native(this.locks.daemonDir) : this.locks.daemonDir;
            this.ledgerWatcher = watch(watchDir, (_eventType, fileName) => {
                if (!fileName || String(fileName).includes("desired-state")) {
                    checkLedger();
                }
            });
            this.ledgerWatcher.on("error", () => { });
        }
        catch {
            // Poll timer guarantees pickup even when fs.watch is unavailable.
        }
        this.ledgerPollTimer = setInterval(checkLedger, this.desiredStatePollMs);
        this.ledgerPollTimer.unref?.();
    }
    startPeriodicTick() {
        this.tickTimer = setInterval(() => {
            if (this.closed || this.stopInFlight)
                return;
            void (async () => {
                await this.refreshSessionIfNeeded();
                if (this.closed || this.stopInFlight)
                    return;
                if (this.pendingLedgerVersionSync && this.runtimeLock?.isHeld()) {
                    const syncTarget = this.pendingLedgerVersionSync;
                    const cur = this.sessionRecord;
                    if (!cur ||
                        this.sessionState !== "active" ||
                        cur.origin !== syncTarget.origin ||
                        cur.coreId !== syncTarget.coreId ||
                        cur.sessionId !== syncTarget.sessionId ||
                        cur.loginGeneration !== syncTarget.loginGeneration) {
                        // Discard stale deferred ledger sync after account switch, logout, or invalidation (S2.16)!
                        this.pendingLedgerVersionSync = null;
                    }
                    else {
                        try {
                            await this.locks.recordActiveScope(this.runtimeLock, {
                                loginGeneration: cur.loginGeneration,
                                tokenVersion: Math.max(syncTarget.tokenVersion, cur.tokenVersion),
                                scopeKey: this.activeScopeKey ?? syncTarget.scopeKey,
                            });
                            if (this.pendingLedgerVersionSync === syncTarget) {
                                this.pendingLedgerVersionSync = null;
                            }
                        }
                        catch (err) {
                            this.log("warn", `Deferred ledger version sync retry failed: ${err instanceof Error ? err.message : String(err)}`);
                        }
                    }
                }
                if (this.sessionState === "active" && this.sessionRecord) {
                    await this.flushPendingRevokes(this.sessionRecord).catch((err) => {
                        this.log("warn", `Periodic flushPendingRevokes failed: ${err instanceof Error ? err.message : String(err)}`);
                    });
                    if (this.runtime) {
                        await this.checkDeviceBinding();
                    }
                    else if (this.acceptingWork) {
                        this.enqueueConnect();
                    }
                }
            })().catch((err) => {
                this.log("warn", `Periodic daemon tick error: ${err instanceof Error ? err.message : String(err)}`);
            });
        }, this.tickIntervalMs);
        this.tickTimer.unref?.();
    }
    async handleExternalStopLedger(initialLedger) {
        if (this.externalStopCheckInFlight) {
            this.pendingExternalStopCheck = true;
            return;
        }
        this.externalStopCheckInFlight = true;
        try {
            let ledger = initialLedger;
            for (;;) {
                this.pendingExternalStopCheck = false;
                if (this.closed || this.stopInFlight)
                    return;
                const check = this.isStopConditionSuperseded(ledger.stopCondition, true);
                if (check.superseded && check.session && this.runtimeLock?.isHeld()) {
                    const cancelled = await this.locks
                        .cancelSupersededConditionalStop(this.runtimeLock, {
                        expectedCommandSeq: ledger.commandSeq,
                        loginGeneration: check.session.loginGeneration,
                        tokenVersion: check.session.tokenVersion,
                        scopeKey: this.activeScopeKey ?? undefined,
                        reason: "superseded_by_newer_session",
                    })
                        .catch(() => null);
                    if (cancelled?.cancelled) {
                        this.observedCommandSeq = Math.max(this.observedCommandSeq, cancelled.ledger.commandSeq);
                        if (isStopDesired(cancelled.ledger)) {
                            this.acceptingWork = false;
                            this.sessionState = cancelled.ledger.desiredState === "logged_out" ? "logged_out" : "stopped";
                            this.publishState();
                        }
                        this.log("info", `Skipped stale conditional stop seq=${ledger.commandSeq} (superseded by gen=${check.session.loginGeneration}, ver=${check.session.tokenVersion})`);
                        if (!this.pendingExternalStopCheck)
                            return;
                        const reread = this.locks.tryReadDesiredState();
                        if (reread.ok && isStopDesired(reread.ledger) && (reread.ledger.commandSeq > this.observedCommandSeq || needsCleanupOnly(reread.ledger))) {
                            ledger = reread.ledger;
                            continue;
                        }
                        return;
                    }
                    if (cancelled && cancelled.ledger.commandSeq > ledger.commandSeq) {
                        ledger = cancelled.ledger;
                        if (!isStopDesired(ledger)) {
                            this.observedCommandSeq = Math.max(this.observedCommandSeq, ledger.commandSeq);
                            return;
                        }
                        continue;
                    }
                    if (!cancelled) {
                        // Defer retry to next poll/watcher tick without stopping V2 runtime!
                        return;
                    }
                }
                const result = await this.executeStopForLedger(ledger, { revokeOnLogout: ledger.targetStopState === "logged_out" });
                if (result.skipped) {
                    this.observedCommandSeq = Math.max(this.observedCommandSeq, result.ledger.commandSeq);
                    if (!this.pendingExternalStopCheck)
                        return;
                    const reread = this.locks.tryReadDesiredState();
                    if (reread.ok && isStopDesired(reread.ledger) && (reread.ledger.commandSeq > this.observedCommandSeq || needsCleanupOnly(reread.ledger))) {
                        ledger = reread.ledger;
                        continue;
                    }
                    return;
                }
                this.ipc?.broadcast("stopStatus", result, (c) => c.tier === "gui_trusted" || c.tier === "uninstall_stop");
                await this.releaseAndClose();
                this.options.onExit?.(result.verified ? 0 : 1);
                return;
            }
        }
        finally {
            this.externalStopCheckInFlight = false;
        }
    }
    /**
     * Executes a full stop & owned-process cleanup for `targetState`, strictly holding `runtime.lock`,
     * persisting `pendingCleanup`, verifying exit of all owned processes, and advancing `cleanupCompletedSeq`
     * ONLY after verification passes (F01 / S2.03).
     */
    async executeStopIntent(targetState, options = {}) {
        const wantsRevoke = options.revoke === true || targetState === "logged_out";
        if (options.expectedIdentity && !this.matchesExpectedSession(options.expectedIdentity, undefined, { allowPendingLogoutTarget: wantsRevoke })) {
            return {
                stage: "skipped_session_mismatch",
                verified: false,
                skipped: true,
                reason: "session_mismatch",
                commandSeq: this.observedCommandSeq,
                unverifiedTargets: [],
                ledger: this.locks.readDesiredState(),
                session: this.getSessionSnapshot(),
            };
        }
        if (this.closed) {
            throw new Error("Daemon is closing; refusing new stop execution");
        }
        const scopedRevokeTarget = wantsRevoke
            ? (this.sessionRecord ?? this.pendingLogoutRevokeTarget ?? this.loadPersistedSession({ includeRevokeOnly: true }))
            : null;
        const effectiveScopeKey = this.activeScopeKey ?? this.bindingRecord?.scopeKey ?? undefined;
        const stopCondition = options.expectedIdentity
            ? {
                ...(options.expectedIdentity.origin ? { origin: options.expectedIdentity.origin } : {}),
                ...(options.expectedIdentity.coreId ? { coreId: options.expectedIdentity.coreId } : {}),
                ...(options.expectedIdentity.sessionId ? { sessionId: options.expectedIdentity.sessionId } : {}),
                loginGeneration: typeof options.expectedIdentity.loginGeneration === "number"
                    ? options.expectedIdentity.loginGeneration
                    : (scopedRevokeTarget?.loginGeneration ?? this.sessionRecord?.loginGeneration ?? 0),
                tokenVersion: typeof options.expectedIdentity.tokenVersion === "number"
                    ? options.expectedIdentity.tokenVersion
                    : (scopedRevokeTarget?.tokenVersion ?? this.sessionRecord?.tokenVersion ?? 0),
            }
            : null;
        const beforeCommitCheck = options.expectedIdentity || (wantsRevoke && scopedRevokeTarget)
            ? (current) => {
                if (options.expectedIdentity &&
                    !this.matchesExpectedSession(options.expectedIdentity, current, { allowPendingLogoutTarget: wantsRevoke })) {
                    return "session_mismatch";
                }
                if (wantsRevoke && scopedRevokeTarget) {
                    // If Account B took over while A's logout waited for `control.lock`, abort atomically BEFORE writing ledger (S2.19)!
                    if (this.sessionRecord && !NexBotDesktopDaemon.sameSessionRecord(this.sessionRecord, scopedRevokeTarget)) {
                        return "session_mismatch";
                    }
                    if (current.loginGeneration > scopedRevokeTarget.loginGeneration ||
                        (current.loginGeneration === scopedRevokeTarget.loginGeneration &&
                            (current.tokenVersion ?? 0) > scopedRevokeTarget.tokenVersion)) {
                        return "session_mismatch";
                    }
                }
                return null;
            }
            : undefined;
        const submitted = await this.locks.submitStopIntent({
            targetState,
            loginGeneration: scopedRevokeTarget?.loginGeneration ?? this.sessionRecord?.loginGeneration ?? 0,
            tokenVersion: scopedRevokeTarget?.tokenVersion ?? this.sessionRecord?.tokenVersion ?? 0,
            ...(effectiveScopeKey ? { scopeKey: effectiveScopeKey } : {}),
            ...(options.expectedIdentity?.loginGeneration !== undefined
                ? { maxLoginGeneration: options.expectedIdentity.loginGeneration }
                : {}),
            ...(options.expectedIdentity?.tokenVersion !== undefined
                ? { maxTokenVersion: options.expectedIdentity.tokenVersion }
                : {}),
            ...(options.expectedIdentity?.expectedCommandSeq !== undefined
                ? { expectedCommandSeq: options.expectedIdentity.expectedCommandSeq }
                : {}),
            ...(options.clearSessionTarget !== undefined ? { clearSessionTarget: options.clearSessionTarget } : {}),
            stopCondition,
            ...(beforeCommitCheck ? { beforeCommit: beforeCommitCheck } : {}),
            reason: options.reason ?? targetState,
        });
        if (submitted.skipped) {
            return {
                stage: "skipped_session_mismatch",
                verified: false,
                skipped: true,
                reason: submitted.reason,
                commandSeq: submitted.ledger.commandSeq,
                unverifiedTargets: [],
                ledger: submitted.ledger,
                session: this.getSessionSnapshot(),
            };
        }
        // Only record `pendingLogoutRevokeTarget` AFTER the stop intent atomically committed inside `control.lock` (S2.19)!
        if (wantsRevoke && scopedRevokeTarget) {
            this.pendingLogoutRevokeTarget = scopedRevokeTarget;
        }
        if (this.closed) {
            // Durable stop intent is already persisted in desired-state.json for the next Daemon's cleanup-only pass (S2.08).
            return {
                stage: "stop_recorded",
                verified: false,
                reason: "daemon_closing",
                commandSeq: submitted.ledger.commandSeq,
                unverifiedTargets: submitted.ledger.unverifiedTargets,
                ledger: submitted.ledger,
            };
        }
        if (this.stopInFlight) {
            const prior = await this.stopInFlight;
            if (this.closed) {
                const latestClosing = this.locks.tryReadDesiredState();
                return {
                    stage: "stop_recorded",
                    verified: false,
                    reason: "daemon_closing",
                    commandSeq: latestClosing.ok ? latestClosing.ledger.commandSeq : submitted.ledger.commandSeq,
                    unverifiedTargets: latestClosing.ok ? latestClosing.ledger.unverifiedTargets : [],
                    ledger: latestClosing.ok ? latestClosing.ledger : submitted.ledger,
                };
            }
            const latestRes = this.locks.tryReadDesiredState();
            const pendingRead = wantsRevoke ? this.readPendingRevokesStrict() : { ok: true, entries: [] };
            const hasPendingOrError = !pendingRead.ok || pendingRead.entries.length > 0;
            if (latestRes.ok &&
                (latestRes.ledger.commandSeq > prior.commandSeq ||
                    needsCleanupOnly(latestRes.ledger) ||
                    (wantsRevoke && (scopedRevokeTarget !== null || hasPendingOrError)))) {
                return this.executeStopForLedger(latestRes.ledger, {
                    revokeOnLogout: wantsRevoke || latestRes.ledger.targetStopState === "logged_out",
                    revokeSession: scopedRevokeTarget,
                });
            }
            return prior;
        }
        return this.executeStopForLedger(submitted.ledger, {
            revokeOnLogout: wantsRevoke,
            revokeSession: scopedRevokeTarget,
        });
    }
    async executeStopForLedger(initialLedger, options) {
        if (this.stopInFlight)
            return this.stopInFlight;
        if (this.closed) {
            return {
                stage: "stop_recorded",
                verified: false,
                reason: "daemon_closing",
                commandSeq: initialLedger.commandSeq,
                unverifiedTargets: initialLedger.unverifiedTargets,
                ledger: initialLedger,
            };
        }
        const work = (async () => {
            if (!this.runtimeLock?.isHeld()) {
                throw new Error("Cannot execute stop cleanup without holding runtime.lock");
            }
            let targetLedger = initialLedger;
            // Pre-freeze conditional stop check BEFORE flipping `acceptingWork = false` or tearing down V2 runtime (S2.09)!
            const initialSuperseded = this.isStopConditionSuperseded(targetLedger.stopCondition, true);
            if (initialSuperseded.superseded && initialSuperseded.session) {
                const cancelled = await this.locks.cancelSupersededConditionalStop(this.runtimeLock, {
                    expectedCommandSeq: targetLedger.commandSeq,
                    loginGeneration: initialSuperseded.session.loginGeneration,
                    tokenVersion: initialSuperseded.session.tokenVersion,
                    scopeKey: this.activeScopeKey ?? undefined,
                    reason: "execute_stop_superseded_conditional_stop",
                });
                if (cancelled.cancelled || !isStopDesired(cancelled.ledger)) {
                    this.observedCommandSeq = Math.max(this.observedCommandSeq, cancelled.ledger.commandSeq);
                    return {
                        stage: "skipped_session_mismatch",
                        verified: false,
                        skipped: true,
                        reason: "session_mismatch",
                        commandSeq: cancelled.ledger.commandSeq,
                        unverifiedTargets: [],
                        ledger: cancelled.ledger,
                        session: this.getSessionSnapshot(),
                    };
                }
                targetLedger = cancelled.ledger;
            }
            this.acceptingWork = false;
            this.stopCleanupCommitted = true;
            this.pendingLedgerVersionSync = null;
            this.bindingGeneration += 1;
            let finalResult = null;
            let revokedResult;
            let revokeStatusResult;
            let failedRevokeIds;
            let failedRevokeReasons;
            let runtimeTornDown = false;
            try {
                for (let attempt = 0; attempt < 5; attempt += 1) {
                    if (attempt > 0) {
                        targetLedger = this.locks.readDesiredState();
                        // Re-verify stop state AND stopCondition on every superseded retry — NEVER write cleanup progress onto `active` (S2.09)!
                        if (!isStopDesired(targetLedger)) {
                            if (!runtimeTornDown) {
                                this.acceptingWork = true;
                                return {
                                    stage: "skipped_session_mismatch",
                                    verified: false,
                                    skipped: true,
                                    reason: "superseded_by_active_state",
                                    commandSeq: targetLedger.commandSeq,
                                    unverifiedTargets: [],
                                    ledger: targetLedger,
                                    session: this.getSessionSnapshot(),
                                };
                            }
                            break;
                        }
                        if (!runtimeTornDown && targetLedger.stopCondition) {
                            const loopSuperseded = this.isStopConditionSuperseded(targetLedger.stopCondition, true);
                            if (loopSuperseded.superseded && loopSuperseded.session) {
                                const cancelled = await this.locks.cancelSupersededConditionalStop(this.runtimeLock, {
                                    expectedCommandSeq: targetLedger.commandSeq,
                                    loginGeneration: loopSuperseded.session.loginGeneration,
                                    tokenVersion: loopSuperseded.session.tokenVersion,
                                    scopeKey: this.activeScopeKey ?? undefined,
                                    reason: "execute_stop_loop_superseded_conditional_stop",
                                });
                                if (cancelled.cancelled || !isStopDesired(cancelled.ledger)) {
                                    this.observedCommandSeq = Math.max(this.observedCommandSeq, cancelled.ledger.commandSeq);
                                    if (!isStopDesired(cancelled.ledger)) {
                                        this.acceptingWork = true;
                                    }
                                    return {
                                        stage: "skipped_session_mismatch",
                                        verified: false,
                                        skipped: true,
                                        reason: "session_mismatch",
                                        commandSeq: cancelled.ledger.commandSeq,
                                        unverifiedTargets: [],
                                        ledger: cancelled.ledger,
                                        session: this.getSessionSnapshot(),
                                    };
                                }
                                targetLedger = cancelled.ledger;
                            }
                        }
                    }
                    const targetSeq = targetLedger.commandSeq;
                    this.observedCommandSeq = Math.max(this.observedCommandSeq, targetSeq);
                    // NEVER leak an earlier account's failed logout into a different account's normal `stop_all` (S2.19)!
                    const effectiveRevoke = options.revokeOnLogout || targetLedger.targetStopState === "logged_out";
                    // Build concrete pendingCleanup list BEFORE terminating so a mid-cleanup crash has full evidence.
                    const hadPriorPending = targetLedger.pendingCleanup.length > 0;
                    const hadPriorUnverified = targetLedger.unverifiedTargets.length > 0;
                    const pendingCleanup = [...targetLedger.pendingCleanup];
                    const liveCmdStarts = new Map();
                    const liveCmdCallIds = new Map();
                    const effectiveScope = targetLedger.scopeKey ?? this.activeScopeKey ?? this.bindingRecord?.scopeKey ?? undefined;
                    if (this.runtime) {
                        // Wait boundedly for spawn-time `processCreateTime` lookups to settle BEFORE recording `pendingCleanup` (S2.07).
                        const cmdIdentities = typeof this.runtime.node.awaitCommandIdentities === "function"
                            ? await this.runtime.node.awaitCommandIdentities(500)
                            : typeof this.runtime.node.activeCommandIdentities === "function"
                                ? this.runtime.node.activeCommandIdentities()
                                : Array.from(this.runtime.node.commands)
                                    .filter((c) => typeof c.pid === "number")
                                    .map((c) => ({ pid: c.pid, processCreateTime: null, callId: undefined }));
                        for (const cmd of cmdIdentities) {
                            if (cmd.processCreateTime)
                                liveCmdStarts.set(cmd.pid, cmd.processCreateTime);
                            if (cmd.callId)
                                liveCmdCallIds.set(cmd.pid, cmd.callId);
                            const itemId = cmd.callId ?? `cmd-${cmd.pid}`;
                            if (!pendingCleanup.some((p) => p.kind === "device_exec" && p.id === itemId)) {
                                pendingCleanup.push({
                                    kind: "device_exec",
                                    id: itemId,
                                    ...(effectiveScope ? { scopeKey: effectiveScope } : {}),
                                    pid: cmd.pid,
                                    ...(cmd.processCreateTime ? { processCreateTime: cmd.processCreateTime } : {}),
                                });
                            }
                        }
                        for (const prov of this.runtime.node.bridge?.openOwnedProvenance() ?? []) {
                            if (!pendingCleanup.some((p) => p.kind === "herdr_terminal" && p.id === prov.launchId)) {
                                pendingCleanup.push({
                                    kind: "herdr_terminal",
                                    id: prov.launchId,
                                    scopeKey: prov.scopeKey,
                                    launchId: prov.launchId,
                                    ...(prov.address ? { address: prov.address } : {}),
                                    ...(prov.pid ? { pid: prov.pid } : {}),
                                    ...(prov.processCreateTime ? { processCreateTime: prov.processCreateTime } : {}),
                                });
                            }
                        }
                    }
                    // Adopt the persisted ledger returned by `recordCleanupProgress` AND loop on `superseded` so
                    // every live target captured on the first stop enters `verifyPersistedScopeCleanup` (S2.03 / S2.09)!
                    const inProgress = await this.locks.recordCleanupProgress(this.runtimeLock, targetSeq, {
                        phase: "in_progress",
                        pendingCleanup,
                        reason: "cleanup_in_progress",
                    });
                    if (inProgress.superseded) {
                        targetLedger = inProgress.ledger;
                        if (!isStopDesired(targetLedger)) {
                            if (!runtimeTornDown) {
                                this.acceptingWork = true;
                                return {
                                    stage: "skipped_session_mismatch",
                                    verified: false,
                                    skipped: true,
                                    reason: "superseded_by_active_state",
                                    commandSeq: targetLedger.commandSeq,
                                    unverifiedTargets: [],
                                    ledger: targetLedger,
                                    session: this.getSessionSnapshot(),
                                };
                            }
                            break;
                        }
                        continue;
                    }
                    targetLedger = inProgress.ledger;
                    const unverified = [];
                    const nextCarried = [];
                    const active = this.runtime;
                    // Require BOTH that a bridge exists AND that it has completed DCP `bound` with matching target scope (S2.06)!
                    const activeHadBoundMatchingBridge = Boolean(active &&
                        (typeof active.node.hasBoundBridgeForScope === "function"
                            ? active.node.hasBoundBridgeForScope(effectiveScope ?? null)
                            : active.node.bridge && effectiveScope && active.node.bridge.getScopeKey() === effectiveScope));
                    this.runtime = null;
                    if (active) {
                        runtimeTornDown = true;
                        // Track active shutdown + DB close inside `closingRuntimes` so `releaseAndClose()` NEVER releases `runtime.lock` early (S2.08)!
                        const stopActiveTask = (async () => {
                            try {
                                const shutdown = await active.node.shutdownAndCleanup({
                                    stopOwnedCli: true,
                                    markActiveUnknown: true,
                                    reason: "已停止后台",
                                });
                                try {
                                    await active.close();
                                }
                                catch (closeErr) {
                                    this.dbCloseUnverified = true;
                                    const closeItem = {
                                        kind: "database",
                                        id: "runtime_close",
                                        reason: closeErr instanceof Error ? closeErr.message : String(closeErr),
                                    };
                                    unverified.push(closeItem);
                                    nextCarried.push({ item: closeItem });
                                }
                                if (shutdown.dbCloseUnverified) {
                                    this.dbCloseUnverified = true;
                                    const dbItem = {
                                        kind: "database",
                                        id: "cli_agents_db",
                                        reason: "CliAgentBridge database did not finish closing before timeout",
                                    };
                                    unverified.push(dbItem);
                                    nextCarried.push({ item: dbItem });
                                }
                                if (shutdown.approvalsPersistUnverified) {
                                    const approvalItem = {
                                        kind: "approval_closures",
                                        id: "pending_gone_requests",
                                        reason: "failed to durably persist closed approval request IDs before shutdown",
                                    };
                                    unverified.push(approvalItem);
                                    nextCarried.push({ item: approvalItem, scopeKey: effectiveScope });
                                }
                                for (const pid of shutdown.unverifiedCommands) {
                                    const callId = liveCmdCallIds.get(pid);
                                    const item = {
                                        kind: "device_exec",
                                        id: callId ?? String(pid),
                                        reason: "command did not exit during stop cleanup",
                                    };
                                    unverified.push(item);
                                    nextCarried.push({ item, pid, processCreateTime: liveCmdStarts.get(pid), scopeKey: effectiveScope, callId });
                                }
                                if (shutdown.cliCleanup) {
                                    let sawRuntimeScopeIssue = false;
                                    for (const f of shutdown.cliCleanup.failed) {
                                        const item = f.address === "runtime:agy" || f.address === "runtime:zcode"
                                            ? { kind: "runtime_scope", id: f.address, reason: f.detail }
                                            : f.launchId && f.launchId !== f.address
                                                ? { kind: "herdr_terminal", id: f.launchId, reason: f.detail }
                                                : { kind: "herdr_address", id: f.address, reason: f.detail };
                                        if (item.kind === "runtime_scope")
                                            sawRuntimeScopeIssue = true;
                                        unverified.push(item);
                                        nextCarried.push({ item, scopeKey: effectiveScope });
                                    }
                                    for (const u of shutdown.cliCleanup.unverified) {
                                        const item = u.launchId === "scope-runtimes"
                                            ? { kind: "runtime_scope", id: "scope-runtimes", reason: u.detail }
                                            : u.launchId === "scope-hc" || u.launchId === "active-launches"
                                                ? { kind: "herdr_scope", id: u.launchId, reason: u.detail }
                                                : u.launchId && u.launchId !== u.address
                                                    ? { kind: "herdr_terminal", id: u.launchId, reason: u.detail }
                                                    : u.address
                                                        ? { kind: "herdr_address", id: u.address, reason: u.detail }
                                                        : { kind: "herdr_scope", id: u.launchId || "unknown", reason: u.detail };
                                        if (item.kind === "runtime_scope")
                                            sawRuntimeScopeIssue = true;
                                        unverified.push(item);
                                        nextCarried.push({ item, scopeKey: effectiveScope });
                                    }
                                    if (shutdown.cliCleanup.runtimesStatus === "unverified" && !sawRuntimeScopeIssue) {
                                        const rtItem = {
                                            kind: "runtime_scope",
                                            id: "scope-runtimes",
                                            reason: "AGY/ZCode runtime cleanup unverified",
                                        };
                                        unverified.push(rtItem);
                                        nextCarried.push({ item: rtItem, scopeKey: effectiveScope });
                                    }
                                }
                            }
                            catch (stopErr) {
                                this.dbCloseUnverified = true;
                                const errItem = {
                                    kind: "runtime_shutdown",
                                    id: "shutdown",
                                    reason: stopErr instanceof Error ? stopErr.message : String(stopErr),
                                };
                                unverified.push(errItem);
                                nextCarried.push({ item: errItem });
                            }
                        })();
                        this.closingRuntimes.add(stopActiveTask);
                        try {
                            await stopActiveTask;
                        }
                        finally {
                            this.closingRuntimes.delete(stopActiveTask);
                        }
                        this.carriedLiveUnverified = [...this.carriedLiveUnverified, ...nextCarried];
                    }
                    // ALWAYS run persisted-scope verification BEFORE ever writing `verified` (S2.02 / S2.03 / S2.06 / S2.07)!
                    // Covers: active-crash persisted `node_calls` from previous Daemon process, pre-bound bridge with `"local"` scope,
                    // disabled CLI bridge, missing workspace directory, newly recorded first-stop `pendingCleanup`, and exact per-launch exit proof!
                    const effectiveLedgerForVerify = !targetLedger.scopeKey && effectiveScope ? { ...targetLedger, scopeKey: effectiveScope } : targetLedger;
                    const extraCliTargets = this.carriedLiveUnverified
                        .filter((c) => c.item.kind === "herdr_terminal" ||
                        c.item.kind === "herdr_address" ||
                        c.item.kind === "herdr_scope" ||
                        c.item.kind === "runtime_scope" ||
                        c.item.kind === "agy" ||
                        c.item.kind === "zcode")
                        .map((c) => ({ scopeKey: c.scopeKey, id: c.item.id, kind: c.item.kind }));
                    const persistedRes = await this.verifyPersistedScopeCleanup(effectiveLedgerForVerify, {
                        skipCliIfCleanAndNoDb: Boolean(active) &&
                            activeHadBoundMatchingBridge &&
                            !hadPriorPending &&
                            !hadPriorUnverified &&
                            effectiveLedgerForVerify.pendingCleanup.length === 0 &&
                            !this.hadPriorInvalidatedRuntime &&
                            nextCarried.length === 0 &&
                            extraCliTargets.length === 0,
                        extraCliTargetIds: extraCliTargets,
                    });
                    for (const item of persistedRes.unverified) {
                        if (!unverified.some((u) => u.kind === item.kind && u.id === item.id)) {
                            unverified.push(item);
                        }
                    }
                    if (persistedRes.unverified.length === 0) {
                        this.hadPriorInvalidatedRuntime = false;
                    }
                    if (!active) {
                        // Retry / re-check in same process: reconcile carried live items ONLY with exact verified exit proof (S2.03 / S2.07)!
                        const stillUnverified = [];
                        for (const carried of this.carriedLiveUnverified) {
                            if (carried.item.kind === "device_exec") {
                                if (carried.callId && persistedRes.verifiedNodeCallIds.has(carried.callId))
                                    continue;
                                if (persistedRes.verifiedNodeCallIds.has(carried.item.id))
                                    continue;
                                if (carried.pid && carried.processCreateTime) {
                                    const outcome = await endVerifiedProcessTreeWithOutcome(carried.pid, {
                                        platform: this.platform,
                                        expectedCreateTime: carried.processCreateTime,
                                    });
                                    if (outcome === "stopped")
                                        continue;
                                }
                            }
                            else if (carried.item.kind === "device_computer") {
                                const matchedVerified = Array.from(persistedRes.verifiedNodeCallKeys).some((k) => k.endsWith(`\0device_computer\0${carried.item.id}`));
                                if (matchedVerified)
                                    continue;
                            }
                            else if (carried.item.kind === "herdr_terminal" || carried.item.kind === "agy" || carried.item.kind === "zcode") {
                                const checkScope = carried.scopeKey ?? effectiveScope ?? "";
                                if (checkScope &&
                                    persistedRes.verifiedCleanCliScopes.has(checkScope) &&
                                    !persistedRes.stillUnverifiedCliIds.has(carried.item.id) &&
                                    persistedRes.verifiedExitedCliLaunches.has(`${checkScope}\0${carried.item.id}`)) {
                                    continue;
                                }
                            }
                            else if (carried.item.kind === "herdr_address") {
                                const checkScope = carried.scopeKey ?? effectiveScope ?? "";
                                if (checkScope &&
                                    persistedRes.verifiedScopeHcClean.has(checkScope) &&
                                    !persistedRes.stillUnverifiedCliIds.has(carried.item.id) &&
                                    persistedRes.verifiedCleanCliAddresses.has(`${checkScope}\0${carried.item.id}`)) {
                                    continue;
                                }
                            }
                            else if (carried.item.kind === "herdr_scope") {
                                const checkScope = carried.scopeKey ?? effectiveScope ?? "";
                                if (checkScope &&
                                    persistedRes.verifiedScopeHcClean.has(checkScope) &&
                                    !persistedRes.stillUnverifiedCliIds.has(carried.item.id)) {
                                    continue;
                                }
                            }
                            else if (carried.item.kind === "runtime_scope") {
                                const checkScope = carried.scopeKey ?? effectiveScope ?? "";
                                if (checkScope &&
                                    persistedRes.verifiedRuntimesClean.has(checkScope) &&
                                    !persistedRes.stillUnverifiedCliIds.has(carried.item.id)) {
                                    continue;
                                }
                            }
                            stillUnverified.push(carried);
                            if (!unverified.some((u) => u.kind === carried.item.kind && u.id === carried.item.id)) {
                                unverified.push(carried.item);
                            }
                        }
                        this.carriedLiveUnverified = stillUnverified;
                    }
                    let logoutClearSessionTarget = null;
                    const hadPriorSessionClear = targetLedger.unverifiedTargets.some((u) => u.kind === "session_clear" && u.id === "session.bin") ||
                        this.carriedLiveUnverified.some((c) => c.item.kind === "session_clear" && c.item.id === "session.bin");
                    if (effectiveRevoke) {
                        const diskSession = this.readDiskSessionForClear();
                        const legacyDisk = diskSession.status === "missing" ? this.readLegacyConnectionForClear() : null;
                        const legacyMatchesClearTarget = legacyDisk?.status === "present" &&
                            (!targetLedger.clearSessionTarget ||
                                targetLedger.clearSessionTarget.mode === "all" ||
                                NexBotDesktopDaemon.legacyMatchesTarget(legacyDisk.record, targetLedger.clearSessionTarget));
                        const sessionToRevoke = options.revokeSession ??
                            this.sessionRecord ??
                            this.pendingLogoutRevokeTarget ??
                            (diskSession.status === "present"
                                ? diskSession.record
                                : legacyMatchesClearTarget && legacyDisk?.status === "present"
                                    ? this.legacyRecordToReadOnlySession(legacyDisk.record)
                                    : null);
                        if (sessionToRevoke) {
                            this.noteSessionVersion(sessionToRevoke.loginGeneration, sessionToRevoke.tokenVersion);
                            const revokeOutcome = await this.reconcileLogoutRevocation(sessionToRevoke);
                            revokedResult = revokeOutcome.allConfirmed;
                            revokeStatusResult = revokeOutcome.status;
                            failedRevokeIds = revokeOutcome.failedDeviceIds;
                            failedRevokeReasons = revokeOutcome.failedReasons;
                            const exactClearTarget = targetLedger.clearSessionTarget ?? {
                                mode: "matching",
                                origin: sessionToRevoke.origin,
                                coreId: sessionToRevoke.coreId,
                                sessionId: sessionToRevoke.sessionId,
                                loginGeneration: sessionToRevoke.loginGeneration,
                                tokenVersion: sessionToRevoke.tokenVersion,
                            };
                            if (revokeOutcome.allConfirmed) {
                                // Confirmed remotely -> wipe persisted session & matching legacy token ONLY if disk/memory still matches `sessionToRevoke` (S2.19 / S2.21)!
                                const delRes = targetLedger.clearSessionTarget
                                    ? this.applyClearSessionTargetUnderRuntimeLock(targetLedger.clearSessionTarget)
                                    : this.deleteSessionIfMatchingUnderRuntimeLock(sessionToRevoke);
                                const reconciled = this.reconcileSessionClearOutcome(unverified, delRes, {
                                    hadPriorSessionClear,
                                });
                                if (!reconciled.settled) {
                                    logoutClearSessionTarget = exactClearTarget;
                                }
                            }
                            else {
                                // Retain token ONLY as `revokeOnly: true` AND ONLY if disk/memory still matches `sessionToRevoke` (NEVER overwrites B, S2.19)!
                                if (diskSession.status === "present" || this.sessionRecord || this.pendingLogoutRevokeTarget) {
                                    this.persistRevokeOnlyIfMatchingUnderRuntimeLock(sessionToRevoke);
                                }
                                if (targetLedger.clearSessionTarget || hadPriorSessionClear) {
                                    logoutClearSessionTarget = targetLedger.clearSessionTarget ?? exactClearTarget;
                                    this.upsertSessionClearUnverified(unverified, "awaiting confirmed remote revoke before clearing session.bin");
                                }
                            }
                        }
                        else if (diskSession.status === "read_failed") {
                            revokedResult = false;
                            revokeStatusResult = "unconfirmed";
                            failedRevokeIds = ["session.bin"];
                            failedRevokeReasons = { "session.bin": diskSession.reason };
                            this.upsertSessionClearUnverified(unverified, diskSession.reason);
                            logoutClearSessionTarget = targetLedger.clearSessionTarget ?? null;
                        }
                        else if (legacyDisk?.status === "read_failed") {
                            revokedResult = false;
                            revokeStatusResult = "unconfirmed";
                            failedRevokeIds = ["connection.bin"];
                            failedRevokeReasons = { "connection.bin": legacyDisk.reason };
                            this.upsertSessionClearUnverified(unverified, legacyDisk.reason);
                            logoutClearSessionTarget = targetLedger.clearSessionTarget ?? null;
                        }
                        else {
                            const pendingRead = this.readPendingRevokesStrict();
                            const discovered = this.discoverNodeDirectories();
                            const existingBindings = discovered.filter((d) => Boolean(d.deviceId || d.unreadableBinding || d.symlinkRejected));
                            let reconciledNoSessionClear = false;
                            if (!pendingRead.ok || pendingRead.entries.length > 0 || existingBindings.length > 0) {
                                revokedResult = false;
                                revokeStatusResult = "unconfirmed";
                                failedRevokeIds = Array.from(new Set([
                                    ...(!pendingRead.ok ? ["pending-revokes"] : pendingRead.entries.map((e) => e.deviceId)),
                                    ...existingBindings.map((d) => d.deviceId || path.basename(path.dirname(d.nodeDir)) || "binding").filter(Boolean),
                                ]));
                                failedRevokeReasons = Object.fromEntries(failedRevokeIds.map((id) => [
                                    id,
                                    id === "pending-revokes" && !pendingRead.ok ? pendingRead.error : "no_session_for_remote_revoke",
                                ]));
                            }
                            else if (revokedResult === undefined) {
                                revokedResult = true;
                                revokeStatusResult = "confirmed";
                                failedRevokeIds = [];
                                failedRevokeReasons = {};
                                const clearTarget = targetLedger.clearSessionTarget ?? { mode: "all" };
                                const delRes = this.applyClearSessionTargetUnderRuntimeLock(clearTarget);
                                const reconciled = this.reconcileSessionClearOutcome(unverified, delRes, {
                                    hadPriorSessionClear,
                                });
                                if (!reconciled.settled) {
                                    logoutClearSessionTarget = clearTarget;
                                }
                                reconciledNoSessionClear = true;
                            }
                            if (!reconciledNoSessionClear && targetLedger.clearSessionTarget) {
                                const delRes = this.applyClearSessionTargetUnderRuntimeLock(targetLedger.clearSessionTarget);
                                const reconciled = this.reconcileSessionClearOutcome(unverified, delRes, {
                                    hadPriorSessionClear,
                                });
                                if (!reconciled.settled) {
                                    logoutClearSessionTarget = targetLedger.clearSessionTarget;
                                }
                            }
                        }
                        if (!this.sessionRecord) {
                            this.sessionState = "logged_out";
                            this.broadcastSessionChanged();
                        }
                    }
                    else if (targetLedger.clearSessionTarget) {
                        const clearRes = this.applyClearSessionTargetUnderRuntimeLock(targetLedger.clearSessionTarget);
                        const reconciled = this.reconcileSessionClearOutcome(unverified, clearRes, {
                            hadPriorSessionClear,
                        });
                        if (reconciled.settled) {
                            if (!this.sessionRecord) {
                                this.sessionState = "logged_out";
                                this.broadcastSessionChanged();
                            }
                            else if (targetLedger.targetStopState === "stopped_by_user") {
                                this.sessionState = "stopped";
                            }
                        }
                    }
                    else if (targetLedger.targetStopState === "stopped_by_user") {
                        this.sessionState = "stopped";
                    }
                    const verified = unverified.length === 0 && !this.dbCloseUnverified;
                    const recorded = await this.locks.recordCleanupProgress(this.runtimeLock, targetSeq, {
                        phase: verified ? "verified" : "partial_unknown",
                        unverifiedTargets: unverified,
                        ...(!verified && logoutClearSessionTarget ? { clearSessionTarget: logoutClearSessionTarget } : {}),
                        reason: verified ? "cleanup_verified" : "cleanup_partial_unknown",
                    });
                    if (recorded.superseded) {
                        // A newer commandSeq arrived during cleanup; NEVER overwrite an `active` ledger (S2.09).
                        targetLedger = recorded.ledger;
                        if (!isStopDesired(targetLedger)) {
                            break;
                        }
                        continue;
                    }
                    finalResult = {
                        stage: recorded.stage,
                        verified,
                        commandSeq: targetSeq,
                        unverifiedTargets: unverified,
                        ledger: recorded.ledger,
                        session: this.getSessionSnapshot(),
                        ...(revokedResult !== undefined
                            ? {
                                revoked: revokedResult,
                                revokeStatus: revokeStatusResult,
                                failedRevokeDeviceIds: failedRevokeIds ?? [],
                                ...(failedRevokeReasons && Object.keys(failedRevokeReasons).length > 0 ? { failedRevokeReasons } : {}),
                            }
                            : {}),
                    };
                    break;
                }
            }
            finally {
                this.stopCleanupCommitted = false;
            }
            this.publishState();
            return (finalResult ?? {
                stage: "cleanup_partial_unknown",
                verified: false,
                commandSeq: targetLedger.commandSeq,
                unverifiedTargets: [{ kind: "daemon", id: "stop", reason: "stop sequence superseded repeatedly" }],
                ledger: this.locks.readDesiredState(),
                ...(revokedResult !== undefined
                    ? {
                        revoked: revokedResult,
                        revokeStatus: revokeStatusResult,
                        failedRevokeDeviceIds: failedRevokeIds ?? [],
                        ...(failedRevokeReasons && Object.keys(failedRevokeReasons).length > 0 ? { failedRevokeReasons } : {}),
                    }
                    : {}),
            });
        })();
        this.stopInFlight = work;
        try {
            return await work;
        }
        finally {
            if (this.stopInFlight === work)
                this.stopInFlight = null;
        }
    }
    closeActiveRuntime(options) {
        const active = this.runtime;
        this.runtime = null;
        if (!active)
            return Promise.resolve();
        const task = (async () => {
            if (options.stopOwnedCli) {
                try {
                    const res = await active.node.shutdownAndCleanup({ stopOwnedCli: true, markActiveUnknown: true, reason: options.reason });
                    if (res.dbCloseUnverified)
                        this.dbCloseUnverified = true;
                }
                catch {
                    this.dbCloseUnverified = true;
                }
            }
            try {
                await active.close();
            }
            catch {
                this.dbCloseUnverified = true;
            }
        })();
        this.closingRuntimes.add(task);
        const cleanupClose = () => {
            this.closingRuntimes.delete(task);
        };
        void task.then(cleanupClose, cleanupClose);
        return task;
    }
    // -- Tier-scoped state projections (S2.29: zero credentials & zero sensitive args in public_state!) --
    /** Minimal non-sensitive status projection for `public_state` / low-privilege tiers (S2.29). */
    publicSafeState() {
        const local = this.runtime?.node.publicState();
        const ledgerRes = this.locks.tryReadDesiredState();
        const activeCommands = this.runtime?.node.commands.size ?? 0;
        const bridge = this.runtime?.node.bridge;
        const activeCliSessions = bridge ? (typeof bridge.handoffActiveSessionCount === "function" ? bridge.handoffActiveSessionCount() : bridge.activeSessionCount()) : 0;
        const pendingApprovals = bridge ? (typeof bridge.handoffPendingApprovalCount === "function" ? bridge.handoffPendingApprovalCount() : bridge.pendingApprovalCount()) : 0;
        const unknownCalls = Array.isArray(local?.unknownCalls) ? local.unknownCalls : [];
        return {
            available: true,
            daemonPid: process.pid,
            desiredState: ledgerRes.ok ? ledgerRes.ledger.desiredState : "corrupt",
            commandSeq: ledgerRes.ok ? ledgerRes.ledger.commandSeq : 0,
            cleanupCompletedSeq: ledgerRes.ok ? ledgerRes.ledger.cleanupCompletedSeq : 0,
            sessionState: this.sessionState,
            status: this.deviceError || local?.status || this.deviceStatus,
            connected: Boolean(local?.connected),
            authorized: this.consentAllowed && this.sessionState === "active",
            exec: Boolean(this.bindingRecord?.exec),
            computer: Boolean(this.bindingRecord?.computer),
            computerSupported: this.runtime?.node.computer.available() ?? ["win32", "darwin", "linux"].includes(this.platform),
            cliAgents: {
                available: local ? Boolean(local.cliAgents) : true,
                enabled: this.bindingRecord?.cliAgents !== false,
                hc: local?.cliAgents?.hc ?? "starting",
            },
            unknownCallCount: unknownCalls.length,
            workload: {
                activeCommands,
                activeCliSessions,
                pendingApprovals,
                activeTotal: activeCommands + activeCliSessions + pendingApprovals,
            },
        };
    }
    /** Trusted GUI state projection (still zero credentials, and strips raw `arguments_json` from `unknownCalls`, S2.29). */
    publicState() {
        const local = this.runtime?.node.publicState();
        const ledgerRes = this.locks.tryReadDesiredState();
        const activeCommands = this.runtime?.node.commands.size ?? 0;
        const bridge = this.runtime?.node.bridge;
        const activeCliSessions = bridge ? (typeof bridge.handoffActiveSessionCount === "function" ? bridge.handoffActiveSessionCount() : bridge.activeSessionCount()) : 0;
        const pendingApprovals = bridge ? (typeof bridge.handoffPendingApprovalCount === "function" ? bridge.handoffPendingApprovalCount() : bridge.pendingApprovalCount()) : 0;
        const sanitizedUnknownCalls = Array.isArray(local?.unknownCalls)
            ? local.unknownCalls.map((row) => ({
                call_id: row.call_id,
                capability: row.capability,
                status: row.status,
                received_at: row.received_at,
                version: row.version,
            }))
            : [];
        return {
            available: true,
            daemonPid: process.pid,
            desiredState: ledgerRes.ok ? ledgerRes.ledger.desiredState : "corrupt",
            commandSeq: ledgerRes.ok ? ledgerRes.ledger.commandSeq : 0,
            cleanupCompletedSeq: ledgerRes.ok ? ledgerRes.ledger.cleanupCompletedSeq : 0,
            loginGeneration: this.resolveMonotonicVersion(this.sessionRecord, ledgerRes.ok ? ledgerRes.ledger : null).loginGeneration,
            tokenVersion: this.resolveMonotonicVersion(this.sessionRecord, ledgerRes.ok ? ledgerRes.ledger : null).tokenVersion,
            sessionState: this.sessionState,
            name: this.sessionRecord?.name ?? "此电脑",
            status: this.deviceError || local?.status || this.deviceStatus,
            connected: Boolean(local?.connected),
            deviceId: local?.deviceId || this.bindingRecord?.deviceId || "",
            credentialId: this.bindingRecord?.credentialId ?? "",
            authorized: this.consentAllowed && this.sessionState === "active",
            root: this.bindingRecord?.root || "",
            exec: Boolean(this.bindingRecord?.exec),
            computer: Boolean(this.bindingRecord?.computer),
            computerSupported: this.runtime?.node.computer.available() ?? ["win32", "darwin", "linux"].includes(this.platform),
            ...(this.macTccStatus ? { tcc: this.macTccStatus } : {}),
            cliAgents: {
                available: local ? Boolean(local.cliAgents) : true,
                enabled: this.bindingRecord?.cliAgents !== false,
                hc: local?.cliAgents?.hc ?? "starting",
                engines: local?.cliAgents?.engines ?? [],
            },
            unknownCalls: sanitizedUnknownCalls,
            activeCalls: typeof local?.activeCalls === "number"
                ? Number(local.activeCalls)
                : activeCommands,
            workload: {
                activeCommands,
                activeCliSessions,
                pendingApprovals,
                activeTotal: activeCommands + activeCliSessions + pendingApprovals,
            },
        };
    }
    /** Structured local readiness, workload, and endpoint reclamation status for Stage 3 update coordination. */
    getHandoffStatus() {
        const ledgerRes = this.locks.tryReadDesiredState();
        const endpoints = this.getEndpointReclamationStatus();
        const localReady = this.isLocalReady(ledgerRes);
        const safeWorkload = this.publicSafeState().workload;
        return {
            draining: this.draining,
            desiredState: ledgerRes.ok ? ledgerRes.ledger.desiredState : "corrupt",
            commandSeq: ledgerRes.ok ? ledgerRes.ledger.commandSeq : 0,
            localReady,
            ...(this.localBootError ? { localError: this.localBootError } : {}),
            runtimeLockHeld: Boolean(this.runtimeLock?.isHeld()),
            dbReady: !this.localBootError &&
                (this.sessionRecord === null ||
                    this.runtime !== null ||
                    this.findVerifiedLocalWorkspaceForSession(this.sessionRecord).status === "missing"),
            workload: safeWorkload,
            endpoints,
            endpointsReclaimed: endpoints.allReclaimed,
            hasLiveHerdrTerminals: endpoints.hasLiveHerdrTerminals,
            daemonPid: process.pid,
            daemonCreateTime: this.selfProcessCreateTime,
            appVersion: this.options.appVersion ?? null,
        };
    }
    publishState() {
        if (!this.ipc || this.closed)
            return;
        const gui = this.publicState();
        const guiJson = JSON.stringify(gui);
        if (guiJson !== this.lastPublishedGuiStateJson) {
            this.lastPublishedGuiStateJson = guiJson;
            this.ipc.broadcast("state", gui, (conn) => conn.tier === "gui_trusted" && this.subscribedGui.has(conn.id));
        }
        const pub = this.publicSafeState();
        const pubJson = JSON.stringify(pub);
        if (pubJson !== this.lastPublishedPublicStateJson) {
            this.lastPublishedPublicStateJson = pubJson;
            this.ipc.broadcast("state", pub, (conn) => this.subscribedPublic.has(conn.id) && !(conn.tier === "gui_trusted" && this.subscribedGui.has(conn.id)));
        }
    }
    // -- 4-tier IPC handler -------------------------------------------------------------------
    parseExpectedIdentity(params) {
        const rawExpected = params.expectedIdentity;
        if (!rawExpected || typeof rawExpected !== "object" || Array.isArray(rawExpected)) {
            return undefined;
        }
        const r = rawExpected;
        return {
            origin: typeof r.origin === "string" ? r.origin : undefined,
            coreId: typeof r.coreId === "string" ? r.coreId : undefined,
            sessionId: typeof r.sessionId === "string" ? r.sessionId : undefined,
            loginGeneration: typeof r.loginGeneration === "number" ? r.loginGeneration : undefined,
            tokenVersion: typeof r.tokenVersion === "number" ? r.tokenVersion : undefined,
            expectedCommandSeq: typeof r.expectedCommandSeq === "number"
                ? r.expectedCommandSeq
                : typeof params.expectedCommandSeq === "number"
                    ? params.expectedCommandSeq
                    : undefined,
        };
    }
    resolveMacAppBundlePath() {
        const exe = this.options.guiExecutable;
        if (!exe)
            return undefined;
        const macOsDir = path.dirname(exe);
        const contentsDir = path.dirname(macOsDir);
        const appDir = path.dirname(contentsDir);
        if (path.basename(macOsDir) === "MacOS" && path.basename(contentsDir) === "Contents" && appDir.endsWith(".app")) {
            return appDir;
        }
        return undefined;
    }
    getNexBotReportedInfo() {
        const version = this.options.appVersion?.trim() || undefined;
        const validSemver = Boolean(version && /^\d+\.\d+\.\d+$/.test(version));
        const installKind = this.platform === "win32" ? "windows-client" : this.platform === "darwin" ? "mac-app" : "linux-node";
        const updatePlatform = this.platform === "win32" ? "windows" : this.platform === "darwin" ? "mac" : undefined;
        let canRemoteUpgrade = false;
        let cannotUpgradeReason;
        if (this.options.fixtureMode) {
            cannotUpgradeReason = "隔离测试模式不支持后台升级";
        }
        else if (!validSemver) {
            cannotUpgradeReason = "开发模式不支持后台升级";
        }
        else if (this.platform === "win32") {
            if (this.options.guiExecutable &&
                existsSync(this.options.guiExecutable) &&
                this.options.uninstallerExecutable &&
                existsSync(this.options.uninstallerExecutable)) {
                canRemoteUpgrade = true;
            }
            else {
                cannotUpgradeReason = "当前安装方式不支持应用内升级";
            }
        }
        else if (this.platform === "darwin") {
            const appBundle = this.resolveMacAppBundlePath();
            if (appBundle && existsSync(appBundle)) {
                canRemoteUpgrade = true;
            }
            else {
                cannotUpgradeReason = "当前安装方式不支持应用内升级";
            }
        }
        else {
            cannotUpgradeReason = "当前平台不支持桌面后台升级";
        }
        return {
            ...(version ? { version } : {}),
            installKind,
            ...(updatePlatform ? { updatePlatform } : {}),
            canRemoteUpgrade,
            ...(cannotUpgradeReason ? { cannotUpgradeReason } : {}),
            runtimeMode: "daemon",
            guiAttached: this.subscribedGui.size > 0,
        };
    }
    clearPendingRemoteUpgrade() {
        if (this.pendingRemoteUpgrade?.timer) {
            clearTimeout(this.pendingRemoteUpgrade.timer);
        }
        this.pendingRemoteUpgrade = null;
    }
    deliverPendingRemoteUpgradeToGui() {
        const pending = this.pendingRemoteUpgrade;
        if (!pending || pending.delivered || this.subscribedGui.size === 0 || !this.ipc)
            return;
        pending.delivered = true;
        this.ipc.broadcast("remoteUpgradeRequested", {
            requestId: pending.requestId,
            ...(pending.targetVersion ? { targetVersion: pending.targetVersion } : {}),
            ...(pending.origin ? { origin: pending.origin } : {}),
        }, (conn) => conn.tier === "gui_trusted" && this.subscribedGui.has(conn.id));
    }
    handleRemoteNexBotUpgrade(request) {
        const info = this.getNexBotReportedInfo();
        const reportLocal = (status) => {
            this.runtime?.node.sendNexBotUpgradeStatus(status);
        };
        if (!info.canRemoteUpgrade) {
            reportLocal({
                phase: "failed",
                requestId: request.requestId,
                previousVersion: info.version,
                targetVersion: request.targetVersion,
                updatedAt: this.nowFn(),
                error: info.cannotUpgradeReason ?? "当前安装方式不支持后台升级",
            });
            return;
        }
        if (this.pendingRemoteUpgrade) {
            return;
        }
        const startedAt = this.nowFn();
        const pending = {
            requestId: request.requestId,
            targetVersion: request.targetVersion,
            origin: this.sessionRecord?.origin,
            startedAt,
            delivered: false,
            timer: undefined,
        };
        this.pendingRemoteUpgrade = pending;
        reportLocal({
            phase: "checking",
            requestId: request.requestId,
            previousVersion: info.version,
            targetVersion: request.targetVersion,
            startedAt,
            updatedAt: startedAt,
        });
        // If GUI is already attached, hand off immediately over IPC; otherwise launch GUI silently in background.
        if (this.subscribedGui.size > 0 && this.ipc) {
            this.deliverPendingRemoteUpgradeToGui();
        }
        else {
            try {
                const profileArgs = this.options.profileName && this.options.profileName !== "default"
                    ? [`--profile=${this.options.profileName}`]
                    : [];
                const extraArgs = [...profileArgs, "--background-upgrade", `--remote-upgrade-id=${request.requestId}`];
                if (this.platform === "win32" && this.options.guiExecutable) {
                    const child = spawn(this.options.guiExecutable, extraArgs, {
                        cwd: os.tmpdir(),
                        detached: true,
                        stdio: "ignore",
                        windowsHide: true,
                    });
                    child.on("error", () => { });
                    child.unref();
                }
                else if (this.platform === "darwin") {
                    const appBundle = this.resolveMacAppBundlePath();
                    if (!appBundle)
                        throw new Error("未找到 NexBot.app 安装路径");
                    const child = spawn("/usr/bin/open", ["-g", "-j", "-a", appBundle, "--args", ...extraArgs], {
                        cwd: os.tmpdir(),
                        detached: true,
                        stdio: "ignore",
                    });
                    child.on("error", () => { });
                    child.unref();
                }
                else {
                    throw new Error("无法启动本机更新程序");
                }
            }
            catch (error) {
                this.clearPendingRemoteUpgrade();
                reportLocal({
                    phase: "failed",
                    requestId: request.requestId,
                    previousVersion: info.version,
                    targetVersion: request.targetVersion,
                    updatedAt: this.nowFn(),
                    error: error instanceof Error && error.message ? error.message : "启动本机更新程序失败",
                });
                return;
            }
        }
        // Watchdog: if the GUI fails to attach or acknowledge progress within 45 s, report a clear error.
        pending.timer = setTimeout(() => {
            if (this.pendingRemoteUpgrade?.requestId !== request.requestId)
                return;
            this.clearPendingRemoteUpgrade();
            reportLocal({
                phase: "failed",
                requestId: request.requestId,
                previousVersion: info.version,
                targetVersion: request.targetVersion,
                updatedAt: this.nowFn(),
                error: "本机更新程序未响应，请在该设备客户端内手动更新",
            });
        }, 45_000);
        pending.timer.unref?.();
    }
    async handleIpcRequest(conn, op, params) {
        switch (op) {
            case "ping":
                return { ok: true, pid: process.pid, tier: conn.tier };
            case "get_state":
                return conn.tier === "gui_trusted" ? this.publicState() : this.publicSafeState();
            case "subscribe_public":
                this.subscribedPublic.add(conn.id);
                return { subscribed: true, state: this.publicSafeState() };
            case "subscribe": {
                const wasEmpty = this.subscribedGui.size === 0;
                this.subscribedGui.add(conn.id);
                this.subscribedPublic.add(conn.id);
                if (wasEmpty) {
                    this.runtime?.node.sendNexBotInfo();
                }
                if (this.pendingRemoteUpgrade && !this.pendingRemoteUpgrade.delivered) {
                    setTimeout(() => this.deliverPendingRemoteUpgradeToGui(), 50).unref?.();
                }
                return {
                    subscribed: true,
                    state: this.publicState(),
                    session: this.getSessionSnapshot(),
                };
            }
            case "report_upgrade_status": {
                const parsed = parseDeviceNexBotUpgradeStatus(params, this.nowFn());
                if (!parsed)
                    throw new Error("Invalid upgrade status");
                const active = this.pendingRemoteUpgrade;
                if (active && (!parsed.requestId || parsed.requestId === active.requestId)) {
                    if (active.timer) {
                        clearTimeout(active.timer);
                        active.timer = undefined;
                    }
                    if (parsed.phase === "restarting" || parsed.phase === "succeeded" || parsed.phase === "failed") {
                        this.clearPendingRemoteUpgrade();
                    }
                }
                this.runtime?.node.sendNexBotUpgradeStatus({
                    ...parsed,
                    requestId: parsed.requestId ?? active?.requestId,
                    previousVersion: parsed.previousVersion ?? this.options.appVersion,
                });
                return { ok: true };
            }
            case "get_session_snapshot":
                return this.getSessionSnapshot();
            case "check_session_auth":
                return this.checkSessionAuth({
                    loginGeneration: typeof params.loginGeneration === "number" ? params.loginGeneration : undefined,
                    tokenVersion: typeof params.tokenVersion === "number" ? params.tokenVersion : undefined,
                });
            case "sync_protected_identities": {
                const list = Array.isArray(params.identities)
                    ? params.identities
                        .filter((e) => Boolean(e && typeof e === "object" && !Array.isArray(e)))
                        .slice(0, 64)
                    : [];
                this.guiIdentitiesByConn.set(conn.id, list);
                return { count: list.length };
            }
            case "set_session":
                return this.runSerializedSessionMutation(async () => {
                    const s = params.session;
                    if (!s ||
                        typeof s.origin !== "string" ||
                        typeof s.token !== "string" ||
                        typeof s.coreId !== "string" ||
                        typeof s.sessionId !== "string" ||
                        typeof s.expiresAt !== "number") {
                        throw new Error("Invalid session payload");
                    }
                    this.assertOriginAllowed(s.origin);
                    if (this.refreshInFlight)
                        await this.refreshInFlight;
                    const interactive = params.interactive !== false;
                    const autoRelaunch = params.autoRelaunch === true;
                    const isNewLogin = params.isNewLogin === true;
                    const reqLoginGen = typeof params.loginGeneration === "number" ? params.loginGeneration : undefined;
                    const reqTokenVer = typeof params.tokenVersion === "number" ? params.tokenVersion : undefined;
                    const expectedCommandSeq = typeof params.expectedCommandSeq === "number" ? params.expectedCommandSeq : undefined;
                    const beforeRecord = this.sessionRecord;
                    const currentLedger = this.locks.readDesiredState();
                    if (this.closed) {
                        return { accepted: false, reason: "daemon_closing", session: this.getSessionSnapshot(), state: this.publicState() };
                    }
                    if (expectedCommandSeq !== undefined && currentLedger.commandSeq !== expectedCommandSeq) {
                        return { accepted: false, reason: "stop_preempted", session: this.getSessionSnapshot(), state: this.publicState() };
                    }
                    const sameSession = Boolean(beforeRecord &&
                        beforeRecord.origin === s.origin &&
                        beforeRecord.coreId === s.coreId &&
                        beforeRecord.sessionId === s.sessionId);
                    // Reject stale snapshot attaches / older versions while an active session already exists (S2.16 / R05).
                    if (!isNewLogin && beforeRecord && this.sessionState === "active") {
                        if (reqLoginGen !== undefined &&
                            (reqLoginGen < beforeRecord.loginGeneration ||
                                (reqLoginGen === beforeRecord.loginGeneration && (reqTokenVer ?? 0) < beforeRecord.tokenVersion))) {
                            return { accepted: false, reason: "stale_session_version", session: this.getSessionSnapshot(), state: this.publicState() };
                        }
                        if (sameSession && s.token !== beforeRecord.token && s.expiresAt <= beforeRecord.expiresAt) {
                            this.enqueueConnect();
                            return { accepted: true, session: this.getSessionSnapshot(), state: this.publicState() };
                        }
                        if (!sameSession && !interactive) {
                            return { accepted: false, reason: "stale_session_identity", session: this.getSessionSnapshot(), state: this.publicState() };
                        }
                    }
                    const isConcurrentlyRotated = () => {
                        if (!sameSession || !beforeRecord || !this.sessionRecord)
                            return false;
                        return (this.sessionRecord.origin !== beforeRecord.origin ||
                            this.sessionRecord.coreId !== beforeRecord.coreId ||
                            this.sessionRecord.sessionId !== beforeRecord.sessionId ||
                            this.sessionRecord.loginGeneration > beforeRecord.loginGeneration ||
                            this.sessionRecord.tokenVersion > beforeRecord.tokenVersion);
                    };
                    const nextGen = sameSession
                        ? beforeRecord.loginGeneration
                        : Math.max(beforeRecord?.loginGeneration ?? 0, currentLedger.loginGeneration) + 1;
                    const nextVer = sameSession
                        ? (s.token !== beforeRecord.token ? beforeRecord.tokenVersion + 1 : beforeRecord.tokenVersion)
                        : 1;
                    // Commit `desired-state.json` under `control.lock` BEFORE clearing/closing A's runtime, re-verifying
                    // concurrent rotation and version INSIDE `beforeCommit` so a rejected commit NEVER advances `commandSeq` (S2.16)!
                    const resume = await this.locks.submitResumeActive({
                        loginGeneration: nextGen,
                        tokenVersion: nextVer,
                        scopeKey: sameSession ? this.activeScopeKey : null,
                        interactiveUserAction: interactive,
                        autoRelaunch,
                        ...(expectedCommandSeq !== undefined ? { expectedCommandSeq } : {}),
                        beforeCommit: (current) => {
                            if (this.closed)
                                return "daemon_closing";
                            if (isConcurrentlyRotated())
                                return "rotated_concurrently";
                            if (!isNewLogin &&
                                reqLoginGen !== undefined &&
                                (reqLoginGen < current.loginGeneration ||
                                    (reqLoginGen === current.loginGeneration && (reqTokenVer ?? 0) < (current.tokenVersion ?? 0)))) {
                                return "stale_session_version";
                            }
                            return null;
                        },
                        reason: sameSession ? "session_attach" : "user_login",
                    });
                    if (!resume.resumed) {
                        return { accepted: false, reason: resume.reason, session: this.getSessionSnapshot(), state: this.publicState() };
                    }
                    // Re-check for concurrent rotation or newer stop command that arrived right after `control.lock` (S2.16).
                    const afterLedger = this.locks.readDesiredState();
                    if (this.closed || isStopDesired(afterLedger) || afterLedger.commandSeq > resume.ledger.commandSeq) {
                        return { accepted: false, reason: this.closed ? "daemon_closing" : "stop_preempted", session: this.getSessionSnapshot(), state: this.publicState() };
                    }
                    if (isConcurrentlyRotated()) {
                        return { accepted: false, reason: "rotated_concurrently", session: this.getSessionSnapshot(), state: this.publicState() };
                    }
                    // Account / session switch committed: synchronously freeze old generation and tear down A's runtime
                    // BEFORE persisting/connecting B so late A pairing replies can NEVER hijack B (S2.04 / S2.16)!
                    if (!sameSession) {
                        this.bindingGeneration += 1;
                        this.acceptingWork = false;
                        this.bindingRecord = null;
                        this.bindingFolder = null;
                        this.consentFile = null;
                        this.consentAllowed = false;
                        this.activeScopeKey = null;
                        this.deviceError = "";
                        this.deviceStatus = "未连接";
                        this.pendingLogoutRevokeTarget = null;
                        this.pendingLedgerVersionSync = null;
                        await this.closeActiveRuntime({ stopOwnedCli: false });
                        // Re-check after awaiting old runtime close: if a stop or close arrived, refuse activating B (S2.16)!
                        const postCloseLedger = this.locks.readDesiredState();
                        if (this.closed || isStopDesired(postCloseLedger) || postCloseLedger.commandSeq > resume.ledger.commandSeq) {
                            return { accepted: false, reason: this.closed ? "daemon_closing" : "stop_preempted", session: this.getSessionSnapshot(), state: this.publicState() };
                        }
                    }
                    this.observedCommandSeq = resume.ledger.commandSeq;
                    this.acceptingWork = true;
                    this.sessionState = "active";
                    this.sessionInvalidReason = "";
                    const nextRecord = {
                        version: 1,
                        loginGeneration: nextGen,
                        tokenVersion: nextVer,
                        sessionId: s.sessionId,
                        coreId: s.coreId,
                        origin: s.origin,
                        name: typeof s.name === "string" && s.name ? s.name : (beforeRecord?.name ?? (os.hostname() || "此电脑")),
                        ...(typeof s.account === "string" ? { account: s.account } : {}),
                        token: s.token,
                        expiresAt: s.expiresAt,
                        refreshCeiling: 0,
                        updatedAt: this.nowFn(),
                    };
                    this.sessionRecord = nextRecord;
                    this.noteSessionVersion(nextRecord.loginGeneration, nextRecord.tokenVersion);
                    this.pendingLogoutRevokeTarget = null;
                    this.pendingLedgerVersionSync = null;
                    this.persistSession(nextRecord);
                    this.broadcastSessionChanged();
                    this.enqueueConnect();
                    return { accepted: true, session: this.getSessionSnapshot(), state: this.publicState() };
                });
            case "resume_active":
                return this.runSerializedSessionMutation(async () => {
                    const interactive = params.interactive === true;
                    const autoRelaunch = params.autoRelaunch === true;
                    const expectedCommandSeq = typeof params.expectedCommandSeq === "number" ? params.expectedCommandSeq : undefined;
                    if (this.refreshInFlight)
                        await this.refreshInFlight;
                    const beforeLedger = this.locks.readDesiredState();
                    if (expectedCommandSeq !== undefined && beforeLedger.commandSeq !== expectedCommandSeq) {
                        return { resumed: false, reason: "stop_preempted", state: this.publicState(), session: this.getSessionSnapshot() };
                    }
                    // Verify we have a valid, unexpired, non-revokeOnly session matching current `(loginGeneration, tokenVersion)` BEFORE flipping to `active` (S2.16 / S2.19)!
                    const minGen = beforeLedger.loginGeneration;
                    const minVer = beforeLedger.tokenVersion ?? 0;
                    const memCandidate = this.sessionRecord &&
                        this.sessionRecord.revokeOnly !== true &&
                        (minGen <= 0 ||
                            this.sessionRecord.loginGeneration > minGen ||
                            (this.sessionRecord.loginGeneration === minGen && this.sessionRecord.tokenVersion >= minVer))
                        ? this.sessionRecord
                        : null;
                    const candidate = memCandidate ??
                        this.loadPersistedSession({ minLoginGeneration: minGen, minTokenVersion: minVer });
                    if (!candidate || candidate.expiresAt <= this.nowFn()) {
                        return { resumed: false, reason: "no_valid_session", state: this.publicState(), session: this.getSessionSnapshot() };
                    }
                    const candidateGen = candidate.loginGeneration;
                    const candidateVer = candidate.tokenVersion;
                    const candidateIdentity = `${candidate.origin}|${candidate.coreId}|${candidate.sessionId}`;
                    const rotatedOrChanged = () => {
                        if (this.closed)
                            return true;
                        const cur = this.sessionRecord;
                        if (!cur)
                            return false;
                        const curIdentity = `${cur.origin}|${cur.coreId}|${cur.sessionId}`;
                        return (curIdentity !== candidateIdentity ||
                            cur.loginGeneration > candidateGen ||
                            (cur.loginGeneration === candidateGen && cur.tokenVersion > candidateVer));
                    };
                    this.assertOriginAllowed(candidate.origin);
                    try {
                        const verified = await this.requestFn(candidate.origin, "/api/session", { token: candidate.token });
                        if (rotatedOrChanged()) {
                            return { resumed: false, reason: "rotated_concurrently", state: this.publicState(), session: this.getSessionSnapshot() };
                        }
                        if (verified.authenticated !== true ||
                            verified.sessionId !== candidate.sessionId ||
                            verified.coreId !== candidate.coreId) {
                            await this.handleSessionInvalidated("登录已失效，请重新登录", {
                                origin: candidate.origin,
                                coreId: candidate.coreId,
                                sessionId: candidate.sessionId,
                                loginGeneration: candidateGen,
                                tokenVersion: candidateVer,
                            });
                            return { resumed: false, reason: "session_invalidated", state: this.publicState(), session: this.getSessionSnapshot() };
                        }
                    }
                    catch (error) {
                        if (rotatedOrChanged()) {
                            // Stale candidate 401 MUST NEVER invalidate a newer rotated session (S2.16)!
                            return { resumed: false, reason: "rotated_concurrently", state: this.publicState(), session: this.getSessionSnapshot() };
                        }
                        if (isLoginHttpRejected(error)) {
                            await this.handleSessionInvalidated("登录已失效，请重新登录", {
                                origin: candidate.origin,
                                coreId: candidate.coreId,
                                sessionId: candidate.sessionId,
                                loginGeneration: candidateGen,
                                tokenVersion: candidateVer,
                            });
                            return { resumed: false, reason: "session_invalidated", state: this.publicState(), session: this.getSessionSnapshot() };
                        }
                        return { resumed: false, reason: "session_verify_failed", state: this.publicState(), session: this.getSessionSnapshot() };
                    }
                    const currentLedger = this.locks.readDesiredState();
                    if (this.closed) {
                        return { resumed: false, reason: "daemon_closing", state: this.publicState(), session: this.getSessionSnapshot() };
                    }
                    if (expectedCommandSeq !== undefined && currentLedger.commandSeq !== expectedCommandSeq) {
                        return { resumed: false, reason: "stop_preempted", state: this.publicState(), session: this.getSessionSnapshot() };
                    }
                    const nextGen = Math.max(1, candidate.loginGeneration, currentLedger.loginGeneration);
                    const resume = await this.locks.submitResumeActive({
                        loginGeneration: nextGen,
                        tokenVersion: candidateVer,
                        interactiveUserAction: interactive,
                        autoRelaunch,
                        ...(expectedCommandSeq !== undefined ? { expectedCommandSeq } : {}),
                        beforeCommit: () => (this.closed ? "daemon_closing" : rotatedOrChanged() ? "rotated_concurrently" : null),
                        reason: "resume_active",
                    });
                    if (!resume.resumed) {
                        return { resumed: false, reason: resume.reason, state: this.publicState(), session: this.getSessionSnapshot() };
                    }
                    const afterLedger = this.locks.readDesiredState();
                    if (this.closed || isStopDesired(afterLedger) || afterLedger.commandSeq > resume.ledger.commandSeq) {
                        return { resumed: false, reason: "stop_preempted", state: this.publicState(), session: this.getSessionSnapshot() };
                    }
                    if (rotatedOrChanged()) {
                        return { resumed: false, reason: "rotated_concurrently", state: this.publicState(), session: this.getSessionSnapshot() };
                    }
                    this.observedCommandSeq = resume.ledger.commandSeq;
                    this.acceptingWork = true;
                    this.sessionRecord = candidate;
                    this.noteSessionVersion(candidate.loginGeneration, candidate.tokenVersion);
                    this.pendingLedgerVersionSync = null;
                    this.sessionState = "active";
                    this.sessionInvalidReason = "";
                    this.broadcastSessionChanged();
                    this.enqueueConnect();
                    return { resumed: true, state: this.publicState(), session: this.getSessionSnapshot() };
                });
            case "set_cli_agents": {
                if (typeof params.enabled !== "boolean")
                    throw new Error("Invalid enabled flag");
                if (!this.bindingRecord || !this.bindingFolder || !this.sessionRecord)
                    throw new Error("请等待此电脑完成登录");
                this.bindingRecord = { ...this.bindingRecord, cliAgents: params.enabled };
                this.encryptWrite(path.join(this.bindingFolder, "binding.bin"), this.bindingRecord);
                if (this.runtime) {
                    this.runtime.node.configure({ ...this.bindingRecord, origin: this.sessionRecord.origin });
                }
                this.publishState();
                return this.publicState();
            }
            case "set_computer": {
                if (typeof params.enabled !== "boolean")
                    throw new Error("Invalid enabled flag");
                if (!this.bindingRecord || !this.bindingFolder || !this.sessionRecord)
                    throw new Error("请等待此电脑完成登录");
                if (params.enabled && this.platform === "darwin") {
                    this.macTccStatus = this.checkMacTccFn ? this.checkMacTccFn() : null;
                    if (!this.macTccStatus || !this.macTccStatus.accessibility || !this.macTccStatus.screenRecording) {
                        throw new Error("本机缺少辅助功能或录屏权限，无法启用屏幕控制");
                    }
                }
                const computerReady = this.runtime ? this.runtime.node.computer.available() : true;
                if (params.enabled && !computerReady)
                    throw new Error("本机 computer use 运行时不可用");
                this.bindingRecord = { ...this.bindingRecord, computerEnabled: params.enabled, computer: params.enabled && computerReady };
                this.encryptWrite(path.join(this.bindingFolder, "binding.bin"), this.bindingRecord);
                if (this.runtime) {
                    this.runtime.node.configure({ ...this.bindingRecord, origin: this.sessionRecord.origin });
                }
                this.publishState();
                return this.publicState();
            }
            case "reconcile": {
                if (!this.runtime)
                    throw new Error("此电脑未连接");
                if (typeof params.callId !== "string" || typeof params.version !== "number")
                    throw new Error("Invalid reconcile parameters");
                this.runtime.node.reconcile(params.callId, params.version);
                this.publishState();
                return this.publicState();
            }
            case "logout": {
                const expectedIdentity = this.parseExpectedIdentity(params);
                if (expectedIdentity) {
                    await this.sessionMutationQueue.catch(() => { });
                    if (!this.matchesExpectedSession(expectedIdentity, undefined, { allowPendingLogoutTarget: true })) {
                        return {
                            stage: "skipped_session_mismatch",
                            verified: false,
                            skipped: true,
                            reason: "session_mismatch",
                            commandSeq: this.observedCommandSeq,
                            unverifiedTargets: [],
                            ledger: this.locks.readDesiredState(),
                            session: this.getSessionSnapshot(),
                        };
                    }
                }
                const result = await this.executeStopIntent("logged_out", {
                    reason: "user_logout",
                    revoke: true,
                    ...(expectedIdentity ? { expectedIdentity } : {}),
                });
                return result;
            }
            case "stop_all": {
                const clearSession = params.clearSession === true;
                const expectedIdentity = this.parseExpectedIdentity(params);
                // Guard conditional auth-invalidation stops against concurrent account switch / newer login / V2 rotation (S2.09 / S2.21)!
                if (expectedIdentity) {
                    await this.sessionMutationQueue.catch(() => { });
                    if (!this.matchesExpectedSession(expectedIdentity)) {
                        return {
                            stage: "skipped_session_mismatch",
                            verified: false,
                            skipped: true,
                            reason: "session_mismatch",
                            commandSeq: this.observedCommandSeq,
                            unverifiedTargets: [],
                            ledger: this.locks.readDesiredState(),
                            session: this.getSessionSnapshot(),
                        };
                    }
                }
                const clearSessionTarget = clearSession
                    ? expectedIdentity
                        ? {
                            mode: "matching",
                            ...(expectedIdentity.origin ? { origin: expectedIdentity.origin } : {}),
                            ...(expectedIdentity.coreId ? { coreId: expectedIdentity.coreId } : {}),
                            ...(expectedIdentity.sessionId ? { sessionId: expectedIdentity.sessionId } : {}),
                            ...(typeof expectedIdentity.loginGeneration === "number"
                                ? { loginGeneration: expectedIdentity.loginGeneration }
                                : {}),
                            ...(typeof expectedIdentity.tokenVersion === "number"
                                ? { tokenVersion: expectedIdentity.tokenVersion }
                                : {}),
                        }
                        : { mode: "all" }
                    : undefined;
                const result = await this.executeStopIntent("stopped_by_user", {
                    reason: "user_stop_all",
                    revoke: false,
                    ...(expectedIdentity ? { expectedIdentity } : {}),
                    ...(clearSessionTarget ? { clearSessionTarget } : {}),
                });
                if (result.skipped) {
                    return result;
                }
                // Schedule clean daemon exit right after delivering reply to GUI.
                setTimeout(() => {
                    void this.releaseAndClose().then(() => this.options.onExit?.(result.verified ? 0 : 1));
                }, 50).unref?.();
                return result;
            }
            case "uninstall_stop": {
                const result = await this.executeStopIntent("stopped_by_user", { reason: "uninstall_stop", revoke: false });
                setTimeout(() => {
                    void this.releaseAndClose().then(() => this.options.onExit?.(result.verified ? 0 : 1));
                }, 50).unref?.();
                return result;
            }
            case "handoff_status": {
                return this.getHandoffStatus();
            }
            case "enter_draining": {
                if (!this.runtimeLock?.isHeld())
                    throw new Error("runtime.lock not held");
                if (this.handoffExiting)
                    return { ok: false, reason: "handoff_already_prepared" };
                const res = await this.locks.setDraining(this.runtimeLock, true, "update_handoff");
                if (!res.ok)
                    return { ok: false, reason: "stop_preempted", ledger: res.ledger };
                this.draining = true;
                this.publishState();
                return {
                    ok: true,
                    ledger: res.ledger,
                    workload: this.publicSafeState().workload,
                    daemonPid: process.pid,
                    daemonCreateTime: this.selfProcessCreateTime,
                };
            }
            case "cancel_draining": {
                if (!this.runtimeLock?.isHeld())
                    throw new Error("runtime.lock not held");
                if (this.handoffExiting)
                    return { ok: false, reason: "handoff_already_prepared" };
                const res = await this.locks.setDraining(this.runtimeLock, false, "update_handoff_cancelled");
                if (res.ok) {
                    this.draining = false;
                    this.publishState();
                }
                return { ok: res.ok, ledger: res.ledger };
            }
            case "prepare_handoff": {
                if (!this.runtimeLock?.isHeld()) {
                    return { ok: false, reason: "runtime_lock_not_held" };
                }
                if (this.handoffExiting) {
                    return {
                        ok: true,
                        handoffPrepared: true,
                        daemonPid: process.pid,
                        daemonCreateTime: this.selfProcessCreateTime,
                        workload: this.publicSafeState().workload,
                    };
                }
                const ledgerRes = this.locks.tryReadDesiredState();
                if (!ledgerRes.ok) {
                    return { ok: false, reason: "corrupt_ledger" };
                }
                if (isStopDesired(ledgerRes.ledger) || this.stopInFlight !== null) {
                    return { ok: false, reason: "stop_preempted", ledger: ledgerRes.ledger };
                }
                if (!this.draining && ledgerRes.ledger.desiredState !== "draining") {
                    return { ok: false, reason: "not_draining", ledger: ledgerRes.ledger };
                }
                if (this.refreshInFlight) {
                    await this.refreshInFlight.catch(() => { });
                }
                const afterRefreshLedger = this.locks.tryReadDesiredState();
                if (!afterRefreshLedger.ok || isStopDesired(afterRefreshLedger.ledger) || this.stopInFlight !== null) {
                    return { ok: false, reason: "stop_preempted", ...(afterRefreshLedger.ok ? { ledger: afterRefreshLedger.ledger } : {}) };
                }
                const workload = this.publicSafeState().workload;
                if (workload.activeTotal > 0) {
                    return { ok: false, reason: "workload_not_drained", workload };
                }
                // Safepoint reached: freeze new work, gracefully close DCP + DBs + endpoints while KEEPING herdr-core terminals alive!
                this.handoffExiting = true;
                this.acceptingWork = false;
                if (this.tickTimer) {
                    clearInterval(this.tickTimer);
                    this.tickTimer = null;
                }
                await this.closeActiveRuntime({ stopOwnedCli: false, reason: "update_handoff" });
                if (this.closingRuntimes.size > 0) {
                    await Promise.allSettled(Array.from(this.closingRuntimes));
                }
                if (this.dbCloseUnverified) {
                    // Retain `runtime.lock` when DB close could not be verified (S2.08 / F03).
                    return {
                        ok: false,
                        reason: "db_close_unverified",
                        runtimeLockReleased: false,
                        daemonPid: process.pid,
                        daemonCreateTime: this.selfProcessCreateTime,
                    };
                }
                // Release IPC + `runtime.lock` and exit cleanly right after flushing reply to coordinator.
                setTimeout(() => {
                    void this.releaseAndClose().then(() => this.options.onExit?.(0));
                }, 20).unref?.();
                return {
                    ok: true,
                    handoffPrepared: true,
                    daemonPid: process.pid,
                    daemonCreateTime: this.selfProcessCreateTime,
                    workload: { activeCommands: 0, activeCliSessions: 0, pendingApprovals: 0, activeTotal: 0 },
                };
            }
            default:
                throw new Error(`Unsupported IPC operation: ${String(op)}`);
        }
    }
    /**
     * Serializes timers, in-flight stop/connect operations, IPC close, runtime DB closure, and `runtime.lock` release.
     * If business DB closure (`cli-agents.db` / `node.db`) cannot be verified, `runtime.lock` is RETAINED until
     * process exit so no second instance can open the profile concurrently (S2.08)!
     */
    async releaseAndClose() {
        if (this.closingPromise)
            return this.closingPromise;
        this.closingPromise = (async () => {
            // 1. Freeze new work, timers, watcher, and IPC listener FIRST so no new stop/session RPC can enter (S2.08).
            this.closed = true;
            this.acceptingWork = false;
            if (this.tickTimer) {
                clearInterval(this.tickTimer);
                this.tickTimer = null;
            }
            if (this.ledgerPollTimer) {
                clearInterval(this.ledgerPollTimer);
                this.ledgerPollTimer = null;
            }
            if (this.ledgerWatcher) {
                try {
                    this.ledgerWatcher.close();
                }
                catch { /* ignore */ }
                this.ledgerWatcher = null;
            }
            const ipc = this.ipc;
            this.ipc = null;
            if (ipc)
                await ipc.close().catch(() => { });
            // 2. Drain ALL in-flight IPC handlers, stops, session mutations, connects, active runtime, and closing runtimes
            //    until the entire set stabilizes BEFORE releasing `runtime.lock` (S2.08)!
            for (let pass = 0; pass < 8; pass += 1) {
                const hadWork = this.stopInFlight !== null ||
                    this.inFlightIpcHandlers.size > 0 ||
                    this.closingRuntimes.size > 0 ||
                    this.runtime !== null;
                if (this.stopInFlight) {
                    await this.stopInFlight.catch(() => { });
                }
                if (this.inFlightIpcHandlers.size > 0) {
                    await Promise.allSettled(Array.from(this.inFlightIpcHandlers));
                }
                await this.sessionMutationQueue.catch(() => { });
                await this.connectQueue.catch(() => { });
                if (this.runtime) {
                    await this.closeActiveRuntime({ stopOwnedCli: false });
                }
                if (this.closingRuntimes.size > 0) {
                    await Promise.allSettled(Array.from(this.closingRuntimes));
                }
                if (!hadWork &&
                    this.stopInFlight === null &&
                    this.inFlightIpcHandlers.size === 0 &&
                    this.closingRuntimes.size === 0 &&
                    this.runtime === null) {
                    break;
                }
            }
            const lock = this.runtimeLock;
            if (lock?.isHeld() &&
                !this.dbCloseUnverified &&
                this.stopInFlight === null &&
                this.inFlightIpcHandlers.size === 0 &&
                this.closingRuntimes.size === 0 &&
                this.runtime === null) {
                this.runtimeLock = null;
                try {
                    lock.release();
                }
                catch { /* ignore */ }
            }
        })();
        return this.closingPromise;
    }
}
// ---------------------------------------------------------------------------
// Standalone CLI entry point:
//   node desktop-daemon.js --profile-dir=<dir> [--profile=<name>] [--fixture] [--auto-relaunch]
//   [--ipc-endpoint=<path|pipe>] [--win-ipc-helper=<exe>] [--gui-exe=<path>] [--uninstaller-exe=<path>]
//   [--bundle-id=<id>] [--team-id=<id>] [--require-signature] [--machine-id=<id>]
// On macOS, a 32-byte Keychain master key may be passed once on stdin line 1 as `{"op":"key","key":"<base64>"}`
// (never in argv or environment variables).
function argValue(argv, prefix) {
    const hit = argv.find((a) => a.startsWith(prefix));
    return hit ? hit.slice(prefix.length) : undefined;
}
async function readStdinMasterKeyOnce(timeoutMs = 5_000) {
    return new Promise((resolve, reject) => {
        let buf = "";
        const timer = setTimeout(() => {
            cleanup();
            reject(new Error("Timed out waiting for daemon master key on stdin"));
        }, timeoutMs);
        timer.unref?.();
        const onData = (chunk) => {
            buf += typeof chunk === "string" ? chunk : chunk.toString("utf8");
            const nl = buf.indexOf("\n");
            if (nl < 0)
                return;
            cleanup();
            try {
                const parsed = JSON.parse(buf.slice(0, nl));
                if (parsed.op !== "key" || typeof parsed.key !== "string") {
                    reject(new Error("Invalid daemon key bootstrap payload"));
                    return;
                }
                const key = Buffer.from(parsed.key, "base64");
                if (key.length !== 32) {
                    reject(new Error("Master key must be 32 bytes"));
                    return;
                }
                resolve(key);
            }
            catch (err) {
                reject(err instanceof Error ? err : new Error(String(err)));
            }
        };
        const onEnd = () => {
            cleanup();
            reject(new Error("Stdin ended before daemon master key arrived"));
        };
        const cleanup = () => {
            clearTimeout(timer);
            process.stdin.off("data", onData);
            process.stdin.off("end", onEnd);
            process.stdin.pause();
        };
        process.stdin.on("data", onData);
        process.stdin.once("end", onEnd);
        process.stdin.resume();
    });
}
async function captureMacLoginEnv() {
    if (process.platform !== "darwin")
        return undefined;
    let userShell;
    try {
        userShell = os.userInfo().shell ?? undefined;
    }
    catch { /* ignore */ }
    const shellPath = process.env.SHELL || userShell || "/bin/zsh";
    if (!path.posix.isAbsolute(shellPath) || shellPath.includes("\0"))
        return undefined;
    const nonce = randomBytes(8).toString("hex");
    const start = `NEXBOT_ENV_START_${nonce}`;
    const end = `NEXBOT_ENV_END_${nonce}`;
    const shQuote = (v) => `'${v.replace(/'/g, "'\\''")}'`;
    const printer = "process.stdout.write(Object.entries(process.env).map(([k,v])=>k+'='+v).join(String.fromCharCode(0)))";
    const script = `printf %s ${start}; ${shQuote(process.execPath)} -e ${shQuote(printer)}; printf %s ${end}`;
    const skip = new Set(["_", "SHLVL", "PWD", "OLDPWD"]);
    const envName = /^[A-Za-z_][A-Za-z0-9_]*$/;
    return await new Promise((resolve) => {
        let settled = false;
        let size = 0;
        const chunks = [];
        const done = (val) => {
            if (settled)
                return;
            settled = true;
            clearTimeout(timer);
            resolve(val);
        };
        let child;
        try {
            child = spawn(shellPath, ["-l", "-i", "-c", script], {
                stdio: ["ignore", "pipe", "ignore"],
                detached: true,
                env: { ...process.env },
            });
        }
        catch {
            done(undefined);
            return;
        }
        const killTree = () => {
            try {
                if (child.pid)
                    process.kill(-child.pid, "SIGKILL");
                return;
            }
            catch { /* ignore */ }
            try {
                child.kill("SIGKILL");
            }
            catch { /* ignore */ }
        };
        const timer = setTimeout(() => { killTree(); done(undefined); }, 10_000);
        timer.unref?.();
        child.once("error", () => done(undefined));
        child.stdout?.on("data", (chunk) => {
            size += chunk.length;
            if (size > 1024 * 1024) {
                killTree();
                done(undefined);
                return;
            }
            chunks.push(chunk);
        });
        child.once("close", () => {
            if (settled)
                return;
            const raw = Buffer.concat(chunks).toString("utf8");
            const from = raw.lastIndexOf(start);
            const to = from >= 0 ? raw.indexOf(end, from + start.length) : -1;
            if (from < 0 || to < 0) {
                done(undefined);
                return;
            }
            const parsed = { ...process.env };
            let count = 0;
            for (const entry of raw.slice(from + start.length, to).split("\0")) {
                const at = entry.indexOf("=");
                if (at <= 0)
                    continue;
                const name = entry.slice(0, at);
                if (envName.test(name) && !skip.has(name)) {
                    parsed[name] = entry.slice(at + 1);
                    count += 1;
                }
            }
            done(count > 0 ? parsed : undefined);
        });
    });
}
/**
 * Prepares and validates the standalone Daemon IPC endpoint BEFORE any directory creation or `chmod` (S2.32).
 * Rejects symlinked profile roots immediately without creating `daemon/` or modifying external target permissions.
 */
export function prepareDaemonIpcEndpoint(options) {
    const platform = options.platform ?? process.platform;
    assertProfileRootSafe(options.profileDir);
    if (options.explicitEndpoint) {
        return platform === "win32"
            ? options.explicitEndpoint
            : validateExplicitUnixSocketPath(options.explicitEndpoint, { profileRoot: options.profileDir });
    }
    if (platform === "win32") {
        return resolveWindowsPipeName({
            userIdentity: options.expectedSid || os.userInfo().username,
            profileId: options.profileDir,
            fixtureMode: options.fixtureMode,
        });
    }
    return resolveSafeUnixSocketPath({
        primaryDir: path.join(options.profileDir, "daemon"),
        profileId: options.profileDir,
        profileRoot: options.profileDir,
    });
}
async function runCli() {
    const argv = process.argv.slice(2);
    const profileDir = argValue(argv, "--profile-dir=");
    if (!profileDir) {
        process.stderr.write("usage: desktop-daemon --profile-dir=<dir>\n");
        process.exit(2);
    }
    // Reject symlinked profile root BEFORE any helper, directory creation, or Unix socket setup (S2.32)!
    assertProfileRootSafe(profileDir);
    const profileName = argValue(argv, "--profile=") ?? "default";
    const fixtureMode = argv.includes("--fixture") || process.env.NEXBOT_FIXTURE === "1";
    const cleanupOnly = argv.includes("--cleanup-only");
    const autoRelaunch = !cleanupOnly && argv.includes("--auto-relaunch");
    const requireCodeSignature = argv.includes("--require-signature");
    const winIpcHelperPath = argValue(argv, "--win-ipc-helper=");
    const machineId = argValue(argv, "--machine-id=");
    const guiExe = argValue(argv, "--gui-exe=");
    const uninstallerExe = argValue(argv, "--uninstaller-exe=");
    const macBundleId = argValue(argv, "--bundle-id=");
    const macTeamId = argValue(argv, "--team-id=");
    const appVersion = argValue(argv, "--app-version=");
    const updaterExe = argValue(argv, "--updater-exe=");
    let safeStorage;
    let expectedSid;
    if (process.platform === "win32") {
        const helper = winIpcHelperPath ??
            path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../win-helper/nexbot-win-ipc.exe");
        if (!existsSync(helper)) {
            process.stderr.write(`[desktop-daemon] Missing Windows IPC/DPAPI helper: ${helper}\n`);
            process.exit(2);
        }
        safeStorage = createDpapiSafeStorage(createWindowsDpapiCodec(helper));
        const { execFileSync } = await import("node:child_process");
        expectedSid = execFileSync(helper, ["--current-user-sid"], { encoding: "utf8", windowsHide: true, timeout: 5_000 }).trim();
    }
    else {
        const key = await readStdinMasterKeyOnce();
        safeStorage = createAesKeySafeStorage(key);
    }
    const explicitEndpoint = argValue(argv, "--ipc-endpoint=");
    const endpoint = prepareDaemonIpcEndpoint({
        profileDir,
        explicitEndpoint,
        platform: process.platform,
        expectedSid,
        fixtureMode,
    });
    const policy = {
        platform: process.platform,
        ...(process.platform === "win32" ? { expectedSid } : { expectedUid: process.getuid?.() }),
        requireCodeSignature,
        ...(macBundleId ? { allowedMacBundleIds: [macBundleId] } : {}),
        ...(macTeamId ? { expectedMacTeamId: macTeamId } : {}),
        ...(guiExe ? { allowedGuiExecutables: [guiExe] } : {}),
        ...(updaterExe ? { allowedUpdaterExecutables: [updaterExe] } : {}),
        ...(uninstallerExe ? { allowedUninstallerExecutables: [uninstallerExe] } : {}),
        fixtureMode,
    };
    // Capture macOS login shell env in the background (and skip for --cleanup-only) so
    // `daemon.start()` acquires `runtime.lock` and opens IPC immediately without blocking on `.zshrc`.
    const agentEnvPromise = process.platform === "darwin" && !fixtureMode && !cleanupOnly
        ? captureMacLoginEnv().catch(() => undefined)
        : undefined;
    const daemon = new NexBotDesktopDaemon({
        profileDir,
        profileName,
        safeStorage,
        ipcEndpoint: endpoint,
        ipcPolicy: policy,
        winIpcHelperPath: process.platform === "win32"
            ? (winIpcHelperPath ?? path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../win-helper/nexbot-win-ipc.exe"))
            : undefined,
        machineId,
        ...(appVersion ? { appVersion } : {}),
        ...(guiExe ? { guiExecutable: guiExe } : {}),
        ...(uninstallerExe ? { uninstallerExecutable: uninstallerExe } : {}),
        fixtureMode,
        autoRelaunch,
        cleanupOnly,
        agentEnvPromise,
        log: (level, msg) => process.stderr.write(`[${level}] ${msg}\n`),
        onExit: (code) => process.exit(code),
    });
    process.on("SIGTERM", () => {
        void daemon.releaseAndClose().then(() => process.exit(0));
    });
    process.on("SIGINT", () => {
        void daemon.releaseAndClose().then(() => process.exit(0));
    });
    const started = await daemon.start();
    if (started.mode === "cleanup_only") {
        process.exit(started.verified ? 0 : 1);
    }
    if (started.mode === "stopped") {
        process.exit(0);
    }
}
const cliEntryRealPath = (() => {
    if (!process.argv[1])
        return null;
    try {
        return realpathSync(process.argv[1]);
    }
    catch {
        return path.resolve(process.argv[1]);
    }
})();
if (cliEntryRealPath && import.meta.url === pathToFileURL(cliEntryRealPath).href) {
    void runCli().catch((error) => {
        process.stderr.write(`[desktop-daemon] fatal: ${error instanceof Error ? error.message : String(error)}\n`);
        process.exit(1);
    });
}
