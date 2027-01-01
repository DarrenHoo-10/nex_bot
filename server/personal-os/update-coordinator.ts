// Standalone Update Coordinator & persistent `handoff-journal.json` (v4 plan Stage 3: §3.6, P0-04, R08, F03).
//
// Invariants:
// - NEVER skips handoff because a GUI window is closed: strictly enumerates ALL profiles registered for
//   the installation via `listProfilesStrict`, inspecting `runtime.lock` and `desired-state.json` without
//   ever constructing a second `DeviceNode`.
// - Direct package swap is permitted ONLY when ALL registered profiles are confirmed idle (no active
//   `runtime.lock`, no `needsCleanupOnly`, no corrupt ledger, no crashed `active`/`draining` profile).
// - Preserves BOTH the previous runtime directory AND its trusted manifest/anchor digest until ALL active
//   profiles reach `candidate_ready` and commit.
// - Pre-lock-release timeout calls `cancel_draining` on every draining Daemon so the old version stays active.
// - Candidate local readiness deadline is strictly decoupled from external network/Core connectivity
//   (offline upgrades commit cleanly with ZERO rollback loops).
// - Candidate crash or stuck-with-lock timeout: terminates candidate strictly by verified `(pid, createTime)`,
//   verifies BOTH candidate exit AND `runtime.lock` release (staying blocked & reporting failure if unverified,
//   NEVER launching a second writer), re-checks `desired-state.json` (stop/logout/revoke ALWAYS preempts
//   handoff & rollback), re-verifies the preserved previous manifest, and restores the compatible previous build.
import { randomBytes, randomUUID } from "node:crypto";
import { existsSync, lstatSync, mkdirSync, readFileSync, renameSync, unlinkSync, writeFileSync } from "node:fs";
import path from "node:path";
import { endVerifiedProcessTreeWithOutcome, verifyProcessTreeExited } from "./cli-agents-node/ownership.ts";
import { DaemonIpcClient, type PeerIdentity } from "./daemon-ipc.ts";
import {
  isStopDesired,
  needsCleanupOnly,
  UNSCOPED_STOP_LEDGER_REASON,
  ProfileLockManager,
  type DesiredDaemonState,
  type LockEnvironment,
} from "./daemon-locks.ts";
import { verifyRuntimeDirectory, type VerifyRuntimeResult } from "./runtime-manifest.ts";

export const HANDOFF_JOURNAL_FILENAME = "handoff-journal.json";

export type HandoffProfilePhase =
  | "pending"
  | "idle_skip"
  | "draining"
  | "prepared"
  | "launching_candidate"
  | "candidate_ready"
  | "rolling_back"
  | "rolled_back"
  | "stop_preempted"
  | "deferred"
  | "blocked_unverified"
  | "failed";

export type HandoffOverallPhase =
  | "inspecting"
  | "draining"
  | "swapping"
  | "verifying_candidates"
  | "committed"
  | "deferred"
  | "rolling_back"
  | "rolled_back"
  | "stop_preempted"
  | "blocked_unverified"
  | "failed";

export interface HandoffProfileRecord {
  profileDir: string;
  phase: HandoffProfilePhase;
  initialCommandSeq: number;
  wasActiveBeforeHandoff: boolean;
  previousDaemonPid: number | null;
  previousDaemonCreateTime: string | null;
  candidateDaemonPid: number | null;
  candidateDaemonCreateTime: string | null;
  endpointsVerified: boolean;
  error: string | null;
}

export interface HandoffJournal {
  version: 1;
  handoffId: string;
  targetVersion: string;
  authorizedCandidatePath: string;
  candidateManifestPath: string;
  candidateAnchorRootDigest: string;
  previousVersionPath: string;
  previousManifestPath: string;
  previousAnchorRootDigest: string;
  installDir: string;
  profiles: HandoffProfileRecord[];
  stopIntent: boolean;
  phase: HandoffOverallPhase;
  startedAt: number;
  updatedAt: number;
  /** Original stage code survives a subsequent rollback failure. */
  rollbackReason?: string;
  error: string | null;
}

export interface HandoffWorkloadSnapshot {
  activeCommands: number;
  activeCliSessions: number;
  pendingApprovals: number;
  activeTotal: number;
}

export interface HandoffStatusReply {
  draining: boolean;
  desiredState: string;
  commandSeq?: number;
  localReady?: boolean;
  localError?: string;
  runtimeLockHeld?: boolean;
  dbReady?: boolean;
  workload: HandoffWorkloadSnapshot;
  endpoints?: {
    streamObserver?: {
      enabled?: boolean;
      listening?: boolean;
      expectedPort?: number | null;
      actualPort?: number | null;
      reclaimed?: boolean;
    };
    hookServer?: {
      listening?: boolean;
      reclaimed?: boolean;
    } | null;
    hasLiveHerdrTerminals?: boolean;
    allReclaimed?: boolean;
  };
  endpointsReclaimed?: boolean;
  hasLiveHerdrTerminals?: boolean;
  daemonPid: number;
  daemonCreateTime?: string | null;
  appVersion?: string | null;
}

export interface CoordinatorIpcHandle {
  ping(): Promise<{ ok?: boolean; pid?: number; tier?: string }>;
  handoffStatus(): Promise<HandoffStatusReply>;
  enterDraining(): Promise<{ ok: boolean; reason?: string; daemonPid?: number; daemonCreateTime?: string | null }>;
  cancelDraining(): Promise<{ ok: boolean; reason?: string }>;
  prepareHandoff(): Promise<{
    ok: boolean;
    handoffPrepared?: boolean;
    reason?: string;
    daemonPid?: number;
    daemonCreateTime?: string | null;
  }>;
  close(): void;
}

export interface InspectedInstallProfile {
  profileDir: string;
  active: boolean;
  ownerPid: number | null;
  ownerCreateTime: string | null;
  initialCommandSeq: number;
  desiredState: DesiredDaemonState;
}

export interface InstallInspectionResult {
  canProceed: boolean;
  allIdle: boolean;
  profiles: InspectedInstallProfile[];
  /** Internal only. The renderer cannot name a profile to recover. */
  blockedProfileDir?: string;
  reason?: string;
  error?: string;
}

export interface LaunchDaemonRequest {
  kind: "candidate" | "previous";
  profileDir: string;
  runtimePath: string;
  manifestPath: string;
  expectedRootDigest: string;
  handoffId: string;
}

export interface LaunchDaemonResult {
  pid: number;
  processCreateTime: string | null;
}

export interface UpdateCoordinatorOptions {
  journalPath: string;
  installDir: string;
  targetVersion: string;
  authorizedCandidatePath: string;
  candidateManifestPath: string;
  candidateAnchorRootDigest: string;
  previousVersionPath: string;
  previousManifestPath: string;
  previousAnchorRootDigest: string;
  listProfilesStrict: () => { ok: boolean; profiles: string[]; error?: string };
  connectIpc: (profileDir: string, options: { role: "update_coordinator" }) => Promise<CoordinatorIpcHandle>;
  swapPackage: (context: { journal: HandoffJournal; allIdle: boolean }) => Promise<void>;
  restorePreviousPackage?: (context: { journal: HandoffJournal }) => Promise<void>;
  launchDaemon: (request: LaunchDaemonRequest) => Promise<LaunchDaemonResult>;
  terminateProcessVerified?: (pid: number, expectedCreateTime: string | null) => Promise<"stopped" | "not_owned" | "unverified">;
  verifyProcessExited?: (pid: number, expectedCreateTime: string | null) => Promise<"exited" | "alive_or_unverified">;
  verifyRuntime?: (options: {
    trustedManifestPath: string;
    targetDir: string;
    expectedRootDigest?: string;
    requireExternalTrustRoot?: boolean;
    platform?: NodeJS.Platform;
  }) => VerifyRuntimeResult;
  onCommitCleanupPrevious?: (journal: HandoffJournal) => Promise<void> | void;
  lockEnv?: LockEnvironment;
  platform?: NodeJS.Platform;
  now?: () => number;
  sleep?: (ms: number) => Promise<void>;
  drainTimeoutMs?: number;
  lockReleaseTimeoutMs?: number;
  candidateReadyTimeoutMs?: number;
  rollbackExitTimeoutMs?: number;
  rollbackReadyTimeoutMs?: number;
  pollIntervalMs?: number;
}

export interface CompleteSwappedHandoffOptions {
  journalPath: string;
  journal: HandoffJournal;
  /** Version of the GUI actually relaunched by the Windows installer. */
  installedVersion?: string;
  authorizedCandidatePath?: string;
  candidateManifestPath?: string;
  candidateAnchorRootDigest?: string;
  connectIpc: (profileDir: string, options: { role: "update_coordinator" }) => Promise<CoordinatorIpcHandle>;
  restorePreviousPackage?: (context: { journal: HandoffJournal }) => Promise<void>;
  launchDaemon: (request: LaunchDaemonRequest) => Promise<LaunchDaemonResult>;
  terminateProcessVerified?: (pid: number, expectedCreateTime: string | null) => Promise<"stopped" | "not_owned" | "unverified">;
  verifyProcessExited?: (pid: number, expectedCreateTime: string | null) => Promise<"exited" | "alive_or_unverified">;
  verifyRuntime?: (options: {
    trustedManifestPath: string;
    targetDir: string;
    expectedRootDigest?: string;
    requireExternalTrustRoot?: boolean;
    platform?: NodeJS.Platform;
  }) => VerifyRuntimeResult;
  onCommitCleanupPrevious?: (journal: HandoffJournal) => Promise<void> | void;
  lockEnv?: LockEnvironment;
  platform?: NodeJS.Platform;
  now?: () => number;
  sleep?: (ms: number) => Promise<void>;
  candidateReadyTimeoutMs?: number;
  rollbackExitTimeoutMs?: number;
  rollbackReadyTimeoutMs?: number;
  pollIntervalMs?: number;
}

export interface UpdateCoordinatorResult {
  ok: boolean;
  status: "committed" | "deferred" | "rolled_back" | "stop_preempted" | "blocked_unverified" | "failed";
  directSwap?: boolean;
  reason?: string;
  error?: string;
  journal: HandoffJournal;
}

const VALID_PROFILE_PHASES = new Set<HandoffProfilePhase>([
  "pending",
  "idle_skip",
  "draining",
  "prepared",
  "launching_candidate",
  "candidate_ready",
  "rolling_back",
  "rolled_back",
  "stop_preempted",
  "deferred",
  "blocked_unverified",
  "failed",
]);

const VALID_OVERALL_PHASES = new Set<HandoffOverallPhase>([
  "inspecting",
  "draining",
  "swapping",
  "verifying_candidates",
  "committed",
  "deferred",
  "rolling_back",
  "rolled_back",
  "stop_preempted",
  "blocked_unverified",
  "failed",
]);

const SHA256_RE = /^[a-f0-9]{64}$/i;

function defaultSleep(ms: number): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, ms).unref?.());
}

function assertNotSymlinkIfPresent(targetPath: string): void {
  try {
    const st = lstatSync(targetPath);
    if (st.isSymbolicLink()) {
      throw new Error(`Refusing symlink at handoff journal path: ${path.basename(targetPath)}`);
    }
  } catch (error) {
    if ((error as NodeJS.ErrnoException)?.code === "ENOENT") return;
    throw error;
  }
}

export function parseHandoffJournal(raw: unknown): HandoffJournal | null {
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) return null;
  const r = raw as Record<string, unknown>;
  if (r.version !== 1) return null;
  if (typeof r.handoffId !== "string" || !r.handoffId.trim()) return null;
  if (typeof r.targetVersion !== "string" || !r.targetVersion.trim()) return null;
  if (typeof r.authorizedCandidatePath !== "string" || !r.authorizedCandidatePath.trim()) return null;
  if (typeof r.candidateManifestPath !== "string" || !r.candidateManifestPath.trim()) return null;
  if (typeof r.candidateAnchorRootDigest !== "string" || !SHA256_RE.test(r.candidateAnchorRootDigest)) return null;
  if (typeof r.previousVersionPath !== "string" || !r.previousVersionPath.trim()) return null;
  if (typeof r.previousManifestPath !== "string" || !r.previousManifestPath.trim()) return null;
  if (typeof r.previousAnchorRootDigest !== "string" || !SHA256_RE.test(r.previousAnchorRootDigest)) return null;
  if (typeof r.installDir !== "string" || !r.installDir.trim()) return null;
  if (typeof r.stopIntent !== "boolean") return null;
  if (typeof r.phase !== "string" || !VALID_OVERALL_PHASES.has(r.phase as HandoffOverallPhase)) return null;
  if (typeof r.startedAt !== "number" || !Number.isFinite(r.startedAt)) return null;
  if (typeof r.updatedAt !== "number" || !Number.isFinite(r.updatedAt)) return null;
  if (r.rollbackReason !== undefined && (typeof r.rollbackReason !== "string" || !/^[a-z_]{1,64}$/.test(r.rollbackReason))) return null;
  if (!Array.isArray(r.profiles)) return null;

  const profiles: HandoffProfileRecord[] = [];
  for (const entry of r.profiles) {
    if (!entry || typeof entry !== "object" || Array.isArray(entry)) return null;
    const p = entry as Record<string, unknown>;
    if (typeof p.profileDir !== "string" || !p.profileDir.trim()) return null;
    if (typeof p.phase !== "string" || !VALID_PROFILE_PHASES.has(p.phase as HandoffProfilePhase)) return null;
    if (typeof p.initialCommandSeq !== "number" || !Number.isInteger(p.initialCommandSeq) || p.initialCommandSeq < 0) return null;
    if (typeof p.wasActiveBeforeHandoff !== "boolean") return null;
    if (p.previousDaemonPid !== null && (!Number.isInteger(p.previousDaemonPid) || (p.previousDaemonPid as number) <= 0)) return null;
    if (p.previousDaemonCreateTime !== null && typeof p.previousDaemonCreateTime !== "string") return null;
    if (p.candidateDaemonPid !== null && (!Number.isInteger(p.candidateDaemonPid) || (p.candidateDaemonPid as number) <= 0)) return null;
    if (p.candidateDaemonCreateTime !== null && typeof p.candidateDaemonCreateTime !== "string") return null;
    if (typeof p.endpointsVerified !== "boolean") return null;
    if (p.error !== null && typeof p.error !== "string") return null;
    profiles.push({
      profileDir: p.profileDir,
      phase: p.phase as HandoffProfilePhase,
      initialCommandSeq: p.initialCommandSeq,
      wasActiveBeforeHandoff: p.wasActiveBeforeHandoff,
      previousDaemonPid: p.previousDaemonPid as number | null,
      previousDaemonCreateTime: p.previousDaemonCreateTime as string | null,
      candidateDaemonPid: p.candidateDaemonPid as number | null,
      candidateDaemonCreateTime: p.candidateDaemonCreateTime as string | null,
      endpointsVerified: p.endpointsVerified,
      error: p.error as string | null,
    });
  }

  return {
    version: 1,
    handoffId: r.handoffId,
    targetVersion: r.targetVersion,
    authorizedCandidatePath: r.authorizedCandidatePath,
    candidateManifestPath: r.candidateManifestPath,
    candidateAnchorRootDigest: r.candidateAnchorRootDigest,
    previousVersionPath: r.previousVersionPath,
    previousManifestPath: r.previousManifestPath,
    previousAnchorRootDigest: r.previousAnchorRootDigest,
    installDir: r.installDir,
    profiles,
    stopIntent: r.stopIntent,
    phase: r.phase as HandoffOverallPhase,
    startedAt: r.startedAt,
    updatedAt: r.updatedAt,
    ...(r.rollbackReason !== undefined ? { rollbackReason: r.rollbackReason } : {}),
    error: typeof r.error === "string" ? r.error : null,
  };
}

/** Strict fail-closed read of `handoff-journal.json` (returns `null` ONLY on `ENOENT`, throws on symlink/corrupt). */
export function readHandoffJournalStrict(journalPath: string): HandoffJournal | null {
  const abs = path.resolve(journalPath);
  assertNotSymlinkIfPresent(path.dirname(abs));
  assertNotSymlinkIfPresent(abs);
  let raw: string;
  try {
    const st = lstatSync(abs);
    if (st.isSymbolicLink() || !st.isFile()) {
      throw new Error(`Handoff journal is not a regular file: ${abs}`);
    }
    raw = readFileSync(abs, "utf8");
  } catch (error) {
    if ((error as NodeJS.ErrnoException)?.code === "ENOENT") return null;
    throw error;
  }
  let parsed: unknown;
  try {
    parsed = JSON.parse(raw);
  } catch (error) {
    throw new Error(`Handoff journal contains invalid JSON: ${error instanceof Error ? error.message : String(error)}`);
  }
  const valid = parseHandoffJournal(parsed);
  if (!valid) {
    throw new Error("Handoff journal schema is invalid");
  }
  return valid;
}

/** Atomic write of `handoff-journal.json` rejecting symlinks on target & parent directory. */
export function writeHandoffJournalAtomic(journalPath: string, journal: HandoffJournal): void {
  const abs = path.resolve(journalPath);
  const dir = path.dirname(abs);
  assertNotSymlinkIfPresent(dir);
  mkdirSync(dir, { recursive: true, mode: 0o700 });
  assertNotSymlinkIfPresent(dir);
  assertNotSymlinkIfPresent(abs);
  const tmp = `${abs}.${process.pid}.${randomBytes(4).toString("hex")}.tmp`;
  try {
    writeFileSync(tmp, `${JSON.stringify(journal, null, 2)}\n`, { mode: 0o600, flush: true });
    renameSync(tmp, abs);
  } catch (error) {
    try { unlinkSync(tmp); } catch { /* ignore */ }
    throw error;
  }
}

/** Helper constructing a `CoordinatorIpcHandle` backed by `DaemonIpcClient` at `update_coordinator` tier. */
export async function connectUpdateCoordinatorIpc(options: {
  endpoint: string;
  platform?: NodeJS.Platform;
  winIpcHelperPath?: string;
  verifyServerPeer?: (peer: PeerIdentity | null) => boolean;
  inspectServerSocket?: (socket: import("node:net").Socket) => Promise<PeerIdentity | null> | PeerIdentity | null;
  connectTimeoutMs?: number;
  callTimeoutMs?: number;
}): Promise<CoordinatorIpcHandle> {
  const client = new DaemonIpcClient({
    endpoint: options.endpoint,
    platform: options.platform ?? process.platform,
    narrowRole: "update_coordinator",
    winIpcHelperPath: options.winIpcHelperPath,
    verifyServerPeer: options.verifyServerPeer,
    inspectServerSocket: options.inspectServerSocket,
  });
  await client.connect(options.connectTimeoutMs ?? 5_000);
  const callTimeout = options.callTimeoutMs ?? 15_000;
  return {
    ping: () => client.call<{ ok?: boolean; pid?: number; tier?: string }>("ping", {}, Math.min(callTimeout, 5_000)),
    handoffStatus: () => client.call<HandoffStatusReply>("handoff_status", {}, Math.min(callTimeout, 5_000)),
    enterDraining: () => client.call("enter_draining", {}, callTimeout),
    cancelDraining: () => client.call("cancel_draining", {}, callTimeout),
    prepareHandoff: () => client.call("prepare_handoff", {}, Math.max(callTimeout, 20_000)),
    close: () => client.close(),
  };
}

function hasPersistedProfileState(profileDir: string, locks: ProfileLockManager): boolean {
  return existsSync(locks.desiredStatePath) || existsSync(path.join(path.resolve(profileDir), "devices"));
}

/**
 * Inspects EVERY profile registered for an installation (F03):
 * - Fails closed (`canProceed: false`) if the profile registry is invalid/unreadable/incomplete,
 *   or if ANY profile has a corrupt ledger, unreadable lock, pending cleanup, or crashed active/draining state.
 * - NEVER skips handoff merely because a GUI is closed: reports EVERY profile with an active `runtime.lock`
 *   so the coordinator drains and hands off ALL of them.
 */
export async function inspectInstallProfilesForHandoff(options: {
  listProfilesStrict: () => { ok: boolean; profiles: string[]; error?: string };
  lockEnv?: LockEnvironment;
  platform?: NodeJS.Platform;
}): Promise<InstallInspectionResult> {
  const listed = options.listProfilesStrict();
  if (!listed.ok) {
    return {
      canProceed: false,
      allIdle: false,
      profiles: [],
      reason: "profile_registry_unverified",
      error: listed.error ?? "安装配置登记表不可核验，已延后更新",
    };
  }
  const inspected: InspectedInstallProfile[] = [];
  for (const rawDir of listed.profiles) {
    const profileDir = path.resolve(rawDir);
    const locks = new ProfileLockManager(profileDir, {
      platform: options.platform ?? process.platform,
      ...options.lockEnv,
    });
    let lockProbe: { active: boolean; owner: { pid: number; processCreateTime: string | null } | null };
    try {
      lockProbe = await locks.inspectRuntimeLock();
    } catch (error) {
      return {
        canProceed: false,
        allIdle: false,
        profiles: inspected,
        reason: "profile_lock_unverified",
        error: `无法核验配置目录运行锁（${profileDir}）：${error instanceof Error ? error.message : String(error)}`,
      };
    }
    const ledgerRes = locks.tryReadDesiredState();
    if (!ledgerRes.ok) {
      return {
        canProceed: false,
        allIdle: false,
        profiles: inspected,
        reason: "profile_ledger_corrupt",
        error: `配置目录状态账本损坏（${profileDir}）：${ledgerRes.error}`,
      };
    }
    const ledger = ledgerRes.ledger;
    if (needsCleanupOnly(ledger)) {
      return {
        canProceed: false,
        allIdle: false,
        profiles: inspected,
        // Checking installation readiness must never repair or stop another profile.
        blockedProfileDir: profileDir,
        reason: !ledger.scopeKey && ledger.unverifiedTargets.some(
          (item) => item.kind === "scope_unverifiable" && item.reason === UNSCOPED_STOP_LEDGER_REASON,
        ) ? "profile_scope_unverified" : "profile_cleanup_pending",
        error: `配置目录存在未完成清场任务（${profileDir}），已延后更新`,
      };
    }
    if (
      !lockProbe.active &&
      (ledger.desiredState === "active" || ledger.desiredState === "draining") &&
      hasPersistedProfileState(profileDir, locks)
    ) {
      return {
        canProceed: false,
        allIdle: false,
        profiles: inspected,
        reason: "profile_crashed_unverified",
        error: `配置目录存在异常退出残留状态（${profileDir}），已延后更新`,
      };
    }
    inspected.push({
      profileDir,
      active: lockProbe.active,
      ownerPid: lockProbe.owner?.pid ?? null,
      ownerCreateTime: lockProbe.owner?.processCreateTime ?? null,
      initialCommandSeq: ledger.commandSeq,
      desiredState: ledger.desiredState,
    });
  }
  return {
    canProceed: true,
    allIdle: inspected.every((p) => !p.active),
    profiles: inspected,
  };
}

function isLedgerStopPreempted(locks: ProfileLockManager): { preempted: boolean; corrupt: boolean } {
  const res = locks.tryReadDesiredState();
  if (!res.ok) return { preempted: false, corrupt: true };
  return { preempted: isStopDesired(res.ledger), corrupt: false };
}

/**
 * Executes the full Stage 3 update coordination state machine with persistent `handoff-journal.json` (P0-04 / R08 / F03).
 */
export async function executeUpdateHandoff(options: UpdateCoordinatorOptions): Promise<UpdateCoordinatorResult> {
  const platform = options.platform ?? process.platform;
  const nowFn = options.now ?? (() => Date.now());
  const sleepFn = options.sleep ?? defaultSleep;
  const verifyRuntime = options.verifyRuntime ?? verifyRuntimeDirectory;
  const drainTimeoutMs = options.drainTimeoutMs ?? 30_000;
  const lockReleaseTimeoutMs = options.lockReleaseTimeoutMs ?? 10_000;
  const candidateReadyTimeoutMs = options.candidateReadyTimeoutMs ?? 30_000;
  const rollbackExitTimeoutMs = options.rollbackExitTimeoutMs ?? 10_000;
  const rollbackReadyTimeoutMs = options.rollbackReadyTimeoutMs ?? 20_000;
  const pollIntervalMs = options.pollIntervalMs ?? 150;

  const journal: HandoffJournal = {
    version: 1,
    handoffId: randomUUID(),
    targetVersion: options.targetVersion,
    authorizedCandidatePath: path.resolve(options.authorizedCandidatePath),
    candidateManifestPath: path.resolve(options.candidateManifestPath),
    candidateAnchorRootDigest: options.candidateAnchorRootDigest,
    previousVersionPath: path.resolve(options.previousVersionPath),
    previousManifestPath: path.resolve(options.previousManifestPath),
    previousAnchorRootDigest: options.previousAnchorRootDigest,
    installDir: path.resolve(options.installDir),
    profiles: [],
    stopIntent: false,
    phase: "inspecting",
    startedAt: nowFn(),
    updatedAt: nowFn(),
    error: null,
  };

  const persist = () => {
    journal.updatedAt = nowFn();
    writeHandoffJournalAtomic(options.journalPath, journal);
  };

  const makeLocks = (profileDir: string) =>
    new ProfileLockManager(profileDir, { platform, now: nowFn, ...options.lockEnv });

  // 1. Validate candidate bundle against trusted manifest & anchor BEFORE touching any running daemon.
  const candPreCheck = verifyRuntime({
    trustedManifestPath: journal.candidateManifestPath,
    targetDir: journal.authorizedCandidatePath,
    expectedRootDigest: journal.candidateAnchorRootDigest,
    requireExternalTrustRoot: false,
    platform,
  });
  if (!candPreCheck.ok) {
    journal.phase = "failed";
    journal.error = `候选运行时完整性校验失败：${candPreCheck.error ?? "unknown"}`;
    persist();
    return {
      ok: false,
      status: "failed",
      reason: "candidate_manifest_invalid",
      error: journal.error,
      journal,
    };
  }

  // 2. Inspect ALL registered profiles for this installation (F03: NEVER skip because GUI is closed!).
  const inspection = await inspectInstallProfilesForHandoff({
    listProfilesStrict: options.listProfilesStrict,
    lockEnv: options.lockEnv,
    platform,
  });
  journal.profiles = inspection.profiles.map((p) => ({
    profileDir: p.profileDir,
    phase: p.active ? "pending" : "idle_skip",
    initialCommandSeq: p.initialCommandSeq,
    wasActiveBeforeHandoff: p.active,
    previousDaemonPid: p.ownerPid,
    previousDaemonCreateTime: p.ownerCreateTime,
    candidateDaemonPid: null,
    candidateDaemonCreateTime: null,
    endpointsVerified: false,
    error: null,
  }));

  if (!inspection.canProceed) {
    journal.phase = "deferred";
    journal.error = inspection.error ?? "无法核实所有后台配置，已延后更新";
    persist();
    return {
      ok: false,
      status: "deferred",
      reason: inspection.reason ?? "profile_state_unverified",
      error: journal.error,
      journal,
    };
  }

  // 3. Direct swap ONLY when ALL registered profiles are confirmed idle (0 active runtime.lock, 0 pending cleanup).
  if (inspection.allIdle) {
    journal.phase = "swapping";
    persist();
    try {
      await options.swapPackage({ journal, allIdle: true });
    } catch (error) {
      journal.phase = "failed";
      journal.error = error instanceof Error ? error.message : String(error);
      persist();
      return { ok: false, status: "failed", reason: "swap_failed", error: journal.error, journal };
    }
    journal.phase = "committed";
    persist();
    try { await options.onCommitCleanupPrevious?.(journal); } catch { /* best-effort post-commit cleanup */ }
    return { ok: true, status: "committed", directSwap: true, journal };
  }

  // Verify preserved previous version & manifest BEFORE draining so rollback path is known valid (F03).
  const prevPreCheck = verifyRuntime({
    trustedManifestPath: journal.previousManifestPath,
    targetDir: journal.previousVersionPath,
    expectedRootDigest: journal.previousAnchorRootDigest,
    requireExternalTrustRoot: false,
    platform,
  });
  if (!prevPreCheck.ok) {
    journal.phase = "deferred";
    journal.error = `旧版运行时或可信清单保留校验失败，已延后更新：${prevPreCheck.error ?? "unknown"}`;
    persist();
    return {
      ok: false,
      status: "deferred",
      reason: "previous_manifest_unverified",
      error: journal.error,
      journal,
    };
  }

  const activeRecords = journal.profiles.filter((p) => p.wasActiveBeforeHandoff);
  const ipcByProfile = new Map<string, CoordinatorIpcHandle>();
  const closeAllIpc = () => {
    for (const handle of ipcByProfile.values()) {
      try { handle.close(); } catch { /* ignore */ }
    }
    ipcByProfile.clear();
  };

  const cancelAllDraining = async () => {
    for (const rec of activeRecords) {
      if (rec.phase !== "draining") continue;
      const handle = ipcByProfile.get(rec.profileDir);
      if (handle) {
        try { await handle.cancelDraining(); } catch { /* best-effort restore */ }
      }
      rec.phase = "deferred";
    }
  };

  // 4. Phase 1: Enter `draining` and wait for safepoint across ALL active profiles (before releasing any lock).
  journal.phase = "draining";
  persist();
  try {
    for (const rec of activeRecords) {
      const locks = makeLocks(rec.profileDir);
      const preempt = isLedgerStopPreempted(locks);
      if (preempt.preempted) {
        rec.phase = "stop_preempted";
        journal.stopIntent = true;
        await cancelAllDraining();
        closeAllIpc();
        journal.phase = "stop_preempted";
        journal.error = "检测到用户停止/退出意图，已中止更新交接";
        persist();
        return { ok: false, status: "stop_preempted", reason: "stop_intent_preempted", error: journal.error, journal };
      }
      if (preempt.corrupt) {
        await cancelAllDraining();
        closeAllIpc();
        journal.phase = "deferred";
        journal.error = `配置目录状态账本损坏（${rec.profileDir}），已延后更新`;
        persist();
        return { ok: false, status: "deferred", reason: "profile_ledger_corrupt", error: journal.error, journal };
      }

      let handle: CoordinatorIpcHandle;
      try {
        handle = await options.connectIpc(rec.profileDir, { role: "update_coordinator" });
      } catch (error) {
        await cancelAllDraining();
        closeAllIpc();
        journal.phase = "deferred";
        journal.error = `无法连接后台控制通道（${rec.profileDir}）：${error instanceof Error ? error.message : String(error)}`;
        persist();
        return { ok: false, status: "deferred", reason: "ipc_connect_failed", error: journal.error, journal };
      }
      ipcByProfile.set(rec.profileDir, handle);

      const drainRes: { ok: boolean; reason?: string; daemonPid?: number; daemonCreateTime?: string | null } =
        await handle.enterDraining().catch((error) => ({
          ok: false,
          reason: error instanceof Error ? error.message : String(error),
        }));
      if (!drainRes.ok) {
        if (drainRes.reason === "stop_preempted") {
          rec.phase = "stop_preempted";
          journal.stopIntent = true;
          await cancelAllDraining();
          closeAllIpc();
          journal.phase = "stop_preempted";
          journal.error = "检测到用户停止/退出意图，已中止更新交接";
          persist();
          return { ok: false, status: "stop_preempted", reason: "stop_intent_preempted", error: journal.error, journal };
        }
        await cancelAllDraining();
        closeAllIpc();
        journal.phase = "deferred";
        journal.error = `无法进入安全排空状态（${drainRes.reason ?? "unknown"}），已延后更新`;
        persist();
        return { ok: false, status: "deferred", reason: "enter_draining_failed", error: journal.error, journal };
      }
      if (typeof drainRes.daemonPid === "number") rec.previousDaemonPid = drainRes.daemonPid;
      if (typeof drainRes.daemonCreateTime === "string") rec.previousDaemonCreateTime = drainRes.daemonCreateTime;
      rec.phase = "draining";
      persist();
    }

    // Poll until ALL active profiles reach safepoint (activeTotal === 0) or drainTimeoutMs expires.
    const drainDeadline = nowFn() + drainTimeoutMs;
    for (;;) {
      let allDrained = true;
      for (const rec of activeRecords) {
        const locks = makeLocks(rec.profileDir);
        const preempt = isLedgerStopPreempted(locks);
        if (preempt.preempted) {
          rec.phase = "stop_preempted";
          journal.stopIntent = true;
          await cancelAllDraining();
          closeAllIpc();
          journal.phase = "stop_preempted";
          journal.error = "排空期间检测到用户停止/退出意图，已中止更新交接";
          persist();
          return { ok: false, status: "stop_preempted", reason: "stop_intent_preempted", error: journal.error, journal };
        }
        const handle = ipcByProfile.get(rec.profileDir);
        if (!handle) {
          allDrained = false;
          continue;
        }
        const status = await handle.handoffStatus().catch(() => null);
        if (!status) {
          allDrained = false;
          continue;
        }
        if (
          status.desiredState === "stopping" ||
          status.desiredState === "stopped_by_user" ||
          status.desiredState === "logged_out" ||
          status.desiredState === "revoked"
        ) {
          rec.phase = "stop_preempted";
          journal.stopIntent = true;
          await cancelAllDraining();
          closeAllIpc();
          journal.phase = "stop_preempted";
          journal.error = "排空期间检测到用户停止/退出意图，已中止更新交接";
          persist();
          return { ok: false, status: "stop_preempted", reason: "stop_intent_preempted", error: journal.error, journal };
        }
        if ((status.workload?.activeTotal ?? 0) > 0) {
          allDrained = false;
        }
      }
      if (allDrained) break;
      if (nowFn() >= drainDeadline) {
        await cancelAllDraining();
        closeAllIpc();
        journal.phase = "deferred";
        journal.error = "等待在途任务达到安全点超时，已恢复旧版本继续运行并延后更新";
        persist();
        return { ok: false, status: "deferred", reason: "drain_timeout", error: journal.error, journal };
      }
      await sleepFn(pollIntervalMs);
    }

    // 5. Phase 2: `prepare_handoff` on each draining Daemon (keeps herdr-core terminals alive!) and verify `runtime.lock` release.
    for (const rec of activeRecords) {
      const locks = makeLocks(rec.profileDir);
      if (isLedgerStopPreempted(locks).preempted) {
        rec.phase = "stop_preempted";
        journal.stopIntent = true;
        continue;
      }
      const handle = ipcByProfile.get(rec.profileDir)!;
      const prep: { ok: boolean; handoffPrepared?: boolean; reason?: string; daemonPid?: number; daemonCreateTime?: string | null } =
        await handle.prepareHandoff().catch((error) => ({
          ok: false,
          reason: error instanceof Error ? error.message : String(error),
        }));
      if (!prep.ok) {
        if (prep.reason === "stop_preempted") {
          rec.phase = "stop_preempted";
          journal.stopIntent = true;
          continue;
        }
        // If no other profile was prepared yet, cleanly cancel draining and defer.
        const anyPrepared = activeRecords.some((r) => r.phase === "prepared");
        if (!anyPrepared) {
          await cancelAllDraining();
          closeAllIpc();
          journal.phase = "deferred";
          journal.error = `旧后台未能完成交接准备（${prep.reason ?? "unknown"}），已延后更新`;
          persist();
          return { ok: false, status: "deferred", reason: prep.reason ?? "prepare_handoff_failed", error: journal.error, journal };
        }
        rec.phase = "blocked_unverified";
        rec.error = prep.reason ?? "prepare_handoff_failed";
        closeAllIpc();
        journal.phase = "blocked_unverified";
        journal.error = `部分后台未能安全释放锁（${rec.error}），已阻塞更新以避免双写`;
        persist();
        return { ok: false, status: "blocked_unverified", reason: rec.error, error: journal.error, journal };
      }
      if (typeof prep.daemonPid === "number") rec.previousDaemonPid = prep.daemonPid;
      if (typeof prep.daemonCreateTime === "string") rec.previousDaemonCreateTime = prep.daemonCreateTime;
      rec.phase = "prepared";
      persist();
    }
    closeAllIpc();

    const preparedRecords = activeRecords.filter((r) => r.phase === "prepared");
    if (preparedRecords.length === 0 && journal.stopIntent) {
      journal.phase = "stop_preempted";
      journal.error = "所有活跃配置均收到停止意图，已中止更新交接";
      persist();
      return { ok: false, status: "stop_preempted", reason: "stop_intent_preempted", error: journal.error, journal };
    }

    // Wait until EVERY prepared profile confirms `!inspectRuntimeLock().active`.
    const releaseDeadline = nowFn() + lockReleaseTimeoutMs;
    for (;;) {
      let allReleased = true;
      for (const rec of preparedRecords) {
        const locks = makeLocks(rec.profileDir);
        const lockProbe = await locks.inspectRuntimeLock().catch(() => ({ active: true, owner: null }));
        if (lockProbe.active) {
          allReleased = false;
          break;
        }
      }
      if (allReleased) break;
      if (nowFn() >= releaseDeadline) {
        for (const rec of preparedRecords) {
          const locks = makeLocks(rec.profileDir);
          const lockProbe = await locks.inspectRuntimeLock().catch(() => ({ active: true, owner: null }));
          if (lockProbe.active) {
            rec.phase = "blocked_unverified";
            rec.error = "旧后台未在期限内释放 runtime.lock";
          }
        }
        journal.phase = "blocked_unverified";
        journal.error = "旧后台未确认释放 runtime.lock，已阻塞换包以防止双写";
        persist();
        return {
          ok: false,
          status: "blocked_unverified",
          reason: "previous_runtime_lock_not_released",
          error: journal.error,
          journal,
        };
      }
      await sleepFn(pollIntervalMs);
    }

    // 6. Phase 3: Swap package (previous runtime & previous manifest remain preserved on disk!).
    journal.phase = "swapping";
    persist();
    try {
      await options.swapPackage({ journal, allIdle: false });
    } catch (error) {
      journal.error = `换包失败：${error instanceof Error ? error.message : String(error)}`;
      return await rollbackSwappedHandoff(
        {
          journalPath: options.journalPath,
          journal,
          connectIpc: options.connectIpc,
          restorePreviousPackage: options.restorePreviousPackage,
          launchDaemon: options.launchDaemon,
          terminateProcessVerified: options.terminateProcessVerified,
          verifyProcessExited: options.verifyProcessExited,
          verifyRuntime: options.verifyRuntime,
          lockEnv: options.lockEnv,
          platform,
          now: nowFn,
          sleep: sleepFn,
          rollbackExitTimeoutMs,
          rollbackReadyTimeoutMs,
          pollIntervalMs,
        },
        "swap_failed",
        journal.error,
      );
    }

    // 7. Phase 4 & 5: Verify candidates (offline-decoupled) and commit or execute strict F03 rollback.
    return await completeSwappedUpdateHandoff({
      journalPath: options.journalPath,
      journal,
      connectIpc: options.connectIpc,
      restorePreviousPackage: options.restorePreviousPackage,
      launchDaemon: options.launchDaemon,
      terminateProcessVerified: options.terminateProcessVerified,
      verifyProcessExited: options.verifyProcessExited,
      verifyRuntime: options.verifyRuntime,
      onCommitCleanupPrevious: options.onCommitCleanupPrevious,
      lockEnv: options.lockEnv,
      platform,
      now: nowFn,
      sleep: sleepFn,
      candidateReadyTimeoutMs,
      rollbackExitTimeoutMs,
      rollbackReadyTimeoutMs,
      pollIntervalMs,
    });
  } catch (error) {
    closeAllIpc();
    journal.phase = "failed";
    journal.error = error instanceof Error ? error.message : String(error);
    persist();
    return { ok: false, status: "failed", reason: "unexpected_error", error: journal.error, journal };
  }
}

/**
 * Completes a `"swapping"` handoff journal (Phase 4 & Phase 5): launches candidate Daemons for every
 * prepared profile, verifies offline-decoupled local readiness & endpoint reclamation within deadline,
 * and either commits or executes strict F03 rollback to the preserved previous version.
 */
export async function completeSwappedUpdateHandoff(
  options: CompleteSwappedHandoffOptions,
): Promise<UpdateCoordinatorResult> {
  const platform = options.platform ?? process.platform;
  const nowFn = options.now ?? (() => Date.now());
  const sleepFn = options.sleep ?? defaultSleep;
  const verifyRuntime = options.verifyRuntime ?? verifyRuntimeDirectory;
  const candidateReadyTimeoutMs = options.candidateReadyTimeoutMs ?? 30_000;
  const rollbackExitTimeoutMs = options.rollbackExitTimeoutMs ?? 10_000;
  const rollbackReadyTimeoutMs = options.rollbackReadyTimeoutMs ?? 20_000;
  const pollIntervalMs = options.pollIntervalMs ?? 150;

  const verifyExited =
    options.verifyProcessExited ??
    ((pid: number, expectedCreateTime: string | null) =>
      verifyProcessTreeExited(pid, {
        platform,
        ...(expectedCreateTime ? { expectedCreateTime } : {}),
      }));

  const journal = options.journal;
  if (options.authorizedCandidatePath) {
    journal.authorizedCandidatePath = path.resolve(options.authorizedCandidatePath);
  }
  if (options.candidateManifestPath) {
    journal.candidateManifestPath = path.resolve(options.candidateManifestPath);
  }
  if (options.candidateAnchorRootDigest) {
    journal.candidateAnchorRootDigest = options.candidateAnchorRootDigest;
  }

  const persist = () => {
    journal.updatedAt = nowFn();
    writeHandoffJournalAtomic(options.journalPath, journal);
  };
  const makeLocks = (profileDir: string) =>
    new ProfileLockManager(profileDir, { platform, now: nowFn, ...options.lockEnv });

  const finish = async (directSwap: boolean): Promise<UpdateCoordinatorResult> => {
    // Setup also relaunches on failure. Restore active profiles first, but never
    // certify a different GUI version or discard the verified backup for it.
    if (options.installedVersion !== undefined && options.installedVersion !== journal.targetVersion) {
      journal.phase = "failed";
      journal.error = "installed_version_mismatch";
      persist();
      return { ok: false, status: "failed", reason: journal.error, error: journal.error, journal };
    }
    journal.phase = "committed";
    journal.error = null;
    persist();
    try { await options.onCommitCleanupPrevious?.(journal); } catch { /* best-effort post-commit cleanup */ }
    return { ok: true, status: "committed", directSwap, journal };
  };
  const preparedRecords = journal.profiles.filter(
    (r) => r.phase === "prepared" || r.phase === "launching_candidate" || r.phase === "candidate_ready",
  );
  if (preparedRecords.length === 0) {
    if (journal.stopIntent) {
      journal.phase = "stop_preempted";
      journal.error = journal.error ?? "交接期间收到用户停止/退出意图，未启动候选后台";
      persist();
      return { ok: false, status: "stop_preempted", reason: "stop_intent_preempted", error: journal.error, journal };
    }
    return finish(true);
  }

  try {
    // Re-verify authorized candidate path & manifest before launching candidates.
    const candLaunchCheck = verifyRuntime({
      trustedManifestPath: journal.candidateManifestPath,
      targetDir: journal.authorizedCandidatePath,
      expectedRootDigest: journal.candidateAnchorRootDigest,
      requireExternalTrustRoot: false,
      platform,
    });
    if (!candLaunchCheck.ok) {
      return await rollbackSwappedHandoff(
        options,
        "candidate_manifest_invalid",
        `启动候选前完整性复核失败：${candLaunchCheck.error ?? "unknown"}`,
      );
    }

    journal.phase = "verifying_candidates";
    persist();

    let candidateFailure: { reason: string; error: string } | null = null;
    for (const rec of preparedRecords) {
      const locks = makeLocks(rec.profileDir);
      if (isLedgerStopPreempted(locks).preempted) {
        rec.phase = "stop_preempted";
        journal.stopIntent = true;
        persist();
        continue;
      }

      rec.phase = "launching_candidate";
      persist();
      let launched: LaunchDaemonResult;
      try {
        launched = await options.launchDaemon({
          kind: "candidate",
          profileDir: rec.profileDir,
          runtimePath: journal.authorizedCandidatePath,
          manifestPath: journal.candidateManifestPath,
          expectedRootDigest: journal.candidateAnchorRootDigest,
          handoffId: journal.handoffId,
        });
      } catch (error) {
        rec.phase = "failed";
        rec.error = error instanceof Error ? error.message : String(error);
        persist();
        candidateFailure = { reason: "candidate_launch_failed", error: `候选进程启动失败：${rec.error}` };
        break;
      }
      rec.candidateDaemonPid = launched.pid;
      rec.candidateDaemonCreateTime = launched.processCreateTime;
      persist();

      // Poll candidate local readiness within `candidateReadyTimeoutMs` (ZERO dependency on external network/Core!).
      const readyDeadline = nowFn() + candidateReadyTimeoutMs;
      let ready = false;
      let preempted = false;
      while (nowFn() < readyDeadline) {
        if (isLedgerStopPreempted(locks).preempted) {
          preempted = true;
          break;
        }
        const exitCheck = await verifyExited(launched.pid, launched.processCreateTime).catch(
          () => "alive_or_unverified" as const,
        );
        if (exitCheck === "exited") {
          rec.phase = "failed";
          rec.error = `候选后台进程（PID ${launched.pid}）在就绪前退出`;
          candidateFailure = { reason: "candidate_crashed", error: rec.error };
          break;
        }
        const lockProbe = await locks.inspectRuntimeLock().catch(() => ({ active: false, owner: null }));
        if (
          lockProbe.active &&
          !rec.candidateDaemonCreateTime &&
          lockProbe.owner?.pid === rec.candidateDaemonPid &&
          typeof lockProbe.owner.processCreateTime === "string" &&
          lockProbe.owner.processCreateTime.length > 0
        ) {
          rec.candidateDaemonCreateTime = lockProbe.owner.processCreateTime;
          persist();
        }
        if (lockProbe.active) {
          let probeIpc: CoordinatorIpcHandle | null = null;
          try {
            probeIpc = await options.connectIpc(rec.profileDir, { role: "update_coordinator" });
            const pingRes = await probeIpc.ping();
            const status = await probeIpc.handoffStatus();
            if (
              status.desiredState === "stopping" ||
              status.desiredState === "stopped_by_user" ||
              status.desiredState === "logged_out" ||
              status.desiredState === "revoked"
            ) {
              preempted = true;
              break;
            }
            if (status.localError) {
              rec.phase = "failed";
              rec.error = status.localError;
              candidateFailure = { reason: "candidate_local_error", error: status.localError };
              break;
            }
            const locallyHealthy =
              pingRes?.ok === true &&
              status.localReady === true &&
              status.runtimeLockHeld !== false &&
              status.dbReady !== false;
            if (locallyHealthy) {
              const hasLiveTerms = Boolean(status.hasLiveHerdrTerminals || status.endpoints?.hasLiveHerdrTerminals);
              const endpointsOk =
                status.endpointsReclaimed !== false && status.endpoints?.allReclaimed !== false;
              if (hasLiveTerms && !endpointsOk) {
                const streamSettledWrong =
                  status.endpoints?.streamObserver?.listening === true &&
                  status.endpoints?.streamObserver?.reclaimed === false;
                const hookSettledWrong =
                  status.endpoints?.hookServer?.listening === true &&
                  status.endpoints?.hookServer?.reclaimed === false;
                if (streamSettledWrong || hookSettledWrong) {
                  rec.phase = "failed";
                  rec.error = "候选后台未能回收原有固定端点（StreamObserver/HookServer），拒绝静默中断活跃终端";
                  candidateFailure = { reason: "endpoints_not_reclaimed", error: rec.error };
                  break;
                }
              } else {
                rec.phase = "candidate_ready";
                rec.endpointsVerified = endpointsOk;
                rec.error = null;
                ready = true;
                persist();
                break;
              }
            }
          } catch {
            // IPC not listening yet; keep polling until deadline.
          } finally {
            probeIpc?.close();
          }
        }
        await sleepFn(pollIntervalMs);
      }

      if (preempted) {
        rec.phase = "stop_preempted";
        journal.stopIntent = true;
        persist();
        continue;
      }
      if (candidateFailure) {
        persist();
        break;
      }
      if (!ready) {
        rec.phase = "failed";
        rec.error = `候选后台在 ${candidateReadyTimeoutMs}ms 内未完成本地就绪（可能持锁卡死）`;
        persist();
        candidateFailure = { reason: "candidate_ready_timeout", error: rec.error };
        break;
      }
    }

    if (candidateFailure) {
      return await rollbackSwappedHandoff(
        {
          ...options,
          rollbackExitTimeoutMs,
          rollbackReadyTimeoutMs,
          pollIntervalMs,
        },
        candidateFailure.reason,
        candidateFailure.error,
      );
    }

    const allPreempted =
      preparedRecords.length > 0 && preparedRecords.every((r) => r.phase === "stop_preempted");
    if (allPreempted) {
      journal.phase = "stop_preempted";
      journal.error = "交接期间收到用户停止/退出意图，未启动候选后台";
      persist();
      return { ok: false, status: "stop_preempted", reason: "stop_intent_preempted", error: journal.error, journal };
    }

    return await finish(false);
  } catch (error) {
    journal.phase = "failed";
    journal.error = error instanceof Error ? error.message : String(error);
    persist();
    return { ok: false, status: "failed", reason: "unexpected_error", error: journal.error, journal };
  }
}

// Phase 5: Strict F03 Rollback Protocol — verified kill + verified exit & runtime.lock release + stop-intent check + manifest re-verify!
async function rollbackSwappedHandoff(
  options: CompleteSwappedHandoffOptions,
  failureReason: string,
  failureError: string,
): Promise<UpdateCoordinatorResult> {
  const platform = options.platform ?? process.platform;
  const nowFn = options.now ?? (() => Date.now());
  const sleepFn = options.sleep ?? defaultSleep;
  const verifyRuntime = options.verifyRuntime ?? verifyRuntimeDirectory;
  const rollbackExitTimeoutMs = options.rollbackExitTimeoutMs ?? 10_000;
  const rollbackReadyTimeoutMs = options.rollbackReadyTimeoutMs ?? 20_000;
  const pollIntervalMs = options.pollIntervalMs ?? 150;
  const journal = options.journal;
  const activeRecords = journal.profiles.filter((p) => p.wasActiveBeforeHandoff);

  const terminateVerified =
    options.terminateProcessVerified ??
    (async (pid: number, expectedCreateTime: string | null) => {
      if (!expectedCreateTime) {
        const exited = await verifyProcessTreeExited(pid, { platform }).catch(() => "alive_or_unverified" as const);
        return exited === "exited" ? "stopped" : "unverified";
      }
      return endVerifiedProcessTreeWithOutcome(pid, { platform, expectedCreateTime });
    });

  const verifyExited =
    options.verifyProcessExited ??
    ((pid: number, expectedCreateTime: string | null) =>
      verifyProcessTreeExited(pid, {
        platform,
        ...(expectedCreateTime ? { expectedCreateTime } : {}),
      }));

  const persist = () => {
    journal.updatedAt = nowFn();
    writeHandoffJournalAtomic(options.journalPath, journal);
  };
  const makeLocks = (profileDir: string) =>
    new ProfileLockManager(profileDir, { platform, now: nowFn, ...options.lockEnv });

  journal.phase = "rolling_back";
  journal.rollbackReason = failureReason;
  journal.error = failureError;
  persist();

  // 5a. Terminate any launched candidate strictly by verified (pid, createTime) AND verify exit + runtime.lock release!
  for (const rec of activeRecords) {
    if (rec.phase === "stop_preempted") continue;
    const locks = makeLocks(rec.profileDir);
    if (rec.candidateDaemonPid !== null) {
      rec.phase = "rolling_back";
      persist();
      const termOutcome = await terminateVerified(rec.candidateDaemonPid, rec.candidateDaemonCreateTime).catch(
        () => "unverified" as const,
      );
      if (termOutcome !== "stopped") {
        rec.phase = "blocked_unverified";
        rec.error = `无法按 PID/创建时间确认终止候选进程（PID ${rec.candidateDaemonPid}），已阻塞回退以防止双写`;
        journal.phase = "blocked_unverified";
        journal.error = rec.error;
        persist();
        return {
          ok: false,
          status: "blocked_unverified",
          reason: "candidate_termination_unverified",
          error: rec.error,
          journal,
        };
      }
      const exitDeadline = nowFn() + rollbackExitTimeoutMs;
      let verifiedGoneAndUnlocked = false;
      while (nowFn() < exitDeadline) {
        const exited = await verifyExited(rec.candidateDaemonPid, rec.candidateDaemonCreateTime).catch(
          () => "alive_or_unverified" as const,
        );
        const lockProbe = await locks.inspectRuntimeLock().catch(() => ({ active: true, owner: null }));
        if (exited === "exited" && !lockProbe.active) {
          verifiedGoneAndUnlocked = true;
          break;
        }
        await sleepFn(pollIntervalMs);
      }
      if (!verifiedGoneAndUnlocked) {
        rec.phase = "blocked_unverified";
        rec.error = `未能确认候选进程（PID ${rec.candidateDaemonPid}）已退出且 runtime.lock 已释放，严禁拉起第二个写入者`;
        journal.phase = "blocked_unverified";
        journal.error = rec.error;
        persist();
        return {
          ok: false,
          status: "blocked_unverified",
          reason: "candidate_exit_or_lock_unverified",
          error: rec.error,
          journal,
        };
      }
    } else {
      // Candidate wasn't launched yet for this profile, still confirm runtime.lock is NOT active before restarting previous!
      const lockProbe = await locks.inspectRuntimeLock().catch(() => ({ active: true, owner: null }));
      if (lockProbe.active) {
        rec.phase = "blocked_unverified";
        rec.error = "无法确认配置目录 runtime.lock 已释放，已阻塞回退以防止双写";
        journal.phase = "blocked_unverified";
        journal.error = rec.error;
        persist();
        return {
          ok: false,
          status: "blocked_unverified",
          reason: "runtime_lock_unverified_before_rollback",
          error: rec.error,
          journal,
        };
      }
    }
  }

  // 5b. Re-check `desired-state.json` on EVERY profile — stop/logout/revoke ALWAYS forbids rollback!
  const profilesToRestore: HandoffProfileRecord[] = [];
  for (const rec of activeRecords) {
    if (rec.phase === "stop_preempted") continue;
    const locks = makeLocks(rec.profileDir);
    const preempt = isLedgerStopPreempted(locks);
    if (preempt.preempted) {
      rec.phase = "stop_preempted";
      journal.stopIntent = true;
      persist();
      continue;
    }
    if (preempt.corrupt) {
      rec.phase = "blocked_unverified";
      rec.error = "回退前状态账本损坏，已停止恢复";
      journal.phase = "blocked_unverified";
      journal.error = rec.error;
      persist();
      return {
        ok: false,
        status: "blocked_unverified",
        reason: "profile_ledger_corrupt",
        error: rec.error,
        journal,
      };
    }
    profilesToRestore.push(rec);
  }

  if (profilesToRestore.length === 0) {
    journal.phase = "stop_preempted";
    journal.error = "回退前检测到用户停止/退出意图，已禁止复活旧版本";
    persist();
    return {
      ok: false,
      status: "stop_preempted",
      reason: "stop_intent_preempted",
      error: journal.error,
      journal,
    };
  }

  // 5c. Re-verify preserved previous runtime against preserved previous trusted manifest & anchor digest (F03)!
  const prevCheck = verifyRuntime({
    trustedManifestPath: journal.previousManifestPath,
    targetDir: journal.previousVersionPath,
    expectedRootDigest: journal.previousAnchorRootDigest,
    requireExternalTrustRoot: false,
    platform,
  });
  if (!prevCheck.ok) {
    journal.phase = "failed";
    journal.error = `回退旧版本完整性校验失败：${prevCheck.error ?? "unknown"}`;
    persist();
    return {
      ok: false,
      status: "failed",
      reason: "previous_manifest_verification_failed",
      error: journal.error,
      journal,
    };
  }

  // 5d. Restore previous package files if needed.
  if (options.restorePreviousPackage) {
    try {
      await options.restorePreviousPackage({ journal });
    } catch (error) {
      journal.phase = "failed";
      journal.error = `恢复旧版本安装包失败：${error instanceof Error ? error.message : String(error)}`;
      persist();
      return {
        ok: false,
        status: "failed",
        reason: "restore_previous_package_failed",
        error: journal.error,
        journal,
      };
    }
  }

  // 5e. Re-launch compatible previous Daemon for each non-preempted profile and verify local readiness.
  for (const rec of profilesToRestore) {
    const locks = makeLocks(rec.profileDir);
    if (isLedgerStopPreempted(locks).preempted) {
      rec.phase = "stop_preempted";
      journal.stopIntent = true;
      persist();
      continue;
    }
    try {
      const restored = await options.launchDaemon({
        kind: "previous",
        profileDir: rec.profileDir,
        runtimePath: journal.previousVersionPath,
        manifestPath: journal.previousManifestPath,
        expectedRootDigest: journal.previousAnchorRootDigest,
        handoffId: journal.handoffId,
      });
      rec.previousDaemonPid = restored.pid;
      rec.previousDaemonCreateTime = restored.processCreateTime;
    } catch (error) {
      rec.phase = "failed";
      rec.error = error instanceof Error ? error.message : String(error);
      journal.phase = "failed";
      journal.error = `回退启动旧版本失败：${rec.error}`;
      persist();
      return { ok: false, status: "failed", reason: "rollback_launch_failed", error: journal.error, journal };
    }

    const rbDeadline = nowFn() + rollbackReadyTimeoutMs;
    let rbReady = false;
    while (nowFn() < rbDeadline) {
      if (isLedgerStopPreempted(locks).preempted) {
        rec.phase = "stop_preempted";
        journal.stopIntent = true;
        break;
      }
      const lockProbe = await locks.inspectRuntimeLock().catch(() => ({ active: false, owner: null }));
      if (lockProbe.active) {
        let probeIpc: CoordinatorIpcHandle | null = null;
        try {
          probeIpc = await options.connectIpc(rec.profileDir, { role: "update_coordinator" });
          const pingRes = await probeIpc.ping();
          const status = await probeIpc.handoffStatus();
          if (pingRes?.ok === true && status.localReady === true) {
            rbReady = true;
            break;
          }
        } catch {
          // keep polling
        } finally {
          probeIpc?.close();
        }
      }
      await sleepFn(pollIntervalMs);
    }
    if (rec.phase !== "stop_preempted") {
      rec.phase = rbReady ? "rolled_back" : "failed";
      if (!rbReady) {
        rec.error = "回退后的旧版本未能在期限内恢复本地就绪";
        journal.phase = "failed";
        journal.error = rec.error;
        persist();
        return { ok: false, status: "failed", reason: "rollback_ready_timeout", error: rec.error, journal };
      }
    }
    persist();
  }

  const allEndedPreempted = activeRecords.every((r) => r.phase === "stop_preempted");
  journal.phase = allEndedPreempted ? "stop_preempted" : "rolled_back";
  persist();
  return {
    ok: false,
    status: allEndedPreempted ? "stop_preempted" : "rolled_back",
    reason: allEndedPreempted ? "stop_intent_preempted" : failureReason,
    error: failureError,
    journal,
  };
}
