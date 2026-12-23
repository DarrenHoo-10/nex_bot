// Embedded TokenDance collector sidecar manager for nex_bot desktop DeviceNode
// (Windows & macOS desktop clients only — mobile clients never bundle it).
//
// Coexistence & workspace ownership contract (closes P1-11 / R10 / P0.03):
// - Every authenticated workspace owner `(origin, workspaceCoreId, deviceId)` receives its own
//   isolated collector data root (`<baseCollectorDir>/owners/<ownerSlug>`) AND aligned metrics
//   directory (`<baseMetricsDir>/owners/<ownerSlug>`), so different accounts/workspaces (even on
//   the same API origin) NEVER share `collector-session.json`, `nexbot-bootstrap.json`, or
//   unuploaded stream metrics, and standalone TokenDance's shared session files are never deleted.
// - Ownership is only promoted from `pending` to `committed` AFTER our per-bootstrap nonce file
//   is consumed AND a fresh registered `collector-session.json` with a new fingerprint is written.
// - Switching or stopping waits for verified child exit; timeout/failure aborts switching cleanly.
// - Isolated fixture mode (`disabled: true`) never reads or writes any real collector dir.
import { spawn } from "node:child_process";
import { createHash, randomUUID } from "node:crypto";
import { existsSync, mkdirSync, readFileSync, renameSync, statSync, unlinkSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
export const COLLECTOR_YIELD_EXIT_CODE = 75;
const RECHECK_YIELD_MS = 60_000;
const BASE_BACKOFF_MS = 10_000;
const MAX_BACKOFF_MS = 60_000;
/** Refresh the sidecar's session bearer on reconnect if older than 6 hours. */
const SESSION_REFRESH_AGE_MS = 6 * 60 * 60 * 1000;
const STDERR_LINE_BUF_MAX_CHARS = 4096;
const QUICK_EXIT_MS = 3_000;
const CLEAN_RUN_CLEAR_MS = 5_000;
/** Map a stderr fragment from `tokendance-collector` to a closed, non-sensitive error code. */
export function classifyCollectorStderr(text) {
    if (!text)
        return undefined;
    if (/\b409\b|userMismatch|publicKeyConflict|public key conflict|already registered|DEVICE_PUBLIC_KEY_CONFLICT|DEVICE_USER_MISMATCH|DEVICE_REVOKED/i.test(text)) {
        return "register_conflict";
    }
    if (/\b401\b|grant[_ ]?token|invalid[_ ]?grant|grantSessionExpired|AUTH_INVALID_GRANT|unauthorized/i.test(text)) {
        return "register_unauthorized";
    }
    if (/collector\.lock|lock(?:ed| file)?\b.*(?:held|busy|in use|failed|exists|another)|already running|another (?:collector|instance)/i.test(text)) {
        return "lock_held";
    }
    return undefined;
}
export function collectorOwnerKey(owner) {
    if (typeof owner === "string")
        return owner.trim();
    return createHash("sha256")
        .update(JSON.stringify(["nexbot-collector-owner-v1", owner.origin.trim(), owner.workspaceCoreId.trim(), owner.deviceId.trim()]))
        .digest("hex");
}
export function collectorOwnerSlug(owner) {
    return createHash("sha256").update(collectorOwnerKey(owner)).digest("hex").slice(0, 16);
}
/** Matches TokenDance Rust `AppPaths::production().collector` on all three desktop OSes. */
export function resolveTokenDanceCollectorDir(env = process.env) {
    if (env.TOKENDANCE_DATA_ROOT?.trim()) {
        return path.resolve(env.TOKENDANCE_DATA_ROOT.trim());
    }
    if (process.platform === "win32") {
        const localAppData = env.LOCALAPPDATA?.trim() || path.join(os.homedir(), "AppData", "Local");
        return path.join(localAppData, "TokenDance", "collector");
    }
    if (process.platform === "darwin") {
        return path.join(os.homedir(), "Library", "Application Support", "io.tokendance.desktop", "collector");
    }
    const xdg = env.XDG_DATA_HOME?.trim() || path.join(os.homedir(), ".local", "share");
    return path.join(xdg, "TokenDance", "collector");
}
/** Reads the shared TokenDance `installation-id` (`ins_xxx`) if already generated on this device. */
export function readTokenDanceInstallationId(collectorDir = resolveTokenDanceCollectorDir(), onFsAccess) {
    const file = path.join(collectorDir, "installation-id");
    onFsAccess?.({ op: "exists", path: file });
    if (!existsSync(file))
        return undefined;
    try {
        onFsAccess?.({ op: "read", path: file });
        const value = readFileSync(file, "utf8").trim();
        return /^ins_[A-Za-z0-9_-]{8,128}$/.test(value) ? value : undefined;
    }
    catch {
        return undefined;
    }
}
function readOwnerRecord(collectorDir, onFsAccess) {
    const file = path.join(collectorDir, "collector-owner.json");
    onFsAccess?.({ op: "exists", path: file });
    if (!existsSync(file))
        return null;
    try {
        onFsAccess?.({ op: "read", path: file });
        return JSON.parse(readFileSync(file, "utf8"));
    }
    catch {
        return null;
    }
}
export function resolveCollectorBinary(explicitOrOptions, envArg = process.env) {
    const opts = typeof explicitOrOptions === "string" || explicitOrOptions === undefined
        ? { explicit: explicitOrOptions, env: envArg }
        : explicitOrOptions;
    const env = opts.env ?? process.env;
    const platform = opts.platform ?? process.platform;
    const arch = opts.arch ?? process.arch;
    const overrides = [
        opts.explicit,
        env.NEX_TOKENDANCE_COLLECTOR_BIN,
        env.TOKENDANCE_COLLECTOR_BIN,
    ].filter((p) => Boolean(p && p.trim()));
    for (const candidate of overrides) {
        if (existsSync(candidate))
            return path.resolve(candidate);
    }
    // The desktop clients and the Linux node bundle the collector sidecar.
    if (platform !== "win32" && platform !== "darwin" && platform !== "linux")
        return undefined;
    const exeName = platform === "win32" ? "tokendance-collector.exe" : "tokendance-collector";
    const here = path.dirname(fileURLToPath(opts.moduleUrl ?? import.meta.url));
    const candidates = [
        path.resolve(here, "..", "tokendance-collector", exeName),
    ];
    // Dev checkout lookup (walk up from source/built bundle to repo root).
    let directory = here;
    for (let depth = 0; depth < 8; depth += 1) {
        candidates.push(path.join(directory, "dist-native", "tokendance-collector", `${platform}-${arch}`, exeName));
        const parent = path.dirname(directory);
        if (parent === directory)
            break;
        directory = parent;
    }
    const resourcesPath = process.resourcesPath;
    if (resourcesPath) {
        candidates.push(path.join(resourcesPath, "client-executor", "tokendance-collector", exeName));
        candidates.push(path.join(resourcesPath, "bin", exeName));
        candidates.push(path.join(resourcesPath, exeName));
    }
    for (const candidate of candidates) {
        if (existsSync(candidate))
            return path.resolve(candidate);
    }
    return undefined;
}
export class CollectorSidecarManager {
    options;
    baseCollectorDir;
    baseMetricsDir;
    disabled;
    binaryPath;
    child;
    runningOwnerKey;
    timer;
    cleanRunTimer;
    identityTimers = [];
    stopping = false;
    opGeneration = 0;
    lifecycleQueue = Promise.resolve();
    backoffMs = BASE_BACKOFF_MS;
    apiBaseUrlByOwner = new Map();
    ownerState = "none";
    errorState;
    childStderrError;
    lastErrorAt = 0;
    activeOwner;
    activeBootstrapNonce;
    activeBootstrapOwnerKey;
    activeBootstrapOwnerDir;
    /** Serializes applyBootstrap / ensureRunning / stop so concurrent switch and stop never spawn after stop (R3.01). */
    enqueueLifecycle(work) {
        const next = this.lifecycleQueue.then(work, work);
        this.lifecycleQueue = next.then(() => undefined, () => undefined);
        return next;
    }
    constructor(options = {}) {
        this.options = options;
        this.disabled = options.disabled === true;
        this.baseCollectorDir = options.collectorDir ?? resolveTokenDanceCollectorDir();
        this.baseMetricsDir = options.metricsDir;
        this.binaryPath = this.disabled
            ? undefined
            : resolveCollectorBinary({
                explicit: options.binaryPath,
                platform: options.platform,
                arch: options.arch,
            });
        if (!this.disabled)
            this.refreshOwnerSnapshot();
    }
    ownerCollectorDir(ownerKey) {
        const slug = createHash("sha256").update(ownerKey).digest("hex").slice(0, 16);
        return path.join(this.baseCollectorDir, "owners", slug);
    }
    ownerMetricsDir(ownerKey) {
        if (!this.baseMetricsDir)
            return undefined;
        const slug = createHash("sha256").update(ownerKey).digest("hex").slice(0, 16);
        return path.join(this.baseMetricsDir, "owners", slug);
    }
    /** Effective collector data-root directory (per-owner isolated subdirectory once bound). */
    getCollectorDir(owner) {
        const target = owner ?? this.activeOwner;
        if (target) {
            const key = collectorOwnerKey(target);
            if (key)
                return this.ownerCollectorDir(key);
        }
        return this.baseCollectorDir;
    }
    /** Aligned stream-metrics directory passed to the collector (per-owner isolated once bound). */
    getMetricsDir(owner) {
        const target = owner ?? this.activeOwner;
        if (target) {
            const key = collectorOwnerKey(target);
            if (key)
                return this.ownerMetricsDir(key);
        }
        return this.baseMetricsDir;
    }
    /** True when a bundled `tokendance-collector` binary is present on this desktop client. */
    available() {
        return !this.disabled && Boolean(this.binaryPath);
    }
    /** Returns the current installation ID (`ins_xxx`) for the active owner (or standalone TokenDance if owning). */
    installationId(owner) {
        if (this.disabled)
            return undefined;
        const target = owner ?? this.activeOwner;
        if (target) {
            const key = collectorOwnerKey(target);
            if (key) {
                const own = readTokenDanceInstallationId(this.ownerCollectorDir(key), this.options.onFsAccess);
                if (own)
                    return own;
            }
        }
        const baseRecord = readOwnerRecord(this.baseCollectorDir, this.options.onFsAccess);
        if (baseRecord?.owner === "tokendance") {
            return readTokenDanceInstallationId(this.baseCollectorDir, this.options.onFsAccess);
        }
        return undefined;
    }
    /** Reports who currently owns telemetry collection on this machine. */
    owner() {
        if (this.disabled)
            return "none";
        this.refreshOwnerSnapshot();
        return this.ownerState;
    }
    /** Latest non-sensitive collector error category, cleared once the sidecar recovers. */
    error() {
        if (this.disabled)
            return undefined;
        this.refreshHealthSnapshot();
        return this.errorState;
    }
    /** Record a Core bootstrap failure unless the collector is already running cleanly. */
    noteBootstrapFailure() {
        if (this.disabled || this.stopping)
            return;
        if (this.isChildRunning(this.child) && !this.child.killed && !this.errorState)
            return;
        this.setError("bootstrap_failed");
    }
    /** Clear a previously recorded bootstrap failure once Core responds cleanly. */
    clearBootstrapFailure() {
        if (this.errorState === "bootstrap_failed")
            this.setError(undefined);
    }
    setError(next, notify = true) {
        if (next)
            this.lastErrorAt = Date.now();
        if (this.errorState === next)
            return;
        this.errorState = next;
        if (notify)
            this.options.onChange?.();
    }
    refreshHealthSnapshot() {
        if (!this.errorState || !this.activeOwner)
            return;
        if (this.isChildRunning(this.child) && !this.child.killed && !this.childStderrError) {
            const key = collectorOwnerKey(this.activeOwner);
            if (!key)
                return;
            const session = this.readParsedSession(this.ownerCollectorDir(key));
            if (session?.registeredInstallationId && session.mtimeMs > this.lastErrorAt) {
                this.errorState = undefined;
            }
        }
    }
    sessionFilePath(dir) {
        return path.join(dir, "collector-session.json");
    }
    bootstrapFilePath(dir) {
        return path.join(dir, "nexbot-bootstrap.json");
    }
    workspaceOwnerFilePath(dir) {
        return path.join(dir, "nexbot-workspace-owner.json");
    }
    readParsedSession(dir) {
        const file = this.sessionFilePath(dir);
        this.options.onFsAccess?.({ op: "exists", path: file });
        if (!existsSync(file))
            return null;
        try {
            this.options.onFsAccess?.({ op: "read", path: file });
            const raw = readFileSync(file);
            this.options.onFsAccess?.({ op: "stat", path: file });
            const mtimeMs = statSync(file).mtimeMs;
            const fingerprint = createHash("sha256").update(raw).digest("hex");
            const parsed = JSON.parse(raw.toString("utf8"));
            return {
                fingerprint,
                mtimeMs,
                apiBaseUrl: typeof parsed.apiBaseUrl === "string" && parsed.apiBaseUrl.trim() ? parsed.apiBaseUrl.trim() : undefined,
                registeredInstallationId: typeof parsed.registeredInstallationId === "string" && parsed.registeredInstallationId.trim()
                    ? parsed.registeredInstallationId.trim()
                    : undefined,
            };
        }
        catch {
            return null;
        }
    }
    readWorkspaceOwner(owner) {
        if (this.disabled)
            return null;
        const target = owner ?? this.activeOwner;
        if (!target)
            return null;
        const key = collectorOwnerKey(target);
        if (!key)
            return null;
        return this.readWorkspaceOwnerInDir(this.ownerCollectorDir(key));
    }
    readWorkspaceOwnerInDir(dir) {
        const file = this.workspaceOwnerFilePath(dir);
        this.options.onFsAccess?.({ op: "exists", path: file });
        if (!existsSync(file))
            return null;
        try {
            this.options.onFsAccess?.({ op: "read", path: file });
            const parsed = JSON.parse(readFileSync(file, "utf8"));
            if (parsed.version === 2 &&
                (parsed.status === "pending" || parsed.status === "committed" || parsed.status === "cancelled") &&
                typeof parsed.ownerKey === "string" &&
                parsed.ownerKey.trim()) {
                return {
                    version: 2,
                    status: parsed.status,
                    ownerKey: parsed.ownerKey.trim(),
                    ...(typeof parsed.origin === "string" ? { origin: parsed.origin } : {}),
                    ...(typeof parsed.workspaceCoreId === "string" ? { workspaceCoreId: parsed.workspaceCoreId } : {}),
                    ...(typeof parsed.deviceId === "string" ? { deviceId: parsed.deviceId } : {}),
                    ...(typeof parsed.bootstrapNonce === "string" ? { bootstrapNonce: parsed.bootstrapNonce } : {}),
                    ...(typeof parsed.bootstrapMtimeMs === "number" ? { bootstrapMtimeMs: parsed.bootstrapMtimeMs } : {}),
                    ...(typeof parsed.expectedApiBaseUrl === "string" ? { expectedApiBaseUrl: parsed.expectedApiBaseUrl } : {}),
                    ...(parsed.previousSessionFingerprint !== undefined ? { previousSessionFingerprint: parsed.previousSessionFingerprint } : {}),
                    ...(typeof parsed.sessionFingerprint === "string" ? { sessionFingerprint: parsed.sessionFingerprint } : {}),
                    ...(typeof parsed.registeredInstallationId === "string" ? { registeredInstallationId: parsed.registeredInstallationId } : {}),
                    updatedAt: typeof parsed.updatedAt === "number" ? parsed.updatedAt : 0,
                };
            }
            return null;
        }
        catch {
            return null;
        }
    }
    writeWorkspaceOwnerRecord(dir, record) {
        mkdirSync(dir, { recursive: true, mode: 0o700 });
        const target = this.workspaceOwnerFilePath(dir);
        const tmp = `${target}.${process.pid}.${Date.now()}.tmp`;
        this.options.onFsAccess?.({ op: "write", path: target });
        writeFileSync(tmp, JSON.stringify(record), { mode: 0o600 });
        renameSync(tmp, target);
    }
    /**
     * Promotes a `pending` workspace ownership record to `committed` ONLY once:
     * 1. Status is strictly `"pending"` (never `"cancelled"` after `stop()` revoked an unconsumed bootstrap, P0.03);
     * 2. Inside this owner's isolated directory, the pending `nexbot-bootstrap.json` was consumed by the sidecar;
     * 3. A fresh registered `collector-session.json` exists with matching `apiBaseUrl`, a distinct
     *    fingerprint from any pre-bootstrap session, and mtime >= bootstrap file mtime (no negative slack).
     */
    tryCommitOwnership(expectedKey) {
        const dir = this.ownerCollectorDir(expectedKey);
        const persisted = this.readWorkspaceOwnerInDir(dir);
        if (!persisted || persisted.ownerKey !== expectedKey)
            return null;
        if (persisted.status === "committed" || persisted.status === "cancelled")
            return persisted;
        // Never commit while this owner's bootstrap file is still unconsumed on disk!
        const bootFile = this.bootstrapFilePath(dir);
        this.options.onFsAccess?.({ op: "exists", path: bootFile });
        if (existsSync(bootFile))
            return persisted;
        const session = this.readParsedSession(dir);
        if (!session || !session.registeredInstallationId)
            return persisted;
        if (persisted.expectedApiBaseUrl && session.apiBaseUrl !== persisted.expectedApiBaseUrl)
            return persisted;
        if (persisted.previousSessionFingerprint && session.fingerprint === persisted.previousSessionFingerprint)
            return persisted;
        const minMtime = persisted.bootstrapMtimeMs ?? persisted.updatedAt;
        if (session.mtimeMs < minMtime)
            return persisted;
        const committed = {
            ...persisted,
            status: "committed",
            sessionFingerprint: session.fingerprint,
            registeredInstallationId: session.registeredInstallationId,
            updatedAt: Date.now(),
        };
        this.writeWorkspaceOwnerRecord(dir, committed);
        return committed;
    }
    hasOwnedPendingBootstrap(dir, expectedKey) {
        const file = this.bootstrapFilePath(dir);
        this.options.onFsAccess?.({ op: "exists", path: file });
        if (!existsSync(file))
            return false;
        try {
            this.options.onFsAccess?.({ op: "read", path: file });
            const parsed = JSON.parse(readFileSync(file, "utf8"));
            const persisted = this.readWorkspaceOwnerInDir(dir);
            return (typeof parsed.ownerKey === "string" &&
                parsed.ownerKey.trim() === expectedKey &&
                typeof parsed.bootstrapNonce === "string" &&
                Boolean(persisted?.bootstrapNonce && persisted.bootstrapNonce === parsed.bootstrapNonce));
        }
        catch {
            return false;
        }
    }
    hasSavedSession(owner) {
        if (this.disabled)
            return false;
        const target = owner ?? this.activeOwner;
        if (!target)
            return false;
        const key = collectorOwnerKey(target);
        if (!key)
            return false;
        const file = this.sessionFilePath(this.ownerCollectorDir(key));
        this.options.onFsAccess?.({ op: "exists", path: file });
        return existsSync(file);
    }
    /**
     * True ONLY when `collector-session.json` inside this owner's isolated directory exists,
     * is registered, has a `committed` workspace ownership record for `owner`, AND its live
     * SHA-256 fingerprint still matches the committed record.
     */
    hasProvenSession(owner) {
        if (this.disabled)
            return false;
        const targetOwner = owner ?? this.activeOwner;
        if (!targetOwner)
            return false;
        const expectedKey = collectorOwnerKey(targetOwner);
        if (!expectedKey)
            return false;
        const dir = this.ownerCollectorDir(expectedKey);
        const persisted = this.tryCommitOwnership(expectedKey);
        if (!persisted || persisted.status !== "committed" || persisted.ownerKey !== expectedKey)
            return false;
        const session = this.readParsedSession(dir);
        if (!session || !session.registeredInstallationId)
            return false;
        if (!persisted.sessionFingerprint || session.fingerprint !== persisted.sessionFingerprint)
            return false;
        return true;
    }
    /**
     * Whether an embedded `tokendance-collector` binary is available and needs fresh
     * credentials for `owner`.
     */
    needsBootstrap(owner) {
        if (this.disabled || !this.binaryPath)
            return false;
        if (this.errorState === "register_unauthorized")
            return true;
        const targetOwner = owner ?? this.activeOwner;
        if (!targetOwner)
            return true;
        const expectedKey = collectorOwnerKey(targetOwner);
        if (!expectedKey)
            return true;
        if (!this.hasProvenSession(targetOwner))
            return true;
        const session = this.readParsedSession(this.ownerCollectorDir(expectedKey));
        if (!session)
            return true;
        if (Date.now() - session.mtimeMs >= SESSION_REFRESH_AGE_MS)
            return true;
        return false;
    }
    isChildRunning(child) {
        return Boolean(child && child.exitCode === null && child.signalCode === null);
    }
    refreshOwnerSnapshot() {
        if (this.isChildRunning(this.child)) {
            this.ownerState = "nexbot";
            return;
        }
        // Check standalone TokenDance ownership on the shared base dir first.
        const baseRecord = readOwnerRecord(this.baseCollectorDir, this.options.onFsAccess);
        if (baseRecord?.owner === "tokendance") {
            this.ownerState = "tokendance";
            return;
        }
        if (this.activeOwner) {
            const key = collectorOwnerKey(this.activeOwner);
            const ownRecord = key ? readOwnerRecord(this.ownerCollectorDir(key), this.options.onFsAccess) : null;
            if (ownRecord?.owner === "nexbot") {
                this.ownerState = "nexbot";
                return;
            }
        }
        this.ownerState = baseRecord?.owner === "nexbot" ? "nexbot" : "none";
    }
    scheduleIdentityRefresh() {
        for (const t of this.identityTimers)
            clearTimeout(t);
        this.identityTimers = [];
        for (const delayMs of [1500, 6500, 15_000]) {
            const t = setTimeout(() => {
                if (this.stopping)
                    return;
                if (this.activeOwner)
                    this.tryCommitOwnership(collectorOwnerKey(this.activeOwner));
                this.refreshOwnerSnapshot();
                this.refreshHealthSnapshot();
                this.options.onChange?.();
            }, delayMs);
            t.unref();
            this.identityTimers.push(t);
        }
    }
    /**
     * Stops the active sidecar child and waits for confirmed exit. Returns `false` if the child did NOT
     * exit before timeout (keeping `this.child` tracked even when `child.killed === true`, R3.01 / P0.03).
     */
    async stopChildAndWait(timeoutMs = 2000) {
        const child = this.child;
        if (!this.isChildRunning(child)) {
            this.child = undefined;
            this.runningOwnerKey = undefined;
            return true;
        }
        const exited = await new Promise((resolve) => {
            let done = false;
            const finish = (ok) => {
                if (done)
                    return;
                done = true;
                clearTimeout(timer);
                child.off("exit", onExit);
                resolve(ok);
            };
            const onExit = () => finish(true);
            const timer = setTimeout(() => finish(!this.isChildRunning(child)), timeoutMs);
            timer.unref?.();
            child.once("exit", onExit);
            try {
                // If a previous stop already sent default kill() and timed out, escalate to SIGKILL.
                if (child.killed)
                    child.kill("SIGKILL");
                else
                    child.kill();
            }
            catch {
                finish(!this.isChildRunning(child));
            }
        });
        if (exited) {
            if (this.child === child) {
                this.child = undefined;
                this.runningOwnerKey = undefined;
            }
            return true;
        }
        return false;
    }
    /**
     * Transitions workspace ownership cleanly within the owner's isolated root:
     * - Stops and confirms exit of any prior sidecar child (aborts on failure);
     * - Never deletes foreign/standalone `collector-session.json` in the shared base dir;
     * - Writes a nonce-bound `pending` ownership record plus `nexbot-bootstrap.json` in `ownerDir`
     *   and launches the sidecar pointing strictly at `ownerDir` & `ownerMetricsDir`.
     */
    async applyBootstrap(payload, owner) {
        if (this.disabled || this.stopping || !this.binaryPath)
            return false;
        const myGen = ++this.opGeneration;
        return this.enqueueLifecycle(async () => {
            if (this.disabled || this.stopping || !this.binaryPath || this.opGeneration !== myGen)
                return false;
            const effectiveOwner = owner ?? this.activeOwner;
            if (!effectiveOwner)
                return false;
            const ownerKey = collectorOwnerKey(effectiveOwner);
            if (!ownerKey)
                return false;
            const stoppedPrev = await this.stopChildAndWait();
            if (!stoppedPrev || this.stopping || this.opGeneration !== myGen)
                return false;
            const ownerDir = this.ownerCollectorDir(ownerKey);
            mkdirSync(ownerDir, { recursive: true, mode: 0o700 });
            const ownerMetrics = this.ownerMetricsDir(ownerKey);
            if (ownerMetrics)
                mkdirSync(ownerMetrics, { recursive: true, mode: 0o700 });
            const existingSession = this.readParsedSession(ownerDir);
            const bootstrapNonce = randomUUID();
            const bootstrapPath = this.bootstrapFilePath(ownerDir);
            const tmp = `${bootstrapPath}.${process.pid}.${Date.now()}.tmp`;
            this.options.onFsAccess?.({ op: "write", path: bootstrapPath });
            writeFileSync(tmp, JSON.stringify({
                ownerKey,
                bootstrapNonce,
                apiBaseUrl: payload.apiBaseUrl,
                sessionBearer: payload.sessionBearer,
                deviceGrantToken: payload.deviceGrantToken,
                bindingStatusVersion: payload.bindingStatusVersion,
            }), { mode: 0o600 });
            renameSync(tmp, bootstrapPath);
            this.options.onFsAccess?.({ op: "stat", path: bootstrapPath });
            const bootstrapMtimeMs = statSync(bootstrapPath).mtimeMs;
            const pendingRecord = {
                version: 2,
                status: "pending",
                ownerKey,
                ...(typeof effectiveOwner === "object"
                    ? { origin: effectiveOwner.origin, workspaceCoreId: effectiveOwner.workspaceCoreId, deviceId: effectiveOwner.deviceId }
                    : {}),
                bootstrapNonce,
                bootstrapMtimeMs,
                expectedApiBaseUrl: payload.apiBaseUrl,
                previousSessionFingerprint: existingSession?.fingerprint ?? null,
                updatedAt: Date.now(),
            };
            this.writeWorkspaceOwnerRecord(ownerDir, pendingRecord);
            this.activeBootstrapNonce = bootstrapNonce;
            this.activeBootstrapOwnerKey = ownerKey;
            this.activeBootstrapOwnerDir = ownerDir;
            this.apiBaseUrlByOwner.set(ownerKey, payload.apiBaseUrl);
            this.activeOwner = effectiveOwner;
            this.childStderrError = undefined;
            if (this.errorState === "bootstrap_failed" ||
                this.errorState === "register_unauthorized" ||
                this.errorState === "register_conflict") {
                this.setError(undefined);
            }
            await this.ensureRunningLocked(effectiveOwner, myGen);
            return true;
        });
    }
    async ensureRunning(owner) {
        if (this.disabled || this.stopping || !this.binaryPath)
            return;
        const myGen = ++this.opGeneration;
        return this.enqueueLifecycle(() => this.ensureRunningLocked(owner, myGen));
    }
    async ensureRunningLocked(owner, myGen) {
        if (this.disabled || this.stopping || !this.binaryPath || this.opGeneration !== myGen)
            return;
        const expectedOwner = owner ?? this.activeOwner;
        if (!expectedOwner)
            return;
        const expectedKey = collectorOwnerKey(expectedOwner);
        if (!expectedKey)
            return;
        // Never check `!child.killed` to infer exit; wait for actual termination and re-verify stopping/opGeneration after await (R3.01).
        if (this.isChildRunning(this.child)) {
            if (this.runningOwnerKey === expectedKey && !this.child.killed) {
                this.activeOwner = expectedOwner;
                this.scheduleIdentityRefresh();
                return;
            }
            const stopped = await this.stopChildAndWait();
            if (!stopped || this.stopping || this.opGeneration !== myGen)
                return;
        }
        const ownerDir = this.ownerCollectorDir(expectedKey);
        const ownerMetrics = this.ownerMetricsDir(expectedKey);
        // Require either an owner+nonce-matched pending bootstrap OR a committed, fingerprint-verified session (P0.03).
        const hasPending = this.hasOwnedPendingBootstrap(ownerDir, expectedKey);
        const hasProven = this.hasProvenSession(expectedOwner);
        if (!hasPending && !hasProven)
            return;
        if (this.stopping || this.opGeneration !== myGen)
            return;
        this.activeOwner = expectedOwner;
        clearTimeout(this.timer);
        clearTimeout(this.cleanRunTimer);
        const bootstrapPath = this.bootstrapFilePath(ownerDir);
        const args = ["--owner=nexbot", `--bootstrap-file=${bootstrapPath}`, `--data-root=${ownerDir}`];
        // Strictly resolve apiBaseUrl for THIS owner (never leak another owner's cached apiBaseUrl, R3.01).
        const persisted = this.readWorkspaceOwnerInDir(ownerDir);
        const effectiveApiBase = this.apiBaseUrlByOwner.get(expectedKey) ??
            this.readParsedSession(ownerDir)?.apiBaseUrl ??
            (persisted?.ownerKey === expectedKey ? persisted.expectedApiBaseUrl : undefined);
        if (effectiveApiBase)
            args.push(`--api-base=${effectiveApiBase}`);
        const childEnv = { ...process.env };
        delete childEnv.TOKENDANCE_API_BASE_URL;
        delete childEnv.TOKENSHOW_API_BASE_URL;
        if (ownerMetrics)
            childEnv.NEXBOT_STREAM_METRICS_DIR = ownerMetrics;
        const startedAt = Date.now();
        let stderrLineBuf = "";
        let childStderrErr;
        this.childStderrError = undefined;
        const spawner = this.options.spawnProcess ?? spawn;
        const child = spawner(this.binaryPath, args, {
            windowsHide: true,
            stdio: ["ignore", "ignore", "pipe"],
            env: childEnv,
        });
        this.child = child;
        this.runningOwnerKey = expectedKey;
        this.ownerState = "nexbot";
        this.options.onChange?.();
        this.scheduleIdentityRefresh();
        child.stderr?.on("data", (chunk) => {
            if (this.stopping)
                return;
            const text = typeof chunk === "string" ? chunk : chunk.toString("utf8");
            stderrLineBuf = (stderrLineBuf + text).slice(-STDERR_LINE_BUF_MAX_CHARS);
            const lines = stderrLineBuf.split(/\r?\n/);
            stderrLineBuf = lines.pop() ?? "";
            for (const line of lines) {
                const classified = classifyCollectorStderr(line);
                if (classified) {
                    childStderrErr = classified;
                    if (this.child === child) {
                        this.childStderrError = classified;
                        this.setError(classified);
                    }
                }
            }
            const trailing = classifyCollectorStderr(stderrLineBuf);
            if (trailing) {
                childStderrErr = trailing;
                if (this.child === child) {
                    this.childStderrError = trailing;
                    this.setError(trailing);
                }
            }
        });
        this.cleanRunTimer = setTimeout(() => {
            if (this.stopping || this.child !== child || !this.isChildRunning(child) || child.killed)
                return;
            if (!childStderrErr) {
                this.backoffMs = BASE_BACKOFF_MS;
                if (this.errorState === "lock_held" || this.errorState === "crashed") {
                    this.setError(undefined);
                }
            }
        }, CLEAN_RUN_CLEAR_MS);
        this.cleanRunTimer.unref();
        child.once("error", () => {
            // Only release handle when spawn itself failed (no PID) or exit is confirmed (R3.01).
            if (this.child === child && (child.pid === undefined || !this.isChildRunning(child))) {
                this.child = undefined;
                this.runningOwnerKey = undefined;
                clearTimeout(this.cleanRunTimer);
            }
            if (this.stopping)
                return;
            this.setError("crashed", false);
            this.refreshOwnerSnapshot();
            this.options.onChange?.();
            this.scheduleCheck(this.nextBackoff());
        });
        child.once("exit", (code) => {
            if (this.child === child) {
                this.child = undefined;
                this.runningOwnerKey = undefined;
                clearTimeout(this.cleanRunTimer);
            }
            if (this.stopping)
                return;
            if (code === COLLECTOR_YIELD_EXIT_CODE) {
                this.backoffMs = BASE_BACKOFF_MS;
                this.ownerState = "tokendance";
                this.setError(undefined, false);
                this.options.onChange?.();
                this.scheduleCheck(RECHECK_YIELD_MS);
                return;
            }
            const runtimeMs = Date.now() - startedAt;
            const stderrErr = childStderrErr ?? classifyCollectorStderr(stderrLineBuf);
            if (stderrErr) {
                this.setError(stderrErr, false);
            }
            else if (code !== 0) {
                const lockOwner = readOwnerRecord(this.baseCollectorDir, this.options.onFsAccess)?.owner;
                this.setError(runtimeMs < QUICK_EXIT_MS && lockOwner === "tokendance" ? "lock_held" : "crashed", false);
            }
            this.refreshOwnerSnapshot();
            this.options.onChange?.();
            this.scheduleCheck(this.nextBackoff());
        });
    }
    nextBackoff() {
        const delay = this.backoffMs;
        this.backoffMs = Math.min(MAX_BACKOFF_MS, this.backoffMs * 2);
        return delay;
    }
    scheduleCheck(delayMs) {
        if (this.stopping)
            return;
        clearTimeout(this.timer);
        this.timer = setTimeout(() => {
            void this.ensureRunning();
        }, delayMs);
        this.timer.unref();
    }
    async stop() {
        this.stopping = true;
        this.opGeneration += 1;
        clearTimeout(this.timer);
        clearTimeout(this.cleanRunTimer);
        for (const t of this.identityTimers)
            clearTimeout(t);
        this.identityTimers = [];
        this.childStderrError = undefined;
        // Serialize behind any in-flight lifecycle operation so stop() always observes & stops every spawned child (R3.01).
        await this.enqueueLifecycle(async () => {
            const stopped = await this.stopChildAndWait();
            if (!this.disabled && stopped && this.activeBootstrapOwnerDir && this.activeBootstrapNonce && this.activeBootstrapOwnerKey) {
                // Only revoke & remove an unconsumed bootstrap file created by THIS manager instance with matching ownerKey & nonce (P0.03).
                const bootstrapPath = this.bootstrapFilePath(this.activeBootstrapOwnerDir);
                this.options.onFsAccess?.({ op: "exists", path: bootstrapPath });
                if (existsSync(bootstrapPath)) {
                    try {
                        this.options.onFsAccess?.({ op: "read", path: bootstrapPath });
                        const parsed = JSON.parse(readFileSync(bootstrapPath, "utf8"));
                        if (parsed.ownerKey === this.activeBootstrapOwnerKey && parsed.bootstrapNonce === this.activeBootstrapNonce) {
                            const persisted = this.readWorkspaceOwnerInDir(this.activeBootstrapOwnerDir);
                            if (persisted &&
                                persisted.status === "pending" &&
                                persisted.ownerKey === this.activeBootstrapOwnerKey &&
                                persisted.bootstrapNonce === this.activeBootstrapNonce) {
                                // Mark pending record as cancelled BEFORE removing bootstrap file so another writer's session can NEVER be promoted (P0.03).
                                this.writeWorkspaceOwnerRecord(this.activeBootstrapOwnerDir, {
                                    ...persisted,
                                    status: "cancelled",
                                    updatedAt: Date.now(),
                                });
                            }
                            this.options.onFsAccess?.({ op: "unlink", path: bootstrapPath });
                            unlinkSync(bootstrapPath);
                        }
                    }
                    catch {
                        // Ignore cleanup failure or unreadable foreign file.
                    }
                }
            }
            this.activeBootstrapNonce = undefined;
            this.activeBootstrapOwnerKey = undefined;
            this.activeBootstrapOwnerDir = undefined;
            this.ownerState = "none";
        });
    }
}
