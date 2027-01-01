// Dual-lock separation (runtime.lock + control.lock) and desired-state ledger
// for NexBot Desktop Daemon (v4 plan §3.4 / §3.6, closing P0-04, P0-05, R03, F01).
//
// Invariants:
// - `runtime.lock` is long-held ONLY by the single active Daemon while business SQLite DBs
//   (`node.db`, `cli-agents.db`), DCP links, or owned-process cleanup are open.
// - `control.lock` is short-held ONLY for atomic read-modify-write of `desired-state.json`.
//   GUI, updater, or uninstaller can submit a stop intent under `control.lock` even when the
//   background Daemon still holds `runtime.lock` and local IPC is unresponsive (F01).
// - Only the live `runtime.lock` holder may open business DBs, execute cleanup, or mark
//   `cleanupCompletedSeq = commandSeq`. A stale cleanup completion NEVER overwrites a newer
//   `commandSeq`, and unverified targets keep `cleanupCompletedSeq < commandSeq`.
// - Non-interactive `--auto-relaunch` NEVER clears `stopped_by_user` / `logged_out` / `revoked`.
// - Both locks use atomic `wx` candidate + `linkSync` + deterministic chained reaper election
//   (never unlinking reaper records) + boot-session & exact OS process creation time matching.
import { execFileSync } from "node:child_process";
import { createHash, randomBytes, randomUUID } from "node:crypto";
import {
  closeSync,
  linkSync,
  lstatSync,
  mkdirSync,
  openSync,
  readFileSync,
  renameSync,
  unlinkSync,
  writeFileSync,
} from "node:fs";
import os from "node:os";
import path from "node:path";
import { readProcessCreateTime, strictSameProcessStart } from "./cli-agents-node/ownership.ts";

export type DesiredDaemonState =
  | "active"
  | "draining"
  | "stopping"
  | "stopped_by_user"
  | "logged_out"
  | "revoked";

export type StopTargetState = "stopped_by_user" | "logged_out" | "revoked";

export interface OwnedCleanupTarget {
  kind: "herdr_terminal" | "agy" | "zcode" | "pi" | "device_exec" | "device_computer" | "stream_observer";
  id: string;
  scopeKey?: string;
  launchId?: string;
  address?: string;
  pid?: number;
  processCreateTime?: string;
}

export interface UnverifiedCleanupItem {
  kind: string;
  id: string;
  reason: string;
}

export interface ClearSessionTarget {
  mode: "all" | "matching";
  origin?: string;
  coreId?: string;
  sessionId?: string;
  loginGeneration?: number;
  tokenVersion?: number;
}

export interface ClearedSessionReceipt {
  commandSeq: number;
  target: ClearSessionTarget;
}

export interface StopCondition {
  origin?: string;
  coreId?: string;
  sessionId?: string;
  loginGeneration: number;
  tokenVersion: number;
}

export interface CancelRestoreState {
  desiredState: DesiredDaemonState;
  targetStopState: StopTargetState | null;
  cleanupCompletedSeq: number;
  cleanupOutcome: "none" | "verified";
}

export interface DesiredStateLedger {
  version: 1;
  desiredState: DesiredDaemonState;
  targetStopState: StopTargetState | null;
  commandSeq: number;
  loginGeneration: number;
  tokenVersion?: number;
  scopeKey: string | null;
  pendingCleanup: OwnedCleanupTarget[];
  cleanupCompletedSeq: number;
  cleanupOutcome: "none" | "in_progress" | "verified" | "partial_unknown";
  unverifiedTargets: UnverifiedCleanupItem[];
  clearSessionTarget?: ClearSessionTarget | null;
  /** Non-secret audit receipt recorded when a verified stop completed `clearSessionTarget` (distinct from ordinary tray stop). */
  clearedSessionReceipt?: ClearedSessionReceipt | null;
  /** Bound session identity/version for conditional stops (auth invalidation / scoped logout); MUST be null/omitted for unconditional stops (S2.09 / S2.19). */
  stopCondition?: StopCondition | null;
  /** Exact prior clean state to restore if a stale conditional stop is cancelled before cleanup starts (R6.01). */
  cancelRestore?: CancelRestoreState | null;
  updatedAt: number;
  updatedByPid?: number;
  reason?: string;
}

export interface LockOwnerRecord {
  version: 1;
  purpose: "runtime" | "control";
  pid: number;
  processCreateTime: string | null;
  host: string;
  token: string;
  createdAt: number;
  boot: string | null;
  uptime: number;
}

interface ReaperOwnerRecord extends LockOwnerRecord {
  targetToken: string;
}

export interface RuntimeLockHandle {
  readonly purpose: "runtime";
  readonly lockPath: string;
  readonly ownerPid: number;
  readonly token: string;
  isHeld(): boolean;
  release(): boolean;
}

export interface ControlLockHandle {
  readonly purpose: "control";
  readonly lockPath: string;
  readonly ownerPid: number;
  readonly token: string;
  isHeld(): boolean;
  release(): boolean;
}

export interface LockEnvironment {
  platform?: NodeJS.Platform;
  pid?: number;
  hostname?: () => string;
  bootSession?: () => string | null;
  uptimeMs?: () => number;
  now?: () => number;
  isProcessAlive?: (pid: number) => boolean;
  readProcessCreateTime?: (pid: number) => Promise<string | null>;
  unlinkSync?: (targetPath: string) => void;
}

export class DaemonLockError extends Error {
  readonly code: "locked" | "timeout" | "corrupt" | "io" | "unverified";
  constructor(code: "locked" | "timeout" | "corrupt" | "io" | "unverified", message: string, options?: { cause?: unknown }) {
    super(message, options);
    this.name = "DaemonLockError";
    this.code = code;
  }
}

const UUID_RE = /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/i;
const MAX_PID = 0x7fffffff;
const MAX_BOOT_ID = 128;
const MAX_REAPER_GENERATIONS = 64;
const CONTROL_LOCK_DEFAULT_TIMEOUT_MS = 5_000;

let cachedBootId: string | null | undefined;
/** Per-canonical-lock-path in-process serializer so concurrent same-PID reapers never interleave (S2.12). */
const inProcessReclaimQueues = new Map<string, Promise<void>>();
/**
 * Records the exact reaper token of a completed same-PID reclaim attempt whose `unlinkSync(lockPath)`
 * hit transient `EBUSY`/`EPERM`/`EACCES`, allowing ONLY that exact token to be retried sequentially (S2.12).
 */
const retryableReaperTokens = new Map<string, string>();
/**
 * Records the exact owner token of a finished same-PID `control.lock` critical section whose `unlinkSync`
 * failed, allowing ONLY that exact finished owner token (never an active sibling handle!) to be cleaned up
 * sequentially on the next same-PID acquire (S2.12).
 */
const retryableControlOwnerTokens = new Map<string, string>();

/**
 * Verifies BEFORE any directory creation or lock write that `profileDir` itself (and its immediate
 * `daemon` / `devices` subdirectories if already present) is NOT a symlink (S2.32).
 * Allows OS-level ancestor symlinks (e.g. macOS `/var -> /private/var`) while blocking any symlinked profile root.
 */
export function assertProfileRootSafe(profileDir: string): void {
  const resolved = path.resolve(profileDir);
  for (const candidate of [resolved, path.join(resolved, "daemon"), path.join(resolved, "devices")]) {
    try {
      if (lstatSync(candidate).isSymbolicLink()) {
        throw new DaemonLockError("io", `Refusing symlink at profile path: ${candidate}`);
      }
    } catch (error) {
      if ((error as NodeJS.ErrnoException)?.code === "ENOENT") continue;
      if (error instanceof DaemonLockError) throw error;
      throw new DaemonLockError("io", `Failed to inspect profile path: ${candidate}`, { cause: error });
    }
  }
}

function canonicalLockPathKey(lockPath: string, platform: NodeJS.Platform): string {
  const resolved = path.resolve(lockPath);
  return platform === "win32" || platform === "darwin" ? resolved.toLowerCase() : resolved;
}

async function withInProcessReclaimMutex<T>(key: string, fn: () => Promise<T>): Promise<T> {
  const prior = inProcessReclaimQueues.get(key) ?? Promise.resolve();
  let release!: () => void;
  const gate = new Promise<void>((resolve) => {
    release = resolve;
  });
  const tail = prior.then(() => gate, () => gate);
  inProcessReclaimQueues.set(key, tail);
  await prior.catch(() => {});
  try {
    return await fn();
  } finally {
    release();
    if (inProcessReclaimQueues.get(key) === tail) {
      inProcessReclaimQueues.delete(key);
    }
  }
}

function normalizeBootId(raw: string): string | null {
  const id = raw.trim().toLowerCase();
  return id.length > 0 && id.length <= MAX_BOOT_ID && !/[^0-9a-z:_.-]/.test(id) ? id : null;
}

function defaultBootSession(platform: NodeJS.Platform): string | null {
  if (cachedBootId !== undefined) return cachedBootId;
  try {
    if (platform === "linux") {
      cachedBootId = normalizeBootId(readFileSync("/proc/sys/kernel/random/boot_id", "utf8"));
      return cachedBootId;
    }
    if (platform === "darwin") {
      cachedBootId = normalizeBootId(
        execFileSync("/usr/sbin/sysctl", ["-n", "kern.bootsessionuuid"], {
          encoding: "utf8",
          timeout: 3_000,
          stdio: ["ignore", "pipe", "ignore"],
        }),
      );
      return cachedBootId;
    }
  } catch {
    // Unreadable boot id falls back safely to uptime + PID + processCreateTime.
  }
  cachedBootId = null;
  return cachedBootId;
}

function defaultUptimeMs(): number {
  const sec = os.uptime();
  return Number.isFinite(sec) && sec >= 0 ? Math.floor(sec * 1000) : 0;
}

function defaultProcessIsAlive(pid: number): boolean {
  try {
    process.kill(pid, 0);
    return true;
  } catch (error) {
    const code = (error as NodeJS.ErrnoException)?.code;
    if (code === "ESRCH") return false;
    if (code === "EPERM") return true;
    throw new DaemonLockError("unverified", `Cannot verify liveness of PID ${pid}`, { cause: error });
  }
}

function isValidPid(value: unknown): value is number {
  return typeof value === "number" && Number.isInteger(value) && value > 0 && value <= MAX_PID;
}

function parseLockOwner(value: unknown, expectedPurpose?: "runtime" | "control"): LockOwnerRecord | null {
  if (!value || typeof value !== "object" || Array.isArray(value)) return null;
  const r = value as Record<string, unknown>;
  if (r.version !== 1) return null;
  if (expectedPurpose && r.purpose !== expectedPurpose) return null;
  if (r.purpose !== "runtime" && r.purpose !== "control") return null;
  if (!isValidPid(r.pid)) return null;
  if (r.processCreateTime !== undefined && r.processCreateTime !== null && typeof r.processCreateTime !== "string") return null;
  if (typeof r.host !== "string" || !r.host || r.host.length > 255 || /[\r\n\0]/.test(r.host)) return null;
  if (typeof r.token !== "string" || !UUID_RE.test(r.token)) return null;
  if (typeof r.createdAt !== "number" || !Number.isFinite(r.createdAt) || r.createdAt <= 0) return null;
  let normalizedBoot: string | null = null;
  if (r.boot !== undefined && r.boot !== null) {
    if (typeof r.boot !== "string") return null;
    normalizedBoot = normalizeBootId(r.boot);
    if (normalizedBoot === null) return null;
  }
  if (typeof r.uptime !== "number" || !Number.isInteger(r.uptime) || r.uptime < 0) return null;
  return {
    version: 1,
    purpose: r.purpose,
    pid: r.pid,
    processCreateTime: typeof r.processCreateTime === "string" ? r.processCreateTime : null,
    host: r.host,
    token: r.token,
    createdAt: r.createdAt,
    boot: normalizedBoot,
    uptime: r.uptime,
  };
}

function parseReaperOwner(value: unknown, expectedPurpose: "runtime" | "control", targetToken: string): ReaperOwnerRecord | null {
  const owner = parseLockOwner(value, expectedPurpose);
  if (!owner) return null;
  const rawTarget = (value as Record<string, unknown>).targetToken;
  if (rawTarget !== targetToken) return null;
  return { ...owner, targetToken };
}

function assertNotSymlink(targetPath: string): void {
  try {
    const st = lstatSync(targetPath);
    if (st.isSymbolicLink()) {
      throw new DaemonLockError("io", `Refusing to use symlinked lock/state path: ${path.basename(targetPath)}`);
    }
  } catch (error) {
    if (error instanceof DaemonLockError) throw error;
    if ((error as NodeJS.ErrnoException)?.code !== "ENOENT") {
      throw new DaemonLockError("io", `Cannot inspect path: ${path.basename(targetPath)}`, { cause: error });
    }
  }
}

function unlinkBestEffort(filePath: string): void {
  try {
    unlinkSync(filePath);
  } catch (error) {
    if ((error as NodeJS.ErrnoException)?.code !== "ENOENT") {
      throw new DaemonLockError("io", `Failed to remove ${path.basename(filePath)}`, { cause: error });
    }
  }
}

function sleep(ms: number): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, ms).unref?.());
}

export function defaultDesiredStateLedger(nowMs = Date.now()): DesiredStateLedger {
  return {
    version: 1,
    desiredState: "active",
    targetStopState: null,
    commandSeq: 0,
    loginGeneration: 0,
    tokenVersion: 0,
    scopeKey: null,
    pendingCleanup: [],
    cleanupCompletedSeq: 0,
    cleanupOutcome: "none",
    unverifiedTargets: [],
    clearSessionTarget: null,
    clearedSessionReceipt: null,
    stopCondition: null,
    cancelRestore: null,
    updatedAt: nowMs,
  };
}

/** True whenever the `runtime.lock` holder MUST enter cleanup-only mode before opening DCP or normal control (F01).
 * Notice: even if `pendingCleanup` is empty (e.g. crash before generating the cleanup list), an incomplete stop
 * intent (`cleanupCompletedSeq < commandSeq` or `desiredState === "stopping"`) STILL triggers cleanup-only mode. */
export function needsCleanupOnly(ledger: DesiredStateLedger): boolean {
  if (ledger.desiredState === "stopping") return true;
  if (
    (ledger.desiredState === "stopped_by_user" ||
      ledger.desiredState === "logged_out" ||
      ledger.desiredState === "revoked") &&
    ledger.cleanupCompletedSeq < ledger.commandSeq
  ) {
    return true;
  }
  return false;
}

/** True when the desired state forbids starting or accepting any new work (stop / logout / revoke). */
export function isStopDesired(ledger: DesiredStateLedger): boolean {
  return (
    ledger.desiredState === "stopping" ||
    ledger.desiredState === "stopped_by_user" ||
    ledger.desiredState === "logged_out" ||
    ledger.desiredState === "revoked"
  );
}

export const UNSCOPED_STOP_LEDGER_REASON =
  "stop ledger lacks target scopeKey; refused cross-account cleanup sweep";

/**
 * True ONLY for the permanent self-deadlock produced when an offline `stopped_by_user`
 * intent was recorded with `scopeKey === null` (before the daemon recorded an active scope)
 * and a prior cleanup pass refused cross-account sweeping with no pending cleanup
 * targets or pending `clearSessionTarget` (a completed `clearedSessionReceipt` for the same
 * `commandSeq` is completed evidence, not pending work).
 *
 * Security invariants preserved:
 * - Never matches `logged_out` or `revoked` stops.
 * - Never matches scoped stops (`scopeKey !== null`), corrupt bindings, missing `node/`
 *   directories, or symlink rejections.
 * - Never matches any real `pendingCleanup`, pending `clearSessionTarget`, stale/malformed
 *   `clearedSessionReceipt`, or non-unscoped `unverifiedTargets` (`herdr_terminal`, `agy`,
 *   `zcode`, `device_exec`, `session_clear`, etc.).
 */
export function isUnscopedUserStopDeadlock(ledger: DesiredStateLedger): boolean {
  const receipt = ledger.clearedSessionReceipt;
  const receiptValidOrAbsent =
    receipt === undefined ||
    receipt === null ||
    (receipt.commandSeq === ledger.commandSeq && sanitizeClearedSessionReceipt(receipt) !== null);
  return (
    ledger.desiredState === "stopping" &&
    ledger.targetStopState === "stopped_by_user" &&
    ledger.scopeKey === null &&
    ledger.pendingCleanup.length === 0 &&
    !ledger.clearSessionTarget &&
    receiptValidOrAbsent &&
    ledger.cleanupOutcome === "partial_unknown" &&
    ledger.unverifiedTargets.length > 0 &&
    ledger.unverifiedTargets.every(
      (item) => item.kind === "scope_unverifiable" && item.reason === UNSCOPED_STOP_LEDGER_REASON,
    )
  );
}

function sanitizeCleanupTarget(raw: unknown): OwnedCleanupTarget | null {
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) return null;
  const r = raw as Record<string, unknown>;
  const validKinds = new Set(["herdr_terminal", "agy", "zcode", "pi", "device_exec", "device_computer", "stream_observer"]);
  if (typeof r.kind !== "string" || !validKinds.has(r.kind)) return null;
  if (typeof r.id !== "string" || !r.id.trim() || r.id.length > 512) return null;
  return {
    kind: r.kind as OwnedCleanupTarget["kind"],
    id: r.id,
    ...(typeof r.scopeKey === "string" && r.scopeKey ? { scopeKey: r.scopeKey } : {}),
    ...(typeof r.launchId === "string" && r.launchId ? { launchId: r.launchId } : {}),
    ...(typeof r.address === "string" && r.address ? { address: r.address } : {}),
    ...(typeof r.pid === "number" && Number.isInteger(r.pid) && r.pid > 1 ? { pid: r.pid } : {}),
    ...(typeof r.processCreateTime === "string" && r.processCreateTime ? { processCreateTime: r.processCreateTime } : {}),
  };
}

function sanitizeUnverifiedItem(raw: unknown): UnverifiedCleanupItem | null {
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) return null;
  const r = raw as Record<string, unknown>;
  if (typeof r.kind !== "string" || typeof r.id !== "string" || typeof r.reason !== "string") return null;
  return { kind: r.kind.slice(0, 64), id: r.id.slice(0, 256), reason: r.reason.slice(0, 512) };
}

function sanitizeClearSessionTarget(raw: unknown): ClearSessionTarget | null {
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) return null;
  const r = raw as Record<string, unknown>;
  if (r.mode === "all") return { mode: "all" };
  if (r.mode !== "matching") return null;
  return {
    mode: "matching",
    ...(typeof r.origin === "string" && r.origin ? { origin: r.origin.slice(0, 512) } : {}),
    ...(typeof r.coreId === "string" && r.coreId ? { coreId: r.coreId.slice(0, 256) } : {}),
    ...(typeof r.sessionId === "string" && r.sessionId ? { sessionId: r.sessionId.slice(0, 256) } : {}),
    ...(typeof r.loginGeneration === "number" && Number.isInteger(r.loginGeneration) && r.loginGeneration >= 0
      ? { loginGeneration: r.loginGeneration }
      : {}),
    ...(typeof r.tokenVersion === "number" && Number.isInteger(r.tokenVersion) && r.tokenVersion >= 0
      ? { tokenVersion: r.tokenVersion }
      : {}),
  };
}

function sanitizeClearedSessionReceipt(raw: unknown): ClearedSessionReceipt | null {
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) return null;
  const r = raw as Record<string, unknown>;
  if (typeof r.commandSeq !== "number" || !Number.isInteger(r.commandSeq) || r.commandSeq < 0) return null;
  const target = sanitizeClearSessionTarget(r.target);
  if (!target) return null;
  return { commandSeq: r.commandSeq, target };
}

function sanitizeStopCondition(raw: unknown): StopCondition | null {
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) return null;
  const r = raw as Record<string, unknown>;
  if (typeof r.loginGeneration !== "number" || !Number.isInteger(r.loginGeneration) || r.loginGeneration < 0) return null;
  if (typeof r.tokenVersion !== "number" || !Number.isInteger(r.tokenVersion) || r.tokenVersion < 0) return null;
  return {
    ...(typeof r.origin === "string" && r.origin ? { origin: r.origin.slice(0, 512) } : {}),
    ...(typeof r.coreId === "string" && r.coreId ? { coreId: r.coreId.slice(0, 256) } : {}),
    ...(typeof r.sessionId === "string" && r.sessionId ? { sessionId: r.sessionId.slice(0, 256) } : {}),
    loginGeneration: r.loginGeneration,
    tokenVersion: r.tokenVersion,
  };
}

function sanitizeCancelRestore(raw: unknown): CancelRestoreState | null {
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) return null;
  const r = raw as Record<string, unknown>;
  const validStates = new Set<DesiredDaemonState>(["active", "stopped_by_user", "logged_out", "revoked"]);
  if (typeof r.desiredState !== "string" || !validStates.has(r.desiredState as DesiredDaemonState)) return null;
  const validStopTargets = new Set<StopTargetState>(["stopped_by_user", "logged_out", "revoked"]);
  const targetStopState =
    typeof r.targetStopState === "string" && validStopTargets.has(r.targetStopState as StopTargetState)
      ? (r.targetStopState as StopTargetState)
      : r.desiredState === "stopped_by_user" || r.desiredState === "logged_out" || r.desiredState === "revoked"
        ? (r.desiredState as StopTargetState)
        : null;
  const cleanupCompletedSeq =
    typeof r.cleanupCompletedSeq === "number" && Number.isInteger(r.cleanupCompletedSeq) && r.cleanupCompletedSeq >= 0
      ? r.cleanupCompletedSeq
      : 0;
  const cleanupOutcome = r.cleanupOutcome === "verified" ? "verified" : "none";
  return {
    desiredState: r.desiredState as DesiredDaemonState,
    targetStopState,
    cleanupCompletedSeq,
    cleanupOutcome,
  };
}

export function parseDesiredStateLedger(raw: unknown, fallbackNow = Date.now()): DesiredStateLedger | null {
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) return null;
  const r = raw as Record<string, unknown>;
  if (r.version !== 1) return null;
  const validStates = new Set<DesiredDaemonState>(["active", "draining", "stopping", "stopped_by_user", "logged_out", "revoked"]);
  if (typeof r.desiredState !== "string" || !validStates.has(r.desiredState as DesiredDaemonState)) return null;
  const validStopTargets = new Set<StopTargetState>(["stopped_by_user", "logged_out", "revoked"]);
  const targetStopState =
    typeof r.targetStopState === "string" && validStopTargets.has(r.targetStopState as StopTargetState)
      ? (r.targetStopState as StopTargetState)
      : r.desiredState === "stopped_by_user" || r.desiredState === "logged_out" || r.desiredState === "revoked"
        ? (r.desiredState as StopTargetState)
        : null;
  if (typeof r.commandSeq !== "number" || !Number.isInteger(r.commandSeq) || r.commandSeq < 0) return null;
  if (typeof r.loginGeneration !== "number" || !Number.isInteger(r.loginGeneration) || r.loginGeneration < 0) return null;
  if (typeof r.cleanupCompletedSeq !== "number" || !Number.isInteger(r.cleanupCompletedSeq) || r.cleanupCompletedSeq < 0) return null;
  const tokenVersion =
    typeof r.tokenVersion === "number" && Number.isInteger(r.tokenVersion) && r.tokenVersion >= 0 ? r.tokenVersion : 0;
  const validOutcomes = new Set(["none", "in_progress", "verified", "partial_unknown"]);
  const cleanupOutcome =
    typeof r.cleanupOutcome === "string" && validOutcomes.has(r.cleanupOutcome)
      ? (r.cleanupOutcome as DesiredStateLedger["cleanupOutcome"])
      : "none";
  const pendingCleanup = Array.isArray(r.pendingCleanup)
    ? r.pendingCleanup.map(sanitizeCleanupTarget).filter((item): item is OwnedCleanupTarget => item !== null)
    : [];
  const unverifiedTargets = Array.isArray(r.unverifiedTargets)
    ? r.unverifiedTargets.map(sanitizeUnverifiedItem).filter((item): item is UnverifiedCleanupItem => item !== null)
    : [];
  const clearSessionTarget = sanitizeClearSessionTarget(r.clearSessionTarget);
  const clearedSessionReceipt = sanitizeClearedSessionReceipt(r.clearedSessionReceipt);
  const stopCondition = sanitizeStopCondition(r.stopCondition);
  const cancelRestore = sanitizeCancelRestore(r.cancelRestore);
  return {
    version: 1,
    desiredState: r.desiredState as DesiredDaemonState,
    targetStopState,
    commandSeq: r.commandSeq,
    loginGeneration: r.loginGeneration,
    tokenVersion,
    scopeKey: typeof r.scopeKey === "string" && r.scopeKey ? r.scopeKey : null,
    pendingCleanup,
    cleanupCompletedSeq: r.cleanupCompletedSeq,
    cleanupOutcome,
    unverifiedTargets,
    ...(clearSessionTarget ? { clearSessionTarget } : {}),
    ...(clearedSessionReceipt ? { clearedSessionReceipt } : {}),
    ...(stopCondition ? { stopCondition } : {}),
    ...(cancelRestore ? { cancelRestore } : {}),
    updatedAt: typeof r.updatedAt === "number" && Number.isFinite(r.updatedAt) ? r.updatedAt : fallbackNow,
    ...(typeof r.updatedByPid === "number" && Number.isInteger(r.updatedByPid) ? { updatedByPid: r.updatedByPid } : {}),
    ...(typeof r.reason === "string" && r.reason ? { reason: r.reason.slice(0, 256) } : {}),
  };
}

/**
 * Per-profile lock & desired-state ledger manager implementing v4 plan §3.4 & F01.
 */
export class ProfileLockManager {
  readonly profileDir: string;
  readonly daemonDir: string;
  readonly runtimeLockPath: string;
  readonly controlLockPath: string;
  readonly desiredStatePath: string;
  private readonly platform: NodeJS.Platform;
  private readonly pid: number;
  private readonly hostnameFn: () => string;
  private readonly bootSessionFn: () => string | null;
  private readonly uptimeMsFn: () => number;
  private readonly nowFn: () => number;
  private readonly isProcessAliveFn: (pid: number) => boolean;
  private readonly readCreateTimeFn: (pid: number) => Promise<string | null>;
  private readonly unlinkFn: (targetPath: string) => void;
  private cachedSelfCreateTime: Promise<string | null> | null = null;

  constructor(profileDir: string, env: LockEnvironment = {}) {
    if (!profileDir || !profileDir.trim() || /[\r\n\0]/.test(profileDir)) {
      throw new DaemonLockError("io", "Invalid profile directory");
    }
    this.profileDir = path.resolve(profileDir);
    this.daemonDir = path.join(this.profileDir, "daemon");
    this.runtimeLockPath = path.join(this.daemonDir, "runtime.lock");
    this.controlLockPath = path.join(this.daemonDir, "control.lock");
    this.desiredStatePath = path.join(this.daemonDir, "desired-state.json");
    this.platform = env.platform ?? process.platform;
    this.pid = env.pid ?? process.pid;
    this.hostnameFn = env.hostname ?? (() => os.hostname());
    this.bootSessionFn = env.bootSession ?? (() => defaultBootSession(this.platform));
    this.uptimeMsFn = env.uptimeMs ?? defaultUptimeMs;
    this.nowFn = env.now ?? (() => Date.now());
    this.isProcessAliveFn = env.isProcessAlive ?? defaultProcessIsAlive;
    this.readCreateTimeFn = env.readProcessCreateTime ?? ((p) => readProcessCreateTime(p, { platform: this.platform }));
    this.unlinkFn = env.unlinkSync ?? unlinkSync;
  }

  private ensureDir(): void {
    assertProfileRootSafe(this.profileDir);
    mkdirSync(this.daemonDir, { recursive: true, mode: 0o700 });
    assertNotSymlink(this.daemonDir);
  }

  private selfCreateTime(): Promise<string | null> {
    this.cachedSelfCreateTime ??= this.readCreateTimeFn(this.pid).catch(() => null);
    return this.cachedSelfCreateTime;
  }

  private normalizedCurrentBoot(): string | null {
    const raw = this.bootSessionFn();
    return raw === null ? null : normalizeBootId(raw);
  }

  private sameMachine(record: LockOwnerRecord): boolean {
    if (record.host === this.hostnameFn()) return true;
    const boot = this.normalizedCurrentBoot();
    const recordBoot = record.boot === null ? null : normalizeBootId(record.boot);
    return boot !== null && recordBoot !== null && recordBoot === boot;
  }

  private ownerPredatesBoot(record: LockOwnerRecord): boolean {
    const boot = this.normalizedCurrentBoot();
    const recordBoot = record.boot === null ? null : normalizeBootId(record.boot);
    if (boot !== null && recordBoot !== null) return recordBoot !== boot;
    return this.uptimeMsFn() < record.uptime;
  }

  private async ownerIsAlive(record: LockOwnerRecord): Promise<boolean> {
    if (this.ownerPredatesBoot(record)) return false;
    if (!this.isProcessAliveFn(record.pid)) return false;
    // Fail-closed on process creation time: only a proven mismatch marks a reused PID dead (R5.01).
    if (record.processCreateTime) {
      let actual: string | null = null;
      try {
        actual = await this.readCreateTimeFn(record.pid);
      } catch {
        return true;
      }
      if (actual && strictSameProcessStart(record.processCreateTime, actual) === "mismatch") {
        return false;
      }
    }
    return true;
  }

  private readLockRecord(lockPath: string, expectedPurpose: "runtime" | "control"): LockOwnerRecord | null {
    assertNotSymlink(lockPath);
    let raw: string;
    try {
      raw = readFileSync(lockPath, "utf8");
    } catch (error) {
      if ((error as NodeJS.ErrnoException)?.code === "ENOENT") return null;
      throw new DaemonLockError("io", `Failed to read ${path.basename(lockPath)}`, { cause: error });
    }
    let parsed: unknown;
    try {
      parsed = JSON.parse(raw);
    } catch (error) {
      throw new DaemonLockError("corrupt", `${path.basename(lockPath)} is corrupt`, { cause: error });
    }
    const valid = parseLockOwner(parsed, expectedPurpose);
    if (!valid) {
      throw new DaemonLockError("corrupt", `${path.basename(lockPath)} has invalid owner schema`);
    }
    return valid;
  }

  private readReaperRecord(reaperPath: string, expectedPurpose: "runtime" | "control", targetToken: string): ReaperOwnerRecord | null {
    assertNotSymlink(reaperPath);
    let raw: string;
    try {
      raw = readFileSync(reaperPath, "utf8");
    } catch (error) {
      if ((error as NodeJS.ErrnoException)?.code === "ENOENT") return null;
      throw new DaemonLockError("io", `Failed to read reaper record`, { cause: error });
    }
    let parsed: unknown;
    try {
      parsed = JSON.parse(raw);
    } catch (error) {
      throw new DaemonLockError("corrupt", "Corrupt reaper record", { cause: error });
    }
    const valid = parseReaperOwner(parsed, expectedPurpose, targetToken);
    if (!valid) {
      throw new DaemonLockError("corrupt", "Invalid reaper record");
    }
    return valid;
  }

  private publishAtomic(targetPath: string, record: LockOwnerRecord | ReaperOwnerRecord): boolean {
    const candidate = `${targetPath}.cand-${this.pid}-${record.token}`;
    try {
      writeFileSync(candidate, `${JSON.stringify(record)}\n`, { flag: "wx", mode: 0o600, flush: true });
    } catch (error) {
      throw new DaemonLockError("io", `Cannot prepare lock candidate for ${path.basename(targetPath)}`, { cause: error });
    }
    try {
      try {
        linkSync(candidate, targetPath);
        return true;
      } catch (error) {
        if ((error as NodeJS.ErrnoException)?.code === "EEXIST") return false;
        throw new DaemonLockError("io", `Cannot publish lock ${path.basename(targetPath)}`, { cause: error });
      }
    } finally {
      unlinkBestEffort(candidate);
    }
  }

  private async claimReaperAuthority(
    lockPath: string,
    purpose: "runtime" | "control",
    expected: LockOwnerRecord,
    reclaimKey: string,
  ): Promise<string | null> {
    let reaperPath = `${lockPath}.reap-${expected.token}`;
    const createTime = await this.selfCreateTime();
    const retryableToken = retryableReaperTokens.get(reclaimKey) ?? null;
    for (let generation = 0; generation < MAX_REAPER_GENERATIONS; generation += 1) {
      const candidate: ReaperOwnerRecord = {
        version: 1,
        purpose,
        pid: this.pid,
        processCreateTime: createTime,
        host: this.hostnameFn(),
        token: randomUUID(),
        createdAt: this.nowFn(),
        boot: this.normalizedCurrentBoot(),
        uptime: this.uptimeMsFn(),
        targetToken: expected.token,
      };
      if (this.publishAtomic(reaperPath, candidate)) return candidate.token;
      const current = this.readReaperRecord(reaperPath, purpose, expected.token);
      if (!current) continue;
      if (!this.sameMachine(current)) {
        throw new DaemonLockError("locked", `Stale ${purpose} lock is being recovered by another host`);
      }
      // ONLY reuse an on-disk same-PID reaper record if it matches the exact operation token left by a
      // PRIOR finished reclaim attempt that hit transient EBUSY/EPERM/EACCES (never concurrent same-PID callers, S2.12).
      if (
        retryableToken !== null &&
        current.token === retryableToken &&
        current.pid === this.pid &&
        current.targetToken === expected.token &&
        strictSameProcessStart(current.processCreateTime, createTime) === "match"
      ) {
        return current.token;
      }
      if (await this.ownerIsAlive(current)) return null;
      const digest = createHash("sha256").update(current.token).digest("hex").slice(0, 32);
      reaperPath = `${lockPath}.reap-${expected.token}-${digest}`;
    }
    throw new DaemonLockError("io", `Exceeded stale-lock reaper recovery depth for ${purpose}`);
  }

  private async retireDeadOwner(lockPath: string, purpose: "runtime" | "control", expected: LockOwnerRecord): Promise<boolean> {
    const lockKey = canonicalLockPathKey(lockPath, this.platform);
    const reclaimKey = `${lockKey}\0${expected.token}`;
    return await withInProcessReclaimMutex(lockKey, async () => {
      // Re-check current lock owner inside the per-path mutex before claiming reaper authority (S2.12).
      const before = this.readLockRecord(lockPath, purpose);
      if (!before || before.token !== expected.token) {
        retryableReaperTokens.delete(reclaimKey);
        return true;
      }
      const claimedToken = await this.claimReaperAuthority(lockPath, purpose, expected, reclaimKey);
      if (!claimedToken) return false;
      const current = this.readLockRecord(lockPath, purpose);
      if (!current || current.token !== expected.token) {
        retryableReaperTokens.delete(reclaimKey);
        return true;
      }
      if (!this.sameMachine(current)) {
        throw new DaemonLockError("locked", `${purpose} lock moved to another host`);
      }
      if (await this.ownerIsAlive(current)) return false;
      try {
        this.unlinkFn(lockPath);
      } catch (error) {
        const code = (error as NodeJS.ErrnoException)?.code;
        if (code === "ENOENT") {
          retryableReaperTokens.delete(reclaimKey);
          return true;
        }
        // On Windows an actively held open fd returns EBUSY/EPERM: refuse reclamation,
        // and record this exact operation token so a subsequent sequential retry can finish it (S2.12).
        if (code === "EBUSY" || code === "EPERM" || code === "EACCES") {
          retryableReaperTokens.set(reclaimKey, claimedToken);
          return false;
        }
        throw new DaemonLockError("io", `Failed to retire stale ${purpose} lock`, { cause: error });
      }
      retryableReaperTokens.delete(reclaimKey);
      return true;
    });
  }

  private async acquireExclusiveLock(
    lockPath: string,
    purpose: "runtime" | "control",
    options: { timeoutMs?: number; holdFd?: boolean } = {},
  ): Promise<{ owner: LockOwnerRecord; holdFd: number | null }> {
    this.ensureDir();
    const createTime = await this.selfCreateTime();
    const deadline = this.nowFn() + (options.timeoutMs ?? 0);
    for (;;) {
      const owner: LockOwnerRecord = {
        version: 1,
        purpose,
        pid: this.pid,
        processCreateTime: createTime,
        host: this.hostnameFn(),
        token: randomUUID(),
        createdAt: this.nowFn(),
        boot: this.normalizedCurrentBoot(),
        uptime: this.uptimeMsFn(),
      };
      if (this.publishAtomic(lockPath, owner)) {
        let holdFd: number | null = null;
        if (options.holdFd && this.platform === "win32") {
          try {
            holdFd = openSync(lockPath, "r+");
          } catch {
            holdFd = null;
          }
        }
        return { owner, holdFd };
      }
      const current = this.readLockRecord(lockPath, purpose);
      if (!current) continue;
      if (!this.sameMachine(current)) {
        throw new DaemonLockError("locked", `${purpose} lock is held by another host (${current.host})`);
      }
      if (await this.ownerIsAlive(current)) {
        // If `control.lock` is left behind ONLY by a PRIOR finished same-PID release whose unlink failed,
        // retry its exact-token conditional unlink serialized under the per-path mutex (NEVER touching active siblings, S2.12).
        if (purpose === "control" && current.pid === this.pid) {
          const lockKey = canonicalLockPathKey(lockPath, this.platform);
          const failedToken = retryableControlOwnerTokens.get(lockKey);
          if (failedToken && failedToken === current.token) {
            const recovered = await withInProcessReclaimMutex(lockKey, async () => {
              const latest = this.readLockRecord(lockPath, "control");
              if (!latest || latest.token !== failedToken || latest.pid !== this.pid) {
                retryableControlOwnerTokens.delete(lockKey);
                return true;
              }
              try {
                this.unlinkFn(lockPath);
                retryableControlOwnerTokens.delete(lockKey);
                return true;
              } catch (error) {
                const code = (error as NodeJS.ErrnoException)?.code;
                if (code === "ENOENT") {
                  retryableControlOwnerTokens.delete(lockKey);
                  return true;
                }
                return false;
              }
            });
            if (recovered) continue;
          }
        }
        if (options.timeoutMs && this.nowFn() < deadline) {
          await sleep(15 + Math.floor(Math.random() * 25));
          continue;
        }
        throw new DaemonLockError(
          options.timeoutMs ? "timeout" : "locked",
          `${purpose} lock is already held by live PID ${current.pid}`,
        );
      }
      const retired = await this.retireDeadOwner(lockPath, purpose, current);
      if (!retired) {
        if (options.timeoutMs && this.nowFn() < deadline) {
          await sleep(15 + Math.floor(Math.random() * 25));
          continue;
        }
        throw new DaemonLockError("locked", `Stale ${purpose} lock is currently being recovered`);
      }
    }
  }

  /**
   * Acquires the long-held exclusive `runtime.lock` BEFORE opening `node.db` / `cli-agents.db`,
   * connecting DCP, or running owned-process cleanup (F01 / P0-04).
   */
  async acquireRuntimeLock(options: { timeoutMs?: number } = {}): Promise<RuntimeLockHandle> {
    const { owner, holdFd } = await this.acquireExclusiveLock(this.runtimeLockPath, "runtime", {
      timeoutMs: options.timeoutMs ?? 0,
      holdFd: true,
    });
    let held = true;
    let openFd = holdFd;
    const lockPath = this.runtimeLockPath;
    return Object.freeze({
      purpose: "runtime" as const,
      lockPath,
      ownerPid: owner.pid,
      token: owner.token,
      isHeld: () => held,
      release: () => {
        if (!held) return false;
        const current = this.readLockRecord(lockPath, "runtime");
        if (!current || current.pid !== owner.pid || current.token !== owner.token) {
          held = false;
          if (openFd !== null) {
            try { closeSync(openFd); } catch { /* ignore */ }
            openFd = null;
          }
          throw new DaemonLockError("io", "Refused to release runtime.lock owned by another instance");
        }
        if (openFd !== null) {
          try { closeSync(openFd); } catch { /* ignore */ }
          openFd = null;
        }
        unlinkBestEffort(lockPath);
        held = false;
        return true;
      },
    });
  }

  /** Read-only probe of current `runtime.lock` owner without acquiring it or constructing DeviceNode. */
  async inspectRuntimeLock(): Promise<{ active: boolean; owner: LockOwnerRecord | null }> {
    try {
      const owner = this.readLockRecord(this.runtimeLockPath, "runtime");
      if (!owner) return { active: false, owner: null };
      if (!this.sameMachine(owner)) return { active: true, owner };
      const alive = await this.ownerIsAlive(owner);
      return { active: alive, owner };
    } catch (error) {
      if (error instanceof DaemonLockError && error.code === "corrupt") {
        // Fail closed when lock record is unreadable/corrupt.
        return { active: true, owner: null };
      }
      throw error;
    }
  }

  /**
   * Executes `fn` while holding the short-lived `control.lock`.
   * Succeeds even while `runtime.lock` is held by a running/wedged Daemon (F01).
   */
  async withControlLock<T>(fn: (handle: ControlLockHandle) => T | Promise<T>, options: { timeoutMs?: number } = {}): Promise<T> {
    const { owner } = await this.acquireExclusiveLock(this.controlLockPath, "control", {
      timeoutMs: options.timeoutMs ?? CONTROL_LOCK_DEFAULT_TIMEOUT_MS,
      holdFd: false,
    });
    let held = true;
    const lockPath = this.controlLockPath;
    const lockKey = canonicalLockPathKey(lockPath, this.platform);
    const handle: ControlLockHandle = Object.freeze({
      purpose: "control" as const,
      lockPath,
      ownerPid: owner.pid,
      token: owner.token,
      isHeld: () => held,
      release: () => {
        if (!held) return false;
        let current: LockOwnerRecord | null;
        try {
          current = this.readLockRecord(lockPath, "control");
        } catch (readError) {
          // Record exact finished owner token so a subsequent same-PID call can recover after transient read/IO failure (S2.12).
          retryableControlOwnerTokens.set(lockKey, owner.token);
          throw readError;
        }
        if (current && current.pid === owner.pid && current.token === owner.token) {
          try {
            this.unlinkFn(lockPath);
          } catch (error) {
            const code = (error as NodeJS.ErrnoException)?.code;
            if (code !== "ENOENT") {
              // Keep `held = true` AND record exact finished owner token for safe sequential retry (S2.12).
              retryableControlOwnerTokens.set(lockKey, owner.token);
              throw new DaemonLockError("io", "Failed to release control.lock", { cause: error });
            }
          }
        }
        if (retryableControlOwnerTokens.get(lockKey) === owner.token) {
          retryableControlOwnerTokens.delete(lockKey);
        }
        held = false;
        return true;
      },
    });
    let bodyError: unknown;
    let hasBodyError = false;
    let result!: T;
    try {
      result = await fn(handle);
    } catch (error) {
      bodyError = error;
      hasBodyError = true;
    }
    try {
      handle.release();
    } catch (releaseError) {
      if (!hasBodyError) throw releaseError;
    }
    if (hasBodyError) throw bodyError;
    return result;
  }

  /**
   * Reads `desired-state.json` strictly (S2.10):
   * - Missing file (`ENOENT`) -> first run default (`active`, `commandSeq: 0`).
   * - Corrupt JSON, invalid schema, symlink, or read/permission error -> throws `DaemonLockError` (NEVER resets to `active`!).
   */
  readDesiredState(): DesiredStateLedger {
    assertNotSymlink(this.desiredStatePath);
    let rawText: string;
    try {
      rawText = readFileSync(this.desiredStatePath, "utf8");
    } catch (error) {
      if ((error as NodeJS.ErrnoException)?.code === "ENOENT") {
        return defaultDesiredStateLedger(this.nowFn());
      }
      throw new DaemonLockError("io", "desired-state.json is unreadable", { cause: error });
    }
    let parsed: unknown;
    try {
      parsed = JSON.parse(rawText);
    } catch (error) {
      throw new DaemonLockError("corrupt", "desired-state.json contains invalid JSON", { cause: error });
    }
    const ledger = parseDesiredStateLedger(parsed, this.nowFn());
    if (!ledger) {
      throw new DaemonLockError("corrupt", "desired-state.json schema is invalid");
    }
    return ledger;
  }

  /** Non-throwing variant for fail-closed status probes (corrupt/unreadable returns `{ ok: false }`, S2.10). */
  tryReadDesiredState(): { ok: true; ledger: DesiredStateLedger } | { ok: false; error: string } {
    try {
      return { ok: true, ledger: this.readDesiredState() };
    } catch (error) {
      return { ok: false, error: error instanceof Error ? error.message : String(error) };
    }
  }

  private writeDesiredStateAtomic(ledger: DesiredStateLedger): void {
    this.ensureDir();
    assertNotSymlink(this.desiredStatePath);
    const tmp = `${this.desiredStatePath}.${this.pid}.${randomBytes(4).toString("hex")}.tmp`;
    try {
      writeFileSync(tmp, `${JSON.stringify(ledger, null, 2)}\n`, { mode: 0o600, flush: true });
      renameSync(tmp, this.desiredStatePath);
    } catch (error) {
      try { unlinkSync(tmp); } catch { /* ignore */ }
      throw new DaemonLockError("io", "Failed to persist desired-state.json", { cause: error });
    }
  }

  /**
   * Submits a stop/logout/revoke intent purely under `control.lock` (NEVER needing `runtime.lock`).
   * Returns stage `"stop_recorded"` — callers MUST NOT claim stop success until the `runtime.lock`
   * holder later verifies cleanup and advances `cleanupCompletedSeq` to `ledger.commandSeq` (F01).
   */
  async submitStopIntent(input: {
    targetState: StopTargetState;
    loginGeneration?: number;
    tokenVersion?: number;
    scopeKey?: string | null;
    reason?: string;
    pendingCleanup?: readonly OwnedCleanupTarget[];
    maxLoginGeneration?: number;
    maxTokenVersion?: number;
    expectedCommandSeq?: number;
    clearSessionTarget?: ClearSessionTarget | null;
    stopCondition?: StopCondition | null;
    beforeCommit?: (current: DesiredStateLedger) => string | null;
    /** Resolve cold-start ownership under control.lock. Explicit null forbids a stale ledger fallback. */
    resolveScopeKey?: (current: DesiredStateLedger) => string | null;
    timeoutMs?: number;
  }): Promise<
    | { stage: "stop_recorded"; skipped?: false; ledger: DesiredStateLedger }
    | { stage: "skipped_session_mismatch"; skipped: true; reason: string; ledger: DesiredStateLedger }
  > {
    return this.withControlLock(
      () => {
        const current = this.readDesiredState();
        const sanitizedStopCondition =
          input.stopCondition === null
            ? null
            : sanitizeStopCondition(input.stopCondition) ??
              (typeof input.maxLoginGeneration === "number"
                ? {
                    loginGeneration: Math.max(0, Math.floor(input.maxLoginGeneration)),
                    tokenVersion:
                      typeof input.maxTokenVersion === "number" ? Math.max(0, Math.floor(input.maxTokenVersion)) : 0,
                  }
                : null);
        const effectiveMaxGen =
          typeof input.maxLoginGeneration === "number"
            ? input.maxLoginGeneration
            : sanitizedStopCondition?.loginGeneration;
        const effectiveMaxVer =
          typeof input.maxTokenVersion === "number"
            ? input.maxTokenVersion
            : sanitizedStopCondition?.tokenVersion;
        // Enforce conditional stop identity/version/seq atomically INSIDE `control.lock` (S2.09 / S2.19 / S2.21)!
        if (typeof effectiveMaxGen === "number") {
          if (current.loginGeneration > effectiveMaxGen) {
            return {
              stage: "skipped_session_mismatch" as const,
              skipped: true as const,
              reason: "session_mismatch",
              ledger: current,
            };
          }
          if (
            current.loginGeneration === effectiveMaxGen &&
            typeof effectiveMaxVer === "number" &&
            (current.tokenVersion ?? 0) > effectiveMaxVer
          ) {
            return {
              stage: "skipped_session_mismatch" as const,
              skipped: true as const,
              reason: "session_mismatch",
              ledger: current,
            };
          }
        }
        if (typeof input.expectedCommandSeq === "number" && current.commandSeq !== input.expectedCommandSeq) {
          return {
            stage: "skipped_session_mismatch" as const,
            skipped: true as const,
            reason: "command_seq_mismatch",
            ledger: current,
          };
        }
        if (input.beforeCommit) {
          const abortReason = input.beforeCommit(current);
          if (abortReason) {
            return {
              stage: "skipped_session_mismatch" as const,
              skipped: true as const,
              reason: abortReason,
              ledger: current,
            };
          }
        }
        const nextSeq = current.commandSeq + 1;
        const mergedCleanup = [...current.pendingCleanup];
        for (const item of input.pendingCleanup ?? []) {
          const clean = sanitizeCleanupTarget(item);
          if (clean && !mergedCleanup.some((e) => e.kind === clean.kind && e.id === clean.id)) {
            mergedCleanup.push(clean);
          }
        }
        const sanitizedClearTarget =
          input.clearSessionTarget === null ? null : sanitizeClearSessionTarget(input.clearSessionTarget);
        const inputGen = input.loginGeneration ?? 0;
        const inputVer = input.tokenVersion ?? 0;
        const nextLoginGen = Math.max(current.loginGeneration, inputGen);
        const nextTokenVer =
          nextLoginGen > current.loginGeneration
            ? inputVer
            : inputGen < current.loginGeneration
              ? (current.tokenVersion ?? 0)
              : Math.max(current.tokenVersion ?? 0, inputVer);
        const effectiveClearTarget =
          input.clearSessionTarget === null
            ? null
            : sanitizedClearTarget ?? current.clearSessionTarget ?? null;

        // CRITICAL (S2.09 / R6.01):
        // - Unconditional stops MUST explicitly clear `stopCondition` & `cancelRestore`.
        // - A later conditional stop MUST NEVER weaken an unfinished unconditional stop or an already-started/unverified cleanup.
        // - A conditional stop submitted on top of an already-clean stopped state (`stopped_by_user`/`logged_out`/`revoked`)
        //   MUST record that stopped state in `cancelRestore` so cancelling it NEVER flips the ledger back to `"active"`!
        const priorUnfinishedUnconditional = needsCleanupOnly(current) && !current.stopCondition;
        const priorHasStartedOrUnverifiedCleanup =
          current.cleanupOutcome === "in_progress" ||
          current.cleanupOutcome === "partial_unknown" ||
          mergedCleanup.length > 0 ||
          current.unverifiedTargets.length > 0;
        const stopStateRank = (s: StopTargetState | null): number =>
          s === "logged_out" ? 3 : s === "revoked" ? 2 : s === "stopped_by_user" ? 1 : 0;

        let effectiveStopCondition: StopCondition | null = sanitizedStopCondition;
        let effectiveCancelRestore: CancelRestoreState | null = null;
        let effectiveTargetState: StopTargetState = input.targetState;
        if (sanitizedStopCondition === null) {
          effectiveStopCondition = null;
          effectiveCancelRestore = null;
        } else if (priorUnfinishedUnconditional || priorHasStartedOrUnverifiedCleanup) {
          effectiveStopCondition = null;
          effectiveCancelRestore = null;
          if (stopStateRank(current.targetStopState) > stopStateRank(input.targetState)) {
            effectiveTargetState = current.targetStopState!;
          }
        } else if (needsCleanupOnly(current)) {
          effectiveCancelRestore = current.cancelRestore ?? null;
        } else if (isStopDesired(current)) {
          const stoppedState =
            current.desiredState === "stopped_by_user" ||
            current.desiredState === "logged_out" ||
            current.desiredState === "revoked"
              ? current.desiredState
              : (current.targetStopState ?? "stopped_by_user");
          effectiveCancelRestore = {
            desiredState: stoppedState,
            targetStopState: current.targetStopState ?? stoppedState,
            cleanupCompletedSeq: current.cleanupCompletedSeq,
            cleanupOutcome: current.cleanupOutcome === "verified" ? "verified" : "none",
          };
        } else {
          effectiveCancelRestore = {
            desiredState: "active",
            targetStopState: null,
            cleanupCompletedSeq: current.cleanupCompletedSeq,
            cleanupOutcome: "none",
          };
        }

        const next: DesiredStateLedger = {
          version: 1,
          desiredState: "stopping",
          targetStopState: effectiveTargetState,
          commandSeq: nextSeq,
          loginGeneration: nextLoginGen,
          tokenVersion: nextTokenVer,
          scopeKey: input.resolveScopeKey ? input.resolveScopeKey(current) : input.scopeKey ?? current.scopeKey,
          pendingCleanup: mergedCleanup,
          cleanupCompletedSeq: current.cleanupCompletedSeq,
          cleanupOutcome: "none",
          // Preserve prior unverified targets across stop retries until exact persisted evidence proves exit (S2.03).
          unverifiedTargets: [...current.unverifiedTargets],
          ...(effectiveClearTarget ? { clearSessionTarget: effectiveClearTarget } : {}),
          stopCondition: effectiveStopCondition,
          ...(effectiveCancelRestore ? { cancelRestore: effectiveCancelRestore } : {}),
          updatedAt: this.nowFn(),
          updatedByPid: this.pid,
          ...(input.reason ? { reason: input.reason.slice(0, 256) } : {}),
        };
        this.writeDesiredStateAtomic(next);
        return { stage: "stop_recorded" as const, skipped: false as const, ledger: next };
      },
      { timeoutMs: input.timeoutMs },
    );
  }

  /**
   * Records cleanup progress or final verified completion for `commandSeq`.
   * STRICTLY requires an active `runtime.lock` handle — only the single writer may perform and
   * verify cleanup. A stale completion for an older `commandSeq` or a non-stop (`active`) ledger
   * NEVER overwrites a newer stop intent or active state (F01 / S2.09).
   */
  async recordCleanupProgress(
    runtimeLock: RuntimeLockHandle,
    commandSeq: number,
    update: {
      phase: "in_progress" | "verified" | "partial_unknown";
      pendingCleanup?: readonly OwnedCleanupTarget[];
      unverifiedTargets?: readonly UnverifiedCleanupItem[];
      clearSessionTarget?: ClearSessionTarget | null;
      clearedSessionReceipt?: ClearedSessionReceipt | null;
      reason?: string;
      /** Historical Windows recovery only. Revalidate the evidence synchronously under both locks. */
      beforeVerify?: (current: DesiredStateLedger) => void;
    },
  ): Promise<{ superseded: boolean; stage: "cleanup_in_progress" | "cleanup_verified" | "cleanup_partial_unknown"; ledger: DesiredStateLedger }> {
    if (!runtimeLock.isHeld()) {
      throw new DaemonLockError("locked", "Cannot record cleanup progress without holding runtime.lock");
    }
    return this.withControlLock((control) => {
      const current = this.readDesiredState();
      if (!isStopDesired(current) || current.commandSeq > commandSeq) {
        return {
          superseded: true,
          stage: "cleanup_in_progress" as const,
          ledger: current,
        };
      }
      if (update.phase === "in_progress") {
        const mergedPending = [...current.pendingCleanup];
        if (update.pendingCleanup) {
          for (const raw of update.pendingCleanup) {
            const clean = sanitizeCleanupTarget(raw);
            if (clean && !mergedPending.some((e) => e.kind === clean.kind && e.id === clean.id)) {
              mergedPending.push(clean);
            }
          }
        }
        const next: DesiredStateLedger = {
          ...current,
          pendingCleanup: mergedPending,
          cleanupOutcome: "in_progress",
          updatedAt: this.nowFn(),
          updatedByPid: this.pid,
          ...(update.reason ? { reason: update.reason.slice(0, 256) } : {}),
        };
        this.writeDesiredStateAtomic(next);
        return { superseded: false, stage: "cleanup_in_progress" as const, ledger: next };
      }

      const unverified = (update.unverifiedTargets ?? [])
        .map(sanitizeUnverifiedItem)
        .filter((item): item is UnverifiedCleanupItem => item !== null);
      if (update.phase === "verified" && unverified.length === 0) {
        const finalState: StopTargetState = current.targetStopState ?? "stopped_by_user";
        const completedSeq = Math.max(current.cleanupCompletedSeq, commandSeq);
        const {
          clearSessionTarget: _clearedTarget,
          clearedSessionReceipt: prevReceipt,
          stopCondition: _clearedCond,
          cancelRestore: _clearedRestore,
          ...rest
        } = current;
        const explicitReceipt =
          update.clearedSessionReceipt === undefined || update.clearedSessionReceipt === null
            ? null
            : sanitizeClearedSessionReceipt(update.clearedSessionReceipt);
        // Never synthesize a receipt from request intent (`current.clearSessionTarget`): only accept
        // an explicit receipt provided by the executor after an actual `cleared`/`missing` result,
        // or carry forward an already-verified receipt from this exact same `commandSeq`.
        const validExplicitReceipt =
          explicitReceipt && explicitReceipt.commandSeq === completedSeq ? explicitReceipt : null;
        const verifiedReceipt =
          validExplicitReceipt ??
          (prevReceipt && prevReceipt.commandSeq === completedSeq ? prevReceipt : null);
        const next: DesiredStateLedger = {
          ...rest,
          desiredState: finalState,
          targetStopState: finalState,
          pendingCleanup: [],
          cleanupCompletedSeq: completedSeq,
          cleanupOutcome: "verified",
          unverifiedTargets: [],
          ...(verifiedReceipt ? { clearedSessionReceipt: verifiedReceipt } : {}),
          stopCondition: null,
          updatedAt: this.nowFn(),
          updatedByPid: this.pid,
          ...(update.reason ? { reason: update.reason.slice(0, 256) } : {}),
        };
        if (update.beforeVerify) {
          update.beforeVerify(current);
          for (const handle of [runtimeLock, control]) {
            const file = handle.purpose === "runtime" ? this.runtimeLockPath : this.controlLockPath;
            const owner = this.readLockRecord(file, handle.purpose);
            if (!handle.isHeld() || owner?.token !== handle.token || owner.pid !== this.pid) {
              throw new DaemonLockError("locked", "Lost cleanup lock");
            }
          }
        }
        this.writeDesiredStateAtomic(next);
        return { superseded: false, stage: "cleanup_verified" as const, ledger: next };
      }

      // Partial/unverified: NEVER advance cleanupCompletedSeq to commandSeq and NEVER claim verified success (F01 / S2.21).
      const { clearSessionTarget: _prevClear, clearedSessionReceipt: prevPartialReceipt, ...currentWithoutClear } = current;
      const nextClearTarget =
        update.clearSessionTarget === undefined
          ? current.clearSessionTarget ?? null
          : update.clearSessionTarget === null
            ? null
            : sanitizeClearSessionTarget(update.clearSessionTarget) ?? current.clearSessionTarget ?? null;
      const explicitPartialReceipt =
        update.clearedSessionReceipt === undefined
          ? undefined
          : update.clearedSessionReceipt === null
            ? null
            : sanitizeClearedSessionReceipt(update.clearedSessionReceipt);
      const validExplicitPartialReceipt =
        explicitPartialReceipt === undefined
          ? undefined
          : explicitPartialReceipt && explicitPartialReceipt.commandSeq === commandSeq
            ? explicitPartialReceipt
            : null;
      const nextPartialReceipt =
        nextClearTarget !== null
          ? null
          : validExplicitPartialReceipt !== undefined
            ? validExplicitPartialReceipt
            : prevPartialReceipt && prevPartialReceipt.commandSeq === commandSeq
              ? prevPartialReceipt
              : null;
      const next: DesiredStateLedger = {
        ...currentWithoutClear,
        desiredState: "stopping",
        cleanupOutcome: "partial_unknown",
        unverifiedTargets: unverified.length > 0 ? unverified : [{ kind: "unknown", id: "cleanup", reason: "unverified cleanup outcome" }],
        ...(nextClearTarget ? { clearSessionTarget: nextClearTarget } : {}),
        ...(nextPartialReceipt ? { clearedSessionReceipt: nextPartialReceipt } : {}),
        updatedAt: this.nowFn(),
        updatedByPid: this.pid,
        ...(update.reason ? { reason: update.reason.slice(0, 256) } : {}),
      };
      this.writeDesiredStateAtomic(next);
      return { superseded: false, stage: "cleanup_partial_unknown" as const, ledger: next };
    }, update.beforeVerify ? { timeoutMs: 0 } : undefined);
  }

  /**
   * Transitions the ledger to `"active"` ONLY on an explicit interactive user open/login (R03).
   * Rejects `--auto-relaunch` when `stopped_by_user`/`logged_out`/`revoked`/`stopping`, and
   * rejects resuming while any stop intent still has unverified cleanup pending (`needsCleanupOnly`).
   */
  async submitResumeActive(input: {
    loginGeneration: number;
    tokenVersion?: number;
    scopeKey?: string | null;
    interactiveUserAction: boolean;
    autoRelaunch?: boolean;
    expectedCommandSeq?: number;
    beforeCommit?: (current: DesiredStateLedger) => string | null;
    /** Resolve cold-start ownership under control.lock. Explicit null forbids a stale ledger fallback. */
    resolveScopeKey?: (current: DesiredStateLedger) => string | null;
    reason?: string;
  }): Promise<{
    resumed: boolean;
    reason?: "non_interactive_blocked" | "cleanup_pending" | "stop_preempted" | "missing_expected_command_seq" | string;
    ledger: DesiredStateLedger;
  }> {
    return this.withControlLock(() => {
      const current = this.readDesiredState();
      if (input.beforeCommit) {
        const abortReason = input.beforeCommit(current);
        if (abortReason) {
          return { resumed: false, reason: abortReason, ledger: current };
        }
      }
      const resumableUnscopedDeadlock =
        input.interactiveUserAction && input.autoRelaunch !== true && isUnscopedUserStopDeadlock(current);
      if (needsCleanupOnly(current) && !resumableUnscopedDeadlock) {
        return { resumed: false, reason: "cleanup_pending" as const, ledger: current };
      }
      if ((input.autoRelaunch === true || !input.interactiveUserAction) && isStopDesired(current)) {
        return { resumed: false, reason: "non_interactive_blocked" as const, ledger: current };
      }
      // Transitioning OUT of a stop state strictly requires an exact `expectedCommandSeq` captured before the operation (S2.16).
      if (isStopDesired(current) && typeof input.expectedCommandSeq !== "number") {
        return { resumed: false, reason: "missing_expected_command_seq" as const, ledger: current };
      }
      if (input.expectedCommandSeq !== undefined && current.commandSeq !== input.expectedCommandSeq) {
        return { resumed: false, reason: "stop_preempted" as const, ledger: current };
      }
      const nextSeq = current.commandSeq + 1;
      const nextLoginGen = Math.max(current.loginGeneration, input.loginGeneration);
      const nextTokenVer =
        nextLoginGen > current.loginGeneration
          ? Math.max(1, input.tokenVersion ?? 1)
          : input.loginGeneration < current.loginGeneration
            ? Math.max(1, current.tokenVersion ?? 1)
            : Math.max(current.tokenVersion ?? 0, input.tokenVersion ?? 1);
      const next: DesiredStateLedger = {
        version: 1,
        desiredState: "active",
        targetStopState: null,
        commandSeq: nextSeq,
        loginGeneration: nextLoginGen,
        tokenVersion: nextTokenVer,
        scopeKey: input.resolveScopeKey ? input.resolveScopeKey(current) : input.scopeKey !== undefined ? input.scopeKey : current.scopeKey,
        pendingCleanup: [],
        cleanupCompletedSeq: nextSeq,
        cleanupOutcome: "none",
        unverifiedTargets: [],
        stopCondition: null,
        updatedAt: this.nowFn(),
        updatedByPid: this.pid,
        ...(input.reason ? { reason: input.reason.slice(0, 256) } : {}),
      };
      this.writeDesiredStateAtomic(next);
      return { resumed: true, ledger: next };
    });
  }

  /**
   * Updates the active scope/loginGeneration/tokenVersion metadata while already `"active"` (never overrides a stop intent).
   * Strictly compares `(loginGeneration, tokenVersion)` as an ordered pair — older generations are rejected outright so a
   * late sync for Account A/gen1/V3 can NEVER bleed `tokenVersion=3` into Account B/gen2/V1 (S2.16)!
   */
  async recordActiveScope(
    runtimeLock: RuntimeLockHandle,
    input: { loginGeneration: number; tokenVersion?: number; scopeKey: string | null },
  ): Promise<DesiredStateLedger> {
    if (!runtimeLock.isHeld()) {
      throw new DaemonLockError("locked", "Cannot record active scope without holding runtime.lock");
    }
    return this.withControlLock(() => {
      const current = this.readDesiredState();
      if (isStopDesired(current)) return current;
      if (input.loginGeneration < current.loginGeneration) {
        return current;
      }
      const nextLoginGen = input.loginGeneration;
      const nextTokenVer =
        nextLoginGen > current.loginGeneration
          ? Math.max(1, input.tokenVersion ?? 1)
          : Math.max(current.tokenVersion ?? 0, input.tokenVersion ?? current.tokenVersion ?? 0);
      const next: DesiredStateLedger = {
        ...current,
        loginGeneration: nextLoginGen,
        tokenVersion: nextTokenVer,
        scopeKey: input.scopeKey,
        updatedAt: this.nowFn(),
        updatedByPid: this.pid,
      };
      this.writeDesiredStateAtomic(next);
      return next;
    });
  }

  /**
   * Atomically cancels a stale conditional stop intent (`stopCondition != null`) ONLY when cleanup has NOT started
   * (`cleanupOutcome === "none"`) and zero prior pending/unverified targets exist, strictly restoring `cancelRestore`
   * (so a prior `stopped_by_user` stays `stopped_by_user` and NEVER auto-flips to `"active"`, S2.09 / R6.01)!
   */
  async cancelSupersededConditionalStop(
    runtimeLock: RuntimeLockHandle,
    input: {
      expectedCommandSeq: number;
      loginGeneration: number;
      tokenVersion: number;
      scopeKey?: string | null;
      reason?: string;
    },
  ): Promise<{ cancelled: boolean; ledger: DesiredStateLedger }> {
    if (!runtimeLock.isHeld()) {
      throw new DaemonLockError("locked", "Cannot cancel superseded conditional stop without holding runtime.lock");
    }
    return this.withControlLock(() => {
      const current = this.readDesiredState();
      if (
        current.commandSeq !== input.expectedCommandSeq ||
        !isStopDesired(current) ||
        !current.stopCondition ||
        current.cleanupOutcome !== "none" ||
        current.pendingCleanup.length > 0 ||
        current.unverifiedTargets.length > 0
      ) {
        return { cancelled: false, ledger: current };
      }
      const {
        clearSessionTarget: _cleared,
        clearedSessionReceipt: _clearedReceipt,
        stopCondition: _clearedCond,
        cancelRestore: savedRestore,
        ...rest
      } = current;
      const nextSeq = current.commandSeq + 1;
      const nextLoginGen = Math.max(current.loginGeneration, input.loginGeneration);
      const nextTokenVer =
        nextLoginGen > current.loginGeneration
          ? Math.max(1, input.tokenVersion)
          : input.loginGeneration < current.loginGeneration
            ? (current.tokenVersion ?? 0)
            : Math.max(current.tokenVersion ?? 0, input.tokenVersion);
      const restoreStopped =
        savedRestore &&
        (savedRestore.desiredState === "stopped_by_user" ||
          savedRestore.desiredState === "logged_out" ||
          savedRestore.desiredState === "revoked");
      const next: DesiredStateLedger = restoreStopped
        ? {
            ...rest,
            desiredState: savedRestore.desiredState,
            targetStopState: savedRestore.targetStopState ?? (savedRestore.desiredState as StopTargetState),
            commandSeq: nextSeq,
            loginGeneration: nextLoginGen,
            tokenVersion: nextTokenVer,
            scopeKey: input.scopeKey !== undefined ? input.scopeKey : current.scopeKey,
            pendingCleanup: [],
            cleanupCompletedSeq: nextSeq,
            cleanupOutcome: savedRestore.cleanupOutcome,
            unverifiedTargets: [],
            stopCondition: null,
            updatedAt: this.nowFn(),
            updatedByPid: this.pid,
            reason: (input.reason ?? "superseded_conditional_stop_cancelled").slice(0, 256),
          }
        : {
            ...rest,
            desiredState: "active",
            targetStopState: null,
            commandSeq: nextSeq,
            loginGeneration: nextLoginGen,
            tokenVersion: nextTokenVer,
            scopeKey: input.scopeKey !== undefined ? input.scopeKey : current.scopeKey,
            pendingCleanup: [],
            cleanupCompletedSeq: nextSeq,
            cleanupOutcome: "none",
            unverifiedTargets: [],
            stopCondition: null,
            updatedAt: this.nowFn(),
            updatedByPid: this.pid,
            reason: (input.reason ?? "superseded_conditional_stop_cancelled").slice(0, 256),
          };
      this.writeDesiredStateAtomic(next);
      return { cancelled: true, ledger: next };
    });
  }

  /** Transitions `"active"` <-> `"draining"` (used by Stage 3 coordinator handoff; stop intents always preempt). */
  async setDraining(
    runtimeLock: RuntimeLockHandle,
    draining: boolean,
    reason?: string,
  ): Promise<{ ok: boolean; ledger: DesiredStateLedger }> {
    if (!runtimeLock.isHeld()) {
      throw new DaemonLockError("locked", "Cannot toggle draining without holding runtime.lock");
    }
    return this.withControlLock(() => {
      const current = this.readDesiredState();
      if (isStopDesired(current)) {
        // Stop/logout/revoke ALWAYS preempts handoff/draining (F01 / R03).
        return { ok: false, ledger: current };
      }
      const next: DesiredStateLedger = {
        ...current,
        desiredState: draining ? "draining" : "active",
        updatedAt: this.nowFn(),
        updatedByPid: this.pid,
        ...(reason ? { reason: reason.slice(0, 256) } : {}),
      };
      this.writeDesiredStateAtomic(next);
      return { ok: true, ledger: next };
    });
  }
}
