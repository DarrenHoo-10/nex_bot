export function createWorkspaceFloatReadinessGate(options: {
  isQuitting?: () => boolean;
  getLoginEpoch: () => number;
  getOrigin: () => string | undefined;
  getSaved: () => { origin?: string; coreId?: string; sessionId?: string; token?: string } | undefined;
  getDaemon?: () => {
    sessionSnapshot?: () => {
      state?: string;
      origin?: string;
      coreId?: string;
      sessionId?: string;
      token?: string;
    } | null | undefined;
  } | undefined;
  requestAuthStatus: (origin: string, token: string) => Promise<{
    authenticated?: boolean;
    coreId?: string;
    sessionId?: string;
    account?: { needsNickname?: boolean };
  }>;
  onReset?: () => void;
  onReady?: () => void;
}): {
  floatOrigin(): string | undefined;
  reset(): void;
  ensureReady(): Promise<boolean>;
};

export function createRegistrationResumeGuard(options?: {
  getSaved?: () => { origin?: string; coreId?: string; sessionId?: string } | undefined;
  getDaemon?: () => {
    sessionSnapshot?: () => {
      state?: string;
      origin?: string;
      coreId?: string;
      sessionId?: string;
    } | null | undefined;
  } | undefined;
  createId?: () => string;
}): {
  get(): { id: string; origin: string; coreId: string; sessionId: string } | undefined;
  clear(): boolean;
  arm(identity: { origin?: string; coreId?: string; sessionId?: string } | null | undefined): { id: string; origin: string; coreId: string; sessionId: string } | undefined;
  isSuperseded(target?: { origin?: string; coreId?: string; sessionId?: string }): boolean;
  clearIfDifferent(identity?: { origin?: string; coreId?: string; sessionId?: string } | null): boolean;
  resolveManualResume(requestedResumeId?: unknown):
    | { mode: "normal" }
    | { mode: "cancelled" }
    | { mode: "registration"; expected: { id: string; origin: string; coreId: string; sessionId: string } };
};

export function isSessionVersionNewerOrEqual(
  next: { loginGeneration?: number; tokenVersion?: number } | null | undefined,
  current: { loginGeneration?: number; tokenVersion?: number } | null | undefined,
): boolean;

export function createAuthoritativeSessionApplier(options?: {
  fixtureMode?: boolean;
  isOriginAllowed?: (origin: string) => boolean;
  shouldWriteCookie?: (origin: string, expectedIdentity?: { origin?: string; coreId?: string; sessionId?: string }) => boolean;
  setSessionCookie?: (origin: string, token: string, snap: Record<string, unknown>) => void | Promise<void>;
  onCommit?: (snap: Record<string, unknown>, origin: string) => void;
  onBroadcast?: (event: { loginGeneration: number; tokenVersion: number; state?: unknown }) => void;
  initialVersion?: { loginGeneration?: number; tokenVersion?: number };
}): {
  getLastVersion(): { loginGeneration: number; tokenVersion: number };
  getLastState(): string;
  setLastVersion(ver: { loginGeneration?: number; tokenVersion?: number }, state?: string): void;
  apply(
    snap: Record<string, unknown> | null | undefined,
    options?: { broadcast?: boolean; expectedIdentity?: { origin?: string; coreId?: string; sessionId?: string } },
  ): Promise<{ applied: boolean; reason?: string; session?: { loginGeneration: number; tokenVersion: number }; state?: string }>;
};

export function createWindowsLogoutCoordinator(options: {
  getDaemon: () => ClientDaemonController | undefined;
  getLegacyDevice?: () => { stop(opts?: { revoke?: boolean }): Promise<unknown> } | undefined;
  getSaved: () => { origin: string; coreId: string; sessionId: string; token: string } | undefined;
  getLoginEpoch: () => number;
  bumpLoginEpoch: () => void;
  getLastAuthoritativeSession: () => { loginGeneration: number; tokenVersion: number };
  applyAuthoritativeSession: (
    snap: Record<string, unknown>,
    opts?: { broadcast?: boolean; expectedIdentity?: { origin?: string; coreId?: string; sessionId?: string } },
  ) => Promise<{ applied: boolean; reason?: string }>;
  closeFloating?: () => void;
  resetFloat?: () => void;
  requestCoreLogout?: (origin: string, token: string) => Promise<unknown>;
  clearCredentialsAndResetWindow: () => Promise<void>;
}): {
  clearVerifiedLogout(): void;
  getVerifiedLogoutContext(): {
    epoch: number;
    origin?: string;
    coreId?: string;
    sessionId?: string;
    loginGeneration: number;
    tokenVersion: number;
  } | null;
  handleDeviceStop(): Promise<{
    skipped: boolean;
    loggedOut?: boolean;
    reason?: string;
    loginGeneration?: number;
    tokenVersion?: number;
  }>;
  handleForgetLogin(): Promise<{ kept: boolean; reason?: string }>;
  handleDisconnect(): Promise<{ skipped: boolean; loggedOut?: boolean; reason?: string }>;
};

export function promptWindowsQuitChoice(options: {
  showDialog(opts: Record<string, unknown>): Promise<{ response: number }>;
  hasActiveSessionOrDaemon: boolean;
}): Promise<"detach_only" | "stop_all" | "cancel">;

export function createWindowsQuitCoordinator(options: {
  isBusy?: () => boolean;
  hasActiveSessionOrDaemon: () => boolean | Promise<boolean>;
  showDialog(opts: Record<string, unknown>): Promise<{ response: number }>;
  onBeginQuit?: (choice: "detach_only" | "stop_all") => void;
  stopAllAndVerify: () => Promise<{ verified?: boolean; error?: string }>;
  showError?: (title: string, message: string) => void | Promise<void>;
  onStopUnverified?: (detail: string, result: { verified?: boolean; error?: string }) => void;
  detachOnly: () => void;
  quitApp: () => void;
}): () => Promise<{
  action: "ignored" | "cancel" | "detach_only" | "stop_all";
  pending?: Promise<{ verified?: boolean; error?: string }>;
}>;

export function probeSelfCodeSignature(options: {
  winIpcHelper?: string;
  exePath?: string;
  platform?: NodeJS.Platform;
}): { ok: boolean; signed: boolean; error?: string };

export function detectSelfCodeSigned(options: {
  winIpcHelper?: string;
  exePath?: string;
  platform?: NodeJS.Platform;
}): boolean;

export function resolveRequireCodeSignature(options: {
  isPackaged: boolean;
  fixtureMode?: boolean;
  manifestSigned?: boolean;
  winIpcHelper?: string;
  exePath?: string;
  platform?: NodeJS.Platform;
  allowUnsignedDev?: boolean;
}): boolean;

export function registerInstallProfile(options: {
  installDir: string;
  profileDir: string;
  localAppData?: string;
  lockTimeoutMs?: number;
}): void;

export function canRepairDefaultInstallProfile(options: {
  installDir: string;
  profileDir: string;
  localAppData?: string;
}): boolean;

export function repairDefaultInstallProfile(options: {
  installDir: string;
  profileDir: string;
  localAppData?: string;
  confirm: () => boolean | Promise<boolean>;
}): Promise<boolean>;

export function checkUnusedCleanInstallBeforeStage(options: {
  installDir: string;
  localAppData?: string;
  fallbackProfileDir?: string;
  lockTimeoutMs?: number;
}): { cleanUnused: boolean; lockFailed: boolean; reason?: string };

export function resolveClientInstallEntry(options: {
  uninstallStopMode?: boolean;
  fixtureMode?: boolean;
  isPackaged?: boolean;
  installDir: string;
  profileDir: string;
  resourceRoot: string;
  version: string;
  localAppData?: string;
  anchorPath?: string;
  platform?: NodeJS.Platform;
  arch?: string;
  lockTimeoutMs?: number;
  verifyRuntime?: typeof verifyPackagedRuntimeBeforeImport;
}):
  | { action: "exit_clean_unused"; exitCode: 0 }
  | { action: "exit_failed"; exitCode: 1; reason?: string }
  | {
      action: "run_uninstall_stop";
      runtime: ReturnType<typeof verifyPackagedRuntimeBeforeImport>;
      profiles: string[];
    }
  | {
      action: "start_gui";
      runtime: ReturnType<typeof verifyPackagedRuntimeBeforeImport> | null;
    };

export function listInstallProfilesStrict(options: {
  installDir: string;
  localAppData?: string;
  fallbackProfileDir?: string;
}): { ok: boolean; profiles: string[]; error?: string };

export function listInstallProfiles(options: {
  installDir: string;
  localAppData?: string;
  fallbackProfileDir?: string;
}): string[];

export function hasAnyActiveProfileForInstall(options: {
  daemonModule: Record<string, unknown>;
  installDir: string;
  localAppData?: string;
  fallbackProfileDir?: string;
  platform?: NodeJS.Platform;
}): Promise<boolean>;

export function verifyPackagedRuntimeBeforeImport(options: {
  resourceRoot: string;
  installDir: string;
  version: string;
  isPackaged: boolean;
  localAppData?: string;
  anchorPath?: string;
  platform?: NodeJS.Platform;
  arch?: string;
}): {
  runtimeDir: string;
  nodePath: string;
  daemonScript: string;
  winIpcHelper?: string;
  rootDigest: string | null;
  manifestSigned: boolean;
};

export const STOPPED_RESUME_NETWORK_ERROR: string;

export function attemptStoppedDaemonStartupResume(
  daemon: {
    sessionSnapshot?: () => {
      state?: string;
      hasPersistedSession?: boolean;
      origin?: string;
      name?: string;
      token?: string;
    } | null | undefined;
    resumeActive: (options?: {
      interactive?: boolean;
      autoRelaunch?: boolean;
      expectedCommandSeq?: number;
    }) => Promise<Record<string, unknown>>;
  },
  options?: {
    interactive?: boolean;
    autoRelaunch?: boolean;
    expectedCommandSeq?: number;
  },
): Promise<{
  status: "resumed" | "retryable" | "invalidated";
  canRetry: boolean;
  reason?: string;
  error?: string;
  session?: Record<string, unknown>;
  hint?: { origin?: string; name?: string };
}>;

export const DAEMON_LOG_MAX_BYTES: number;

export function openDaemonLogFd(profileDir: string, maxBytes?: number): number | null;

export function spawnClientDaemon(
  options: {
    runtime: { nodePath: string; daemonScript: string; winIpcHelper?: string };
    profileDir: string;
    profileName: string;
    endpoint?: string;
    machineId?: string;
    appVersion?: string;
    guiExecutable?: string;
    uninstallerExecutable?: string;
    fixtureMode?: boolean;
    requireCodeSignature?: boolean;
    spawnImpl?: typeof import("node:child_process").spawn;
  },
  flags?: { autoRelaunch?: boolean; cleanupOnly?: boolean },
): ReturnType<typeof import("node:child_process").spawn>;

export function resolveDaemonRuntime(options: {
  daemonModule?: Record<string, unknown>;
  resourceRoot: string;
  installDir: string;
  version: string;
  isPackaged: boolean;
  localAppData?: string;
  anchorPath?: string;
  platform?: NodeJS.Platform;
}): {
  runtimeDir: string;
  nodePath: string;
  daemonScript: string;
  winIpcHelper?: string;
  rootDigest: string | null;
  manifestSigned?: boolean;
};

export class ClientDaemonController {
  constructor(options: Record<string, unknown>);
  state(): Record<string, unknown>;
  sessionSnapshot(): Record<string, unknown>;
  applySessionSnapshot(next: Record<string, unknown>): boolean;
  ensureWindowsMigration(): Promise<void>;
  hasActiveBackgroundDaemon(): Promise<boolean>;
  ensureConnected(options?: { spawnIfNeeded?: boolean; autoRelaunch?: boolean; interactive?: boolean }): Promise<unknown>;
  verifyDaemonPeer(peer: Record<string, unknown>): boolean;
  syncProtectedIdentities(): Promise<void>;
  setSession(
    session: Record<string, unknown>,
    options?: { interactive?: boolean; isNewLogin?: boolean; autoRelaunch?: boolean; expectedCommandSeq?: number; loginGeneration?: number; tokenVersion?: number },
  ): Promise<Record<string, unknown>>;
  readCurrentCommandSeq(): number;
  resumeActive(options?: { interactive?: boolean; autoRelaunch?: boolean; expectedCommandSeq?: number }): Promise<Record<string, unknown>>;
  checkSessionAuth(reported?: { loginGeneration?: number; tokenVersion?: number }): Promise<Record<string, unknown>>;
  setCliAgentsEnabled(enabled: boolean): Promise<Record<string, unknown>>;
  setComputerEnabled(enabled: boolean): Promise<Record<string, unknown>>;
  reportUpgradeStatus(status: Record<string, unknown>): Promise<boolean>;
  reconcile(callId: string, version: number): Promise<Record<string, unknown>>;
  logout(
    timeoutMs?: number,
    options?: {
      expectedIdentity?: {
        origin?: string;
        coreId?: string;
        sessionId?: string;
        loginGeneration?: number;
        tokenVersion?: number;
        expectedCommandSeq?: number;
      };
    },
  ): Promise<{
    stage: string;
    verified: boolean;
    skipped?: boolean;
    reason?: string;
    revoked?: boolean;
    revokeStatus?: string;
    failedRevokeDeviceIds?: string[];
    unverifiedTargets?: unknown[];
    session?: Record<string, unknown>;
  }>;
  findMatchingInFlightStopLedger(
    ledgerRes: { ok: boolean; ledger?: Record<string, unknown> } | null | undefined,
    seqBeforeIpc: number | undefined,
    options?: {
      clearSession?: boolean;
      expectedIdentity?: {
        origin?: string;
        coreId?: string;
        sessionId?: string;
        loginGeneration?: number;
        tokenVersion?: number;
      };
      targetState?: string;
      lockActive?: boolean;
    },
  ): Record<string, unknown> | null;
  stopAllAndVerify(
    timeoutMs?: number,
    options?: {
      clearSession?: boolean;
      expectedIdentity?: {
        origin?: string;
        coreId?: string;
        sessionId?: string;
        loginGeneration?: number;
        tokenVersion?: number;
        expectedCommandSeq?: number;
      };
    },
  ): Promise<{ stage: string; verified: boolean; skipped?: boolean; reason?: string; commandSeq: number; unverifiedTargets: unknown[]; session?: Record<string, unknown> }>;
  closeConnection(): void;
  detach(): void;
}

export function runUninstallStopHeadless(options: {
  daemonModule: Record<string, unknown>;
  profileDir: string;
  runtime: { runtimeDir: string; nodePath: string; daemonScript: string; winIpcHelper?: string };
  fixtureMode?: boolean;
  requireCodeSignature?: boolean;
  timeoutMs?: number;
  platform?: NodeJS.Platform;
}): Promise<{ verified: boolean; stage: string; error?: string }>;
