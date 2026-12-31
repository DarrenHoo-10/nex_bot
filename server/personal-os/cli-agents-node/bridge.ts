// The Agent bridge (plan 3.9): the computer side of Agent mode. It reports the
// Claude and Codex sessions found on this computer, serves transcripts, starts
// and continues sessions inside herdr-core terminals, and relays terminal
// streams, one message at a time over the device link Core already holds.
//
// Lifecycle: DeviceNode builds it, calls `prepare()` before the hello,
// `link()` once Core bound the device, `unlink()` when the socket drops and
// `detach()` on close. Closing or pausing the device never stops herdr-core or
// its terminals; it just stops watching them. While linked, a terminal whose
// session sat idle for long (or whose collaboration ended) is hibernated: its
// CLI exits and the next message resumes the session (see sweepIdleSessions).
import { writeFileAtomicIfChanged } from "../../atomic.ts";
import { downloadCliFile, downloadCliMedia } from "./attachment-download.ts";
import { createHash, randomBytes, randomUUID } from "node:crypto";
import { existsSync, lstatSync, mkdirSync, readFileSync, renameSync, unlinkSync, writeFileSync } from "node:fs";
import { mkdir, open, readFile, realpath, stat, writeFile } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import { setTimeout as delay } from "node:timers/promises";
import {
  CLAUDE_SETTING_DRAFT_HINT,
  CLAUDE_SETTING_HINT,
  CLI_ATTACH_MAX_BYTES,
  CLI_COMPACT_BUSY_HINTS,
  CLI_ENGINES,
  CLI_ERROR_TEXT,
  CLI_FEATURES,
  cliRegenerationTarget,
  CLI_LIMITS,
  CLI_OP_MUTATING,
  CLI_OP_TIMEOUT_MS,
  HERDR_CORE_VERSION,
  isAgentMessageDelivery,
  isAgentMessagePrompt,
  isAgentMessageRequestId,
  isExternalCliSession,
  isHiddenQueueCommand,
  MAX_ITEMS_PER_MESSAGE,
  MAX_SESSIONS,
  MAX_SEND_TEXT,
  PAGE_SIZE,
  clampTermSize,
  cliModelEfforts,
  cliRef,
  isCliAccountEngine,
  isCliEngine,
  parseCliOpResult,
  parseCliRef,
  parseCoreCliMessage,
  resolveCliEffort,
  utf8ByteLength,
  type ClaudeSessionSettings,
  type CliAgentsCapability,
  type CliEngine,
  type CliErrorCode,
  type CliHarnessStatus,
  type CliHarnessUpgradeResult,
  type CliItem,
  type CliLaunchOptions,
  type CliOp,
  type CliForkPoint,
  type CliOpArgs,
  type CliOpResult,
  type CliPermissionMode,
  type CliReconcileUnknown,
  type CliSessionRef,
  type CliSessionWire,
  type CliTeamDeviceConfig,
  type CliTurnReason,
  type CoreCliMessage,
  type DeviceCliMessage,
} from "../../../shared/cli-agents.ts";
import { DEFAULT_TEAM_DEVICE_CONFIG, isTeamBindingId, type CliTeamStartMeta } from "../../../shared/cli-team.ts";
import { nexMessageArgsError } from "../../../shared/cli-message-args.mjs";
import { boundedSessionActivity } from "../../../shared/cli-session-activity.ts";
import {
  CLI_IMAGE_PREFIX,
  CLI_VIDEO_MAX_BYTES,
  cliVideoMime,
  imageExtensionForMime,
  isVideoFileName,
  localizeCliImageReferences,
  mapCliImageLinks,
  videoExtensionForMime,
} from "../../../shared/cli-images.ts";
import { decodeTermFrame } from "../../../shared/cli-agent-frames.ts";
import { killCliTree, spawnCli } from "../../procs.ts";
import { AgyError, AgyRuntime, type AgyAccountTarget, type AgyHostMemorySample } from "./agy.ts";
import { AgyPoolProxy } from "./agy-pool.ts";
import { agyConfigDir, type agyWriters } from "./agy-native.ts";
import { CodexDaemons, DaemonError, codexQueueEmpty, forkCodexThread, prepareCodexThread, proxyConnector, updateCodexThreadNames, type CodexDaemonOptions } from "./codex-daemon.ts";
import { CodexDesktopQueue } from "./codex-desktop-queue.ts";
import { activeCodexTurn, codexTurnClosed, codexTurnStartedSince, lastCodexTurnAborted } from "./codex.ts";
import { canConsumeCodexQueue, tryManagedCodexQueue } from "./codex-native-queue.ts";
import { codexComposerContainsDraft, inspectCodexComposer, codexReceipt } from "./codex-first-input.ts";
import { WorkerCheckpoints, rolloutIdentity, rolloutStamp, sealDelivery, threadWriter, verifyDelivery, workerContext, workerRepository, type WorkerLaunch } from "./codex-team-resume.ts";
import { applyClaudeSetting, legacyClaudeSettings, readyForClaudeInput } from "./claude-settings.ts";
import { claudeComposer, compactReceipt, compactScreenFailure, emptyClaudePrompt } from "./native-compact.ts";
import { CODEX_INPUT_HINTS, type CodexInputBlock } from "../codex-delivery.ts";
import { dispatchChecks } from "./dispatch-checks.ts";
import { DeviceGit, RepoRoots } from "./device-git.ts";
import { allHarnesses, harnessConfigEnv, harnessFor, type HarnessDriver, type HarnessWatchSource } from "./harness.ts";
import { PiRuntime } from "./pi.ts";
import { PiError } from "./pi-native.ts";
import { canInstallHarness, HarnessInstallError, installHarness } from "./harness-install.ts";
import { harnessUpdateAvailable, latestHarnessVersion, verifyHarnessUpdate } from "./harness-versions.ts";
import { createDefaultHarnessDrivers } from "./harness-drivers.ts";
import { replacementGuidance } from "./regeneration.ts";
import { AccountConfigError, CLAUDE_STRIP_ENV_VARS, CliAccountManager, HOST_AUTH_STRIP_ENV_VARS, assignEnvVars, stripEnvVars, type ResolvedAccount } from "./accounts.ts";
import { normalizeFsKey } from "./codex-shadow-home.ts";
import { prepareWorkerHome, workerHome, workerLaunchEnv } from "./worker-home.ts";
import { isSafeExistingDir } from "./native-nex-fs.ts";
import { CliAccountAuth } from "./account-auth.ts";
import { createAccountQuotaProbe } from "./account-quota.ts";
import { HookError, HookServer, TurnTracker, locateHookPlugin, platformPlugin, type HookServerEndpointStatus, type HookServerOptions, type HookTeamResult } from "./hooks.ts";
import { ScreenPromptError, ScreenPrompts, parsePromptScreen, type ScreenTerminal } from "./screen-prompts.ts";
import { CODEX_QUESTION_MAX_AGE_MS, CodexQuestionError, CodexQuestions } from "./codex-questions.ts";
import { stopHerdrCoreIfIdle, type IdleStopOutcome } from "./hc-sweep.ts";
import { codexWriter, codexWriterPid, isPidAlive } from "./liveness.ts";
import {
  currentOsUser,
  deriveScopeKey,
  endVerifiedProcessTreeWithOutcome,
  readProcessCreateTime,
  verifyProcessTreeExited,
  verifyTerminalOwnership,
  type OwnershipRejectReason,
  type ProcessStartReader,
  type ScopeIdentity,
  type TerminalOriginSource,
} from "./ownership.ts";
import { cleanTempAttachments, pruneWorktrees } from "./housekeeping.ts";
import { InboxError, sendToInbox } from "./inbox.ts";
import { codexConfigMcpServerNames } from "../../drivers/codex-mcp-names.ts";
import { hasManagedNativeMcp, NATIVE_MCP_SERVER, publishNativeNex } from "./native-nex.ts";
import {
  ProcessTableCache,
  resolveNativeCaller,
  type ManagedProcessInfo,
  type NativeCallerEvidence,
  type ProcessTableReader,
} from "./native-identity.ts";
import {
  claudeMcpConfigJson,
  codexMcpArgs,
  ensureTeamBin,
  ensureTeamGuard,
  MESSAGE_BRIDGE_TIMEOUT_MS,
  MESSAGE_UNKNOWN,
  prependPath,
  sessionInstruction,
  writeTeamGuardMode,
  type TeamBinPaths,
  type TeamGuardPaths,
} from "./team-cli.ts";
import { claudeNetworkSettings, systemProxyEnvironment } from "./system-proxy.ts";
import { CODEX_TURN_FAILURE, clipUnits, codexTurnIdFromItem, isCodexFailureNotice, type LocalSession } from "./items.ts";
import { latestClaudeFailure } from "./claude.ts";
import { TurnLedger } from "./turn-ledger.ts";
import { SessionDiscovery, type SessionDiscoveryOptions, type SessionsDiff } from "./discovery.ts";
import {
  HerdrCore,
  HcError,
  DRAFT_GIVE_UP_MS,
  hcSocketPath,
  locateHerdrCore,
  stageHerdrCoreForRuntime,
  type HcAttachParams,
  type HcEvent,
  type HcListResult,
  type HcRunParams,
  type HcSendParams,
  type HcSendResult,
  type HcSnapshot,
  type HcState,
  type HcTerminal,
} from "./hc.ts";
import { LaunchError, PENDING_NATIVE_ID, clearCliCache, cliVersion, codexHasNoDaemonFlag, isCmdScript, launchEnv, launchedPermissions, planLaunch, resolveCli, terminalName, validateCwd } from "./launch.ts";
import { CliLocalStore, type StoredReply } from "./local-store.ts";
import { compressImagePreview, maxImageSourceBytes } from "../image-preview.ts";
import { TranscriptReader, type ReaderPage } from "./reader.ts";
import { ConversationIndex, type ConversationDelta, type ConversationSource, type PageReader } from "./conversation-index.ts";
import { SessionStreamDiff } from "./session-ledger.ts";
import { searchSessions, type SearchSource } from "./search.ts";
import { cliModels } from "./models.ts";
import { ensureDir, listDirs } from "./dirs.ts";
import { refreshWindowsPath, windowsCodexShellPath } from "./windows-path.ts";
import { FileReadError, readDeviceFile } from "./file-read.ts";
import { TermStreams, hcErrorCode, type TermStream } from "./streams.ts";
import { StreamObserver, type StreamObserverEndpointStatus } from "./stream-observer.ts";
import { StdioProxyClient } from "./stdio-proxy.ts";
import { resolveStdioProxyPaths } from "./stdio-proxy-protocol.ts";
import {
  DEFAULT_TEAM_CALL_TIMEOUT_MS,
  TeamCallQueue,
  buildTeamNotSentResult,
  buildTeamUnknownResult,
  isOfflineStageableTeamCommand,
  snapshotTeamArgs,
  teamReceiptArgs,
  type TeamCallDeliveryState,
  type TeamCallQueueLimits,
} from "./team-call-queue.ts";
import type { ZcodeHostChannel, ZcodeLaunchSpec } from "./zcode.ts";
import { ZcodeError, ZcodeRuntime } from "./zcode-runtime.ts";

/** Operations allowed on a `syncProtocol=2` link before Core sends `synced` (cancel/stop/observe only, S1.05). */
const CLI_SYNC_ALLOWED_BRIDGE_OPS: ReadonlySet<CliOp> = new Set(["watch", "unwatch", "interrupt", "stop_session"]);

/** What the bridge needs from herdr-core. `HerdrCore` is one; tests pass a fake. */
export interface HcLike {
  ensureStarted(): Promise<void>;
  close(): void;
  state(): HcState;
  run(params: HcRunParams): Promise<HcTerminal>;
  list(params?: { all?: boolean; labels?: Record<string, string> }): Promise<HcListResult>;
  get(terminal: string): Promise<HcTerminal>;
  read(terminal: string, params?: { lines?: number }): Promise<{ text: string; complete: boolean }>;
  /** presses keys (`enter`, `esc`, `1`...); answers approval dialogs read off the screen */
  keys?(terminal: string, keys: string[]): Promise<unknown>;
  enterGuarded?: HerdrCore["enterGuarded"];
  keysGuarded?: HerdrCore["keysGuarded"];
  /** `send` that fails with kind `hc_draft` instead of merging into a local draft */
  sendGuarded(params: HcSendParams, options?: { beforeSend?: () => Promise<void>; giveUpMs?: number; signal?: AbortSignal }): Promise<HcSendResult>;
  interrupt(terminal: string, params?: { timeout?: number }): Promise<{ outcome: string }>;
  attach(params: HcAttachParams, options?: { autoAck?: boolean }): Promise<TermStream>;
  subscribe(params?: { labels?: Record<string, string> }): Promise<HcSnapshot>;
  on(event: "event", listener: (event: HcEvent) => void): unknown;
  on(event: "snapshot", listener: (snapshot: HcSnapshot) => void): unknown;
  on(event: "state", listener: (state: HcState) => void): unknown;
}

/** Where messages to Core go. Both return false when the socket is not open. */
export interface BridgeLink {
  json(message: DeviceCliMessage): boolean;
  binary(frame: Uint8Array): boolean;
}

export interface HcScope {
  session: string;
  socket: string;
  binary: string | null;
}

export interface BridgeEndpointStatus {
  streamObserver: StreamObserverEndpointStatus;
  hookServer: HookServerEndpointStatus | null;
  hasLiveHerdrTerminals: boolean;
  allReclaimed: boolean;
}

export interface CliAgentBridgeOptions {
  /** Data directory: `cli-agents.db` and `attach-<address>.cmd` live here. */
  dir: string;
  /** An herdr-core client, or a factory given the session, socket and binary. Default: the real one. */
  hc?: HcLike | ((scope: HcScope) => HcLike);
  /** Path of herdr-core; null means "not installed". Default: locateHerdrCore(). */
  binary?: string | null;
  claudeDirs?: string[];
  codexHomes?: string[];
  /** ZCode database homes; defaults to ~/.zcode/cli */
  zcodeHomes?: string[];
  /** Isolated Antigravity CLI profile, used by the release fixture. */
  piDir?: string;
  agyDir?: string;
  agyDesktopDir?: string;
  agyWriters?: typeof agyWriters;
  /** The ZCode host channel this device has, if any. */
  zcodeHost?: ZcodeHostChannel | null;
  /** Override ZCode app-server launch resolution (for tests and isolated fixtures). */
  zcodeLaunch?: () => Promise<ZcodeLaunchSpec | null>;
  discovery?: Partial<SessionDiscoveryOptions>;
  resolveCli?: (engine: CliEngine) => Promise<string | null>;
  cliVersion?: (file: string) => Promise<string | null>;
  /** Isolated executors with custom CLI discovery must supply their own installer. */
  installHarness?: typeof installHarness;
  latestHarnessVersion?: typeof latestHarnessVersion;
  updateHarness?: typeof runCliUpdate;
  platform?: NodeJS.Platform;
  env?: NodeJS.ProcessEnv;
  homedir?: string;
  log?: (level: "debug" | "info" | "warn" | "error", message: string) => void;
  /** How long a new Codex terminal may wait for its session file. Default 10 minutes. */
  codexClaimMs?: number;
  prepareCodexThread?: typeof prepareCodexThread;
  /** Test seam: the app-server fork a Codex branch starts from; on failure the branch falls back to `codex fork`. */
  forkCodexThread?: typeof forkCodexThread;
  /** Maximum time to observe the resumed composer's first usable frame / a native receipt. */
  codexInputReadyMs?: number;
  codexReceiptMs?: number;
  codexHasNoDaemonFlag?: typeof codexHasNoDaemonFlag;
  /** Test seam: the system proxy read for each launch ("网络 · 跟随系统代理"). */
  systemProxy?: (platform: NodeJS.Platform, env: NodeJS.ProcessEnv) => Promise<Record<string, string>>;
  managedCodexQueue?: typeof tryManagedCodexQueue;
  codexQueueEmpty?: typeof codexQueueEmpty;
  codexDesktopQueue?: Pick<CodexDesktopQueue, "refresh" | "supports" | "send">;
  /** After continuing a Codex session without a lock file: how long an immediate exit counts as "open elsewhere". Default 5 s. */
  settleMs?: number;
  /** How long start/continue wait for the new session to show up in the list. Default 5 s. */
  rowWaitMs?: number;
  readerPollMs?: number;
  coalesceMs?: number;
  /** nex_bot's Claude plugin (permission prompts, questions, turn ends). Default: locateHookPlugin(); null turns hooks off. */
  pluginDir?: string | null;
  /** Only login-backed executors publish the local `nex` launcher and ZCode PATH entry. */
  nativeNex?: boolean;
  /** The Node runtime the hooks run with. Default: this process (the Electron executor runs it as Node). */
  hookNode?: string;
  /** How long a Claude session must stay idle before the status fallback reports a turn end. Default 3 s. */
  turnFallbackMs?: number;
  /** How long a detail-less Codex daemon turn completion waits for a tailed rollout to supply a specific error. Default 250 ms. */
  codexDaemonDetailGraceMs?: number;
  /** Directory of the hook socket on Unix and the open request lifetime; tests override them. */
  hookSocketDir?: string;
  /** Optional gate checked before accepting new mutating CLI ops or writable streams (F01 desired-state stop gate). */
  canAcceptNewWork?: () => boolean;
  /** True during update `draining` (NOT stopping): allows follow-up approvals, active-turn steers, model relay, and active team writes while still blocking new external tasks (R09). */
  canContinueActiveTurn?: () => boolean;
  hookTtlMs?: number;
  /** Joining a Codex app-server daemon that a TUI shares. Tests pass a connector and `detect`; by default the
   * connection is `codex app-server proxy`, tried only where a control socket exists. Never starts a daemon. */
  codexDaemon?: Partial<Pick<CodexDaemonOptions, "connect" | "detect" | "ttlMs" | "rpcTimeoutMs" | "retryMs" | "listEveryMs">>;
  /** How long a message to a Claude inbox may take to show up in the transcript. Default 6 s. */
  inboxConfirmMs?: number;
  /** Where `attach` writes files. Default: `<os.tmpdir()>/nexbot-attachments`. */
  attachDir?: string;
  /** How often the screens of nex_bot's terminals are checked for approval dialogs no hook reported. Default 1.5 s; 0 turns it off. */
  screenPromptMs?: number;
  /** How long such a dialog must stay before it becomes a card (tests pass 0). */
  screenPromptGraceMs?: number;
  /** Optional extra or override harness runtime drivers (for extensions or tests). */
  drivers?: readonly HarnessDriver[];
  /** Wall-clock budget of one `search`. Default 8 s (the op itself has 10). */
  searchBudgetMs?: number;
  /** Idle terminal hibernation; false turns it off. Defaults: 2 h idle, at most 20 live terminals,
   * never one used in the last 10 min, checked every 5 min. */
  hibernate?: false | { idleMs?: number; maxLive?: number; minIdleMs?: number; sweepMs?: number };
  /** Stop other scopes' herdr-core servers that have no live terminal once herdr-core is ready.
   * Default: on with the real herdr-core, off when `hc` is injected. */
  sweepHerdrCores?: boolean;
  /** Daily disk cleanup: week-old attachment copies in the temp folder and finished `.nexbot-worktrees`
   * trees (clean, merged, unused for two weeks). Default: on with the real herdr-core, off when `hc` is injected. */
  housekeeping?: boolean;
  /** Test seam: ends a terminal's process tree (default: taskkill /T on Windows, verified POSIX group/descendants elsewhere). */
  endProcess?: (pid: number) => Promise<boolean>;
  /** Test seam: reads an OS process creation timestamp for PID-reuse verification. */
  readProcessCreateTime?: ProcessStartReader;
  /** Test seam: read-only verification that a vanished root's descendants and process group also exited (P1.01). */
  verifyProcessTreeExited?: (pid: number, expectedCreateTime: string | null) => Promise<"exited" | "alive_or_unverified">;
  /** Optional notification when the bridge's active task/session count changes (used for DC battery keep-awake). */
  onActivityChange?: () => void;
  /** Test seam: replaces `stopHerdrCoreIfIdle` for stale-core replacement and idle sweep tests (R4.01 / P1.04 / R9.01). */
  stopIdleHc?: (socket: string, signal?: AbortSignal) => Promise<IdleStopOutcome>;
  /** Override OS user included in scope key derivation (tests). */
  osUser?: string;
  /** Override StreamObserver metrics output directory (aligned with CollectorSidecar data-root / fixture isolation). */
  metricsDir?: string;
  /** HTTP transport for signed Core media and private device attachment downloads. */
  fetch?: typeof fetch;
  /** Test seam: construct a custom HookServer instance (e.g. to pause `start()` across scope changes, S2.33). */
  createHookServer?: (options: HookServerOptions) => HookServer;
  /** Test seam: process table snapshot reader for local native caller identity verification. */
  nativeProcessTable?: ProcessTableReader;
  /** Total wait timeout (ms) for a `cli.team.call` including offline staging/replay. Default 60_000. */
  teamCallTimeoutMs?: number;
  /** Bounds for the offline `cli.team.call` staging queue (tests may tighten limits). */
  teamOfflineQueue?: TeamCallQueueLimits;
  /** Bounded grace window (ms) after v2 `markSynced` to wait for `cli.team.config` before failing closed. Default 3_000. */
  teamConfigGraceMs?: number;
  /** Injectable clock for deterministic offline-queue and approval-expiry tests. */
  now?: () => number;
  /** Detached STDIO-RPC proxy for AGY/Pi/ZCode hot-update continuity.
   * Default: enabled with real herdr-core (off when `hc` or `claudeDirs` is injected); pass `false` to disable or a `StdioProxyClient` to inject. */
  stdioProxy?: StdioProxyClient | boolean;
}

export interface StopAllOwnedResult {
  stopped: string[];
  alreadyExited: string[];
  skipped: Array<{ address: string; reason: OwnershipRejectReason; detail: string }>;
  failed: Array<{ address: string; detail: string; launchId?: string }>;
  unverified: Array<{ launchId: string; address: string | null; detail: string }>;
  /** Explicit HC list probe outcome for this scope (S2.03): "verified" ONLY when `targetHc.list(...)` succeeded. */
  hcListStatus: "verified" | "unavailable" | "not_probed";
  /** Explicit AGY/ZCode runtime cleanup outcome (S2.03): "verified" ONLY when all embedded & persisted runtimes exited cleanly. */
  runtimesStatus: "verified" | "unverified";
}

const HIBERNATE_IDLE_MS = 2 * 3_600_000;
const HIBERNATE_MAX_LIVE = 20;
const HIBERNATE_MIN_IDLE_MS = 10 * 60_000;
const HIBERNATE_SWEEP_MS = 5 * 60_000;
/** A newly launched Claude can spend several minutes in its first-run theme,
 * login, or security screens. Scan its terminal during that window even when
 * herdr-core still reports it as idle, so startup menus become answerable cards. */
const CLAUDE_STARTUP_SCREEN_SCAN_MS = 30 * 60_000;

/**
 * Process-scoped registry of endpoint lock tokens abandoned by ALREADY-DETACHED bridges whose final
 * SQLite DELETE failed right before `store.close()` (R7.02).
 * Keyed by `${canonicalDbPath}\0${socketKey}` so a rebuilt bridge in the same process/dataDir can
 * conditionally release the abandoned token once SQLite recovers, while live same-PID instances
 * remain strictly mutually exclusive.
 */
const orphanedEndpointLockReleases = new Map<string, Set<string>>();

class OpFailure extends Error {
  constructor(readonly code: CliErrorCode, message?: string) {
    super(message ?? CLI_ERROR_TEXT[code]);
  }
}

class CodexInputBlocked extends OpFailure {
  constructor(reason: CodexInputBlock) {
    super("read_only", CODEX_INPUT_HINTS[reason]);
  }
}

function terminalInstance(terminal: HcTerminal): string {
  return `${terminal.created_ms}:${terminal.pid}`;
}

function terminalStatus(terminal: HcTerminal): unknown {
  const { status } = terminal;
  return status && typeof status === "object" && "state" in status ? status.state : status;
}

/** Terminal states where a turn ended (successfully or on error) and the CLI is back at its idle prompt. */
function isTerminalEnded(state: unknown): boolean {
  return state === "done" || state === "error";
}

function isTerminalIdle(state: unknown): boolean {
  return state === "idle" || isTerminalEnded(state);
}

/** Codex 0.180 keeps a resumed TUI live on a lock screen when another app holds the thread. */
const CODEX_OPEN_ELSEWHERE_SCREEN = /this conversation is open in another app/i;

function refusedBeforeTyping(error: unknown): error is HcError {
  return error instanceof HcError && (error.kind === "status_mismatch" ||
    (error.kind === "unavailable" && /nothing was typed/i.test(`${error.message} ${error.hint}`)));
}

interface TerminalInfo {
  address: string;
  instance: string;
  engine: CliEngine;
  /** null while a new Codex session has not been matched to its file */
  nativeId: string | null;
  cwd: string;
  registeredAt: number;
  /** Shared across list refreshes; a fresh bridge conservatively rechecks a labelled terminal. */
  firstCodexInput?: { confirmed: boolean };
  /** Covers a follow-up arriving before Codex flushes its turn_aborted rollout event. */
  codexStoppedAt?: number;
  /** The last message Codex took into its own queue, and how long the rollout was before that. */
  codexQueued?: { at: number; offset: number };
  /** herdr-core has listed it at least once, so a later absence means it ended */
  seen: boolean;
  /** The collaboration run a worker terminal was launched for (kept in its label across client restarts). */
  teamRun?: string;
  /** Only set by a managed Codex start, never inferred from a scanned HC label. */
  workerContext?: string;
  /** The model relay port its CLI was launched with, "off" when it talks to its upstream directly;
   * absent on terminals an older executor launched (see `modelPathStale`). */
  relay?: string;
  /** Last send, steer, interrupt, answer or terminal view from a user, for idle hibernation. */
  accountId?: string | null;
  permissions?: CliPermissionMode;
  effort?: string;
  usedAt?: number;
  /** Non-observer `--settings` file written for this Claude terminal (for example when stream observer is off). */
  launchSettingsFile?: string;
  launchId?: string | null;
  scopeKey?: string | null;
  originSource?: TerminalOriginSource | null;
  provenOwned?: boolean;
  provisionalRef?: string | null;
  pid?: number | null;
  processCreateTime?: string | null;
  hcGeneration?: number;
}

interface WorkerResume {
  runId: string;
  server: HookServer;
  launchId: string;
  account: ResolvedAccount;
  executable: string;
  bind: () => void;
  recheck: () => Promise<void>;
  check: () => void;
}

interface SessionOperation {
  controller: AbortController;
  work: () => Promise<unknown>;
  resolve: (value: unknown) => void;
  reject: (error: unknown) => void;
}

interface SessionLane {
  active: SessionOperation | null;
  queue: SessionOperation[];
}

interface PendingTeamCall {
  readonly callId: string;
  readonly seq: number;
  readonly linkGen: number;
  readonly scopeKey: string;
  readonly scopeEpoch: number;
  readonly ref: CliSessionRef;
  readonly command: string;
  readonly args: Record<string, unknown>;
  readonly payloadBytes: number;
  readonly requestId: string | undefined;
  readonly native: boolean;
  readonly stageable: boolean;
  readonly deliveryState: TeamCallDeliveryState;
  readonly sentWithReceiptSupport: boolean;
  readonly verifiedLiveAtEnqueue: boolean;
  readonly terminalLaunchId: string | null;
  readonly enqueuedAt: number;
  readonly deadlineAt: number;
  readonly retryableAttempts: number;
  readonly fromQueue: boolean;
  readonly signal?: AbortSignal;
  readonly resolve: (result: HookTeamResult) => void;
  readonly timer: NodeJS.Timeout;
  cleanupAbort?: () => void;
}

interface PendingClaim {
  address: string;
  launchId: string;
  scopeKey: string;
  hcGeneration: number;
  provisionalRef?: string;
  cwd: string;
  launchedAt: number;
  known: Set<string>;
  waiter?: (ref: CliSessionRef | null) => void;
}

interface Watch {
  ref: CliSessionRef;
  engine: CliEngine;
  initialEpoch: number;
  view?: CliOpArgs["watch"]["view"];
  subscription: number;
  reader: TranscriptReader | null;
  starting?: Promise<unknown>;
  compact?: { index: ConversationIndex; epoch: number; ready: Promise<void>; pending?: CliItem[] };
  /** The raw differ owns the common epoch, even for conversation-only subscriptions. */
  app?: {
    timer: NodeJS.Timeout | null; diff: SessionStreamDiff; page: PageReader;
    close?: () => void; latest?: ReaderPage; poll: () => Promise<void>;
  };
}

function chatPages({ db, chat }: HarnessWatchSource): { page: PageReader; close?: () => void } {
  return db.openHistory?.(chat.threadId) ?? { page: options => db.page(chat.threadId, options) };
}

function conversationSource(engine: CliEngine, page: PageReader): ConversationSource {
  return { page, codex: engine === "codex" };
}

function isActive(row: CliSessionWire | null): boolean {
  return row?.state === "running" || row?.state === "waiting";
}

function isNexBotManagedSession(row: Pick<CliSessionWire, "liveIn" | "sendVia">): boolean {
  return row.liveIn === "nexbot" || row.liveIn === "background" || row.sendVia === "acp";
}

const HC_LABELS = { nexbot: "1" } as const;
const FIRST_CODEX_INPUT = "nexbot.codex-first-input";
const TEAM_RUN_LABEL = "nexbot.team-run";
const READ_ONLY_TEAM_COMMANDS = new Set(["guide", "devices", "agents", "models", "status", "inbox", "read", "task", "pull"]);
function isReadOnlyTeamCommand(command: string, args?: Record<string, unknown>): boolean {
  return READ_ONLY_TEAM_COMMANDS.has(command) ||
    (command === "message" && args?.self === true) ||
    (command === "board" && args?.action === "read") ||
    (command === "pool" && args?.action === "list");
}
/** Bounded wait after v2 `markSynced` for Core's `notifyDeviceSynced` -> `cli.team.config` frame before failing closed. */
const DEFAULT_TEAM_CONFIG_GRACE_MS = 3_000;
/** The model relay port a terminal's CLI was launched with ("off": none). It lives on the terminal, so a
 * restarted client knows which running sessions it still serves. */
const RELAY_LABEL = "nexbot.relay";
/** While a terminal's model relay address is stale, idle ones are looked at this often. */
const STALE_SWEEP_MS = 10_000;
/** herdr-core's refusal of a holder whose binary differs from its own (an update replaced the file). */
const STALE_CORE_BUILD = /not current for core build/i;
/** Ops that mean someone is using the session now; background reads and scans do not count. */
const USER_OPS: ReadonlySet<CliOp> = new Set<CliOp>(["continue", "send", "steer", "compact", "interrupt", "answer", "attach"]);
/** herdr-core events after which the list of terminals may differ; status, title and size do not matter here */
const TERMINAL_CHANGES = new Set(["created", "lost", "restarted", "finished", "removed"]);
const REGISTER_GRACE_MS = 5000;
const REPLY_RESULT_LIMIT = 900_000;
/** `file` carries the file itself (base64), up to CLI_FILE_MAX_BYTES. */
const FILE_REPLY_LIMIT = 12 * 1024 * 1024;
const ITEMS_MESSAGE_BYTES = 1024 * 1024;
function plainCodexInput(text: string): boolean {
  return !/^[!/]/.test(text.trimStart()) && !/\p{Cc}/u.test(text.replace(/\r\n|[\n\t]/g, ""));
}

const TEAM_TERMINAL_INBOX_LINE = "[NexAgent] You have a new team message. Run `nex inbox`.";

const apiLaunchContext = (settings: { env: Record<string, string>; dir: string } | null) =>
  settings ? { anthropicBaseUrl: settings.env.ANTHROPIC_BASE_URL, settingsDir: settings.dir } : {};

const normalizeDir = (dir: string, platform: NodeJS.Platform): string => {
  const resolved = (platform === "win32" ? path.win32 : path.posix).resolve(dir).replace(/[\\/]+$/, "");
  return platform === "win32" ? resolved.toLowerCase() : resolved;
};

/** Claude's `--fork-session` writes the branch's transcript only with the next message, so a new branch showed an empty
 * conversation. Write the records under the branch id ourselves (what the CLI would write then) and resume that copy:
 * the history is there at once, and messages the parent adds later stay out of the branch. */
async function copyClaudeTranscript(parentFile: string, parentId: string, childId: string, at?: CliForkPoint): Promise<void> {
  const text = await readFile(parentFile, "utf8");
  // a record the CLI is still appending is left out
  let complete = text.slice(0, text.lastIndexOf("\n") + 1);
  if (at) complete = claudeRecordsThrough(complete, at.itemId);
  if (!complete.trim()) throw new OpFailure("invalid", "此会话还没有可分叉的记录");
  const body = complete.split(`"sessionId":"${parentId}"`).join(`"sessionId":"${childId}"`);
  await writeFile(path.join(path.dirname(parentFile), `${childId}.jsonl`), body, { flag: "wx" });
}

/** The records up to and including the one a reply item came from: user items are the record's uuid, assistant
 * blocks `<uuid>:<index>`. The branch resumes from there, so the CLI continues after that reply. */
function claudeRecordsThrough(text: string, itemId: string): string {
  const uuid = itemId.split(":", 1)[0];
  if (!uuid) throw new OpFailure("not_found", "找不到这条回复");
  const lines = text.split("\n");
  let cut = -1;
  for (let i = 0; i < lines.length; i++) {
    if (!lines[i].includes(uuid)) continue;
    try {
      const record = JSON.parse(lines[i]) as { uuid?: unknown };
      if (record?.uuid === uuid) cut = i;
    } catch {
      // not a whole record
    }
  }
  if (cut < 0) throw new OpFailure("not_found", "找不到这条回复");
  return lines.slice(0, cut + 1).join("\n") + "\n";
}

export class CliAgentBridge {
  private readonly platform: NodeJS.Platform;
  private readonly store: CliLocalStore;
  private readonly settingChanges = new Map<CliSessionRef, AbortController>();
  /** Sessions reported as running because of such a change. Outlasts it until Claude's own status has caught up. */
  private readonly settingHolds = new Map<string, AbortController>();
  private readonly regenerating = new Set<CliSessionRef>();
  private readonly regenerationStops = new Map<CliSessionRef, (reason: string) => void>();
  private readonly lockDbKey: string;
  private readonly pi: PiRuntime;
  private readonly agy: AgyRuntime;
  private readonly zcode: ZcodeRuntime;
  private ledger?: TurnLedger;
  private readonly discovery: SessionDiscovery;
  private readonly streams: TermStreams;
  private readonly watches = new Map<string, Watch>();
  private readonly transcriptEpochs = new Map<string, { epoch: number; file?: TranscriptReader["checkpoint"]; persisted?: number }>();
  private readonly terminals = new Map<string, TerminalInfo>();
  /** Recent owners are only candidates. A missing list entry alone cannot authorize a resume. */
  private readonly lostTerminals = new Map<string, { owner: TerminalInfo; at: number }>();
  private readonly pending: PendingClaim[] = [];
  private readonly inflight = new Map<string, Promise<StoredReply>>();
  private readonly codexSends = new Map<string, { text: string; reply: Promise<StoredReply> }>();
  private readonly pendingReplies = new Map<string, StoredReply>();
  private readonly activeStarts = new Map<string, Promise<CliOpResult["start"]>>();
  private readonly busyRefs = new Set<string>();
  /** One mutation lane per scoped session. Interrupts are control work and are placed
   * ahead of queued messages. The active message is cancelled before the
   * interrupt starts so a late terminal paste cannot race the control write. */
  private readonly sessionLanes = new Map<string, SessionLane>();
  private readonly sessionSignals = new Map<string, AbortSignal>();
  private readonly upgradingHarnesses = new Set<CliEngine>();
  private installingHarness?: AbortController;
  private installAttempts: number[] = [];
  private readonly busyPromises = new Map<string, Promise<void>>();
  /** Like an exclusive operation, except Stop must still reach the terminal while we await a receipt. */
  private readonly compactions = new Map<string, AbortController>();
  private codexRecovery = new AbortController();
  private readonly tasks = new Set<Promise<unknown>>();
  private engines: Array<{ engine: CliEngine; version: string | null }> = [];
  private agyNeedsUpdate = false;
  private prepared: Promise<void> | null = null;
  /** a `probe` in progress; a second one waits for it */
  private reprobing: Promise<CliAgentsCapability> | null = null;
  private scope: ScopeIdentity;
  private scopeEpoch = 0;
  private hc: HcLike | null = null;
  private hcScope: HcScope | null = null;
  private hcGeneration = 0;
  private hcRegisteredGen: number | null = null;
  private hcStatus: "starting" | "ready" | "error" = "starting";
  private hcError = "";
  private hcWired = false;
  private endpointUsers = 0;
  private endpointExclusive = false;
  private readonly endpointWaiters: Array<() => void> = [];
  private readonly crossProcessLocks = new Map<string, { count: number; release: () => void }>();
  /** Tokens whose SQLite DELETE failed on release; retried before re-acquiring, NEVER treated as active re-entrant locks (R7.02). */
  private readonly pendingLockReleases = new Map<string, string>();
  private readonly streamContexts = new WeakMap<TermStream, { address: string; scopeKey: string; scopeEpoch: number; hcGeneration: number; launchId: string | null }>();
  private warming: Promise<void> | null = null;
  private refreshTimer: NodeJS.Timeout | null = null;
  private refreshing = false;
  private refreshAgain = false;
  private expiryTimer: NodeJS.Timeout | null = null;
  private graceTimer: NodeJS.Timeout | null = null;
  private link_: BridgeLink | null = null;
  private linkGeneration = 0;
  private linkSyncRoundId: string | null = null;
  private syncedForRound = true;
  private requestsRelinkedForLinkGen = -1;
  private hooksRelinkedForLinkGen = -1;
  private fullSessionsSentForLink = false;
  private reconcilePagesDoneForRound = false;
  private cliSyncDoneSentForRound = false;
  private discoveryRetryTimer: NodeJS.Timeout | null = null;
  private discoveryRetryAttempt = 0;
  private discoveryDegraded = false;
  private readonly lateInflight = new Set<string>();
  private readonly activeSessionRefs = new Set<CliSessionRef>();
  /** Subset of `activeSessionRefs` that belong to NexBot-managed runtimes (excludes external desktop/terminal apps). */
  private readonly activeManagedSessionRefs = new Set<CliSessionRef>();
  private seq = 0;
  private discoveryStarted = false;
  private detached = false;
  /** Aborted synchronously on `detach()` so pre-stop idle HC probes cancel before sending `server.stop` (R9.01). */
  private readonly detachAbort = new AbortController();
  /** Count of in-flight launch / op settlements that still need to write their final result to `this.store` (R10.01). */
  private pendingLaunchSettlements = 0;
  /** Set when `detach()` times out while active launch settlements or endpoint locks are still running; closes `store` once all finish. */
  private closeStoreDeferred = false;
  /** Launch IDs whose initial `hc.run` was explicitly rejected by a stale HC and have not started any retry `hc.run` (R10.01). */
  private readonly confirmedNoSpawnLaunches = new Set<string>();
  private hooks: HookServer | null = null;
  private hooksStarting: Promise<HookServer | null> | null = null;
  private hooksStartingEpoch = -1;
  private inFlightGoneFlush: { scopeKey: string; syncRoundId: string; ids: Set<string> } | null = null;
  private readonly pendingGoneIdsByScope = new Map<string, Set<string>>();
  private gonePersistDirty = false;
  private lastGonePersistError: string | null = null;
  private goneDurableUnverified = false;
  private pluginDir: string | null | undefined;
  private teamConfig: CliTeamDeviceConfig = { ...DEFAULT_TEAM_DEVICE_CONFIG };
  /** True once the current link received an authoritative `cli.team.config` frame from Core. */
  private teamConfigReceivedForLink = false;
  /** Timestamp when v2 `markSynced` completed for the current link (bounds config wait grace). */
  private syncedAtForLink: number | null = null;
  private readonly activeLeadRefs = new Set<CliSessionRef>();
  private workerArchiveHints = new Set<CliSessionRef>();
  /** True once the current link received an authoritative `cli.team.config.activeLeadRefs` list from Core. */
  private activeLeadRefsKnown = false;
  private readonly activeWorkerRefs = new Set<CliSessionRef>();
  private readonly workerTeamRunByRef = new Map<CliSessionRef, string>();
  /** Runs Core still holds open on this device; null until a Core that reports them says so. */
  private activeTeamRuns: Set<string> | null = null;
  private hibernateTimer: NodeJS.Timeout | null = null;
  /** Repeats the stale-relay sweep while a terminal still points at an address this relay does not serve. */
  private staleTimer: NodeJS.Timeout | null = null;
  private staleSoon: NodeJS.Timeout | null = null;
  private sweepingStale = false;
  private housekeepingTimer: NodeJS.Timeout | null = null;
  private sweepingIdle = false;
  private herdrCoresSwept = false;
  private teamBin: TeamBinPaths | null = null;
  private teamGuard: TeamGuardPaths | null = null;
  private readonly workerRefs = new Set<CliSessionRef>();
  private workerCheckpoints?: WorkerCheckpoints;
  private workerLaunches = new Map<CliSessionRef, WorkerLaunch>();
  private resumeExecutable?: string;
  private readonly resumingWorkers = new Set<string>();
  private readonly openingStreams = new Map<string, number>();
  private readonly workerReports = new Map<CliSessionRef, {
    launchId: string; file: string; offset: number;
  }>();
  private revokeNativeNex?: () => void;
  private readonly processTableCache: ProcessTableCache;
  private readonly pendingTeamCalls = new Map<string, PendingTeamCall>();
  private readonly teamCallQueue: TeamCallQueue;
  private teamRetryTimer: NodeJS.Timeout | null = null;
  private teamRetryTimerAt = 0;
  private readonly pendingSecretCalls = new Map<string, { resolve: (result: HookTeamResult) => void; timer: NodeJS.Timeout }>();
  private readonly pendingTodoCalls = new Map<string, { resolve: (result: HookTeamResult) => void; timer: NodeJS.Timeout }>();
  private readonly pendingMemoryCalls = new Map<string, { resolve: (result: HookTeamResult) => void; timer: NodeJS.Timeout }>();
  private readonly pendingKbCalls = new Map<string, { resolve: (result: HookTeamResult) => void; timer: NodeJS.Timeout }>();
  private readonly turns: TurnTracker;
  /** TurnTracker emits synchronously. Only the originating reader can set
   * this for a single report; never retag a daemon notification by ref. */
  private emittingWorkerTurn?: WorkerLaunch;
  private readonly states = new Map<string, CliSessionWire["state"]>();
  private observeErrorsSince: number;
  private readonly fallbackTimers = new Map<string, NodeJS.Timeout>();
  private readonly codexTails = new Map<string, {
    reader: TranscriptReader;
    file: string;
    address: string;
    launchId?: string | null;
    binding?: WorkerLaunch;
    scopeEpoch: number;
    checkTail: (page: ReaderPage) => void;
  }>();
  private readonly pendingCodexDaemonTurns = new Map<string, {
    ref: CliSessionRef;
    reason: CliTurnReason;
    endedAt: number;
    error?: string;
    turnId?: string;
    scopeEpoch: number;
    timer: NodeJS.Timeout;
  }>();
  private readonly codexDaemons: CodexDaemons;
  private readonly codexDesktopQueue: Pick<CodexDesktopQueue, "refresh" | "supports" | "send"> | undefined;
  private readonly screens: ScreenPrompts;
  /** Codex `request_user_input_async` questions read from the session files */
  private readonly codexQuestions: CodexQuestions;
  /** the lastActivityAt each Codex session file was last read for questions at */
  private readonly codexQuestionReads = new Map<string, number>();
  private screenTimer: NodeJS.Timeout | null = null;
  private readonly git: DeviceGit;
  private streamObserver: StreamObserver;
  private streamObserverScopeKey: string | null = null;
  private stdioProxy: StdioProxyClient | null = null;
  private stdioProxyScopeKey: string | null = null;
  private stdioProxyReclaim: Promise<void> | null = null;
  private readonly injectedStdioProxy: StdioProxyClient | null;
  private readonly stdioProxyEnabled: boolean;
  private activeMetricsDir?: string;
  private readonly stoppingScopes = new Set<string>();
  private readonly activeLaunchesByScope = new Map<string, Set<Promise<void>>>();
  private readonly runtimeLaunchByPid = new Map<string, { launchId: string; scopeKey: string; address: string }>();
  private readonly storeCloseWaiters: Array<() => void> = [];
  private readonly accounts: CliAccountManager;
  /** Map a private history root to the account that owns it, even after a daemon restart. */
  private readonly workerAccounts = new Map<string, ResolvedAccount>();
  private accountProbeTimer: NodeJS.Timeout | null = null;
  private readonly accountAuth: CliAccountAuth;
  private readonly drivers: Map<CliEngine, HarnessDriver>;

  constructor(private readonly options: CliAgentBridgeOptions) {
    this.platform = options.platform ?? process.platform;
    this.injectedStdioProxy = options.stdioProxy instanceof StdioProxyClient ? options.stdioProxy : null;
    this.stdioProxyEnabled = this.injectedStdioProxy !== null
      || options.stdioProxy === true
      || (options.stdioProxy !== false && options.hc === undefined && !options.claudeDirs);
    if (this.injectedStdioProxy) {
      this.stdioProxy = this.injectedStdioProxy;
    }
    this.teamCallQueue = new TeamCallQueue({
      ...options.teamOfflineQueue,
      ...(options.now ? { now: options.now } : {}),
      onSizeChange: () => { this.options.onActivityChange?.(); },
    });
    this.processTableCache = new ProcessTableCache({
      platform: this.platform,
      ...(options.nativeProcessTable ? { reader: options.nativeProcessTable } : {}),
    });
    this.scope = {
      osUser: options.osUser ?? currentOsUser(options.env),
      profileDir: options.dir,
      origin: "local",
      workspaceCoreId: "local",
      deviceId: "local",
    };
    const dbFile = path.resolve(options.dir, "cli-agents.db");
    // Reject symlinked data dir or SQLite files before opening (S2.32).
    for (const candidate of [options.dir, dbFile, `${dbFile}-wal`, `${dbFile}-shm`]) {
      try {
        if (lstatSync(candidate).isSymbolicLink()) {
          throw new Error(`Refusing symlinked CLI agent storage path: ${candidate}`);
        }
      } catch (error) {
        if ((error as NodeJS.ErrnoException)?.code !== "ENOENT") throw error;
      }
    }
    this.lockDbKey = this.platform === "win32" || this.platform === "darwin" ? dbFile.toLowerCase() : dbFile;
    this.store = new CliLocalStore(dbFile);
    const agyDir = options.agyDir ?? agyConfigDir(options.env, options.homedir, this.platform);
    const defaultGeminiDir = path.join(options.homedir ?? os.homedir(), ".gemini");
    const desktopDir = options.agyDesktopDir ?? (!options.claudeDirs && !options.agyDir && agyDir === path.join(defaultGeminiDir, "antigravity-cli")
      ? path.join(defaultGeminiDir, "antigravity") : undefined);
    const reservedAgyDirs = [agyDir, desktopDir].filter((dir): dir is string => Boolean(dir));
    const accountProxy = (platform: NodeJS.Platform, env: NodeJS.ProcessEnv) => this.resolveAccountProxyEnv(platform, env);
    this.accounts = new CliAccountManager({
      store: this.store,
      dataDir: options.dir,
      platform: this.platform,
      homedir: options.homedir,
      env: options.env,
      defaultAgyDir: agyDir,
      reservedAgyDirs,
      findCli: (engine) => this.findCli(engine),
      systemProxy: accountProxy,
      onChanged: (accounts) => {
        this.sendJson({ type: "cli.accounts", accounts });
      },
      probeQuota: (resolved, executable, deadlineAt) => createAccountQuotaProbe(this.accounts, options.env, accountProxy)(resolved, executable, deadlineAt),
    });
    this.accountAuth = new CliAccountAuth({
      accounts: this.accounts,
      findCli: (engine) => this.findCli(engine),
      env: options.env,
      platform: this.platform,
      systemProxy: accountProxy,
      onUpdate: (flow) => {
        this.sendJson({ type: "cli.auth", flow });
      },
    });
    this.observeErrorsSince = this.now();
    this.turns = new TurnTracker((message) => {
      const launch = this.emittingWorkerTurn;
      this.emittingWorkerTurn = undefined;
      if (launch && message.type === "cli.turn" && launch.ref === message.ref) {
        return this.isReadyToEmitRequests() && this.sendJson({ ...message, teamBindingId: launch.bindingId });
      }
      return this.sendJson(message);
    }, options.now);
    this.git = new DeviceGit({ platform: this.platform, ...(options.env ? { env: options.env } : {}) });
    // Placeholder until setScope() binds the authenticated scopeKey (prevents cross-binding relay restoration, P1.07).
    this.streamObserver = new StreamObserver({
      platform: this.platform,
      env: options.env ?? process.env,
      homedir: options.homedir,
      ...(options.metricsDir ? { metricsDir: options.metricsDir } : {}),
      disabled: true,
      onTelemetry: (ref, telemetry) => this.pushSessionTelemetry(ref, telemetry),
      log: (level, message) => this.log(level, message),
    });
    // Scoped StreamObserver is activated in setScope() via activateScopedStreamObserver() (P1.07).
    const piEnv = options.env ?? process.env;
    const piHome = options.homedir ?? os.homedir();
    const piDir = options.piDir || piEnv.PI_CODING_AGENT_DIR || path.join(piHome, ".pi", "agent");
    this.pi = new PiRuntime({
      dir: path.resolve(piDir.replace(/^~(?=[\\/]|$)/, () => piHome)),
      dataDir: options.dir, platform: this.platform, env: piEnv, store: this.store,
      executable: () => this.cliPath("pi"),
      proxy: () => this.resolveAccountProxyEnv(this.platform, piEnv),
      fetch: options.fetch,
      teamConfig: () => this.teamConfig,
      teamEnv: (id, isWorker) => this.teamSessionEnv(cliRef("pi", id), isWorker),
      origin: () => this.scope.origin,
      changed: () => this.discovery.reapply({ flush: true }),
      emit: message => this.emitRequestMessage(message),
      linked: () => this.isReadyToEmitRequests(),
      ended: (id, turn, reason, error) => {
        const ref = cliRef("pi", id);
        this.regenerationStops.get(ref)?.(reason);
        this.sendJson({ type: "cli.turn", ref, turn, reason, endedAt: Date.now(),
          ...(error ? { error: clipUnits(error, CLI_LIMITS.turnError) } : {}) });
      },
      onStreamChunk: (id, info) => this.streamObserver.noteExternalChunk(cliRef("pi", id), { engine: "pi", nativeId: id, ...info }),
      onStreamDone: (id, info) => this.streamObserver.finishExternalStream(cliRef("pi", id), { model: info.model, persistToDisk: true }),
      onProcessSpawned: (pid) => { this.recordOwnedRuntimeProcess("pi", pid); },
      onProcessExited: (pid) => { this.markOwnedRuntimeProcessExited("pi", pid); },
      stdioProxy: () => this.ensureScopedStdioProxy(),
    });
    this.agy = new AgyRuntime({
      dataDir: options.dir,
      workerProfiles: () => this.accounts.allResolved("agy").map(({ row, effectiveDir }) => ({
        dir: effectiveDir, accountId: row.id,
        identity: JSON.stringify(row.pool ? [row.id, row.createdAt, row.pool.gatewayUrl] : [row.id, row.createdAt]),
      })),
      dir: agyDir, desktopDir, platform: this.platform,
      modelCacheFile: path.join(options.dir, "agy-models-cache.json"),
      writers: options.agyWriters,
      env: options.agyDir ? { ...(options.env ?? process.env), ANTIGRAVITY_CLI_CONFIG_DIR: agyDir } : options.env ?? process.env,
      executable: () => this.cliPath("agy"),
      origin: () => this.scope.origin,
      changed: () => this.discovery.reapply({ flush: true }),
      emit: (message) => this.emitRequestMessage(message),
      linked: () => this.isReadyToEmitRequests(),
      ...(options.now ? { now: options.now } : {}),
      verifyIsolatedDir: async (dir, accountId) => {
        if (accountId) {
          const resolved = this.accounts.resolveById(accountId, "agy");
          if (!resolved || resolved.row.builtIn) {
            throw new AccountConfigError("conflict", "账号无效或已变更");
          }
          if (normalizeFsKey(resolved.effectiveDir, this.platform) !== normalizeFsKey(dir, this.platform)) {
            throw new AccountConfigError("conflict", "账号目录已变更，请重试");
          }
          return this.accounts.verifyAccountDirIdentity(resolved);
        }
        return this.accounts.verifyIsolatedAgyDirIdentity(dir);
      },
      assertCanConnectDir: (dir) => {
        if (this.accountAuth.hasActiveForDir(dir, this.platform)) {
          throw new AgyError("conflict", "该 Antigravity 账号正在登录，请完成后重试");
        }
      },
      ended: (id, turn, reason, error) => {
        this.regenerationStops.get(cliRef("agy", id))?.(reason);
        this.streamObserver.finishExternalStream(cliRef("agy", id), { persistToDisk: true });
        this.sendJson({
          type: "cli.turn", ref: cliRef("agy", id), turn, reason, endedAt: Date.now(),
          ...(error ? { error: clipUnits(error, CLI_LIMITS.turnError) } : {}),
        });
      },
      onStreamChunk: (id, info) => {
        this.streamObserver.noteExternalChunk(cliRef("agy", id), { engine: "agy", nativeId: id, ...info });
      },
      onStreamDone: (id, info) => {
        this.streamObserver.finishExternalStream(cliRef("agy", id), { model: info.model, persistToDisk: true });
      },
      teamConfig: () => this.teamConfig,
      isWorker: (sessionId) => this.isWorkerSession(cliRef("agy", sessionId)),
      onLifecycle: event => this.log("info", `agy ${event}`),
      teamEnv: (sessionId, isWorker) => this.teamSessionEnv(cliRef("agy", sessionId), isWorker),
      onTeamBound: (pendingId, realId) => {
        const pendingRef = cliRef("agy", pendingId);
        const realRef = cliRef("agy", realId);
        if (this.workerRefs.has(pendingRef)) {
          this.workerRefs.delete(pendingRef);
          this.workerRefs.add(realRef);
        }
        this.hooks?.aliasSession(pendingRef, realRef);
      },
      onProcessSpawned: (pid) => { this.recordOwnedRuntimeProcess("agy", pid); },
      onProcessExited: (pid) => { this.markOwnedRuntimeProcessExited("agy", pid); },
      poolProxy: async (accountId, sessionId) => {
        const resolved = this.accounts.resolveById(accountId, "agy");
        if (!resolved?.row.pool) return undefined;
        const registration = await this.accounts.agyPoolRegistration(resolved);
        if (!registration) throw new AgyError("invalid", "账号池未接入，请重新接入");
        const proxy = new AgyPoolProxy(registration, sessionId, {
          env: options.env ?? process.env,
          platform: this.platform,
          systemProxy: (platform, env) => this.resolveAccountProxyEnv(platform, env),
          onError: (err) => {
            const status = err.failure === "revoked" ? "unauth" : err.failure === "exhausted" ? "ok" : "unknown";
            this.accounts.markStatus(accountId, status, err.message);
          },
          onRecovered: () => {
            this.accounts.markStatus(accountId, "ok");
          },
        });
        const endpoint = await proxy.listen();
        return {
          endpoint,
          setSessionId: (id: string) => proxy.setSessionId(id),
          lastError: () => proxy.lastError(),
          clearLastError: () => proxy.clearLastError(),
          close: () => proxy.close(),
        };
      },
      scopeEpoch: () => this.scopeEpoch,
      stdioProxy: () => this.ensureScopedStdioProxy(),
    });
    this.zcode = new ZcodeRuntime({
      homes: options.zcodeHomes,
      platform: this.platform,
      env: options.env ?? process.env,
      homedir: options.homedir,
      host: options.zcodeHost,
      resolveCli: (engine) => this.findCli(engine),
      resolveLaunch: options.zcodeLaunch,
      nexBin: options.nativeNex ? () => this.ensureTeamBinPaths().binDir : undefined,
      origin: () => this.scope.origin,
      changed: () => this.discovery.reapply({ flush: true }),
      emit: (message) => this.emitRequestMessage(message),
      linked: () => this.isReadyToEmitRequests(),
      ...(options.now ? { now: options.now } : {}),
      ended: (id, turn, reason, error) => {
        this.regenerationStops.get(cliRef("zcode", id))?.(reason);
        this.streamObserver.finishExternalStream(cliRef("zcode", id), { persistToDisk: false });
        this.sendJson({
          type: "cli.turn", ref: cliRef("zcode", id), turn, reason, endedAt: Date.now(),
          ...(error ? { error: clipUnits(error, CLI_LIMITS.turnError) } : {}),
        });
      },
      onStreamChunk: (id, info) => {
        this.streamObserver.noteExternalChunk(cliRef("zcode", id), { engine: "zcode", nativeId: id, ...info });
      },
      onStreamDone: (id, info) => {
        this.streamObserver.finishExternalStream(cliRef("zcode", id), { model: info.model, persistToDisk: false });
      },
      onProcessSpawned: (pid) => { this.recordOwnedRuntimeProcess("zcode", pid); },
      onProcessExited: (pid) => { this.markOwnedRuntimeProcessExited("zcode", pid); },
      stdioProxy: () => this.ensureScopedStdioProxy(),
    });
    this.codexDaemons = new CodexDaemons({
      connect: proxyConnector({ codexPath: () => this.findCli("codex"), ...(options.env ? { env: options.env } : {}), platform: this.platform }),
      emit: (message) => (message.type === "cli.request" || message.type === "cli.request.resolved" ? this.emitRequestMessage(message) : this.sendJson(message)),
      linked: () => this.isReadyToEmitRequests(),
      ...(options.now ? { now: options.now } : {}),
      onLost: () => this.discovery.reapply({ flush: true }),
      onTurnCompleted: (ref, reason, endedAt, error, turnId, hasErrorDetail) => {
        this.handleCodexDaemonTurn(ref, reason, endedAt, error, turnId, hasErrorDetail);
      },
      log: (level, message) => this.log(level, `codex daemon: ${message}`),
      ...options.codexDaemon,
    });
    this.codexDesktopQueue = options.codexDesktopQueue ?? (options.codexHomes ? undefined : new CodexDesktopQueue({ platform: this.platform, env: options.env, homedir: options.homedir }));
    this.codexQuestions = new CodexQuestions({
      workerLaunch: (ref, file) => {
        // Relink, deferred retries and turn-end reads can bypass discovery.
        // Never fall back to a full transcript scan for an unverified worker.
        if (this.resumingWorkers.has(this.scopeRefKey(ref))) return null;
        const expected = this.workerLaunches.get(ref);
        if (!expected) return;
        const address = this.addressFor(ref);
        if (!address) return null;
        const launch = this.workerLaunch(this.terminals.get(address));
        if (launch !== expected) return null;
        const current = () => {
          try {
            return this.workerLaunch(this.terminals.get(address))?.launchId === launch.launchId &&
              this.discovery.transcriptFor(ref) === file && rolloutIdentity(file) === launch.fileId;
          } catch { return false; }
        };
        return current() ? { ...launch, current } : null;
      },
      emit: (message) => this.emitRequestMessage(message),
      linked: () => this.isReadyToEmitRequests(),
      ...(options.now ? { now: options.now } : {}),
      log: (message) => this.log("warn", message),
    });
    this.screens = new ScreenPrompts({
      terminals: () => this.screenTerminals(),
      reported: (ref, prompt) =>
        (this.hooks?.pendingFor(ref) ?? 0) > 0 ||
        (prompt?.settingConfirm === true && this.settingChanges.has(ref)) ||
        (prompt?.mode === "choice" && !prompt.trust && this.codexQuestions.matches(ref, prompt.question)) ||
        (ref.startsWith("codex:") && this.codexDaemons.hasPendingFor(ref.slice(ref.indexOf(":") + 1))),
      maybeWaiting: (terminal) => this.maybeWaiting(terminal),
      read: (terminal) => this.readPromptScreen(terminal),
      press: async (address, keys, terminal) => {
        // Bind approval presses to discovery-time (launchId, scopeKey, hcGeneration) AND re-verify LIVE terminal
        // labels, PID, and OS process creation time right before hc.keys() without waiting for a reconnect (P1.06).
        const expectedScopeKey = terminal?.scopeKey ?? this.getScopeKey();
        const expectedLaunchId = terminal?.launchId ?? null;
        const expectedGen = terminal?.hcGeneration;
        if (!expectedLaunchId || expectedGen === undefined) {
          throw new OpFailure("conflict", "审批缺少原始终端启动归属，已拒绝发送按键");
        }
        const hc = this.hc;
        if (!hc || hc.state().status !== "ready") throw new OpFailure("hc_unavailable");
        if (!hc.keys) throw new OpFailure("not_found");
        if (this.detached || this.getScopeKey() !== expectedScopeKey || this.hcGeneration !== expectedGen) {
          throw new OpFailure("conflict", "终端作用域或连接代次已变更，已拒绝发送审批按键");
        }
        let liveTerm: HcTerminal;
        try {
          liveTerm = await hc.get(address);
        } catch {
          throw new OpFailure("conflict", "无法实时查询审批目标终端，已拒绝发送按键");
        }
        if (terminal?.instance && terminalInstance(liveTerm) !== terminal.instance) {
          throw new OpFailure("conflict", "审批目标终端实例已变更，已拒绝发送按键");
        }
        const prov = this.store.provenanceByLaunchId(expectedLaunchId);
        const verification = await verifyTerminalOwnership({
          expectedScopeKey,
          expectedLaunchId,
          address,
          terminal: liveTerm,
          provenance: prov,
          readProcessCreateTime: this.options.readProcessCreateTime,
          skipProcessCreateTimeCheck: Boolean(this.options.endProcess && !this.options.readProcessCreateTime),
        });
        if (!verification.owned) {
          throw new OpFailure("conflict", `无法核实审批终端归属 (${verification.reason})，已拒绝发送按键`);
        }
        if (this.detached || this.hc !== hc || hc.state().status !== "ready" || this.getScopeKey() !== expectedScopeKey || this.hcGeneration !== expectedGen) {
          throw new OpFailure("conflict", "终端作用域已变更，已拒绝发送审批按键");
        }
        await hc.keys(address, keys);
      },
      emit: (message) => this.emitRequestMessage(message),
      linked: () => this.isReadyToEmitRequests(),
      ...(options.now ? { now: options.now } : {}),
      graceMs: (engine, ref) =>
        options.screenPromptGraceMs !== undefined
          ? options.screenPromptGraceMs
          : engine === "claude"
            ? !this.discovery.get(ref) ? 1000 : 4000
            : 1000,
      log: (message) => this.log("debug", message),
    });
    const accountRoots = this.discoveryRoots();
    this.discovery = new SessionDiscovery({
      ...(options.claudeDirs ? { claudeDirs: options.claudeDirs } : {}),
      ...(options.codexHomes ? { codexHomes: options.codexHomes } : {}),
      extraClaudeDirs: accountRoots.claudeDirs,
      extraCodexHomes: accountRoots.codexHomes,
      codex: { updateNames: (home, names) => updateCodexThreadNames(
        { codexPath: () => this.findCli("codex"), platform: this.platform, env: this.options.env },
        home, names, () => this.link_ !== null && !this.detached,
      ) },
      agy: this.agy,
      // the real machine only when the Claude directories are the default ones: tests that name their own stay hermetic
      ...(options.claudeDirs ? {} : { repoRoots: new RepoRoots({ platform: this.platform, ...(options.homedir ? { home: options.homedir } : {}) }) }),
      codexDaemon: { threads: (home) => this.codexDaemons.threads(home), refresh: (home) => this.codexDaemons.refresh(home) },
      ...(this.codexDesktopQueue ? { codexDesktopQueue: this.codexDesktopQueue } : {}),
      ...options.discovery,
      extraSources: [this.zcode, ...(!options.claudeDirs || options.piDir ? [this.pi] : []), ...(options.discovery?.extraSources ?? [])],
      activeLeadRefs: () => this.activeLeadRefs,
      workerArchiveHints: () => this.workerArchiveHints,
      nexbotTerminals: () => this.nexbotTerminals(),
      terminalEffort: address => this.terminals.get(address)?.effort,
      changingSettings: ref => this.settingHolds.has(ref),
      isWorkerHome: row => !!this.workerAccount(row.engine, row.configDir),
      resolveAccountId: (row) => {
        const owner = this.workerAccount(row.engine, row.configDir);
        if (owner) return owner.row.id;
        const agyOwner = row.engine === "agy" ? this.agy.workerAccountId(row.configDir) : undefined;
        if (agyOwner) return agyOwner;
        const ref = cliRef(row.engine, row.nativeId);
        for (const info of this.terminals.values()) {
          if (info.engine === row.engine && info.nativeId === row.nativeId) {
            if (info.accountId) return info.accountId;
            break;
          }
        }
        const persisted = this.store.getSessionAccount(ref);
        if (persisted) return persisted;
        const dir = row.engine === "agy" ? this.agy.workerAccountDir(row.configDir) ?? row.configDir : row.configDir;
        return this.accounts.matchByConfigDir(row.engine, dir);
      },
      onChange: (diff) => this.onDiscovery(diff),
      onError: (error) => this.log("warn", `scan failed: ${String(error)}`),
    });
    this.streams = new TermStreams({
      attach: async (params) => {
        const expectedScope = this.getScopeKey();
        const expectedEpoch = this.scopeEpoch;
        const info = this.terminals.get(params.terminal);
        const launchId = info?.launchId ?? null;
        const expectedPid = info?.pid ?? null;
        if (!params.observe && (!info?.provenOwned || !launchId || expectedPid === null)) {
          throw new OpFailure("read_only", "目标终端未通过启动归属核验，已拒绝打开可写流");
        }
        const hc = await this.requireHc();
        if (this.detached || this.scopeEpoch !== expectedEpoch || this.getScopeKey() !== expectedScope || this.hc !== hc) {
          throw new OpFailure("paused", "作用域已切换");
        }
        if (!params.observe) {
          const currentInfo = this.terminals.get(params.terminal);
          if (!currentInfo?.provenOwned || currentInfo.launchId !== launchId || currentInfo.pid !== expectedPid) {
            throw new OpFailure("conflict", "目标终端已变更，已拒绝打开可写流");
          }
        }
        const gen = this.hcGeneration;
        const stream = await hc.attach({ ...params, resizeNotifications: params.observe }, { autoAck: false });
        // Track stream closure immediately BEFORE any async ownership check so a mid-verification disconnect
        // is never missed and never reported as `cli.term.opened` (R7.03).
        let closedDuringAttach: { reason: string; exitCode?: number | null } | null = null;
        stream.on("close", (reason) => {
          if (!closedDuringAttach) closedDuringAttach = reason;
        });
        const rejectStream = (code: CliErrorCode, message: string): never => {
          try { stream.close(); } catch { /* ignore */ }
          throw new OpFailure(code, message);
        };
        const assertStreamOpen = () => {
          if (stream.closed || closedDuringAttach !== null) {
            const code: CliErrorCode =
              closedDuringAttach?.reason === "exited" || closedDuringAttach?.reason === "killed" ? "stopped" : "hc_unavailable";
            rejectStream(code, "终端流在归属核验期间已断开");
          }
        };
        assertStreamOpen();
        // Refuse and silently close stale stream if scope, HC, or generation changed while awaiting hc.attach() (P1.02).
        if (
          this.detached ||
          this.scopeEpoch !== expectedEpoch ||
          this.getScopeKey() !== expectedScope ||
          this.hc !== hc ||
          this.hcGeneration !== gen
        ) {
          rejectStream("paused", "作用域已切换");
        }
        // For writable streams, verify the ACTUAL attached terminal receipt (`stream.terminal`) matches the exact
        // expected `(scopeKey, launchId, address, pid)` and live ownership provenance before publishing `opened` (P1.02).
        if (!params.observe) {
          const attached = stream.terminal;
          const attachedLabels = attached?.labels;
          if (
            !attached ||
            attached.address !== params.terminal ||
            typeof attached.pid !== "number" ||
            attached.pid !== expectedPid ||
            !attachedLabels ||
            attachedLabels.nexbot !== "1" ||
            attachedLabels["nexbot.scope"] !== expectedScope ||
            attachedLabels["nexbot.launchId"] !== launchId
          ) {
            rejectStream("conflict", "实际连接的终端身份与预期启动不一致，已拒绝打开可写流");
          }
          const prov = this.store.isClosed || !launchId ? null : this.store.provenanceByLaunchId(launchId);
          const verification = await verifyTerminalOwnership({
            expectedScopeKey: expectedScope,
            expectedLaunchId: launchId,
            address: params.terminal,
            terminal: {
              address: attached.address!,
              state: attached.state ?? "live",
              pid: attached.pid ?? null,
              labels: attachedLabels!,
            },
            provenance: prov,
            readProcessCreateTime: this.options.readProcessCreateTime,
            skipProcessCreateTimeCheck: Boolean(this.options.endProcess && !this.options.readProcessCreateTime),
          });
          assertStreamOpen();
          if (!verification.owned) {
            rejectStream("conflict", `无法核实已连接终端归属 (${verification.reason})，已拒绝打开可写流`);
          }
          const postInfo = this.terminals.get(params.terminal);
          if (
            this.detached ||
            this.scopeEpoch !== expectedEpoch ||
            this.getScopeKey() !== expectedScope ||
            this.hc !== hc ||
            this.hcGeneration !== gen ||
            !postInfo?.provenOwned ||
            postInfo.launchId !== launchId ||
            postInfo.pid !== expectedPid
          ) {
            rejectStream("conflict", "可写流核验期间目标终端或作用域已变更");
          }
        }
        assertStreamOpen();
        const effectiveLaunchId = params.observe
          ? (launchId && stream.terminal?.labels?.["nexbot.launchId"] === launchId ? launchId : null)
          : launchId;
        this.streamContexts.set(stream, {
          address: params.terminal,
          scopeKey: expectedScope,
          scopeEpoch: expectedEpoch,
          hcGeneration: gen,
          launchId: effectiveLaunchId,
        });
        return stream;
      },
      send: (message) => this.sendJson(message),
      sendBinary: (frame) => void this.link_?.binary(frame),
      onExited: (address, exitCode, stream) => {
        // Bind stream exit immutably to the exact TermStream instance and verify whole process tree exit before closing provenance (P1.01 / P1.02).
        const ctx = stream ? this.streamContexts.get(stream) : undefined;
        if (stream) this.streamContexts.delete(stream);
        if (
          !ctx ||
          ctx.address !== address ||
          ctx.scopeEpoch !== this.scopeEpoch ||
          ctx.scopeKey !== this.getScopeKey() ||
          ctx.hcGeneration !== this.hcGeneration
        ) {
          return;
        }
        if (!ctx.launchId) {
          // Read-only observe stream lacking a verified launchId must NEVER delete a verified launch reusing the same address (P1.02).
          this.scheduleRefresh();
          return;
        }
        const info = this.terminals.get(address);
        if (info && info.launchId === ctx.launchId && info.hcGeneration === ctx.hcGeneration) {
          this.terminals.delete(address);
          if (info.nativeId) {
            try {
              const endedRef = cliRef(info.engine, info.nativeId);
              this.cancelAllTeamCalls(
                {
                  notSentError: "原会话已停止，暂存请求已取消（未送达）",
                  unknownError: "原会话已停止，此前发出的请求结果未知，请运行 `nex status` 或 `nex inbox` 核对",
                },
                { scopeKey: ctx.scopeKey, ref: endedRef },
              );
            } catch {
              // ignore non-session native id
            }
          }
          this.discovery.reapply({ flush: true });
          this.scheduleRefresh();
        }
        this.finalizeVanishedProvenance(address, ctx.launchId, ctx.scopeKey, exitCode);
      },
      errorCode: (error) => (error instanceof OpFailure ? error.code : hcErrorCode(error)),
      log: (message) => this.log("debug", message),
      ...(options.coalesceMs === undefined ? {} : { coalesceMs: options.coalesceMs }),
    });
    this.drivers = createDefaultHarnessDrivers({
      platform: this.platform,
      env: this.options.env,
      homedir: this.options.homedir,
      discovery: this.discovery,
      agy: this.agy,
      pi: this.pi,
      shouldProbePi: !options.claudeDirs || !!options.piDir,
      zcode: this.zcode,
      codexDaemons: this.codexDaemons,
      codexDesktopQueue: this.codexDesktopQueue,
      zcodeHomes: this.options.zcodeHomes,
      zcodeHost: this.options.zcodeHost,
      inboxConfirmMs: this.options.inboxConfirmMs,
      shouldProbeAgy: !this.options.claudeDirs || !!this.options.agyDir,
      shouldProbeZcode: !this.options.claudeDirs || !!this.options.zcodeHomes || !!this.options.zcodeLaunch,
      fail: (code, message) => new OpFailure(code, message),
      probeCli: (engine) => this.probeCli(engine),
      findCli: (engine) => this.findCli(engine),
      addressFor: (ref) => this.addressFor(ref),
      firstCodexGate: (address) => this.terminals.get(address)?.firstCodexInput,
      awaitRow: (ref, ms) => this.awaitRow(ref, ms),
      scheduleRefresh: () => this.scheduleRefresh(),
      setAgyNeedsUpdate: (value) => { this.agyNeedsUpdate = value; },
      resolveAccountDir: (engine, accountId) => {
        const resolved = this.accounts.resolveById(accountId, engine);
        if (accountId && !resolved) throw new OpFailure("not_found", "账号不存在");
        return resolved?.effectiveDir;
      },
      resolveAccountTarget: (engine, accountId) => {
        const resolved = this.accounts.resolveById(accountId, engine);
        if (accountId && !resolved) throw new OpFailure("not_found", "账号不存在");
        if (!resolved) return undefined;
        return {
          dir: resolved.effectiveDir,
          builtIn: resolved.row.builtIn,
          accountId: resolved.row.id,
          ...(resolved.row.pool ? { usesPool: true } : {}),
        };
      },
      prepareAgyResume: (ref, configDir, explicitAccountId, rowAccountId, launch) =>
        prepareAgyResume(this.accounts, this.store, this.platform, ref, this.agy.workerAccountDir(configDir) ?? configDir,
          explicitAccountId ?? this.agy.workerAccountId(configDir), rowAccountId, launch),
    });
    if (accountRoots.agyDirs.length) this.agy.setExtraDirs(accountRoots.agyDirs);
    for (const driver of options.drivers ?? []) this.drivers.set(driver.id, driver);
  }

  private resolveAccountProxyEnv(platform: NodeJS.Platform, env: NodeJS.ProcessEnv): Promise<Record<string, string>> {
    if (this.teamConfig.networkProxy === "off") return Promise.resolve({});
    return (this.options.systemProxy ?? systemProxyEnvironment)(platform, env).catch(() => ({}));
  }

  private discoveryRoots() {
    const roots = this.options.claudeDirs || this.options.codexHomes
      ? { claudeDirs: [] as string[], codexHomes: [] as string[], agyDirs: [] as string[] }
      : this.accounts.discoveryRoots();
    this.workerAccounts.clear();
    for (const account of this.accounts.allResolved()) {
      const engine = account.row.engine;
      if (engine !== "codex" && engine !== "claude") continue;
      const dir = workerHome(this.options.dir, account, this.platform).effectiveDir;
      // Avoid scanning a second, empty tree for every unused account. The
      // first launch registers its home before the harness can write to it.
      if (!isSafeExistingDir(dir)) continue;
      this.workerAccounts.set(normalizeFsKey(dir, this.platform), account);
      (engine === "codex" ? roots.codexHomes : roots.claudeDirs).push(dir);
    }
    return roots;
  }

  private workerAccount(engine: CliEngine, configDir: string): ResolvedAccount | undefined {
    if (!configDir || (engine !== "codex" && engine !== "claude")) return undefined;
    const account = this.workerAccounts.get(normalizeFsKey(configDir, this.platform));
    return account?.row.engine === engine ? account : undefined;
  }

  private syncAccountRoots(): void {
    const roots = this.discoveryRoots();
    this.discovery.setRoots({ claudeDirs: roots.claudeDirs, codexHomes: roots.codexHomes });
    this.agy.setExtraDirs(roots.agyDirs);
    if (this.discoveryStarted) void this.discovery.refresh({ flush: true }).catch(() => {});
  }

  private driver(engine: CliEngine): HarnessDriver | undefined {
    return this.drivers.get(engine);
  }

  private async probeCli(engine: CliEngine): Promise<{ available: boolean; version: string | null }> {
    const find = this.options.resolveCli ?? ((name: CliEngine) => resolveCli(name, { platform: this.platform, ...(this.options.env ? { env: this.options.env } : {}) }));
    const version = this.options.cliVersion ?? ((file: string) => cliVersion(file, { platform: this.platform, timeoutMs: 3000, ...(this.options.env ? { env: this.options.env } : {}) }));
    const file = await find(engine);
    if (!file) return { available: false, version: null };
    if (engine === "pi" && !this.options.cliVersion) {
      const env = { ...(this.options.env ?? process.env), PI_SKIP_VERSION_CHECK: "1" };
      return { available: true, version: await cliVersion(file, { platform: this.platform, env, timeoutMs: 3000 }).catch(() => null) };
    }
    return { available: true, version: await version(file).catch(() => null) };
  }

  private canInstall(engine: CliEngine): boolean {
    return canInstallHarness(engine, this.platform) && (!this.options.resolveCli || !!this.options.installHarness);
  }

  private harnessStatus(engine: CliEngine, probed: { available: boolean; version: string | null }, rows = this.discovery.snapshot()): CliHarnessStatus {
    const version = probed.version ? normalizeHarnessVersion(probed.version) : undefined;
    const running = rows.filter((row) => row.engine === engine && row.state === "running").length;
    return {
      engine,
      installed: probed.available,
      ...(version ? { version } : {}),
      canInstall: !probed.available && this.canInstall(engine),
      canUpgrade: engine === "pi" || engine === "codex" || engine === "claude" || engine === "agy",
      running: Math.min(running, MAX_SESSIONS),
    };
  }

  private async opHarnessStatus(refresh: boolean): Promise<CliOpResult["harness_status"]> {
    const capability = refresh ? await this.reprobe() : undefined;
    const rows = this.discovery.snapshot();
    const harnesses = await Promise.all(CLI_ENGINES.map(async (engine) => {
      const fresh = refresh && this.engines.find((entry) => entry.engine === engine);
      if (fresh) return this.harnessStatus(engine, { available: true, version: fresh.version }, rows);
      // ZCode Desktop can supply app-server without a standalone executable on PATH.
      const probe = engine === "zcode" ? this.driver(engine)?.probe : undefined;
      const probed = await (probe ? probe() : this.probeCli(engine)).catch(() => ({ available: false, version: null }));
      return this.harnessStatus(engine, probed, rows);
    }));
    const installed = harnesses.filter((item) => item.installed && item.canUpgrade && item.version);
    if (installed.length) {
      const env = await this.harnessEnv();
      await Promise.all(installed.map(async (item) => {
        const latest = await this.latestVersion(item.engine, env);
        item.updateAvailable = harnessUpdateAvailable(item.version, latest);
      }));
    }
    return { harnesses, ...(capability ? { capability } : {}) };
  }

  private async latestVersion(engine: CliEngine, env: NodeJS.ProcessEnv): Promise<string | undefined> {
    if (this.options.resolveCli && !this.options.latestHarnessVersion) return undefined;
    return (this.options.latestHarnessVersion ?? latestHarnessVersion)(engine, env);
  }

  private async harnessEnv(): Promise<NodeJS.ProcessEnv> {
    const env = this.options.env ?? process.env;
    return { ...env, ...await this.resolveAccountProxyEnv(this.platform, env) };
  }

  private async opHarnessInstall(engine: CliEngine, budget: number): Promise<CliOpResult["harness_install"]> {
    if (!this.canInstall(engine)) throw new OpFailure("invalid", "该设备不支持自动安装此工具");
    if (this.installingHarness || this.upgradingHarnesses.size) throw new OpFailure("busy", "设备正在安装或升级工具");
    const controller = new AbortController();
    this.installingHarness = controller;
    const timeout = AbortSignal.timeout(Math.max(1, budget - 8_000));
    const signal = AbortSignal.any([controller.signal, timeout]);
    try {
      // The list may be stale. Never reinstall or silently upgrade an existing CLI.
      let capability = await this.reprobe();
      if (!capability.engines.includes(engine) && !(await this.findCli(engine))) {
        const now = Date.now();
        this.installAttempts = this.installAttempts.filter((at) => now - at < 3_600_000);
        if (this.installAttempts.length >= 6) throw new OpFailure("busy", "安装过于频繁，请稍后再试");
        const env = await this.harnessEnv();
        signal.throwIfAborted();
        this.installAttempts.push(now);
        await (this.options.installHarness ?? installHarness)(engine, env, signal);
        signal.throwIfAborted();
        // Don't join a refresh that started while the installer was still running.
        await this.reprobing;
        capability = await this.reprobe();
      }
      const installed = this.engines.find((entry) => entry.engine === engine);
      if (!installed?.version || !capability.engines.includes(engine)) {
        throw new OpFailure("cli_missing", "未检测到可用版本，请刷新后重试");
      }
      this.scheduleRefresh();
      return { harness: this.harnessStatus(engine, { available: true, version: installed.version }), capability };
    } catch (error) {
      if (error instanceof OpFailure) throw error;
      if (timeout.aborted) throw new OpFailure("unknown", "安装超时，请刷新后重试");
      if (signal.aborted) throw new OpFailure("unknown", "安装已中断");
      throw new OpFailure("unknown", error instanceof HarnessInstallError ? error.message : "无法运行安装程序，请检查设备环境");
    } finally {
      this.installingHarness = undefined;
    }
  }

  private async opHarnessUpgrade(engine: CliEngine, deadline: number): Promise<CliHarnessUpgradeResult> {
    if (engine !== "codex" && engine !== "claude" && engine !== "agy" && engine !== "pi") {
      throw new OpFailure("invalid", "该工具暂不支持在线升级，请手动更新");
    }
    if (this.installingHarness || this.upgradingHarnesses.has(engine)) {
      throw new OpFailure("busy", "设备正在安装或升级工具");
    }
    this.upgradingHarnesses.add(engine);
    try {
      clearCliCache();
      const file = await this.findCli(engine);
      if (!file) throw new OpFailure("cli_missing", "未检测到该工具");
      const before = await this.probeCli(engine).catch(() => ({ available: true, version: null }));
      const previousVersion = before.version ? normalizeHarnessVersion(before.version) : undefined;
      const env = await this.harnessEnv();
      const latest = await this.latestVersion(engine, env);
      if (harnessUpdateAvailable(previousVersion, latest) === false) {
        return { engine, ok: true, upgraded: false, current: true, previousVersion, version: previousVersion };
      }
      const timeoutMs = deadline - Date.now() - 8000;
      if (timeoutMs <= 0) throw new OpFailure("busy", "检查版本超时，请稍后重试");
      const run = await (this.options.updateHarness ?? runCliUpdate)(file, env, timeoutMs);
      if (!run.ok) {
        return {
          engine,
          ok: false,
          upgraded: false,
          ...(previousVersion ? { previousVersion, version: previousVersion } : {}),
          error: run.error,
          ...(run.output ? { output: run.output } : {}),
        };
      }
      // A concurrent refresh might have seen the old executable. Verify the active path afresh.
      await this.reprobing;
      await this.reprobe();
      const after = this.engines.find((entry) => entry.engine === engine);
      const version = after?.version ? normalizeHarnessVersion(after.version) : undefined;
      this.scheduleRefresh();
      return {
        ...verifyHarnessUpdate(engine, previousVersion, version, latest),
        ...(run.output ? { output: run.output } : {}),
      };
    } finally {
      this.upgradingHarnesses.delete(engine);
    }
  }

  // -- what the device tells Core about itself ---------------------------------

  /** Finds the installed CLIs via registered harness adapters and drivers. Never throws. */
  prepare(): Promise<void> {
    this.prepared ??= (async () => {
      const found: Array<{ engine: CliEngine; version: string | null }> = [];
      await Promise.all(
        allHarnesses().map(async (adapter) => {
          try {
            const custom = this.driver(adapter.id)?.probe;
            const probed = custom
              ? await custom()
              : adapter.features.probe === "cli"
                ? await this.probeCli(adapter.id)
                : { available: false, version: null };
            if (probed.available) found.push({ engine: adapter.id, version: probed.version });
          } catch (error) {
            this.log("warn", `looking for ${adapter.id} failed: ${String(error)}`);
          }
        }),
      );
      this.engines = found.sort((a, b) => a.engine.localeCompare(b.engine));
      this.resumeExecutable = undefined;
      const version = found.find(entry => entry.engine === "codex")?.version?.replace(/^codex-cli\s+/i, "");
      if (!this.detached && canConsumeCodexQueue(version) && !this.driver("codex")?.continueSession &&
          !this.driver("codex")?.start && (this.options.hc || this.binaryPath())) {
        try {
          const file = await this.findCli("codex");
          if (file && !(this.platform === "win32" && isCmdScript(file)) &&
              await (this.options.codexHasNoDaemonFlag ?? codexHasNoDaemonFlag)(file, { platform: this.platform, env: this.options.env }) &&
              !this.detached) {
            this.workerCheckpoints ??= new WorkerCheckpoints(path.resolve(this.options.dir, "cli-agents.db"));
            this.resumeExecutable = file;
          }
        } catch { /* Ordinary launches remain available without verified worker recovery. */ }
      }
    })();
    return this.prepared;
  }

  /** Looks for the CLIs again, so one installed or updated since the computer connected shows up. On Windows the PATH an
   * installer wrote to the registry is read first (this process still has the PATH it started with). Never throws. */
  reprobe(): Promise<CliAgentsCapability> {
    this.reprobing ??= (async () => {
      try {
        if (this.platform === "win32" && process.platform === "win32" && !this.options.env) await refreshWindowsPath();
        clearCliCache();
        this.prepared = null;
        await this.prepare();
        if (!this.detached) void this.discovery.refresh().catch(() => {});
        return this.capability();
      } finally {
        this.reprobing = null;
      }
    })();
    return this.reprobing;
  }

  reportHostMemory(sample: AgyHostMemorySample): void {
    if (!this.detached) this.agy.reportHostMemory(sample);
  }

  capability(): CliAgentsCapability {
    const available = this.binaryPath() !== null || this.options.hc !== undefined;
    const canResume = available && !!this.resumeExecutable && !this.detached && !this.store.isClosed &&
      typeof (this.hooks ?? HookServer.prototype).bindTeamWorker === "function" &&
      this.accounts.allResolved("codex").some(account => {
        const { row, effectiveDir } = account;
        return (row.team || row.isDefault) && (row.api || existsSync(path.join(effectiveDir, "auth.json"))) &&
          (existsSync(path.join(effectiveDir, "thread-writer-locks")) ||
            existsSync(path.join(workerHome(this.options.dir, account, this.platform).effectiveDir, "thread-writer-locks")));
      });
    return {
      version: 1,
      turnLedger: 1,
      engines: this.engines.map((entry) => entry.engine),
      forkEngines: this.engines.map((entry) => entry.engine).filter((engine) => harnessFor(engine)?.features.fork === true),
      // Windows has no login shell whose aliases could be read.
      features: CLI_FEATURES.filter(feature => feature === "teamResumeV1"
        ? canResume
        : feature !== "accountShell" || this.platform !== "win32"),
      ...(this.agyNeedsUpdate ? { agyNeedsUpdate: true } : {}),
      terminal: {
        name: "herdr-core",
        version: HERDR_CORE_VERSION,
        ready: available,
        ...(available ? {} : { error: CLI_ERROR_TEXT.hc_unavailable }),
      },
    };
  }

  /** For the client UI. */
  state(): { hc: "starting" | "ready" | "error"; hcError: string; engines: Array<{ engine: CliEngine; version: string | null }>; discoveryDegraded?: boolean } {
    const available = this.binaryPath() !== null || this.options.hc !== undefined;
    return {
      hc: available ? this.hcStatus : "error",
      hcError: available ? this.hcError : CLI_ERROR_TEXT.hc_unavailable,
      engines: this.engines.map((entry) => ({ ...entry })),
      ...(this.discoveryDegraded ? { discoveryDegraded: true } : {}),
    };
  }

  /** True when initial or resync discovery failed and is awaiting a clean full retry (S1.06). */
  isDiscoveryDegraded(): boolean {
    return this.discoveryDegraded;
  }

  /** Effective StreamObserver metrics output directory (aligned with CollectorSidecar). */
  streamMetricsDir(): string {
    return this.streamObserver.getMetricsDir();
  }

  /** Full authenticated scope key derived from (osUser, profileDir, origin, workspaceCoreId, deviceId). */
  getScopeKey(): string {
    return deriveScopeKey(this.scope, this.platform).scopeKey;
  }

  private activateScopedStreamObserver(scopeKey: string, endpointHash: string, metricsDir?: string): void {
    const resolvedMetrics = metricsDir ?? this.activeMetricsDir ?? this.options.metricsDir;
    if (this.detached || (this.streamObserverScopeKey === scopeKey && this.streamObserver.getMetricsDir() === (resolvedMetrics ?? this.streamObserver.getMetricsDir()))) {
      return;
    }
    const prev = this.streamObserver;
    this.streamObserverScopeKey = scopeKey;
    this.activeMetricsDir = resolvedMetrics;
    const scopedDir = path.join(this.options.dir, "stream-observer", endpointHash);
    this.streamObserver = new StreamObserver({
      platform: this.platform,
      env: this.options.env ?? process.env,
      homedir: this.options.homedir,
      ...(resolvedMetrics ? { metricsDir: resolvedMetrics } : {}),
      settingsDir: scopedDir,
      stateFile: path.join(scopedDir, "relay.json"),
      scopeKey,
      disabled: Boolean(this.options.claudeDirs),
      // Follows the network setting, as launches do. Windows has always read the system proxy here whatever the setting.
      ...(this.platform === "win32" ? {} : { resolveSystemProxy: () => this.resolveAccountProxyEnv(this.platform, this.options.env ?? process.env) }),
      onTelemetry: (ref, telemetry) => this.pushSessionTelemetry(ref, telemetry),
      log: (level, message) => this.log(level, message),
    });
    this.track(prev.close());
    void this.streamObserver.listen().then(() => this.scheduleStaleSweep());
  }

  private ensureScopedStdioProxy(): StdioProxyClient | undefined {
    if (this.detached || !this.stdioProxyEnabled) return undefined;
    if (this.injectedStdioProxy) return this.injectedStdioProxy;
    const scopeKey = this.getScopeKey();
    if (!this.stdioProxy || this.stdioProxyScopeKey !== scopeKey) {
      if (this.stdioProxy) this.stdioProxy.detach();
      this.stdioProxyScopeKey = scopeKey;
      this.stdioProxy = new StdioProxyClient({
        dir: this.options.dir,
        scopeKey,
        platform: this.platform,
        env: this.options.env ?? process.env,
        homedir: this.options.homedir,
        nodePath: this.options.hookNode ?? process.execPath,
      });
    }
    return this.stdioProxy;
  }

  private activateScopedStdioProxy(scopeKey: string): void {
    if (this.detached || !this.stdioProxyEnabled) return;
    const scopeChanged = !this.injectedStdioProxy && this.stdioProxyScopeKey !== scopeKey;
    const proxy = this.ensureScopedStdioProxy();
    if (!proxy) return;
    if (!scopeChanged && this.stdioProxyReclaim && proxy.isConnected()) {
      // Other engines may have reconnected the same client since the last
      // link. AGY deduplicates discovery by connection generation.
      const task = Promise.allSettled([this.stdioProxyReclaim, this.agy.reclaim()]).then(() => {});
      this.stdioProxyReclaim = task;
      this.track(task);
      return;
    }
    const epoch = this.scopeEpoch;
    const task = (async () => {
      try {
        const connected = await proxy.connectIfRunning();
        if (!connected || this.detached || this.scopeEpoch !== epoch) return;
        await Promise.allSettled([this.agy.reclaim(), this.pi.reclaim(), this.zcode.reclaim()]);
        if (!this.detached && this.scopeEpoch === epoch) {
          this.discovery.reapply({ flush: true });
        }
      } catch (error) {
        this.log("warn", `stdio-proxy reclaim failed: ${String(error)}`);
      }
    })();
    this.stdioProxyReclaim = task;
    this.track(task);
  }

  /** The herdr-core session follows the authenticated user, profile, Core, workspace and device. Call before `link()`. */
  setScope(
    origin: string,
    workspaceCoreId: string,
    extra: { deviceId?: string; osUser?: string; profileDir?: string; metricsDir?: string } = {},
  ): void {
    const nextScope: ScopeIdentity = {
      osUser: extra.osUser ?? this.scope.osUser,
      profileDir: extra.profileDir ?? this.scope.profileDir,
      origin,
      workspaceCoreId,
      deviceId: extra.deviceId ?? "",
    };
    const nextDerived = deriveScopeKey(nextScope, this.platform);
    if (
      this.scope.osUser === nextScope.osUser &&
      this.scope.profileDir === nextScope.profileDir &&
      this.scope.origin === nextScope.origin &&
      this.scope.workspaceCoreId === nextScope.workspaceCoreId &&
      this.scope.deviceId === nextScope.deviceId
    ) {
      this.activateScopedStreamObserver(nextDerived.scopeKey, nextDerived.endpointHash, extra.metricsDir);
      this.activateScopedStdioProxy(nextDerived.scopeKey);
      return;
    }
    this.cancelTerminalGuards();
    this.streams.closeAll("detached");
    this.closeWatches();
    this.screens.clear();
    this.codexQuestions.clear();
    this.codexQuestionReads.clear();
    this.clearCodexTailTracking();
    this.states.clear();
    for (const timer of this.fallbackTimers.values()) clearTimeout(timer);
    this.fallbackTimers.clear();
    this.turns.clear();
    this.observeErrorsSince = this.now();
    this.agy.clearRequestsForScopeSwitch();
    this.codexDaemons.clearRequests();
    this.zcode.clearRequestsForScopeSwitch();
    this.pi.clearRequestsForScopeSwitch();
    this.ledger?.close();
    this.ledger = undefined;
    this.transcriptEpochs.clear();
    this.terminals.clear();
    this.pendingReplies.clear();
    for (const claim of this.pending.splice(0)) claim.waiter?.(null);
    this.link_ = null;
    this.linkSyncRoundId = null;
    this.inFlightGoneFlush = null;
    this.syncedForRound = false;
    this.syncedAtForLink = null;
    this.requestsRelinkedForLinkGen = -1;
    this.hooksRelinkedForLinkGen = -1;
    this.fullSessionsSentForLink = false;
    this.reconcilePagesDoneForRound = false;
    this.cliSyncDoneSentForRound = false;
    this.discoveryRetryAttempt = 0;
    if (this.discoveryRetryTimer) {
      clearTimeout(this.discoveryRetryTimer);
      this.discoveryRetryTimer = null;
    }
    if (this.accountProbeTimer) {
      clearInterval(this.accountProbeTimer);
      this.accountProbeTimer = null;
    }
    this.linkGeneration += 1;
    this.clearTeamRetryTimer();
    this.cancelAllTeamCalls({
      notSentError: "账号或设备绑定已变更，暂存请求已取消（未送达）",
      unknownError: "账号或设备绑定已变更，操作结果未知，请运行 `nex status` 或 `nex inbox` 核对状态",
    });
    this.failPendingSecretCalls("账号或设备绑定已变更");
    this.failPendingTodoCalls("账号或设备绑定已变更");
    this.failPendingMemoryCalls("账号或设备绑定已变更");
    this.failPendingKbCalls("账号或设备绑定已变更");
    this.scopeEpoch += 1;
    this.hcGeneration += 1;
    this.scope = nextScope;
    this.workerArchiveHints = this.store.isClosed ? new Set() : this.store.workerArchiveHints(nextDerived.scopeKey);
    this.teamConfig = { ...DEFAULT_TEAM_DEVICE_CONFIG };
    this.teamConfigReceivedForLink = false;
    this.syncedAtForLink = null;
    this.activeLeadRefsKnown = false;
    this.activeLeadRefs.clear();
    this.activeWorkerRefs.clear();
    this.workerRefs.clear();
    this.workerLaunches.clear();
    this.workerReports.clear();
    this.workerTeamRunByRef.clear();
    this.activeTeamRuns = null;
    this.revokeNativeNex?.();
    this.revokeNativeNex = undefined;
    this.hooks?.revokeNativeToken();
    this.processTableCache.clear();
    // Only un-pause the newly entered scope; NEVER clear an active stop gate on another scope (P1.03).
    this.stoppingScopes.delete(nextDerived.scopeKey);
    this.herdrCoresSwept = false;
    // Isolate HookServer per scope: ALWAYS clear any in-flight start promise even when `this.hooks`
    // is still null so scope B never reuses or adopts scope A's HookServer (S2.33).
    this.hooksStarting = null;
    this.hooksStartingEpoch = -1;
    if (this.hooks && this.hooks.scopeKey !== nextDerived.scopeKey) {
      const prevHooks = this.hooks;
      this.hooks = null;
      this.track(prevHooks.close());
    }
    this.activateScopedStreamObserver(nextDerived.scopeKey, nextDerived.endpointHash, extra.metricsDir);
    this.stdioProxyReclaim = null;
    this.activateScopedStdioProxy(nextDerived.scopeKey);
    if (this.hc && this.hcScope) {
      const next = this.scopeFor();
      if (next.session !== this.hcScope.session) this.dropHc();
    }
  }

  /** Persists owned AGY/ZCode/Pi runtime process identity in `cli-agents.db` for crash-safe cleanup verification (S2.07). */
  private recordOwnedRuntimeProcess(engine: "agy" | "zcode" | "pi", pid: number): void {
    if (this.store.isClosed || !Number.isInteger(pid) || pid <= 1) return;
    const scopeKey = this.getScopeKey();
    const launchId = `rt-${engine}-${randomUUID()}`;
    const address = `runtime:${engine}:${launchId}`;
    const mapKey = `${engine}:${pid}`;
    this.runtimeLaunchByPid.set(mapKey, { launchId, scopeKey, address });
    try {
      this.store.recordLaunchIntent({
        launchId,
        scopeKey,
        engine,
        nativeId: PENDING_NATIVE_ID,
      });
      this.store.completeLaunchIntent({
        launchId,
        address,
        pid,
      });
    } catch {
      return;
    }
    const reader = this.options.readProcessCreateTime ?? ((p: number) => readProcessCreateTime(p, { platform: this.platform }));
    this.track(
      reader(pid)
        .then((createTime) => {
          if (!this.store.isClosed && createTime) {
            this.store.completeLaunchIntent({
              launchId,
              address,
              pid,
              processCreateTime: createTime,
            });
          }
        })
        .catch(() => {}),
    );
  }

  private markOwnedRuntimeProcessExited(engine: "agy" | "zcode" | "pi", pid: number): void {
    const mapKey = `${engine}:${pid}`;
    const entry = this.runtimeLaunchByPid.get(mapKey);
    if (!entry) return;
    this.runtimeLaunchByPid.delete(mapKey);
    if (!this.store.isClosed) {
      try {
        this.store.endTerminal(entry.address, undefined, { launchId: entry.launchId, scopeKey: entry.scopeKey });
      } catch { /* ignore */ }
    }
  }

  private goneRequestsFile(): string {
    return path.join(this.options.dir, "gone-requests.json");
  }

  /** Most recent gone-request persistence error (observable when disk persistence fails and awaits retry, S2.35). */
  get goneRequestPersistError(): string | null {
    return this.lastGonePersistError;
  }

  /** True when closed approval request IDs could NOT be persisted to EITHER `gone-requests.json` OR `cli-agents.db` (S2.35). */
  hasUnpersistedGoneRequests(): boolean {
    return this.goneDurableUnverified;
  }

  /** Exact per-launch persisted provenance lookup used to verify exit of carried unverified targets (S2.03). */
  provenanceStatus(launchId: string): { found: boolean; scopeKey: string | null; endedAt: number | null } {
    if (this.store.isClosed) return { found: false, scopeKey: null, endedAt: null };
    const row = this.store.provenanceByLaunchId(launchId);
    if (!row) return { found: false, scopeKey: null, endedAt: null };
    return { found: true, scopeKey: row.scopeKey, endedAt: row.endedAt };
  }

  /** True when `cli-agents.db` still has an open launched provenance row for `(scopeKey, address)` (S2.03). */
  hasOpenProvenanceForAddress(scopeKey: string, address: string): boolean {
    return this.store.hasOpenProvenanceForAddress(scopeKey, address);
  }

  private readGoneRequestsDisk(): { ok: true; map: Record<string, string[]> } | { ok: false; error: string } {
    const file = this.goneRequestsFile();
    if (!existsSync(file)) return { ok: true, map: {} };
    try {
      const parsed = JSON.parse(readFileSync(file, "utf8")) as unknown;
      if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) {
        return { ok: false, error: "gone-requests.json is not an object" };
      }
      const out: Record<string, string[]> = {};
      for (const [k, v] of Object.entries(parsed as Record<string, unknown>)) {
        if (!Array.isArray(v)) continue;
        const clean = Array.from(new Set(v.filter((item): item is string => typeof item === "string" && item.length > 0)));
        if (clean.length > 0) out[k] = clean;
      }
      return { ok: true, map: out };
    } catch (error) {
      return { ok: false, error: error instanceof Error ? error.message : String(error) };
    }
  }

  private writeGoneRequestsDisk(map: Record<string, string[]>): boolean {
    const file = this.goneRequestsFile();
    const tmp = `${file}.${process.pid}.${randomBytes(4).toString("hex")}.tmp`;
    try {
      if (Object.keys(map).length === 0) {
        if (existsSync(file)) unlinkSync(file);
      } else {
        mkdirSync(path.dirname(file), { recursive: true, mode: 0o700 });
        writeFileSync(tmp, JSON.stringify(map), { encoding: "utf8", mode: 0o600 });
        renameSync(tmp, file);
      }
      this.gonePersistDirty = false;
      this.lastGonePersistError = null;
      return true;
    } catch (error) {
      try { unlinkSync(tmp); } catch { /* ignore */ }
      this.gonePersistDirty = true;
      this.lastGonePersistError = error instanceof Error ? error.message : String(error);
      this.log("warn", `failed to persist gone approval requests (retained in memory for retry): ${this.lastGonePersistError}`);
      return false;
    }
  }

  private persistGoneRequestIds(scopeKey: string, ids: readonly string[]): boolean {
    if (ids.length === 0) return true;
    let bucket = this.pendingGoneIdsByScope.get(scopeKey);
    if (!bucket) {
      bucket = new Set<string>();
      this.pendingGoneIdsByScope.set(scopeKey, bucket);
    }
    for (const id of ids) {
      if (typeof id === "string" && id) bucket.add(id);
    }
    // Always mirror into SQLite `pending_gone_requests` so a `gone-requests.json` write failure
    // STILL survives full bridge close & cross-instance rebuild (S2.35)!
    const dbOk = this.store.recordPendingGoneRequests(scopeKey, Array.from(bucket));
    const disk = this.readGoneRequestsDisk();
    if (!disk.ok) {
      // Preserve corrupt disk file and retain IDs in SQLite + memory rather than silently overwriting (S2.35).
      this.gonePersistDirty = true;
      this.lastGonePersistError = disk.error;
      this.goneDurableUnverified = !dbOk;
      this.log("warn", `cannot read gone-requests.json (retained in SQLite/memory): ${disk.error}`);
      return dbOk;
    }
    const map = disk.map;
    for (const [k, memSet] of this.pendingGoneIdsByScope.entries()) {
      const merged = Array.from(new Set([...(map[k] ?? []), ...memSet]));
      if (merged.length > 0) map[k] = merged;
    }
    // NEVER truncate unconfirmed IDs (removed `.slice(-200)`, S2.35)!
    const diskOk = this.writeGoneRequestsDisk(map);
    this.goneDurableUnverified = !diskOk && !dbOk;
    return diskOk || dbOk;
  }

  private prunePersistedGoneRequestIds(scopeKey: string, confirmedIds: ReadonlySet<string>): void {
    if (confirmedIds.size === 0) return;
    const mem = this.pendingGoneIdsByScope.get(scopeKey);
    if (mem) {
      for (const id of confirmedIds) mem.delete(id);
      if (mem.size === 0) this.pendingGoneIdsByScope.delete(scopeKey);
    }
    this.store.deletePendingGoneRequests(scopeKey, confirmedIds);
    const disk = this.readGoneRequestsDisk();
    if (!disk.ok) return;
    const map = disk.map;
    const dbRemaining = this.store.listPendingGoneRequests(scopeKey);
    const remaining = Array.from(
      new Set([...(map[scopeKey] ?? []), ...dbRemaining, ...(this.pendingGoneIdsByScope.get(scopeKey) ?? [])]),
    ).filter((id) => typeof id === "string" && id && !confirmedIds.has(id));
    if (remaining.length === 0) {
      delete map[scopeKey];
    } else {
      map[scopeKey] = remaining;
    }
    const wrote = this.writeGoneRequestsDisk(map);
    if (wrote && this.pendingGoneIdsByScope.size === 0) {
      this.goneDurableUnverified = false;
    }
  }

  private flushPersistedGoneRequests(): void {
    if (!this.link_ || this.detached) return;
    const scopeKey = this.getScopeKey();
    const dbIds = this.store.listPendingGoneRequests(scopeKey);
    if ((this.gonePersistDirty || dbIds.length > 0) && (this.pendingGoneIdsByScope.size > 0 || dbIds.length > 0)) {
      const toHeal = Array.from(new Set([...dbIds, ...(this.pendingGoneIdsByScope.get(scopeKey) ?? [])]));
      if (toHeal.length > 0) this.persistGoneRequestIds(scopeKey, toHeal);
    }
    const disk = this.readGoneRequestsDisk();
    const diskIds = disk.ok ? (disk.map[scopeKey] ?? []) : [];
    const memIds = Array.from(this.pendingGoneIdsByScope.get(scopeKey) ?? []);
    const ids = Array.from(new Set([...diskIds, ...dbIds, ...memIds]));
    if (ids.length === 0) return;
    const sent = new Set<string>();
    for (const id of ids) {
      if (typeof id !== "string" || !id) continue;
      if (this.sendJson({ type: "cli.request.resolved", id, by: "gone" })) {
        sent.add(id);
      }
    }
    // Keep persisted IDs on disk/SQLite/memory until Core confirms receipt via `synced` (FIFO after these frames, S2.35).
    // If the link drops before confirmation, the next reconnect replays them idempotently.
    if (sent.size > 0 && this.linkSyncRoundId !== null) {
      this.inFlightGoneFlush = { scopeKey, syncRoundId: this.linkSyncRoundId, ids: sent };
    }
  }

  /** Resolves once `cli-agents.db` is definitively closed (including deferred launch/lock settlements, S2.08). */
  async waitForClosed(timeoutMs = 10_000): Promise<boolean> {
    if (this.store.isClosed) return true;
    return await new Promise<boolean>((resolve) => {
      let done = false;
      const onClosed = () => {
        if (done) return;
        done = true;
        clearTimeout(timer);
        resolve(this.store.isClosed);
      };
      const timer = setTimeout(() => {
        if (done) return;
        done = true;
        const idx = this.storeCloseWaiters.indexOf(onClosed);
        if (idx >= 0) this.storeCloseWaiters.splice(idx, 1);
        resolve(this.store.isClosed);
      }, timeoutMs);
      timer.unref?.();
      this.storeCloseWaiters.push(onClosed);
    });
  }

  private notifyStoreClosed(): void {
    for (const fn of this.storeCloseWaiters.splice(0)) {
      try { fn(); } catch { /* ignore */ }
    }
  }

  // -- the link to Core ----------------------------------------------------------

  /** Active CLI sessions/operations count on this bridge (drives DC battery keep-awake). */
  activeSessionCount(): number {
    let activeLaunches = 0;
    for (const bucket of this.activeLaunchesByScope.values()) activeLaunches += bucket.size;
    return this.activeSessionRefs.size + this.inflight.size + this.lateInflight.size + this.pendingTeamCalls.size + this.teamCallQueue.size + activeLaunches;
  }

  /** Checks whether a running NexBot-managed session can continue uninterrupted across
   * a daemon hot-update handoff:
   * - `agy` / `pi` / `zcode` backed by a connected detached `stdio-proxy-host` with no open local approval card (Windows & macOS).
   * - `codex` / `claude` in a verified live `herdr-core` terminal on Windows with direct model connection (`relay === "off"`). */
  private survivesUpdateHandoff(row: CliSessionWire): boolean {
    if (this.detached || row.state !== "running") return false;
    if (row.liveIn === "background" && this.stdioProxy?.isConnected()) {
      if (row.engine === "agy" && row.sendVia === "acp" && this.agy.canSurviveHandoff(row.nativeId)) return true;
      if (row.engine === "pi" && row.sendVia === "rpc" && this.pi.canSurviveHandoff(row.nativeId)) return true;
      if (row.engine === "zcode" && row.sendVia === "host" && this.zcode.canSurviveHandoff(row.nativeId)) return true;
    }
    if (this.platform !== "win32" || this.hcStatus !== "ready" || this.hc?.state().status !== "ready" ||
        row.liveIn !== "nexbot" || row.sendVia !== "terminal" ||
        !row.terminal || (row.engine !== "codex" && row.engine !== "claude")) return false;
    const info = this.terminals.get(row.terminal);
    return !!info?.seen && !!info.provenOwned && !!info.launchId &&
      info.hcGeneration === this.hcGeneration && info.scopeKey === this.getScopeKey() &&
      info.engine === row.engine && info.nativeId === row.nativeId && info.relay === "off";
  }

  /** Work that needs the old daemon to stay alive. Keep counting operations and
   * in-memory calls independently, even when their owning terminal can survive. */
  handoffActiveSessionCount(): number {
    let activeLaunches = 0;
    for (const bucket of this.activeLaunchesByScope.values()) activeLaunches += bucket.size;
    let managedSessions = 0;
    for (const ref of this.activeManagedSessionRefs) {
      const row = this.discovery.get(ref);
      if (row && (row.state !== "running" && row.state !== "waiting" || !isNexBotManagedSession(row))) continue;
      if (!row || !this.survivesUpdateHandoff(row)) managedSessions += 1;
    }
    return managedSessions + this.inflight.size + this.lateInflight.size + activeLaunches +
      this.pendingLaunchSettlements + this.pending.length + this.pendingTeamCalls.size + this.teamCallQueue.size +
      this.pendingSecretCalls.size + this.pendingTodoCalls.size + this.pendingMemoryCalls.size + this.pendingKbCalls.size;
  }

  /** Whether this scope currently has live or persisted herdr-core managed terminals that rely on fixed relay/hook endpoints (R09). */
  hasLiveHerdrTerminals(): boolean {
    if (this.terminals.size > 0) return true;
    return this.openOwnedProvenance().some((row) => row.engine === "claude" || row.engine === "codex");
  }

  /** Structured reclamation status for `StreamObserver` & `HookServer` fixed endpoints (R09). */
  endpointStatus(): BridgeEndpointStatus {
    const streamObserver = this.streamObserver.endpointStatus();
    const hookServer = this.hooks ? this.hooks.endpointStatus() : null;
    const hasLiveHerdrTerminals = this.hasLiveHerdrTerminals();
    const streamNeedsReclaim =
      streamObserver.enabled && (streamObserver.expectedPort !== null || streamObserver.hasPersistedRoutes || hasLiveHerdrTerminals);
    const streamOk = !streamNeedsReclaim || streamObserver.reclaimed;
    const hookNeedsReclaim =
      hookServer !== null ||
      hasLiveHerdrTerminals ||
      existsSync(path.join(this.options.dir, "hook-http.json"));
    const hookOk = !hookNeedsReclaim || Boolean(hookServer?.reclaimed);
    return {
      streamObserver,
      hookServer,
      hasLiveHerdrTerminals,
      allReclaimed: streamOk && hookOk,
    };
  }

  /** Proactively binds & verifies reclamation of `StreamObserver`, `HookServer`, and `StdioProxy` endpoints on startup/handoff (even offline, R09). */
  async ensureEndpointsReclaimed(): Promise<BridgeEndpointStatus> {
    if (!this.detached) {
      this.activateScopedStdioProxy(this.getScopeKey());
      if (this.stdioProxyReclaim) {
        await this.stdioProxyReclaim.catch(() => null);
      }
      await this.streamObserver.listen().catch(() => null);
      const needsHooks =
        this.hooks !== null ||
        this.hasLiveHerdrTerminals() ||
        existsSync(path.join(this.options.dir, "hook-secret")) ||
        existsSync(path.join(this.options.dir, "hook-http.json"));
      if (needsHooks) {
        await this.ensureHooks().catch(() => null);
      }
    }
    return this.endpointStatus();
  }

  /** Pending approval card count across hooks, screen prompts, Codex questions, and managed runtimes. */
  pendingApprovalCount(): number {
    return (
      (this.hooks?.pendingCount ?? 0) +
      this.screens.openCount +
      this.codexQuestions.openCount +
      this.agy.pendingRequestCount +
      this.codexDaemons.openCount +
      this.zcode.pendingRequestCount +
      this.pi.pendingRequestCount
    );
  }

  /** Live in-memory approval count that blocks update handoff (excludes stateless file-backed `codexQuestions` from disk rollouts). */
  handoffPendingApprovalCount(): number {
    return (
      (this.hooks?.pendingCount ?? 0) +
      this.screens.openCount +
      this.agy.pendingRequestCount +
      this.codexDaemons.openCount +
      this.zcode.pendingRequestCount +
      this.pi.pendingRequestCount
    );
  }

  /** Number of locally staged `cli.team.call` submissions awaiting reconnect/replay. */
  queuedTeamCallCount(): number {
    return this.teamCallQueue.size;
  }

  /** Closes all pending approval cards as `gone` and persists closures until Core confirms delivery (R06 / F01 / S2.35). */
  closePendingApprovalsGone(): number {
    const ids = [
      ...(this.hooks?.resolveAllAsGoneIds() ?? []),
      ...this.screens.resolveAllAsGoneIds(),
      ...this.codexQuestions.resolveAllAsGoneIds(),
      ...this.agy.resolveAllAsGoneIds(),
      ...this.codexDaemons.resolveAllAsGoneIds(),
      ...this.zcode.resolveAllAsGoneIds(),
      ...this.pi.resolveAllAsGoneIds(),
    ];
    if (ids.length > 0) {
      // Always persist regardless of `this.link_`: `sendJson` can return false on a dying socket, or the
      // connection can drop right after `ws.send()` before Core processes the frame (S2.35).
      this.persistGoneRequestIds(this.getScopeKey(), ids);
    }
    return ids.length;
  }

  /** Invalidates the cached system proxy in StreamObserver on network recovery / wake (R09). */
  notifyNetworkChange(online: boolean): void {
    if (online) this.streamObserver.invalidateProxyCache();
  }

  notifySystemWake(): void {
    this.streamObserver.invalidateProxyCache();
  }

  /** Lists currently open `launched` provenance rows for this scope (used by cleanup-only ledger snapshots, F01). */
  openOwnedProvenance(): Array<{ launchId: string; scopeKey: string; engine: string; address: string | null; pid: number | null; processCreateTime: string | null }> {
    if (this.store.isClosed) return [];
    return this.store.openProvenanceForScope(this.getScopeKey()).map((row) => ({
      launchId: row.launchId,
      scopeKey: row.scopeKey,
      engine: row.engine,
      address: row.address,
      pid: row.pid,
      processCreateTime: row.processCreateTime,
    }));
  }

  private resetCrossDeviceCapability(): void {
    this.activeLeadRefsKnown = false;
    this.teamConfigReceivedForLink = false;
    if (this.teamConfig.crossDevice !== undefined) {
      const { crossDevice: _drop, ...rest } = this.teamConfig;
      this.teamConfig = rest;
    }
  }

  private now(): number {
    return (this.options.now ?? Date.now)();
  }

  private isReadyToEmitRequests(): boolean {
    return !this.detached && this.link_ !== null && this.syncedForRound;
  }

  private emitRequestMessage(message: DeviceCliMessage): boolean {
    if (message.type === "cli.request") {
      return this.isReadyToEmitRequests() && this.sendJson(message);
    }
    if (message.type === "cli.request.resolved") {
      if (message.by === "gone") return !this.detached && this.sendJson(message);
      return this.isReadyToEmitRequests() && this.sendJson(message);
    }
    return this.sendJson(message);
  }

  private relinkPendingRequests(): void {
    if (!this.isReadyToEmitRequests()) return;
    if (this.requestsRelinkedForLinkGen === this.linkGeneration) return;
    this.requestsRelinkedForLinkGen = this.linkGeneration;
    // Core deduplicates device requests by stable ID.
    for (const driver of this.drivers.values()) driver.relink?.();
    if (this.hooks && this.hooksRelinkedForLinkGen !== this.linkGeneration) {
      this.hooksRelinkedForLinkGen = this.linkGeneration;
      this.hooks.relink();
    }
    this.screens.relink();
    const generation = this.linkGeneration;
    this.codexQuestions.relink(async ref => {
      const file = this.discovery.transcriptFor(ref);
      return !!file && await this.refreshCodexQuestions(ref, file) && this.linkGeneration === generation;
    });
    this.recheckCodexTails();
  }

  /** Core accepted the device: report every session and start watching terminals. */
  link(link: BridgeLink, options?: { syncRoundId?: string | null }): void {
    if (this.detached) return;
    const replacingExistingLink = this.link_ !== null && this.link_ !== link;
    if (replacingExistingLink) this.cancelTerminalGuards();
    this.linkGeneration += 1;
    this.clearTeamRetryTimer();
    if (this.pendingTeamCalls.size > 0) {
      this.handleTeamCallsOnLinkLoss();
    }
    this.resetCrossDeviceCapability();
    this.hooks?.revokeNativeToken();
    this.revokeNativeNex?.();
    this.revokeNativeNex = undefined;
    this.ledger?.close();
    this.ledger = undefined;
    this.link_ = link;
    this.linkSyncRoundId = options?.syncRoundId ?? null;
    this.syncedForRound = this.linkSyncRoundId === null;
    this.syncedAtForLink = null;
    this.requestsRelinkedForLinkGen = -1;
    this.hooksRelinkedForLinkGen = -1;
    this.fullSessionsSentForLink = false;
    this.reconcilePagesDoneForRound = false;
    this.cliSyncDoneSentForRound = false;
    this.discoveryRetryAttempt = 0;
    if (this.discoveryRetryTimer) {
      clearTimeout(this.discoveryRetryTimer);
      this.discoveryRetryTimer = null;
    }
    this.seq = 0;
    try {
      this.workerLaunches = this.workerCheckpoints?.launches(this.getScopeKey()) ?? new Map();
    } catch {
      this.workerLaunches.clear();
    }
    // A worker waiting at its first prompt may have no transcript yet. Let
    // Core bind its start receipt before discovery sends a full list without it.
    this.flushPendingReplies();
    this.activateScopedStdioProxy(this.getScopeKey());
    this.resync();
    void this.warm();
    if (!this.options.claudeDirs) {
      this.sendJson({ type: "cli.accounts", accounts: this.accounts.listViews() });
      void this.accounts.probeAll({ includeQuota: true, emit: true }).catch(() => {});
      if (this.accountProbeTimer) clearInterval(this.accountProbeTimer);
      this.accountProbeTimer = setInterval(() => {
        if (this.link_ && !this.detached) {
          void this.accounts.probeAll({ includeQuota: true, emit: true, force: true }).catch(() => {});
        }
      }, 30 * 60_000);
      this.accountProbeTimer.unref?.();
    }
    this.flushPersistedGoneRequests();
    if (this.syncedForRound) {
      this.relinkPendingRequests();
    }
    const currentLinkGen = this.linkGeneration;
    void this.ensureHooks().then((hooks) => {
      if (!hooks || this.detached || this.link_ !== link || this.linkGeneration !== currentLinkGen) return;
      if (this.syncedForRound && this.hooksRelinkedForLinkGen !== currentLinkGen) {
        this.hooksRelinkedForLinkGen = currentLinkGen;
        hooks.relink();
      }
      if (!this.options.nativeNex) return;
      const token = hooks.issueNativeToken();
      try {
        this.revokeNativeNex?.();
        this.revokeNativeNex = publishNativeNex({
          home: this.options.homedir ?? os.homedir(),
          binDir: this.ensureTeamBinPaths().binDir,
          node: this.options.hookNode ?? process.execPath,
          platform: this.platform,
          pipe: hooks.pipe,
          httpUrl: hooks.httpUrl,
          token,
          ...(this.options.claudeDirs ? { claudeDirs: this.options.claudeDirs } : {}),
          ...(this.options.codexHomes ? { codexHomes: this.options.codexHomes } : {}),
          ...(this.options.env ? { env: this.options.env } : {}),
          ...(this.options.zcodeHomes ? { zcodeHomes: this.options.zcodeHomes } : {}),
          ...(this.options.piDir ? { piDirs: [this.options.piDir] } : {}),
        });
      } catch (error) {
        hooks.revokeNativeToken();
        this.log("warn", `native nex launcher unavailable: ${String(error)}`);
      }
    });
    this.armScreens();
    this.armHibernation();
    this.armHousekeeping();
  }

  /** Core confirmed both DCP and CLI sync completed for `syncRoundId`; unblocks new dispatches, writable streams, approval relink, and queued team replay (S1.05). */
  markSynced(syncRoundId: string): void {
    if (this.detached || !this.link_ || !syncRoundId) return;
    if (this.linkSyncRoundId !== syncRoundId) return;
    if (!this.syncedForRound) {
      this.syncedForRound = true;
      this.syncedAtForLink = this.now();
    }
    const pendingGone = this.inFlightGoneFlush;
    if (pendingGone && pendingGone.syncRoundId === syncRoundId && pendingGone.scopeKey === this.getScopeKey()) {
      this.inFlightGoneFlush = null;
      this.prunePersistedGoneRequestIds(pendingGone.scopeKey, pendingGone.ids);
    }
    this.relinkPendingRequests();
    this.flushQueuedTeamCalls();
  }

  /** The socket dropped. Streams and watches die with it (Core re-opens what it needs); scanning, herdr-core, and staged collaboration submissions carry on. */
  unlink(): void {
    this.installingHarness?.abort();
    this.linkGeneration += 1;
    this.resetCrossDeviceCapability();
    this.ledger?.close();
    this.ledger = undefined;
    this.link_ = null;
    this.revokeNativeNex?.();
    this.revokeNativeNex = undefined;
    this.linkSyncRoundId = null;
    this.inFlightGoneFlush = null;
    this.syncedForRound = false;
    this.syncedAtForLink = null;
    this.requestsRelinkedForLinkGen = -1;
    this.hooksRelinkedForLinkGen = -1;
    this.fullSessionsSentForLink = false;
    this.reconcilePagesDoneForRound = false;
    this.cliSyncDoneSentForRound = false;
    this.discoveryRetryAttempt = 0;
    if (this.discoveryRetryTimer) {
      clearTimeout(this.discoveryRetryTimer);
      this.discoveryRetryTimer = null;
    }
    this.cancelTerminalGuards();
    this.streams.closeAll("link_lost");
    this.closeWatches();
    this.hooks?.linkLost();
    this.pi.unlink();
    this.clearTeamRetryTimer();
    this.handleTeamCallsOnLinkLoss();
    this.failPendingSecretCalls("设备与 Core 断开连接");
    this.failPendingTodoCalls("设备与 Core 断开连接");
    this.failPendingMemoryCalls("设备与 Core 断开连接");
    this.failPendingKbCalls("设备与 Core 断开连接");
    if (this.accountProbeTimer) { clearInterval(this.accountProbeTimer); this.accountProbeTimer = null; }
    void this.accountAuth.dispose().catch(() => {});
  }

  /** Core asked for the whole list again, or the link was just re-established. */
  resync(): void {
    if (this.detached) return;
    if (this.discoveryRetryTimer) {
      clearTimeout(this.discoveryRetryTimer);
      this.discoveryRetryTimer = null;
    }
    if (!this.discoveryStarted) {
      this.discoveryStarted = true;
      void this.discovery.start().catch((error) => {
        this.discoveryStarted = false;
        this.discoveryDegraded = true;
        this.log("warn", `discovery failed: ${String(error)}`);
        // Never synthesize an empty `full: true` snapshot on discovery failure (S1.06):
        // preserve Core's cached sessions/requests and retry with bounded backoff.
        this.scheduleDiscoveryRetry();
      });
    } else if (!this.discovery.lastRefreshOk) {
      // Previous scan was incomplete: arm forceFull and run a fresh scan instead of emitting stale/empty data.
      this.discovery.resync();
      void this.discovery.refresh({ flush: true }).catch((error) => {
        this.discoveryDegraded = true;
        this.log("warn", `discovery refresh failed: ${String(error)}`);
        this.scheduleDiscoveryRetry();
      });
    } else {
      this.discovery.resync();
    }
  }

  private scheduleDiscoveryRetry(): void {
    if (this.detached || !this.link_ || this.fullSessionsSentForLink || this.discoveryRetryTimer) return;
    const baseDelay = Math.max(50, this.options.discovery?.coalesceMs ?? 250);
    const delay = Math.min(30_000, baseDelay * (2 ** Math.min(this.discoveryRetryAttempt, 6)));
    this.discoveryRetryAttempt += 1;
    this.discoveryRetryTimer = setTimeout(() => {
      this.discoveryRetryTimer = null;
      if (this.detached || !this.link_ || this.fullSessionsSentForLink) return;
      if (!this.discoveryStarted) {
        this.resync();
        return;
      }
      void this.discovery.refresh({ flush: true }).catch((error) => {
        this.discoveryDegraded = true;
        this.log("warn", `discovery retry failed: ${String(error)}`);
        this.scheduleDiscoveryRetry();
      });
    }, delay);
    this.discoveryRetryTimer.unref?.();
  }

  private maybeSendCliSyncDone(): void {
    if (
      !this.link_ ||
      !this.linkSyncRoundId ||
      !this.fullSessionsSentForLink ||
      !this.reconcilePagesDoneForRound ||
      this.cliSyncDoneSentForRound
    ) {
      return;
    }
    this.cliSyncDoneSentForRound = true;
    this.sendJson({ type: "cli.sync.done", syncRoundId: this.linkSyncRoundId });
  }

  /** Closes the bridge for good: streams, watches, scanning and the herdr-core connection. Terminals keep running. */
  async detach(): Promise<void> {
    if (this.detached) return;
    this.detached = true;
    this.detachAbort.abort();
    this.installingHarness?.abort();
    this.resetCrossDeviceCapability();
    this.processTableCache.clear();
    this.link_ = null;
    this.revokeNativeNex?.();
    this.revokeNativeNex = undefined;
    this.cancelTerminalGuards();
    this.streams.closeAll("detached");
    this.closeWatches();
    this.ledger?.close();
    this.ledger = undefined;
    this.discovery.stop();
    if (this.discoveryRetryTimer) { clearTimeout(this.discoveryRetryTimer); this.discoveryRetryTimer = null; }
    if (this.accountProbeTimer) { clearInterval(this.accountProbeTimer); this.accountProbeTimer = null; }
    await this.accountAuth.dispose().catch(() => {});
    this.accounts.dispose();
    if (this.refreshTimer) clearTimeout(this.refreshTimer);
    if (this.expiryTimer) clearTimeout(this.expiryTimer);
    if (this.graceTimer) clearTimeout(this.graceTimer);
    this.refreshTimer = this.expiryTimer = this.graceTimer = null;
    for (const timer of this.fallbackTimers.values()) clearTimeout(timer);
    this.fallbackTimers.clear();
    if (this.screenTimer) clearInterval(this.screenTimer);
    this.screenTimer = null;
    if (this.hibernateTimer) clearInterval(this.hibernateTimer);
    this.hibernateTimer = null;
    if (this.staleTimer) clearInterval(this.staleTimer);
    if (this.staleSoon) clearTimeout(this.staleSoon);
    this.staleTimer = this.staleSoon = null;
    if (this.housekeepingTimer) clearInterval(this.housekeepingTimer);
    this.housekeepingTimer = null;
    this.screens.clear();
    this.codexQuestions.clear();
    this.codexQuestionReads.clear();
    this.clearCodexTailTracking();
    const hooks = this.hooks;
    this.workerReports.clear();
    this.hooks = null;
    this.hooksStarting = null;
    this.hooksStartingEpoch = -1;
    this.inFlightGoneFlush = null;
    this.linkGeneration += 1;
    this.clearTeamRetryTimer();
    this.cancelAllTeamCalls({
      notSentError: "本机控制已停止，暂存请求已取消（未送达）",
      unknownError: "本机控制已停止，操作结果未知，请勿重复派发，请运行 `nex status` 或 `nex inbox` 核对状态",
    });
    this.failPendingSecretCalls("本机控制已停止");
    this.failPendingTodoCalls("本机控制已停止");
    this.failPendingMemoryCalls("本机控制已停止");
    this.failPendingKbCalls("本机控制已停止");
    if (hooks) this.track(hooks.close());
    for (const claim of this.pending.splice(0)) claim.waiter?.(null);
    const handoffDrivers: Promise<unknown>[] = [];
    for (const driver of this.drivers.values()) {
      const closing = driver.detachForHandoff ? driver.detachForHandoff() : driver.close?.();
      if (closing) {
        const task = Promise.resolve(closing);
        handoffDrivers.push(task);
        this.track(task);
      }
    }
    if (this.stdioProxy) {
      const proxy = this.stdioProxy;
      this.stdioProxy = null;
      this.stdioProxyScopeKey = null;
      this.stdioProxyReclaim = null;
      this.track(
        Promise.race([
          Promise.allSettled(handoffDrivers),
          new Promise<void>((resolve) => {
            setTimeout(resolve, 1500).unref?.();
          }),
        ]).finally(() => {
          proxy.detach();
        }),
      );
    }
    this.discovery.closeZcode();
    this.track(this.streamObserver.close());
    this.dropHc();
    await Promise.race([Promise.allSettled(this.tasks), new Promise((resolve) => setTimeout(resolve, 2000).unref?.())]);
    // Settle launch intents whose initial `hc.run` was already explicitly rejected by a stale HC:
    // `this.detached === true` guarantees `replaceStaleCore` will never retry `hc.run` (R10.01).
    for (const launchId of Array.from(this.confirmedNoSpawnLaunches)) {
      this.confirmedNoSpawnLaunches.delete(launchId);
      if (!this.store.isClosed) {
        this.store.markLaunchEnded(launchId);
      }
    }
    // NEVER force-release entries still actively held in `this.crossProcessLocks` (count > 0): an in-flight
    // operation that outlives the 2s wait (e.g. an already-sent server.stop still settling) MUST keep its lock
    // until its own `finally` finishes (R9.01), and `store` stays open until active launch/lock settlements
    // finish writing their final outcome (`markLaunchEnded` / `completeLaunchIntent` / `retireHcEndpoint` / `finishOp`) (R10.01).
    this.flushPendingLockReleases();
    if (this.pendingLaunchSettlements > 0 || this.crossProcessLocks.size > 0) {
      this.closeStoreDeferred = true;
    } else {
      this.store.close();
      this.notifyStoreClosed();
    }
  }

  private flushPendingLockReleases(): void {
    if (this.store.isClosed) return;
    for (const [key, token] of Array.from(this.pendingLockReleases.entries())) {
      if (this.store.releaseEndpointLock(key, process.pid, token)) {
        this.pendingLockReleases.delete(key);
      } else {
        this.handOverOrphanLockToken(key, token);
        this.pendingLockReleases.delete(key);
      }
    }
  }

  private maybeCloseDeferredStore(): void {
    if (!this.closeStoreDeferred || this.store.isClosed) return;
    if (this.pendingLaunchSettlements > 0 || this.crossProcessLocks.size > 0) return;
    this.flushPendingLockReleases();
    this.store.close();
    this.notifyStoreClosed();
  }

  // -- messages from Core ----------------------------------------------------------

  /** A parsed `cli.*` JSON message from Core. Never throws. */
  handle(raw: unknown): void {
    if (this.detached) return;
    const message = parseCoreCliMessage(raw);
    if (!message) {
      const loose = raw as { type?: unknown; opId?: unknown };
      if (loose && loose.type === "cli.op" && typeof loose.opId === "string") this.sendReply(loose.opId, { ok: false, error: { code: "invalid" } });
      else this.log("warn", "dropped an invalid cli message from Core");
      return;
    }
    switch (message.type) {
      case "cli.resync":
        if (message.turnLedger && !this.ledger) {
          const scope = createHash("sha256").update(JSON.stringify(this.scope)).digest("hex");
          this.ledger = new TurnLedger(path.join(this.options.dir, "turn-ledger", scope), (ref, turns) =>
            this.sendJson({ type: "cli.turns", ref, turns, deviceNow: Date.now() }));
        }
        if (message.syncRoundId) {
          if (this.linkSyncRoundId === null) {
            this.linkSyncRoundId = message.syncRoundId;
            this.syncedForRound = false;
            this.syncedAtForLink = null;
          }
          if (this.linkSyncRoundId !== message.syncRoundId) return;
          if (message.batchId) {
            // Each new/retry reconcile batch for this syncRoundId resets completion gating so Core's bounded
            // retry resync receives a fresh `cli.sync.done` once the retry batch finishes (S1.08).
            this.reconcilePagesDoneForRound = false;
            this.cliSyncDoneSentForRound = false;
          }
          const missingOps = message.reconcileOps?.length ? this.reconcileOps(message.reconcileOps, true) : [];
          if (message.batchId) {
            this.sendJson({
              type: "cli.reconcile.page.done",
              syncRoundId: message.syncRoundId,
              batchId: message.batchId,
              ...(missingOps.length ? { missingOps } : {}),
            });
          }
          if (message.hasMore !== true) {
            this.reconcilePagesDoneForRound = true;
            this.maybeSendCliSyncDone();
          }
          return;
        }
        if (message.reconcileOps?.length) this.reconcileOps(message.reconcileOps);
        this.resync();
        return;
      case "cli.op": {
        const allowDuringDrain = (() => {
          if (this.options.canContinueActiveTurn?.() !== true) return false;
          // During update `draining`, allow follow-up approval/question answers and active-turn steers so accepted turns finish cleanly (R09).
          if (message.op === "answer") return true;
          if (message.op === "steer") {
            const ref = (message.args as { ref?: CliSessionRef }).ref;
            if (!ref) return false;
            return this.activeSessionRefs.has(ref) || this.discovery.get(ref)?.state === "running";
          }
          return false;
        })();
        if (!CLI_SYNC_ALLOWED_BRIDGE_OPS.has(message.op) && !allowDuringDrain && this.options.canAcceptNewWork?.() === false) {
          this.sendReply(message.opId, {
            ok: false,
            error: {
              code: "paused",
              message: this.options.canContinueActiveTurn?.() === true
                ? "设备正在更新排空，已拒绝新任务"
                : "设备正在停止后台，已拒绝新任务",
            },
          });
          return;
        }
        if (!this.syncedForRound && !CLI_SYNC_ALLOWED_BRIDGE_OPS.has(message.op)) {
          this.sendReply(message.opId, { ok: false, error: { code: "busy", message: "设备正在同步状态，请稍后重试" } });
          return;
        }
        this.track(this.runOp(message));
        return;
      }
      case "cli.term.open":
        if (!message.observe && this.options.canAcceptNewWork?.() === false) {
          this.sendJson({ type: "cli.term.error", sid: message.sid, code: "paused" });
          return;
        }
        if (!this.syncedForRound && !message.observe) {
          this.sendJson({ type: "cli.term.error", sid: message.sid, code: "busy" });
          return;
        }
        this.track(this.openStream(message));
        return;
      case "cli.term.resize":
        if (!this.syncedForRound || this.options.canAcceptNewWork?.() === false) return;
        this.streams.resize(message.sid, message.cols, message.rows);
        return;
      case "cli.term.credit":
        this.streams.credit(message.sid, message.bytes);
        return;
      case "cli.term.close":
        this.streams.close(message.sid);
        return;
      case "cli.team.config": {
        this.teamConfig = message.config;
        if (this.link_ !== null) this.teamConfigReceivedForLink = true;
        try { writeTeamGuardMode(this.options.dir, this.teamConfig.dispatchMode); } catch { /* best effort */ }
        let leadsChanged = false;
        if (message.config.activeLeadRefs !== undefined) {
          this.activeLeadRefsKnown = true;
          const prev = new Set(this.activeLeadRefs);
          this.activeLeadRefs.clear();
          for (const ref of message.config.activeLeadRefs) this.activeLeadRefs.add(ref);
          if (prev.size !== this.activeLeadRefs.size || [...this.activeLeadRefs].some((ref) => !prev.has(ref))) {
            leadsChanged = true;
          }
        }
        if (message.config.activeWorkerRefs !== undefined) {
          this.activeWorkerRefs.clear();
          for (const ref of message.config.activeWorkerRefs) this.activeWorkerRefs.add(ref);
        }
        if (message.config.activeTeamRuns !== undefined) {
          this.activeTeamRuns = new Set(message.config.activeTeamRuns);
          for (const [workerRef, runId] of this.workerTeamRunByRef) {
            if (!this.activeTeamRuns.has(runId)) this.workerTeamRunByRef.delete(workerRef);
          }
        }
        if (leadsChanged && this.discoveryStarted) {
          this.discovery.reapply();
        }
        if (this.isReadyToFlushTeamCalls()) {
          this.flushQueuedTeamCalls();
        }
        return;
      }
      case "cli.team.result":
        this.onTeamResult(message);
        return;
      case "cli.secret.result":
        this.onSecretResult(message);
        return;
      case "cli.todo.result":
        this.onTodoResult(message);
        return;
      case "cli.memory.result":
        this.onMemoryResult(message);
        return;
      case "cli.kb.result":
        this.onKbResult(message);
        return;
    }
  }

  private onSecretResult(message: Extract<CoreCliMessage, { type: "cli.secret.result" }>): void {
    const entry = this.pendingSecretCalls.get(message.callId);
    if (!entry) return;
    this.pendingSecretCalls.delete(message.callId);
    clearTimeout(entry.timer);
    entry.resolve({
      ok: message.ok,
      ...(message.text !== undefined ? { text: message.text } : {}),
      ...(message.data !== undefined ? { data: message.data } : {}),
      ...(message.error !== undefined ? { error: message.error } : {}),
    });
  }

  private failPendingSecretCalls(error: string): void {
    for (const [callId, entry] of Array.from(this.pendingSecretCalls)) {
      this.pendingSecretCalls.delete(callId);
      clearTimeout(entry.timer);
      entry.resolve({ ok: false, error });
    }
  }

  private onTodoResult(message: Extract<CoreCliMessage, { type: "cli.todo.result" }>): void {
    const entry = this.pendingTodoCalls.get(message.callId);
    if (!entry) return;
    this.pendingTodoCalls.delete(message.callId);
    clearTimeout(entry.timer);
    entry.resolve({
      ok: message.ok,
      ...(message.text !== undefined ? { text: message.text } : {}),
      ...(message.data !== undefined ? { data: message.data } : {}),
      ...(message.error !== undefined ? { error: message.error } : {}),
    });
  }

  private failPendingTodoCalls(error: string): void {
    for (const [callId, entry] of Array.from(this.pendingTodoCalls)) {
      this.pendingTodoCalls.delete(callId);
      clearTimeout(entry.timer);
      entry.resolve({ ok: false, error });
    }
  }

  private onMemoryResult(message: Extract<CoreCliMessage, { type: "cli.memory.result" }>): void {
    const entry = this.pendingMemoryCalls.get(message.callId);
    if (!entry) return;
    this.pendingMemoryCalls.delete(message.callId);
    clearTimeout(entry.timer);
    entry.resolve({
      ok: message.ok,
      ...(message.text !== undefined ? { text: message.text } : {}),
      ...(message.data !== undefined ? { data: message.data } : {}),
      ...(message.error !== undefined ? { error: message.error } : {}),
    });
  }

  private failPendingMemoryCalls(error: string): void {
    for (const [callId, entry] of Array.from(this.pendingMemoryCalls)) {
      this.pendingMemoryCalls.delete(callId);
      clearTimeout(entry.timer);
      entry.resolve({ ok: false, error });
    }
  }

  private onKbResult(message: Extract<CoreCliMessage, { type: "cli.kb.result" }>): void {
    const entry = this.pendingKbCalls.get(message.callId);
    if (!entry) return;
    this.pendingKbCalls.delete(message.callId);
    clearTimeout(entry.timer);
    entry.resolve({
      ok: message.ok,
      ...(message.text !== undefined ? { text: message.text } : {}),
      ...(message.data !== undefined ? { data: message.data } : {}),
      ...(message.error !== undefined ? { error: message.error } : {}),
    });
  }

  private failPendingKbCalls(error: string): void {
    for (const [callId, entry] of Array.from(this.pendingKbCalls)) {
      this.pendingKbCalls.delete(callId);
      clearTimeout(entry.timer);
      entry.resolve({ ok: false, error });
    }
  }

  private supportsTeamCallReceipts(): boolean {
    if (!this.link_ || this.detached) return false;
    // Durable fail-closed `cli_team_call_receipts` shipped with `syncProtocol=2` (migration 116)
    // and is also present on all Cores advertising `crossDevice: true`.
    return this.linkSyncRoundId !== null || this.teamConfig.crossDevice === true;
  }

  private isReadyToFlushTeamCalls(): boolean {
    if (this.detached || !this.link_ || !this.syncedForRound) return false;
    if (this.linkSyncRoundId === null && !this.fullSessionsSentForLink) return false;
    return true;
  }

  private clearTeamRetryTimer(): void {
    if (this.teamRetryTimer) {
      clearTimeout(this.teamRetryTimer);
      this.teamRetryTimer = null;
    }
    this.teamRetryTimerAt = 0;
  }

  private scheduleTeamRetryFlush(targetAt: number): void {
    if (this.detached || !this.link_ || !Number.isFinite(targetAt)) return;
    if (this.teamRetryTimer && this.teamRetryTimerAt <= targetAt) return;
    this.clearTeamRetryTimer();
    const delayMs = Math.max(1, targetAt - this.now());
    this.teamRetryTimerAt = targetAt;
    this.teamRetryTimer = setTimeout(() => {
      this.teamRetryTimer = null;
      this.teamRetryTimerAt = 0;
      this.flushQueuedTeamCalls();
    }, delayMs);
    this.teamRetryTimer.unref?.();
  }

  private onTeamResult(message: Extract<CoreCliMessage, { type: "cli.team.result" }>): void {
    const entry = this.pendingTeamCalls.get(message.callId);
    if (!entry) return;
    // Ignore stale replies from a previous connection/scope or mismatched requestId.
    if (
      entry.linkGen !== this.linkGeneration ||
      entry.scopeEpoch !== this.scopeEpoch ||
      entry.scopeKey !== this.getScopeKey() ||
      (entry.requestId && message.requestId && message.requestId !== entry.requestId)
    ) {
      return;
    }
    this.pendingTeamCalls.delete(message.callId);
    clearTimeout(entry.timer);
    entry.cleanupAbort?.();
    entry.cleanupAbort = undefined;
    this.teamCallQueue.clearSessionInFlight(entry.scopeKey, entry.ref, message.callId);

    // An `ack_lost` receipt verification reply without `requestId` echo cannot prove receipt match.
    if (entry.deliveryState === "ack_lost" && entry.requestId && !message.requestId) {
      this.options.onActivityChange?.();
      entry.resolve(
        buildTeamUnknownResult(
          entry.requestId,
          "Core 回执缺少 requestId 校验，无法确认原操作是否已完成，请运行 `nex status` 或 `nex inbox` 核对，不要盲目重试",
        ),
      );
      this.flushQueuedTeamCalls();
      return;
    }

    const requestId = message.requestId ?? entry.requestId;
    const isCoreRetryable =
      entry.fromQueue &&
      message.ok === false &&
      !message.uncertain &&
      message.status !== "unknown" &&
      message.data?.retryable === true;
    if (
      isCoreRetryable &&
      entry.retryableAttempts < 2 &&
      !this.detached &&
      this.link_ !== null &&
      !entry.signal?.aborted &&
      entry.deadlineAt - this.now() > 400
    ) {
      // Preserve `entry.deliveryState`: a pre-execution `retryable: true` on a replay hop proves
      // only that THIS attempt did not execute; it never proves an earlier `ack_lost` hop was unsent.
      const now = this.now();
      const delayMs = Math.min(entry.retryableAttempts === 0 ? 300 : 800, Math.max(50, entry.deadlineAt - now - 50));
      const notBefore = now + delayMs;
      const requeued = this.teamCallQueue.enqueue({
        seq: entry.seq,
        scopeKey: entry.scopeKey,
        scopeEpoch: entry.scopeEpoch,
        ref: entry.ref,
        command: entry.command,
        args: entry.args,
        payloadBytes: entry.payloadBytes,
        requestId: entry.requestId,
        deliveryState: entry.deliveryState,
        verifiedLiveAtEnqueue: entry.verifiedLiveAtEnqueue,
        terminalLaunchId: entry.terminalLaunchId,
        enqueuedAt: entry.enqueuedAt,
        deadlineAt: entry.deadlineAt,
        notBefore,
        retryableAttempts: entry.retryableAttempts + 1,
        ...(entry.signal ? { signal: entry.signal } : {}),
        resolve: entry.resolve,
      });
      if (requeued.ok) {
        this.scheduleTeamRetryFlush(notBefore);
        this.options.onActivityChange?.();
        return;
      }
    }

    // Never allow an `ack_lost` call to downgrade to ordinary `retryable` or `notSent` when retries
    // exhaust, re-enqueue fails, or Core returns a non-definitive retryable failure.
    if (
      entry.deliveryState === "ack_lost" &&
      message.ok === false &&
      !message.uncertain &&
      message.status !== "unknown" &&
      (message.data?.retryable === true || message.data?.notSent === true)
    ) {
      this.options.onActivityChange?.();
      entry.resolve(
        buildTeamUnknownResult(
          requestId,
          "Core 暂不可用且无法核对原请求收据，结果未知，请运行 `nex status` 或 `nex inbox` 核对，不要盲目重试",
        ),
      );
      this.flushQueuedTeamCalls();
      return;
    }

    // The CLI also retries retryable replies. Do not let it delay an
    // unpinned short-name send across a run transition.
    if (entry.command === "send" && !entry.stageable && !message.ok && message.data?.retryable === true) {
      message = { ...message, data: { ...message.data, retryable: false } };
    }
    if (this.workerCheckpoints && !entry.native && !entry.fromQueue && entry.command === "report" && entry.terminalLaunchId &&
        entry.verifiedLiveAtEnqueue && entry.requestId && entry.requestId === message.requestId &&
        message.ok && !message.uncertain && message.status !== "unknown" && message.data?.outcome === "succeeded" &&
        entry.args.outcome === "succeeded" && entry.args.verdict !== "fail") {
      this.observeWorkerReport(entry.ref, entry.terminalLaunchId, message.data.runId);
    }
    this.options.onActivityChange?.();
    entry.resolve({
      ok: message.ok,
      ...(message.text !== undefined ? { text: message.text } : {}),
      ...(message.data !== undefined ? { data: message.data } : {}),
      ...(message.status !== undefined ? { status: message.status } : {}),
      ...(message.uncertain !== undefined ? { uncertain: message.uncertain } : {}),
      ...(requestId ? { requestId } : {}),
      ...(message.error !== undefined ? { error: message.error } : {}),
    });
    this.flushQueuedTeamCalls();
  }

  /** Handles in-flight `cli.team.call` entries when the Core link drops:
   * - Stageable managed commands sent with confirmed Core receipt support and a stable `requestId`
   *   move to the scoped queue as `ack_lost` (preserving FIFO seq and original deadline) for receipt-backed replay.
   * - All other calls (`start`, `approve`, `stop`, `decide`, `done`, `send --steer`, native, legacy Core without receipts,
   *   missing `requestId`, or full/expired queue) settle immediately as explicit `unknown`. */
  private handleTeamCallsOnLinkLoss(): void {
    const entries = Array.from(this.pendingTeamCalls.values());
    this.pendingTeamCalls.clear();
    this.teamCallQueue.clearAllInFlight();
    if (entries.length === 0) return;

    const currentScopeKey = this.getScopeKey();
    const currentScopeEpoch = this.scopeEpoch;
    const disconnectUnknown = "设备与 Core 断开连接，操作结果未知，请勿重复派发，请运行 `nex status` 或 `nex inbox` 核对状态";

    for (const entry of entries) {
      clearTimeout(entry.timer);
      entry.cleanupAbort?.();
      entry.cleanupAbort = undefined;
      const canReplayViaReceipt =
        !this.detached &&
        !this.stoppingScopes.has(entry.scopeKey) &&
        entry.scopeKey === currentScopeKey &&
        entry.scopeEpoch === currentScopeEpoch &&
        entry.sentWithReceiptSupport &&
        Boolean(entry.requestId) &&
        !entry.signal?.aborted &&
        entry.deadlineAt > this.now();
      if (canReplayViaReceipt) {
        const queued = this.teamCallQueue.enqueue({
          seq: entry.seq,
          scopeKey: entry.scopeKey,
          scopeEpoch: entry.scopeEpoch,
          ref: entry.ref,
          command: entry.command,
          args: entry.args,
          payloadBytes: entry.payloadBytes,
          requestId: entry.requestId,
          deliveryState: "ack_lost",
          verifiedLiveAtEnqueue: entry.verifiedLiveAtEnqueue,
          terminalLaunchId: entry.terminalLaunchId,
          enqueuedAt: entry.enqueuedAt,
          deadlineAt: entry.deadlineAt,
          retryableAttempts: entry.retryableAttempts,
          ...(entry.signal ? { signal: entry.signal } : {}),
          resolve: entry.resolve,
        });
        if (queued.ok) continue;
      }
      entry.resolve(buildTeamUnknownResult(entry.requestId, disconnectUnknown));
    }
    this.options.onActivityChange?.();
  }

  private cancelAllTeamCalls(
    reason: { notSentError: string; unknownError: string; notSentData?: Record<string, unknown> },
    predicate?: { scopeKey?: string; ref?: CliSessionRef },
  ): void {
    let hadPending = false;
    for (const [callId, entry] of Array.from(this.pendingTeamCalls.entries())) {
      if (predicate?.scopeKey && entry.scopeKey !== predicate.scopeKey) continue;
      if (predicate?.ref && entry.ref !== predicate.ref) continue;
      this.pendingTeamCalls.delete(callId);
      clearTimeout(entry.timer);
      entry.cleanupAbort?.();
      entry.cleanupAbort = undefined;
      this.teamCallQueue.clearSessionInFlight(entry.scopeKey, entry.ref, callId);
      hadPending = true;
      entry.resolve(buildTeamUnknownResult(entry.requestId, reason.unknownError));
    }
    if (predicate?.scopeKey && predicate?.ref) {
      this.teamCallQueue.cancelBySession(predicate.scopeKey, predicate.ref, reason);
    } else if (predicate?.scopeKey) {
      this.teamCallQueue.cancelByScope(predicate.scopeKey, reason);
    } else {
      this.teamCallQueue.clearAllInFlight();
      this.teamCallQueue.cancelAll(reason);
    }
    if (this.teamCallQueue.size === 0) this.clearTeamRetryTimer();
    if (hadPending) this.options.onActivityChange?.();
  }

  private flushQueuedTeamCalls(): void {
    if (!this.isReadyToFlushTeamCalls() || this.teamCallQueue.size === 0) return;
    const scopeKey = this.getScopeKey();
    const scopeEpoch = this.scopeEpoch;
    const linkGen = this.linkGeneration;

    this.teamCallQueue.cancelExceptScope(scopeKey, scopeEpoch, {
      notSentError: "账号或设备绑定已变更，暂存请求已取消（未送达）",
      unknownError: "账号或设备绑定已变更，操作结果未知，请运行 `nex status` 或 `nex inbox` 核对状态",
    });

    if (
      this.stoppingScopes.has(scopeKey) ||
      (this.options.canAcceptNewWork?.() === false && this.options.canContinueActiveTurn?.() !== true)
    ) {
      this.clearTeamRetryTimer();
      this.teamCallQueue.cancelAll({
        notSentError: "设备正在停止后台，暂存请求已取消（未送达）",
        unknownError: "设备正在停止后台，操作结果未知，请运行 `nex status` 或 `nex inbox` 核对状态",
      });
      return;
    }

    const draining = this.options.canAcceptNewWork?.() === false && this.options.canContinueActiveTurn?.() === true;
    const now = this.now();
    const blockedSessions = new Set<CliSessionRef>();
    let nextNotBefore = Infinity;

    for (const candidate of this.teamCallQueue.snapshot()) {
      if (
        this.detached ||
        !this.link_ ||
        !this.syncedForRound ||
        this.linkGeneration !== linkGen ||
        this.scopeEpoch !== scopeEpoch ||
        this.getScopeKey() !== scopeKey
      ) {
        break;
      }

      if (candidate.deadlineAt <= now) {
        const taken = this.teamCallQueue.take(candidate.seq);
        if (!taken) continue;
        taken.resolve(
          taken.deliveryState === "ack_lost"
            ? buildTeamUnknownResult(taken.requestId, "等待 Core 重连核对超时，结果未知，请运行 `nex status` 或 `nex inbox` 核对，不要盲目重试")
            : buildTeamNotSentResult(taken.requestId, "等待 Core 重连超时，请求未送达，请稍后重试", { timedOut: true }),
        );
        continue;
      }

      if (candidate.signal?.aborted) {
        const taken = this.teamCallQueue.take(candidate.seq);
        if (!taken) continue;
        taken.resolve(
          taken.deliveryState === "ack_lost"
            ? buildTeamUnknownResult(taken.requestId, "请求已取消，但之前已发出且未收到确认，结果未知，请运行 `nex status` 或 `nex inbox` 核对")
            : buildTeamNotSentResult(taken.requestId, "请求已取消（未送达）", { cancelled: true }),
        );
        continue;
      }

      // Revalidate existing backlog too. A queued worker submission must
      // retain its original hook identity, never acquire a later binding.
      const bound = this.workerLaunches.get(candidate.ref);
      const bindingChanged = bound
        ? bound.launchId !== candidate.terminalLaunchId || bound.bindingId !== candidate.args._teamBinding || !!bound.stoppedStamp
        : candidate.args._teamBinding !== undefined || this.hooks?.hasTeamBinding(candidate.ref);
      if (bindingChanged || !isOfflineStageableTeamCommand(candidate.command, candidate.args, candidate)) {
        const taken = this.teamCallQueue.take(candidate.seq);
        if (taken) taken.resolve(taken.deliveryState === "ack_lost"
          ? buildTeamUnknownResult(taken.requestId, "原协作身份已变更，无法核对原请求，请勿重复提交")
          : buildTeamNotSentResult(taken.requestId, "无法确认原协作指派，暂存请求未送达"));
        continue;
      }
      const localLive = this.isTeamSessionLive(candidate.ref);
      // An old queue entry with no launch proof cannot follow a ref
      // into a newly registered terminal either.
      const launchChanged = this.terminalLaunchIdFor(candidate.ref) !== (candidate.terminalLaunchId ?? null);
      // Trust locally verified owned runtimes/terminals over a transient discovery `stopped` cache
      // on restart; reject if the terminal truly exited or was replaced by a different launch.
      const sessionStopped =
        launchChanged ||
        (candidate.verifiedLiveAtEnqueue
          ? !localLive
          : !localLive && this.discovery.get(candidate.ref)?.state === "stopped");
      if (sessionStopped) {
        const taken = this.teamCallQueue.take(candidate.seq);
        if (!taken) continue;
        taken.resolve(
          taken.deliveryState === "ack_lost"
            ? buildTeamUnknownResult(taken.requestId, "原会话已停止，此前发出的请求结果未知，请运行 `nex status` 或 `nex inbox` 核对")
            : buildTeamNotSentResult(taken.requestId, "原会话已停止，暂存请求已取消（未送达）"),
        );
        continue;
      }

      if (draining && !this.hasActiveTeamOwnershipForDraining(candidate.ref, candidate.command)) {
        const taken = this.teamCallQueue.take(candidate.seq);
        if (!taken) continue;
        taken.resolve(
          taken.deliveryState === "ack_lost"
            ? buildTeamUnknownResult(taken.requestId, "设备正在更新排空，此前发出的请求结果未知，请运行 `nex status` 或 `nex inbox` 核对")
            : buildTeamNotSentResult(taken.requestId, "设备正在更新排空，已拒绝非活跃会话的协作写入", { retryable: true }),
        );
        continue;
      }

      if (candidate.deliveryState === "ack_lost" && (!isTeamBindingId(candidate.requestId) || !this.supportsTeamCallReceipts())) {
        const taken = this.teamCallQueue.take(candidate.seq);
        if (!taken) continue;
        taken.resolve(
          buildTeamUnknownResult(
            taken.requestId,
            "当前 Core 未确认支持幂等收据校验，操作结果未知，请勿重复提交，请运行 `nex status` 或 `nex inbox` 核对状态",
          ),
        );
        continue;
      }

      if (this.teamCallQueue.hasSessionInFlight(scopeKey, candidate.ref) || blockedSessions.has(candidate.ref)) {
        continue;
      }

      if (candidate.notBefore > now) {
        // Hold this session in FIFO order until backoff elapses without blocking other sessions.
        blockedSessions.add(candidate.ref);
        if (candidate.notBefore < nextNotBefore) nextNotBefore = candidate.notBefore;
        continue;
      }

      const taken = this.teamCallQueue.take(candidate.seq);
      if (!taken) continue;
      const sent = this.transmitTeamCall({
        seq: taken.seq,
        scopeKey: taken.scopeKey,
        scopeEpoch: taken.scopeEpoch,
        ref: taken.ref,
        command: taken.command,
        args: taken.args,
        payloadBytes: taken.payloadBytes,
        requestId: taken.requestId,
        native: false,
        stageable: true,
        deliveryState: taken.deliveryState,
        verifiedLiveAtEnqueue: taken.verifiedLiveAtEnqueue,
        terminalLaunchId: taken.terminalLaunchId ?? null,
        enqueuedAt: taken.enqueuedAt,
        deadlineAt: taken.deadlineAt,
        retryableAttempts: taken.retryableAttempts,
        fromQueue: true,
        ...(taken.signal ? { signal: taken.signal } : {}),
        resolve: taken.resolve,
      });
      if (!sent) break;
    }

    if (Number.isFinite(nextNotBefore)) {
      this.scheduleTeamRetryFlush(nextNotBefore);
    }
  }

  private transmitTeamCall(input: {
    seq: number;
    scopeKey: string;
    scopeEpoch: number;
    ref: CliSessionRef;
    command: string;
    args: Record<string, unknown>;
    payloadBytes: number;
    requestId: string | undefined;
    native: boolean;
    stageable: boolean;
    deliveryState: TeamCallDeliveryState;
    verifiedLiveAtEnqueue: boolean;
    terminalLaunchId: string | null;
    enqueuedAt: number;
    deadlineAt: number;
    retryableAttempts: number;
    fromQueue: boolean;
    signal?: AbortSignal;
    resolve: (result: HookTeamResult) => void;
  }): boolean {
    const remainingMs = Math.max(1, input.deadlineAt - this.now());
    // `callId` is strictly a per-hop DCP correlation ID; durable deduplication uses the caller's invariant `requestId` (R09).
    const callId = randomUUID();
    const linkGen = this.linkGeneration;
    const sentWithReceiptSupport = isTeamBindingId(input.requestId) && this.supportsTeamCallReceipts() &&
      isOfflineStageableTeamCommand(input.command, input.args, { native: input.native, deliveryState: "ack_lost" });

    const timer = setTimeout(() => {
      const active = this.pendingTeamCalls.get(callId);
      if (!active) return;
      this.pendingTeamCalls.delete(callId);
      active.cleanupAbort?.();
      active.cleanupAbort = undefined;
      this.teamCallQueue.clearSessionInFlight(active.scopeKey, active.ref, callId);
      this.options.onActivityChange?.();
      const hint = active.requestId
        ? `Core 响应超时，结果未知（requestId: ${active.requestId}），请运行 \`nex status\` 或 \`nex inbox\` 核对，不要盲目重试`
        : "Core 响应超时，请运行 `nex status` 确认状态";
      active.resolve({ ok: false, status: "unknown", uncertain: true, ...(active.requestId ? { requestId: active.requestId } : {}), error: hint });
      this.flushQueuedTeamCalls();
    }, remainingMs);
    timer.unref?.();

    const entry: PendingTeamCall = {
      callId,
      seq: input.seq,
      linkGen,
      scopeKey: input.scopeKey,
      scopeEpoch: input.scopeEpoch,
      ref: input.ref,
      command: input.command,
      args: input.args,
      payloadBytes: input.payloadBytes,
      requestId: input.requestId,
      native: input.native,
      stageable: input.stageable,
      deliveryState: input.deliveryState,
      sentWithReceiptSupport,
      verifiedLiveAtEnqueue: input.verifiedLiveAtEnqueue,
      terminalLaunchId: input.terminalLaunchId,
      enqueuedAt: input.enqueuedAt,
      deadlineAt: input.deadlineAt,
      retryableAttempts: input.retryableAttempts,
      fromQueue: input.fromQueue,
      ...(input.signal ? { signal: input.signal } : {}),
      resolve: input.resolve,
      timer,
    };

    if (input.signal) {
      const onAbort = () => {
        const active = this.pendingTeamCalls.get(callId);
        if (!active) return;
        this.pendingTeamCalls.delete(callId);
        clearTimeout(active.timer);
        active.cleanupAbort = undefined;
        this.teamCallQueue.clearSessionInFlight(active.scopeKey, active.ref, callId);
        this.options.onActivityChange?.();
        active.resolve(
          buildTeamUnknownResult(
            active.requestId,
            "请求已取消，但之前已发出且未收到确认，结果未知，请运行 `nex status` 或 `nex inbox` 核对",
          ),
        );
        this.flushQueuedTeamCalls();
      };
      input.signal.addEventListener("abort", onAbort, { once: true });
      entry.cleanupAbort = () => input.signal!.removeEventListener("abort", onAbort);
    }

    this.pendingTeamCalls.set(callId, entry);
    if (input.fromQueue) {
      this.teamCallQueue.markSessionInFlight(input.scopeKey, input.ref, callId);
    }
    this.options.onActivityChange?.();

    const sent = this.sendJson({
      type: "cli.team.call",
      callId,
      ...(input.requestId ? { requestId: input.requestId } : {}),
      ref: input.ref,
      command: input.command,
      // Preserve the original request key and binding only. Never put
      // executable arguments back on the wire for an ambiguous write.
      args: input.deliveryState === "ack_lost" ? teamReceiptArgs(input.args) : input.args,
      ...(input.native ? { native: true } : {}),
    });

    if (!sent) {
      this.pendingTeamCalls.delete(callId);
      clearTimeout(timer);
      entry.cleanupAbort?.();
      entry.cleanupAbort = undefined;
      this.teamCallQueue.clearSessionInFlight(input.scopeKey, input.ref, callId);
      this.options.onActivityChange?.();
      if (input.stageable) {
        const deliveryState = input.deliveryState;
        const queued = this.teamCallQueue.enqueue({
          seq: input.seq,
          scopeKey: input.scopeKey,
          scopeEpoch: input.scopeEpoch,
          ref: input.ref,
          command: input.command,
          args: input.args,
          payloadBytes: input.payloadBytes,
          requestId: input.requestId,
          deliveryState,
          verifiedLiveAtEnqueue: input.verifiedLiveAtEnqueue,
          terminalLaunchId: input.terminalLaunchId,
          enqueuedAt: input.enqueuedAt,
          deadlineAt: input.deadlineAt,
          retryableAttempts: input.retryableAttempts,
          ...(input.signal ? { signal: input.signal } : {}),
          resolve: input.resolve,
        });
        if (!queued.ok) {
          input.resolve(
            deliveryState === "ack_lost"
              ? buildTeamUnknownResult(input.requestId, "当前电脑未连接到 Core，此前发出的请求结果未知，请运行 `nex status` 或 `nex inbox` 核对状态")
              : buildTeamNotSentResult(input.requestId, "离线暂存队列已满，请求未送达，请稍后重试", { queueFull: true }),
          );
        }
        return false;
      }
      if (isReadOnlyTeamCommand(input.command, input.args)) {
        input.resolve(buildTeamNotSentResult(input.requestId, "当前电脑未连接到 Core", { retryable: true }));
      } else {
        input.resolve(buildTeamNotSentResult(input.requestId, "当前电脑未连接到 Core，命令未发出，请重连后显式重试"));
      }
      return false;
    }
    return true;
  }

  private terminalLaunchIdFor(ref: CliSessionRef): string | null {
    const address = this.addressFor(ref);
    if (!address) return null;
    return this.terminals.get(address)?.launchId ?? null;
  }

  private isTeamSessionLive(ref: CliSessionRef): boolean {
    if (this.nexbotTerminals().has(ref)) return true;
    if (ref.startsWith("pi:") && this.pi.hasManagedSession(ref.slice(3))) return true;
    if (ref.startsWith("agy:") && this.agy.hasManagedSession(ref.slice(4))) return true;
    if (ref.startsWith("zcode:") && this.zcode.hasManagedSession(ref.slice(6))) return true;
    return false;
  }

  /** Recheck both ends on their own device. Core also verifies workbench lineage and workspace. */
  private isMessageSession(ref: CliSessionRef): boolean {
    if (this.resumingWorkers.has(this.scopeRefKey(ref)) || this.workerLaunches.has(ref) || this.hooks?.hasTeamBinding(ref)) return false;
    const row = this.discovery.get(ref);
    if (!row || row.archived || row.sideOf || row.state === "stopped" || this.isWorkerSession(ref)) return false;
    if (row.engine === "pi") return row.sendVia === "rpc" && this.pi.hasManagedSession(row.nativeId);
    if (row.engine === "agy") return row.sendVia === "acp" && this.agy.hasManagedSession(row.nativeId);
    return (row.engine === "claude" || row.engine === "codex") &&
      row.liveIn === "nexbot" && !!row.terminal && this.addressFor(ref) === row.terminal;
  }

  private hasActiveTeamOwnershipForDraining(ref: CliSessionRef, command: string): boolean {
    if (this.activeLeadRefs.has(ref)) return true;
    // Only an already-active lead owning an active/paused run may dispatch `start` during draining.
    if (command === "start") return false;
    if (this.activeWorkerRefs.has(ref)) return true;
    const mappedRun = this.workerTeamRunByRef.get(ref);
    if (mappedRun && (this.activeTeamRuns === null || this.activeTeamRuns.has(mappedRun))) {
      return true;
    }
    for (const info of this.terminals.values()) {
      if (!info.nativeId || !info.teamRun) continue;
      let termRef: CliSessionRef;
      try {
        termRef = cliRef(info.engine, info.nativeId);
      } catch {
        continue;
      }
      if (termRef === ref && (this.activeTeamRuns === null || this.activeTeamRuns.has(info.teamRun))) {
        return true;
      }
    }
    return false;
  }

  private managedProcessInfos(): ManagedProcessInfo[] {
    const out: ManagedProcessInfo[] = [];
    const seen = new Set<number>();
    const add = (pid: number | null | undefined, createTime?: string | null) => {
      if (typeof pid !== "number" || !Number.isInteger(pid) || pid <= 1 || seen.has(pid)) return;
      seen.add(pid);
      out.push(createTime ? { pid, createTime } : { pid });
    };
    for (const info of this.terminals.values()) {
      if (!info.pid) continue;
      let createTime = info.processCreateTime ?? null;
      if (!createTime && info.launchId && !this.store.isClosed) {
        createTime = this.store.provenanceByLaunchId(info.launchId)?.processCreateTime ?? null;
      }
      add(info.pid, createTime);
    }
    for (const pid of this.agy.ownedPids()) {
      const rt = this.runtimeLaunchByPid.get(`agy:${pid}`);
      const createTime = rt && !this.store.isClosed
        ? this.store.provenanceByLaunchId(rt.launchId)?.processCreateTime ?? null
        : null;
      add(pid, createTime);
    }
    for (const pid of this.zcode.ownedPids()) {
      const rt = this.runtimeLaunchByPid.get(`zcode:${pid}`);
      const createTime = rt && !this.store.isClosed
        ? this.store.provenanceByLaunchId(rt.launchId)?.processCreateTime ?? null
        : null;
      add(pid, createTime);
    }
    for (const pid of this.pi.ownedPids()) {
      const rt = this.runtimeLaunchByPid.get(`pi:${pid}`);
      const createTime = rt && !this.store.isClosed
        ? this.store.provenanceByLaunchId(rt.launchId)?.processCreateTime ?? null
        : null;
      add(pid, createTime);
    }
    return out;
  }

  private nativeSessionMembership(): { managedTerminalRefs: Set<CliSessionRef>; workerTerminalRefs: Set<CliSessionRef> } {
    const managedTerminalRefs = new Set<CliSessionRef>();
    const workerTerminalRefs = new Set<CliSessionRef>();
    for (const info of this.terminals.values()) {
      if (info.nativeId) {
        try {
          const ref = cliRef(info.engine, info.nativeId);
          managedTerminalRefs.add(ref);
          if (info.provenOwned && info.teamRun) workerTerminalRefs.add(ref);
        } catch {
          // ignore invalid native id
        }
      }
      if (info.provisionalRef) {
        managedTerminalRefs.add(info.provisionalRef as CliSessionRef);
      }
    }
    return { managedTerminalRefs, workerTerminalRefs };
  }

  private isAwaitingTeamConfigForLink(): boolean {
    if (this.detached || !this.link_) return false;
    // Only syncProtocol=2 (`linkSyncRoundId !== null`) defers `cli.team.config` behind `bound` -> `synced`;
    // legacy v1 links retain immediate fail-closed compatibility.
    if (this.linkSyncRoundId === null) return false;
    if (this.teamConfigReceivedForLink) return false;
    if (!this.syncedForRound) return true;
    const graceMs = Math.max(0, this.options.teamConfigGraceMs ?? DEFAULT_TEAM_CONFIG_GRACE_MS);
    return this.syncedAtForLink !== null && this.now() - this.syncedAtForLink < graceMs;
  }

  private teamSyncNotReadyResult(
    command: string,
    args: Record<string, unknown>,
    requestId: string | undefined,
    awaitingConfig = false,
  ): HookTeamResult {
    const phase = awaitingConfig ? "设备正在同步协作配置" : "设备正在同步状态";
    if (isReadOnlyTeamCommand(command, args)) {
      return buildTeamNotSentResult(requestId, `${phase}，请求未发出，请稍后重试`, { retryable: true });
    }
    return buildTeamNotSentResult(requestId, `${phase}，命令未发出，请同步完成后显式重试`);
  }

  private gateCrossDeviceReady(
    command: string,
    args: Record<string, unknown>,
    kind: "native" | "device",
    requestId: string | undefined,
  ): HookTeamResult | null {
    if (this.detached) {
      return { ok: false, error: "本机控制已停止", ...(requestId ? { requestId } : {}) };
    }
    if (!this.link_) {
      return isReadOnlyTeamCommand(command, args)
        ? buildTeamNotSentResult(requestId, "当前电脑未连接到 Core", { retryable: true })
        : buildTeamNotSentResult(requestId, "当前电脑未连接到 Core，命令未发出，请重连后显式重试");
    }
    const unsupportedError =
      kind === "native"
        ? "Core 尚未启用统一协作能力或版本过旧，暂不支持原生会话协作，请先升级 Core。"
        : "Core 版本过旧，不支持跨设备 `--device`，请先升级 Core。";
    // Authoritative config already arrived for this link and explicitly does not enable `crossDevice`:
    // fail closed immediately without pointless retries.
    if (this.teamConfigReceivedForLink && this.teamConfig.crossDevice !== true) {
      return { ok: false, error: unsupportedError, ...(requestId ? { requestId } : {}) };
    }
    // v2 link still completing handshake (`bound` -> `synced`) or within bounded grace awaiting `cli.team.config`:
    // return explicit not-sent sync state (retryable ONLY for read-only / hook queries, never for mutating writes).
    if (!this.syncedForRound) {
      return this.teamSyncNotReadyResult(command, args, requestId, false);
    }
    if (this.teamConfig.crossDevice !== true) {
      if (this.isAwaitingTeamConfigForLink()) {
        return this.teamSyncNotReadyResult(command, args, requestId, true);
      }
      return { ok: false, error: unsupportedError, ...(requestId ? { requestId } : {}) };
    }
    return null;
  }

  private async handleNativeTeamCall(
    command: string,
    args: Record<string, unknown>,
    caller: NativeCallerEvidence,
    context: { requestId?: string; isTokenValid: () => boolean },
  ): Promise<HookTeamResult> {
    const { requestId, isTokenValid } = context;
    const startLink = this.link_;
    const startScopeEpoch = this.scopeEpoch;
    const isStillValid = (): boolean =>
      !this.detached &&
      startLink !== null &&
      this.link_ === startLink &&
      this.scopeEpoch === startScopeEpoch &&
      isTokenValid();

    if (!this.options.nativeNex) {
      return { ok: false, error: "当前设备未启用原生协作入口", ...(requestId ? { requestId } : {}) };
    }
    if (!isStillValid()) {
      return { ok: false, error: "NexBot 连接或登录状态已变更，请求未发出", ...(requestId ? { requestId } : {}) };
    }
    const gateBefore = this.gateCrossDeviceReady(command, args, "native", requestId);
    if (gateBefore) return gateBefore;

    // Cheap no-active-run short-circuit for UserPromptSubmit pull/pull-ack:
    // avoids full OS process-table scans, AGY/discovery refreshes, and Core RPCs on everyday sessions
    // once the current link has received `activeLeadRefs`. Never used to relax auth when a lead IS active.
    if ((command === "pull" || command === "pull-ack") && this.activeLeadRefsKnown) {
      const hasCodexHint = Boolean(caller.hints?.codexThreadId);
      const hasClaudeHint = Boolean(caller.hints?.claudeSessionId);
      if (hasCodexHint !== hasClaudeHint) {
        const candidateRef =
          caller.source === "codex-hook" && caller.hints?.codexThreadId
            ? cliRef("codex", caller.hints.codexThreadId)
            : caller.source === "claude-hook" && caller.hints?.claudeSessionId
              ? cliRef("claude", caller.hints.claudeSessionId)
              : null;
        if (candidateRef && !this.activeLeadRefs.has(candidateRef)) {
          return command === "pull"
            ? { ok: true, text: "", data: { runId: "", ids: [] }, ...(requestId ? { requestId } : {}) }
            : { ok: true, ...(requestId ? { requestId } : {}) };
        }
      }
    }

    let membership = this.nativeSessionMembership();
    const isManagedSession = (ref: CliSessionRef, row: LocalSession): boolean =>
      membership.managedTerminalRefs.has(ref) ||
      row.liveIn === "nexbot" ||
      (row.engine === "agy" && this.agy.hasManagedSession(row.nativeId)) ||
      (row.engine === "pi" && this.pi.hasManagedSession(row.nativeId)) ||
      // External ZCode Desktop sessions also use `sendVia: "host"`, so distinguish managed
      // ZCode runs strictly by `zcode.hasManagedSession(nativeId)`.
      (row.engine === "zcode" && this.zcode.hasManagedSession(row.nativeId));
    const isWorkerSession = (ref: CliSessionRef): boolean =>
      this.workerRefs.has(ref) || this.activeWorkerRefs.has(ref) || membership.workerTerminalRefs.has(ref);

    const needsAgyRefresh = caller.source === "cli" && !caller.hints?.codexThreadId && !caller.hints?.claudeSessionId;
    const resolved = await resolveNativeCaller(caller, {
      localRows: () => this.discovery.localRows(),
      localRow: (ref) => this.discovery.localRow(ref),
      refreshDiscovery: async () => {
        if (needsAgyRefresh) {
          await Promise.all([
            this.agy.refreshWritersNow().catch(() => {}),
            this.pi.refreshWritersNow().catch(() => {}),
          ]);
        }
        await this.discovery.refresh({ flush: true });
        membership = this.nativeSessionMembership();
      },
      isStillValid,
      isManagedSession,
      isWorkerSession,
      managedProcesses: () => this.managedProcessInfos(),
      codexWriterPid: (home, threadId) => codexWriterPid(home, threadId),
      processTableForPid: (pid) => this.processTableCache.forPid(pid),
    });

    if (!isStillValid()) {
      return { ok: false, error: "NexBot 连接或登录状态已变更，请求未发出", ...(requestId ? { requestId } : {}) };
    }
    const gateAfter = this.gateCrossDeviceReady(command, args, "native", requestId);
    if (gateAfter) return gateAfter;
    if (!resolved.ok) {
      return { ok: false, error: resolved.error, ...(requestId ? { requestId } : {}) };
    }

    return this.callCoreTeam(resolved.ref, command, args, requestId, { native: true });
  }

  private callCoreTeam(
    ref: CliSessionRef,
    command: string,
    args: Record<string, unknown>,
    requestId?: string,
    options?: { native?: boolean; signal?: AbortSignal },
  ): Promise<HookTeamResult> {
    const native = options?.native === true;
    const signal = options?.signal;
    if (this.resumingWorkers.has(this.scopeRefKey(ref))) {
      return Promise.resolve(buildTeamNotSentResult(requestId, "工人会话正在切换任务"));
    }
    if (command === "message") {
      // Only a live, session-bound launch can speak for this ref. No team run is required.
      if (native || !this.isMessageSession(ref)) {
        return Promise.resolve({ ok: false, error: "仅限 NexBot 托管的独立主会话" });
      }
      if (!isAgentMessageRequestId(requestId)) {
        return Promise.resolve({ ok: false, error: "消息请求缺少有效的 requestId" });
      }
      const error = nexMessageArgsError(args);
      if (error) return Promise.resolve({ ok: false, error, requestId });
    }
    if (this.detached) {
      return Promise.resolve({
        ok: false,
        error: "本机控制已停止",
        ...(requestId ? { requestId } : {}),
      });
    }
    const scopeKey = this.getScopeKey();
    const scopeEpoch = this.scopeEpoch;
    if (this.stoppingScopes.has(scopeKey)) {
      return Promise.resolve({
        ok: false,
        error: "设备正在停止后台，已拒绝协作请求",
        ...(requestId ? { requestId } : {}),
      });
    }
    if (native) {
      if ("ref" in args || "native" in args) {
        return Promise.resolve({
          ok: false,
          error: "原生协作调用不允许通过参数传递会话身份",
          ...(requestId ? { requestId } : {}),
        });
      }
      const nativeGate = this.gateCrossDeviceReady(command, args, "native", requestId);
      if (nativeGate) return Promise.resolve(nativeGate);
    }
    if (command === "wake" || ((command === "start" || command === "agents" || command === "models") && args.device !== undefined)) {
      const deviceGate = this.gateCrossDeviceReady(command, args, "device", requestId);
      if (deviceGate) return Promise.resolve(deviceGate);
    }
    const isReadOnlyCommand = isReadOnlyTeamCommand(command, args);
    if (this.options.canAcceptNewWork?.() === false) {
      if (this.options.canContinueActiveTurn?.() === true) {
        // S3.03 (draining): allow read-only queries and mutating writes ONLY from an active lead
        // or active team run participant; reject idle leads & unrelated sessions with retryable error (R09).
        if (!isReadOnlyCommand && !this.hasActiveTeamOwnershipForDraining(ref, command)) {
          return Promise.resolve({
            ok: false,
            error: "设备正在更新排空，已拒绝非活跃会话的协作写入",
            data: { retryable: command !== "send" || isOfflineStageableTeamCommand(command, args, { native }) },
            ...(requestId ? { requestId } : {}),
          });
        }
      } else {
        return Promise.resolve({
          ok: false,
          error: "设备正在停止后台，已拒绝协作请求",
          ...(requestId ? { requestId } : {}),
        });
      }
    }
    if (signal?.aborted) {
      return Promise.resolve(buildTeamNotSentResult(requestId, "请求已取消（未送达）", { cancelled: true }));
    }

    const stageable = isOfflineStageableTeamCommand(command, args, { native });
    const defaultTimeoutMs =
      command === "wake"
        ? 75_000
        : command === "start" && (args.device !== undefined || (typeof args.in === "string" && args.in !== "here" && args.in !== "worktree"))
          ? 120_000
          : DEFAULT_TEAM_CALL_TIMEOUT_MS;
    const timeoutMs = command === "message" && !args.self
      ? MESSAGE_BRIDGE_TIMEOUT_MS
      : Math.max(50, this.options.teamCallTimeoutMs ?? defaultTimeoutMs);
    const now = this.now();
    const deadlineAt = now + timeoutMs;
    const canTransmitNow = this.link_ !== null && this.syncedForRound;
    const mustQueueForOrder = (stageable || (command === "send" && !native && args.mode !== "steer" && args.steer !== true)) &&
      this.teamCallQueue.hasPendingWorkForSession(scopeKey, ref);

    if (!canTransmitNow || mustQueueForOrder) {
      if (!stageable) {
        if (mustQueueForOrder) {
          return Promise.resolve(buildTeamNotSentResult(requestId, "前序协作请求尚未确认，消息未发送，请核对当前指派后重试"));
        }
        if (isReadOnlyCommand) {
          return Promise.resolve(
            buildTeamNotSentResult(
              requestId,
              this.link_ ? "设备正在同步状态，请稍后重试" : "当前电脑未连接到 Core",
              { retryable: true },
            ),
          );
        }
        return Promise.resolve(
          buildTeamNotSentResult(
            requestId,
            this.link_
              ? "设备正在同步状态，命令未发出，请同步完成后显式重试"
              : "当前电脑未连接到 Core，命令未发出，请重连后显式重试",
          ),
        );
      }
      const snap = snapshotTeamArgs(args);
      if (!snap) {
        return Promise.resolve({
          ok: false,
          error: "协作命令参数无效",
          ...(requestId ? { requestId } : {}),
        });
      }
      return new Promise((resolve) => {
        const queued = this.teamCallQueue.enqueue({
          scopeKey,
          scopeEpoch,
          ref,
          command,
          args: snap.args,
          payloadBytes: snap.bytes,
          requestId,
          deliveryState: "not_sent",
          verifiedLiveAtEnqueue: this.isTeamSessionLive(ref),
          terminalLaunchId: this.terminalLaunchIdFor(ref),
          enqueuedAt: now,
          deadlineAt,
          ...(signal ? { signal } : {}),
          resolve,
        });
        if (!queued.ok) {
          if (queued.reason === "aborted") {
            resolve(buildTeamNotSentResult(requestId, "请求已取消（未送达）", { cancelled: true }));
          } else if (queued.reason === "expired") {
            resolve(buildTeamNotSentResult(requestId, "等待 Core 重连超时，请求未送达，请稍后重试", { timedOut: true }));
          } else if (queued.reason === "invalid_args") {
            resolve({ ok: false, error: "协作命令参数无效", ...(requestId ? { requestId } : {}) });
          } else {
            resolve(buildTeamNotSentResult(requestId, "离线暂存队列已满，请求未送达，请稍后重试", { queueFull: true }));
          }
          return;
        }
        if (this.isReadyToFlushTeamCalls()) {
          this.flushQueuedTeamCalls();
        }
      });
    }

    let wireArgs = args;
    let payloadBytes = 0;
    if (stageable) {
      const snap = snapshotTeamArgs(args);
      if (!snap) {
        return Promise.resolve({
          ok: false,
          error: "协作命令参数无效",
          ...(requestId ? { requestId } : {}),
        });
      }
      wireArgs = snap.args;
      payloadBytes = snap.bytes;
    }

    return new Promise((resolve) => {
      this.transmitTeamCall({
        seq: this.teamCallQueue.nextSeq(),
        scopeKey,
        scopeEpoch,
        ref,
        command,
        args: wireArgs,
        payloadBytes,
        requestId,
        native,
        stageable,
        deliveryState: "not_sent",
        verifiedLiveAtEnqueue: this.isTeamSessionLive(ref),
        terminalLaunchId: this.terminalLaunchIdFor(ref),
        enqueuedAt: now,
        deadlineAt,
        retryableAttempts: 0,
        fromQueue: false,
        ...(signal ? { signal } : {}),
        // Independent messages have no team inbox or status entry to consult after a lost reply.
        resolve: command !== "message" ? resolve : (result) => {
          if (!result.uncertain && result.status !== "unknown") return resolve(result);
          resolve(args.self ? { ok: false, requestId, error: "获取通信 ID 失败，请重试" }
            : buildTeamUnknownResult(requestId, MESSAGE_UNKNOWN));
        },
      });
    });
  }

  private callCoreSecret(
    ref: CliSessionRef,
    command: string,
    args: Record<string, unknown>,
    requestId?: string,
  ): Promise<HookTeamResult> {
    if (this.detached || !this.link_) {
      return Promise.resolve({ ok: false, error: "当前电脑未连接到 Core", data: { retryable: true }, ...(requestId ? { requestId } : {}) });
    }
    const callId = randomUUID();
    const waitLong = (command === "request" && args.wait === true) || command === "delete" || (command === "put" && Boolean(args.update || args.itemId));
    const timeoutMs = waitLong ? 550_000 : 60_000;
    return new Promise((resolve) => {
      const timer = setTimeout(() => {
        if (!this.pendingSecretCalls.delete(callId)) return;
        resolve({ ok: false, status: "unknown", uncertain: true, ...(requestId ? { requestId } : {}), error: "密钥请求响应超时" });
      }, timeoutMs);
      timer.unref?.();
      this.pendingSecretCalls.set(callId, { resolve, timer });
      const sent = this.sendJson({ type: "cli.secret.call", callId, ...(requestId ? { requestId } : {}), ref, command, args });
      if (!sent) {
        this.pendingSecretCalls.delete(callId);
        clearTimeout(timer);
        resolve({ ok: false, error: "当前电脑未连接到 Core", data: { retryable: true }, ...(requestId ? { requestId } : {}) });
      }
    });
  }

  private callCoreTodo(
    ref: CliSessionRef,
    command: string,
    args: Record<string, unknown>,
    requestId?: string,
  ): Promise<HookTeamResult> {
    if (this.detached || !this.link_) {
      return Promise.resolve({ ok: false, error: "当前电脑未连接到 Core", data: { retryable: true }, ...(requestId ? { requestId } : {}) });
    }
    const callId = randomUUID();
    const timeoutMs = command === "delete" ? 550_000 : 60_000;
    return new Promise((resolve) => {
      const timer = setTimeout(() => {
        if (!this.pendingTodoCalls.delete(callId)) return;
        resolve({ ok: false, ...(requestId ? { requestId } : {}), error: "待办请求响应超时" });
      }, timeoutMs);
      timer.unref?.();
      this.pendingTodoCalls.set(callId, { resolve, timer });
      const sent = this.sendJson({ type: "cli.todo.call", callId, ...(requestId ? { requestId } : {}), ref, command, args });
      if (!sent) {
        this.pendingTodoCalls.delete(callId);
        clearTimeout(timer);
        resolve({ ok: false, error: "当前电脑未连接到 Core", data: { retryable: true }, ...(requestId ? { requestId } : {}) });
      }
    });
  }

  private callCoreMemory(ref: CliSessionRef, command: string, args: Record<string, unknown>, requestId?: string): Promise<HookTeamResult> {
    if (this.detached || !this.link_) {
      return Promise.resolve({ ok: false, error: "当前电脑未连接到 Core", data: { retryable: true }, ...(requestId ? { requestId } : {}) });
    }
    const callId = randomUUID();
    const timeoutMs = command === "delete" ? 550_000 : 60_000;
    return new Promise((resolve) => {
      const timer = setTimeout(() => {
        if (!this.pendingMemoryCalls.delete(callId)) return;
        resolve({ ok: false, ...(requestId ? { requestId } : {}), error: "记忆请求响应超时" });
      }, timeoutMs);
      timer.unref?.();
      this.pendingMemoryCalls.set(callId, { resolve, timer });
      const sent = this.sendJson({ type: "cli.memory.call", callId, ...(requestId ? { requestId } : {}), ref, command, args });
      if (!sent) {
        this.pendingMemoryCalls.delete(callId);
        clearTimeout(timer);
        resolve({ ok: false, error: "当前电脑未连接到 Core", data: { retryable: true }, ...(requestId ? { requestId } : {}) });
      }
    });
  }

  private callCoreKb(ref: CliSessionRef, command: string, args: Record<string, unknown>, requestId?: string): Promise<HookTeamResult> {
    if (this.detached || !this.link_) {
      return Promise.resolve({ ok: false, error: "当前电脑未连接到 Core", data: { retryable: true }, ...(requestId ? { requestId } : {}) });
    }
    const callId = randomUUID();
    const timeoutMs = command === "delete" ? 550_000 : 60_000;
    return new Promise((resolve) => {
      const timer = setTimeout(() => {
        if (!this.pendingKbCalls.delete(callId)) return;
        resolve({ ok: false, ...(requestId ? { requestId } : {}), error: "知识库请求响应超时" });
      }, timeoutMs);
      timer.unref?.();
      this.pendingKbCalls.set(callId, { resolve, timer });
      const sent = this.sendJson({ type: "cli.kb.call", callId, ...(requestId ? { requestId } : {}), ref, command, args });
      if (!sent) {
        this.pendingKbCalls.delete(callId);
        clearTimeout(timer);
        resolve({ ok: false, error: "当前电脑未连接到 Core", data: { retryable: true }, ...(requestId ? { requestId } : {}) });
      }
    });
  }

  private ensureTeamBinPaths(): TeamBinPaths {
    this.teamBin ??= ensureTeamBin(this.options.dir, this.options.hookNode ?? process.execPath, this.platform);
    return this.teamBin;
  }

  private ensureTeamGuardPaths(): TeamGuardPaths {
    this.teamGuard ??= ensureTeamGuard(
      this.options.dir,
      this.options.hookNode ?? process.execPath,
      this.teamConfig.dispatchMode,
      this.platform,
    );
    return this.teamGuard;
  }

  private isWorkerSession(ref: CliSessionRef): boolean {
    if (this.workerRefs.has(ref) || this.activeWorkerRefs.has(ref) || this.workerTeamRunByRef.has(ref)) return true;
    if (ref.startsWith("pi:") && this.pi.isManagedWorker(ref.slice(3))) return true;
    if (ref.startsWith("agy:") && this.agy.isManagedWorker(ref.slice(4))) return true;
    const addr = this.addressFor(ref);
    return Boolean(addr && this.terminals.get(addr)?.teamRun);
  }

  private async teamSessionEnv(ref: CliSessionRef, isWorker = false, resume?: WorkerResume): Promise<Record<string, string>> {
    const server = await this.ensureHooks();
    if (!resume && ref.startsWith("codex:") && (this.workerLaunches.has(ref) || server?.hasTeamBinding(ref))) {
      throw new OpFailure("conflict", "已绑定工人不能以普通会话身份启动");
    }
    if (!server) return {};
    const { binDir } = this.ensureTeamBinPaths();
    const { guardDir } = this.ensureTeamGuardPaths();
    const worker = isWorker || this.isWorkerSession(ref);
    if (worker) this.workerRefs.add(ref);
    const baseEnv = this.options.env ?? process.env;
    const pathKey = this.platform === "win32"
      ? (Object.keys(baseEnv).find((k) => k.toLowerCase() === "path") ?? "PATH")
      : "PATH";
    const node = this.options.hookNode ?? process.execPath;
    const withBin = prependPath(binDir, baseEnv[pathKey], this.platform);
    return {
      [pathKey]: prependPath(guardDir, withBin, this.platform),
      NEXBOT_HOOK_NODE: node,
      NEX_PIPE: server.pipe,
      ...(server.httpUrl ? { NEX_HTTP: server.httpUrl } : {}),
      NEX_SESSION: server.sessionTokenFor(ref),
      NEX_TEAM_ROLE: worker ? "worker" : "lead",
    };
  }

  /** A binary DCP frame from Core: terminal input. */
  binary(frame: Uint8Array): void {
    if (this.detached || !this.syncedForRound || this.options.canAcceptNewWork?.() === false) return;
    if (!decodeTermFrame(frame)) {
      this.log("warn", "dropped an invalid terminal frame from Core");
      return;
    }
    this.streams.input(frame);
  }

  // -- test and status helpers ---------------------------------------------------------

  /** Sessions as last computed. */
  sessions(): CliSessionWire[] {
    return this.discovery.snapshot();
  }

  /** Scans now and reports the difference at once. */
  refreshSessions(): Promise<void> {
    return this.discovery.refresh({ flush: true });
  }

  streamCount(): number {
    return this.streams.count;
  }

  // -- internals: plumbing --------------------------------------------------------------

  private log(level: "debug" | "info" | "warn" | "error", message: string): void {
    try {
      this.options.log?.(level, message);
    } catch {
      // logging must not break the bridge
    }
  }

  private track<T>(promise: Promise<T>): void {
    const task = promise.catch((error) => this.log("error", `unexpected failure: ${String(error)}`));
    this.tasks.add(task);
    void task.finally(() => this.tasks.delete(task));
  }

  private sendJson(message: DeviceCliMessage): boolean {
    return this.link_?.json(message) ?? false;
  }

  // Receipts survive reconnects and restarts. Only the wire uses the Core's bare opId.
  private scopedOpId(opId: string): string {
    return `${this.getScopeKey()}:op:${opId}`;
  }

  private sendReply(opId: string, reply: StoredReply, epoch = this.scopeEpoch): void {
    // A scope change invalidates the old delivery path, including offline buffering.
    // A dropped link within the same scope does not.
    if (epoch !== this.scopeEpoch || this.detached) return;
    const sent = this.sendJson({
      type: "cli.reply",
      opId,
      ok: reply.ok,
      ...(reply.ok ? { result: reply.result ?? {} } : { error: reply.error as { code: CliErrorCode; message?: string } }),
    });
    if (epoch !== this.scopeEpoch || this.detached) return;
    if (sent) {
      this.pendingReplies.delete(opId);
      return;
    }
    // Never cache a temporary timeout `unknown` for a `start` still running in `lateInflight`:
    // on reconnect `reconcileOps` reports explicit `in_flight` until the real final outcome arrives (S1.08).
    if (this.lateInflight.has(this.scopedOpId(opId))) return;
    if (!this.pendingReplies.has(opId) && this.pendingReplies.size >= 200) {
      const oldest = this.pendingReplies.keys().next().value;
      if (oldest !== undefined) this.pendingReplies.delete(oldest);
    }
    this.pendingReplies.set(opId, reply);
  }

  private flushPendingReplies(): void {
    if (!this.link_ || this.pendingReplies.size === 0) return;
    const epoch = this.scopeEpoch;
    for (const [opId, reply] of Array.from(this.pendingReplies.entries())) {
      if (epoch !== this.scopeEpoch) return;
      const id = this.scopedOpId(opId);
      if (this.inflight.has(id) || this.lateInflight.has(id)) {
        this.pendingReplies.delete(opId);
        continue;
      }
      this.sendReply(opId, reply);
      if (!this.link_) break;
    }
  }

  private reconcileOps(opIds: string[], reportMissing = false): CliReconcileUnknown[] {
    const missing: CliReconcileUnknown[] = [];
    const epoch = this.scopeEpoch;
    for (const opId of opIds) {
      if (epoch !== this.scopeEpoch) break;
      const id = this.scopedOpId(opId);
      if (this.inflight.has(id) || this.lateInflight.has(id)) {
        // Explicitly account for still-executing ops in the batch so Core can verify completeness and settle later (S1.08).
        if (reportMissing) {
          missing.push({ opId, status: "unknown", reason: "in_flight" });
        }
        continue;
      }
      const entry = this.store.isClosed ? null : this.store.opEntry(id);
      if (entry?.state === "done") {
        this.pendingReplies.delete(opId);
        this.sendReply(opId, entry.reply);
      } else if (reportMissing) {
        missing.push({
          opId,
          status: "unknown",
          reason: entry?.state === "running" ? "interrupted_local_record" : "missing_local_record",
        });
      }
    }
    return missing;
  }

  /** Only the exact proven launch may supply evidence to a native reader.
   * The current HookServer credential is intentionally not a source here. */
  private workerLaunch(info?: TerminalInfo): WorkerLaunch | undefined {
    if (!info?.provenOwned || info.engine !== "codex" || !info.nativeId || !info.launchId ||
        info.hcGeneration !== this.hcGeneration || info.scopeKey !== this.getScopeKey()) return;
    const launch = this.workerLaunches.get(cliRef("codex", info.nativeId));
    if (launch?.launchId === info.launchId && !launch.stoppedStamp && launch.runId === info.teamRun) return launch;
  }

  private workerSnapshot(row: CliSessionWire): CliSessionWire {
    if (row.engine !== "codex" || !this.workerLaunches.size || row.writerUnknown || row.archived) return row;
    const ref = cliRef("codex", row.nativeId);
    const launch = this.workerLaunches.get(ref);
    if (!launch) return row;
    if (row.state === "stopped") {
      const file = this.discovery.transcriptFor(ref);
      if (!launch.stoppedStamp || !file || this.observedAddressFor(ref) || row.liveIn || row.sendVia) return row;
      try {
        if (rolloutStamp(file) !== launch.stoppedStamp) return row;
      } catch { return row; }
    } else if (!row.terminal || row.liveIn !== "nexbot" || this.workerLaunch(this.terminals.get(row.terminal)) !== launch) {
      return row;
    }
    return { ...row, teamBindingId: launch.bindingId };
  }

  private publishWorkerSnapshot(launch: WorkerLaunch): void {
    if (!this.link_ || this.detached || this.workerLaunches.get(launch.ref) !== launch) return;
    const row = this.discovery.get(launch.ref);
    if (!row) return;
    const wire = this.workerSnapshot(row);
    if (wire.teamBindingId === launch.bindingId) {
      this.sendJson({ type: "cli.sessions", full: false, upserts: [wire], removes: [], seq: ++this.seq });
    }
  }

  private workerExited(launchId: string, scope: string): void {
    if (this.detached || scope !== this.getScopeKey() || this.store.isClosed || !this.workerLaunches.size) return;
    const launch = [...this.workerLaunches.values()].find(entry => entry.launchId === launchId);
    if (!launch || launch.stoppedStamp) return;
    try {
      const file = this.discovery.transcriptFor(launch.ref);
      const prov = this.store.provenanceByLaunchId(launchId);
      if (!prov?.endedAt || prov.scopeKey !== scope || !file || rolloutIdentity(file) !== launch.fileId ||
          lstatSync(file).size < launch.offset) return;
      const stopped = { ...launch, stoppedStamp: rolloutStamp(file) };
      this.workerCheckpoints?.stopped(scope, stopped);
      this.workerLaunches.set(launch.ref, stopped);
      this.publishWorkerSnapshot(stopped);
    } catch { /* An unverified stop never gets a binding on reconnect. */ }
  }

  private pushSessionTelemetry(ref: CliSessionRef, telemetry: NonNullable<CliSessionWire["telemetry"]>): void {
    if (!this.link_ || this.detached) return;
    const row = this.discovery.get(ref);
    if (!row) return;
    this.sendJson({
      type: "cli.sessions",
      full: false,
      upserts: [{ ...this.workerSnapshot(row), telemetry }],
      removes: [],
      seq: ++this.seq,
    });
  }

  private onDiscovery(diff: SessionsDiff): void {
    const prevActive = this.activeSessionRefs.size;
    if (diff.full && diff.ok) {
      this.activeSessionRefs.clear();
      this.activeManagedSessionRefs.clear();
    }
    if (diff.ok) {
      for (const ref of diff.removes) {
        this.activeSessionRefs.delete(ref);
        this.activeManagedSessionRefs.delete(ref);
      }
    }
    for (const row of diff.upserts) {
      const ref = cliRef(row.engine, row.nativeId);
      const active = row.state === "running" || row.state === "waiting";
      if (active) this.activeSessionRefs.add(ref);
      else this.activeSessionRefs.delete(ref);
      if (active && isNexBotManagedSession(row)) this.activeManagedSessionRefs.add(ref);
      else this.activeManagedSessionRefs.delete(ref);
    }
    if (this.activeSessionRefs.size !== prevActive) this.options.onActivityChange?.();
    if (diff.full && !diff.ok) {
      // Scan encountered errors: never declare an authoritative full snapshot or wipe Core's cached sessions/requests (S1.06).
      this.discoveryDegraded = true;
      this.log("warn", "discovery scan incomplete; preserving Core sessions and scheduling retry");
      if (this.link_) {
        if (diff.upserts.length > 0) {
          const upserts = diff.upserts.map((row) => {
            const telemetry = this.streamObserver.snapshot(cliRef(row.engine, row.nativeId));
            const wire = this.workerSnapshot(row);
            return telemetry ? { ...wire, telemetry } : wire;
          });
          this.sendJson({ type: "cli.sessions", full: false, upserts, removes: [], seq: ++this.seq });
        }
        this.scheduleDiscoveryRetry();
      }
    } else {
      if (diff.ok) {
        this.discoveryDegraded = false;
        this.discoveryRetryAttempt = 0;
        if (this.discoveryRetryTimer) {
          clearTimeout(this.discoveryRetryTimer);
          this.discoveryRetryTimer = null;
        }
      }
      if (this.link_) {
        const upserts = diff.upserts.map((row) => {
          const telemetry = this.streamObserver.snapshot(cliRef(row.engine, row.nativeId));
          const wire = this.workerSnapshot(row);
          return telemetry ? { ...wire, telemetry } : wire;
        });
        this.sendJson({
          type: "cli.sessions",
          full: diff.full && diff.ok,
          upserts,
          removes: diff.ok ? diff.removes : [],
          seq: ++this.seq,
        });
        if (diff.full && diff.ok) {
          this.fullSessionsSentForLink = true;
          this.maybeSendCliSyncDone();
          if (this.linkSyncRoundId === null && this.syncedForRound) {
            this.flushQueuedTeamCalls();
          }
        }
        // An unmarked reply can become final on idle without another byte on disk.
        for (const row of diff.upserts) {
          const watch = this.watches.get(cliRef(row.engine, row.nativeId));
          if (!watch) continue;
          const active = isActive(row);
          if (watch.compact) this.track(this.updateConversation(watch, index => index.state(active)));
          if (watch.app) this.track(watch.app.poll().catch(() => {}));
          else if (active && watch.reader) this.track(watch.reader.poll().catch(() => {}));
        }
      }
    }
    if (this.ledger) for (const row of diff.upserts) {
      const ref = cliRef(row.engine, row.nativeId);
      // Pi files contain abandoned tree branches. Use the same active path as the viewer.
      const file = row.engine === "pi" ? null : this.discovery.transcriptFor(ref);
      const app = row.engine === "pi" ? this.watchSourceFor(ref, row)
        : file ? null : this.discovery.appChatFor(ref) ?? this.discovery.zcodeChatFor(ref);
      if (file || app) this.ledger.offer({ ref, activity: row.lastActivityAt, engine: row.engine,
        ...(file ? { file } : {}), ...(app ? { app } : {}) });
    }
    this.tryClaims();
    this.track(this.startWaitingWatches());
    this.observeTurns(diff);
    this.observeCodexQuestions(diff);
  }

  // An activity timestamp can stay unchanged while the last JSONL line is
  // being flushed. Retry reads only, never the input that caused the change.
  private async refreshCodexQuestions(ref: CliSessionRef, file: string): Promise<boolean> {
    const epoch = this.scopeEpoch;
    for (const delay of [0, 100, 500]) {
      if (delay) await new Promise(resolve => setTimeout(resolve, delay));
      if (this.detached || epoch !== this.scopeEpoch || this.discovery.transcriptFor(ref) !== file) return false;
      if (await this.codexQuestions.check(ref, file)) return true;
    }
    if (epoch === this.scopeEpoch) this.codexQuestionReads.delete(ref);
    return false;
  }

  /** Reads the end of a Codex session file again when the session changed, for questions waiting on the person. */
  private observeCodexQuestions(diff: SessionsDiff): void {
    if (diff.ok) for (const ref of diff.removes) {
      this.codexQuestionReads.delete(ref);
      this.codexQuestions.drop(ref as CliSessionRef);
    }
    const now = Date.now();
    for (const row of diff.upserts) {
      if (row.engine !== "codex" || now - row.lastActivityAt > CODEX_QUESTION_MAX_AGE_MS) continue;
      const ref = cliRef(row.engine, row.nativeId);
      // During reconnect discovery can see the rollout before HC has
      // identified the launch. Do not cache an unbound read in that gap.
      if (this.workerLaunches.has(ref) && !this.workerLaunch(this.terminals.get(row.terminal ?? ""))) continue;
      if (!diff.full && this.codexQuestionReads.get(ref) === row.lastActivityAt && !this.codexQuestions.hasPendingFor(ref)) continue;
      const file = this.discovery.transcriptFor(ref);
      if (!file) continue;
      this.codexQuestionReads.set(ref, row.lastActivityAt);
      this.track(this.refreshCodexQuestions(ref, file));
    }
  }

  // -- internals: turn ends ---------------------------------------------------------------------

  /** Claude API failures can skip both busy and Stop. Check the idle tail independently
   * of the ordinary running-to-idle fallback and of ledger replay.
   * Codex: the session file tells (see `syncCodexTails`). */
  private observeTurns(diff: SessionsDiff): void {
    for (const ref of diff.removes) this.dropObserved(ref);
    const mine = this.nexbotTerminals();
    for (const row of diff.upserts) {
      if (!harnessFor(row.engine)?.features.statusTurnFallback) continue;
      const ref = cliRef(row.engine, row.nativeId);
      // Running for a settings change is not a turn: neither its start nor its end may count as one.
      if (this.settingHolds.has(ref)) continue;
      const before = this.states.get(ref);
      this.states.set(ref, row.state);
      if (row.engine === "claude" && row.state === "idle" && mine.has(ref)) this.track(this.checkClaudeEnd(ref, false));
      if (row.state === "running") this.cancelFallback(ref);
      else if (before === "running" && row.state === "idle" && mine.has(ref)) this.armFallback(ref);
      else if (row.state === "stopped") this.cancelFallback(ref);
    }
    this.syncCodexTails(mine);
  }

  private dropObserved(ref: string): void {
    this.workerReports.delete(ref as CliSessionRef);
    this.states.delete(ref);
    this.cancelFallback(ref);
    this.flushPendingCodexDaemonTurns(ref);
    this.codexTails.get(ref)?.reader.close();
    this.codexTails.delete(ref);
  }

  private clearCodexTailTracking(): void {
    for (const pending of this.pendingCodexDaemonTurns.values()) clearTimeout(pending.timer);
    this.pendingCodexDaemonTurns.clear();
    for (const tail of this.codexTails.values()) tail.reader.close();
    this.codexTails.clear();
  }

  private flushCodexDaemonTurn(key: string): void {
    const pending = this.pendingCodexDaemonTurns.get(key);
    if (!pending) return;
    clearTimeout(pending.timer);
    this.pendingCodexDaemonTurns.delete(key);
    if (!this.detached && pending.scopeEpoch === this.scopeEpoch) {
      this.turns.report(pending.ref, pending.reason, "codex", pending);
    }
  }

  private flushPendingCodexDaemonTurns(ref: string): void {
    for (const [key, pending] of this.pendingCodexDaemonTurns) {
      if (pending.ref === ref) this.flushCodexDaemonTurn(key);
    }
  }

  /** Pin the *currently reporting* turn before replying to the worker.
   * Do not treat the next arbitrary end event, or the tail at done time,
   * as the delivery. It could be a later private interaction. */
  private observeWorkerReport(ref: CliSessionRef, launchId: string, run: unknown): void {
    const owner = this.terminals.get(this.addressFor(ref) ?? "");
    if (!owner?.provenOwned || !owner.workerContext || owner.engine !== "codex" ||
        owner.launchId !== launchId || !owner.teamRun || owner.teamRun !== run) return;
    const file = this.discovery.transcriptFor(ref);
    if (!file) return;
    try {
      const offset = lstatSync(file).size;
      this.workerReports.set(ref, { launchId, file, offset });
    } catch { /* Never fail a report for missing optional recovery evidence. */ }
  }

  private async recordWorkerDelivery(ref: CliSessionRef, turnId: string, endedAt: number): Promise<void> {
    const report = this.workerReports.get(ref);
    const owner = this.terminals.get(this.addressFor(ref) ?? "");
    const epoch = this.scopeEpoch;
    if (!report || !owner?.workerContext || !owner.provenOwned || !owner.nativeId || !owner.teamRun ||
        owner.launchId !== report.launchId || owner.scopeKey !== this.getScopeKey()) return;
    try {
      const [seal, repository] = await Promise.all([
        sealDelivery(report.file, owner.nativeId, owner.cwd, report.offset, turnId, endedAt),
        workerRepository(owner.cwd, undefined, this.options.env),
      ]);
      if (this.detached || this.scopeEpoch !== epoch || this.workerReports.get(ref) !== report ||
          this.discovery.transcriptFor(ref) !== report.file || rolloutStamp(report.file) !== seal.stamp) return;
      this.workerCheckpoints?.save(owner.scopeKey, ref, owner.teamRun, {
        launchId: report.launchId, context: owner.workerContext, turnId, endedAt, repository, ...seal,
      });
    } catch { /* No durable checkpoint on ambiguous or incomplete evidence. */ }
    finally {
      if (this.workerReports.get(ref) === report) this.workerReports.delete(ref);
    }
  }

  private forgetWorkerDelivery(ref: CliSessionRef): void {
    if (!ref.startsWith("codex:")) return;
    this.workerReports.delete(ref);
    this.workerLaunches.delete(ref);
    this.workerCheckpoints?.forget(this.getScopeKey(), ref);
  }

  private reportCodexTurn(ref: CliSessionRef, reason: CliTurnReason, endedAt: number, error?: string, turnId?: string,
    binding?: WorkerLaunch): void {
    // Completion itself does not settle non-blocking questions. Re-read
    // for an actual answer, cancellation or new turn even on a quiet session.
    const file = this.discovery.transcriptFor(ref);
    if (file) this.track(this.refreshCodexQuestions(ref, file));
    const key = JSON.stringify([ref, turnId ?? endedAt]);
    const pending = this.pendingCodexDaemonTurns.get(key);
    if (pending) {
      clearTimeout(pending.timer);
      this.pendingCodexDaemonTurns.delete(key);
      // A plain end marker carries no diagnostic. It must not turn a known
      // daemon failure into success while we wait for rollout details.
      if (reason === "end" && pending.reason === "error") {
        reason = "error";
        error = pending.error;
      }
    }
    if (this.workerReports.has(ref)) {
      if (reason === "end" && turnId) this.track(this.recordWorkerDelivery(ref, turnId, endedAt));
      else this.workerReports.delete(ref);
    }
    this.emittingWorkerTurn = binding;
    try {
      this.turns.report(ref, reason, "codex", { endedAt, error, turnId });
    } finally { this.emittingWorkerTurn = undefined; }
  }

  private handleCodexDaemonTurn(
    ref: CliSessionRef,
    reason: CliTurnReason,
    endedAt: number,
    error?: string,
    turnId?: string,
    hasErrorDetail?: boolean,
  ): void {
    // A re-bound worker uses --no-daemon. A late shared-daemon event
    // cannot be its turn, or consume the real rollout's deduplication id.
    if (this.detached || this.workerLaunches.has(ref) || this.resumingWorkers.has(this.scopeRefKey(ref)) ||
        this.turns.hasReportedTurn(ref, turnId)) return;
    const specificFailure = hasErrorDetail && error && error !== CODEX_TURN_FAILURE;
    const graceMs = this.options.codexDaemonDetailGraceMs ?? 250;
    if (graceMs > 0 && (reason === "end" || (reason === "error" && !specificFailure))) {
      if (!this.codexTails.has(ref)) {
        const mine = this.nexbotTerminals();
        if (mine.has(ref)) this.syncCodexTails(mine);
      }
      const tail = this.codexTails.get(ref);
      if (tail) {
        const key = JSON.stringify([ref, turnId ?? endedAt]);
        const existing = this.pendingCodexDaemonTurns.get(key);
        if (existing) {
          if (reason === "error") {
            existing.reason = reason;
            existing.error = error;
          }
          return;
        }
        if (this.pendingCodexDaemonTurns.size >= 256) {
          const oldest = this.pendingCodexDaemonTurns.keys().next().value;
          if (oldest !== undefined) this.flushCodexDaemonTurn(oldest);
        }
        const timer = setTimeout(() => this.flushCodexDaemonTurn(key), graceMs);
        timer.unref?.();
        this.pendingCodexDaemonTurns.set(key, { ref, reason, endedAt, error, turnId, scopeEpoch: this.scopeEpoch, timer });
        void tail.reader.poll();
        return;
      }
    }
    this.reportCodexTurn(ref, reason, endedAt, error, turnId);
  }

  private recheckCodexTails(): void {
    if (this.detached || !this.link_) return;
    const mine = this.nexbotTerminals();
    this.syncCodexTails(mine);
    for (const [ref, tail] of Array.from(this.codexTails)) {
      if (!mine.has(ref) || tail.scopeEpoch !== this.scopeEpoch) continue;
      this.track(
        tail.reader
          .poll()
          .then(() => (this.codexTails.get(ref) === tail && !this.detached && this.scopeEpoch === tail.scopeEpoch ? tail.reader.page() : null))
          .then((page) => {
            if (page) tail.checkTail(page);
          })
          .catch(() => undefined),
      );
    }
  }

  private cancelFallback(ref: string): void {
    const timer = this.fallbackTimers.get(ref);
    if (timer) clearTimeout(timer);
    this.fallbackTimers.delete(ref);
  }

  private async checkClaudeEnd(ref: CliSessionRef, fallback: boolean): Promise<void> {
    const link = this.link_;
    const file = ref.startsWith("claude:") ? this.discovery.transcriptFor(ref) : null;
    const failure = file ? await latestClaudeFailure(file).catch(() => undefined) : undefined;
    if (!link || link !== this.link_ || this.detached || !this.addressFor(ref)) return;
    const row = this.discovery.get(ref);
    const idle = row && this.settingHolds.has(ref) ? this.discovery.claudeLive(row.nativeId)?.state !== "running" : row?.state === "idle";
    if (!idle || failure === "retrying") return;
    if (failure && failure.endedAt >= this.observeErrorsSince) {
      this.cancelFallback(ref);
      this.turns.report(ref, "error", "claude-error", failure);
    } else if (fallback) this.turns.report(ref, "end", "status");
  }

  private armFallback(ref: CliSessionRef): void {
    if (this.detached || this.fallbackTimers.has(ref)) return;
    const timer = setTimeout(() => {
      this.fallbackTimers.delete(ref);
      this.track(this.checkClaudeEnd(ref, true));
    }, this.options.turnFallbackMs ?? 3000);
    timer.unref?.();
    this.fallbackTimers.set(ref, timer);
  }

  /** Follows the rollout of every Codex session in a nex_bot terminal for its turn ends and aborts. */
  private syncCodexTails(mine: ReadonlyMap<string, string>): void {
    for (const [ref, tail] of Array.from(this.codexTails)) {
      if (mine.has(ref) && tail.scopeEpoch === this.scopeEpoch) continue;
      this.flushPendingCodexDaemonTurns(ref);
      tail.reader.close();
      this.codexTails.delete(ref);
    }
    for (const [ref, address] of mine) {
      const parsed = parseCliRef(ref);
      if (!parsed || !harnessFor(parsed.engine)?.features.transcriptTurnTails) continue;
      const file = this.discovery.transcriptFor(ref);
      if (!file) continue;
      const info = this.terminals.get(address);
      const launchId = info?.launchId;
      const binding = this.workerLaunch(info);
      const existing = this.codexTails.get(ref);
      if (existing && existing.file === file && existing.address === address && existing.launchId === launchId &&
          existing.binding?.bindingId === binding?.bindingId && existing.scopeEpoch === this.scopeEpoch) continue;
      if (existing) {
        existing.reader.close();
        this.codexTails.delete(ref);
      }
      // Use the terminal's real launch time so fast failures before rollout discovery are caught,
      // while restored terminals (`registeredAt === 0`) and resumed sessions never replay old history.
      const observingSince = binding?.since ?? (info && info.registeredAt > 0 ? info.registeredAt : this.observeErrorsSince);
      const belongs = (item: CliItem) => {
        if (this.terminals.get(address)?.launchId !== launchId) return false;
        if (!binding) return true;
        // TranscriptReader maps Codex turn markers and errors to
        // (byte offset * LINE_SEQ_STRIDE + 1..64), including replay pages.
        if (item.ts < binding.since || !item.seq || item.seq <= binding.offset * 64 ||
            this.workerLaunch(this.terminals.get(address))?.bindingId !== binding.bindingId) return false;
        try { return rolloutIdentity(file) === binding.fileId; } catch { return false; }
      };
      const segment = path.basename(file).replace(/\.jsonl$/i, "");
      const tailScopeEpoch = this.scopeEpoch;
      let tailEntry: {
        reader: TranscriptReader;
        file: string;
        address: string;
        launchId?: string | null;
        binding?: WorkerLaunch;
        scopeEpoch: number;
        checkTail: (page: ReaderPage) => void;
      };
      // Recover an unemitted terminal failure within the observation window on startup, format-switch
      // reset, reader rebuild, or reconnect, without attributing a stale failure to a newer turn.
      const checkTail = ({ items }: ReaderPage): void => {
        if (this.detached || this.scopeEpoch !== tailScopeEpoch || this.codexTails.get(ref) !== tailEntry) return;
        let endedTurn: { ts: number; turnId?: string } | null = null;
        for (let i = items.length - 1; i >= 0; i -= 1) {
          const item = items[i]!;
          if (isCodexFailureNotice(item)) {
            const turnId = codexTurnIdFromItem(item, segment);
            if (endedTurn && (endedTurn.turnId || turnId ? endedTurn.turnId !== turnId : endedTurn.ts !== item.ts)) break;
            const endedAt = endedTurn ? endedTurn.ts : item.ts;
            if (endedAt >= observingSince && belongs(item)) {
              this.reportCodexTurn(ref as CliSessionRef, "error", endedAt, item.text, turnId ?? endedTurn?.turnId, binding);
              return;
            }
            break;
          }
          if (item.kind === "turn") {
            if (endedTurn) break;
            if (item.phase !== "ended" || item.ts < observingSince || !belongs(item)) break;
            endedTurn = { ts: item.ts, turnId: codexTurnIdFromItem(item, segment) };
            continue;
          }
          if (item.kind === "user" && !item.queued) break;
        }
        // On reconnect a successful end may have been observed while
        // offline. TurnTracker accepts it only if the original send failed.
        if (binding && endedTurn?.turnId) {
          this.reportCodexTurn(binding.ref, "end", endedTurn.ts, undefined, endedTurn.turnId, binding);
        }
      };
      const reader = new TranscriptReader({
        path: file,
        engine: parsed.engine,
        onReset: checkTail,
        onItems: (items) => {
          if (this.detached || this.scopeEpoch !== tailScopeEpoch || this.codexTails.get(ref) !== tailEntry) return;
          if (items.some(item => item.kind === "user" || (item.kind === "turn" && item.phase === "started"))) {
            this.track(this.refreshCodexQuestions(ref as CliSessionRef, file));
          }
          for (const item of items) {
            // The notice precedes its native end marker. TurnTracker deduplicates
            // by native turnId (or endedAt when absent), even if split across batches.
            if (isCodexFailureNotice(item)) {
              if (belongs(item)) this.reportCodexTurn(ref as CliSessionRef, "error", item.ts, item.text, codexTurnIdFromItem(item, segment), binding);
              continue;
            }
            if (item.kind !== "turn" || item.phase === "started" || !belongs(item)) continue;
            this.reportCodexTurn(
              ref as CliSessionRef,
              item.phase === "aborted" ? "interrupted" : "end",
              item.ts,
              undefined,
              codexTurnIdFromItem(item, segment),
              binding,
            );
          }
        },
        ...(this.options.readerPollMs === undefined ? {} : { pollMs: this.options.readerPollMs }),
      });
      tailEntry = { reader, file, address, scopeEpoch: tailScopeEpoch, checkTail, launchId, binding };
      this.codexTails.set(ref, tailEntry);
      this.track(
        reader.start().then(
          checkTail,
          (error) => {
            this.log("warn", `following ${ref} for turn ends failed: ${String(error)}`);
            if (this.codexTails.get(ref) === tailEntry) this.codexTails.delete(ref);
            reader.close();
          },
        ),
      );
    }
  }

  // -- internals: approval dialogs on the screen ------------------------------------------------

  /** Starts looking at the screens of nex_bot's terminals for dialogs no hook or daemon reported. */
  private armScreens(): void {
    const every = this.options.screenPromptMs ?? 1500;
    if (this.screenTimer || this.detached || every <= 0) return;
    this.screenTimer = setInterval(() => {
      // nothing to look at until herdr-core runs a terminal of ours
      if (this.detached || !this.hc || this.terminals.size === 0) return;
      this.track(this.screens.scan());
    }, every);
    this.screenTimer.unref?.();
  }

  private screenTerminals(): ScreenTerminal[] {
    const out: ScreenTerminal[] = [];
    const scopeKey = this.getScopeKey();
    const hcGeneration = this.hcGeneration;
    for (const info of this.terminals.values()) {
      // Only verified current-scope owned launches may produce interactive screen-approval prompts (P1.06).
      if (!info.provenOwned || !info.launchId || info.scopeKey !== scopeKey || !info.nativeId || !harnessFor(info.engine)?.features.screenPrompts) continue;
      try {
        out.push({
          ref: cliRef(info.engine, info.nativeId),
          engine: info.engine,
          address: info.address,
          instance: info.instance,
          launchId: info.launchId,
          teamBindingId: this.workerLaunch(info)?.bindingId,
          scopeKey,
          hcGeneration,
        });
      } catch {
        // not a session we can show
      }
    }
    return out;
  }

  private async maybeWaiting(terminal: ScreenTerminal): Promise<boolean> {
    // A live Codex terminal can be at a startup menu even when the last turn
    // is idle or done. A newly launched Claude can do the same before its
    // first-run configuration has been saved.
    const row = this.discovery.get(terminal.ref);
    const info = this.terminals.get(terminal.address);
    const recentClaudeLaunch = terminal.engine === "claude" && info?.originSource === "launched" &&
      info.registeredAt > 0 && Date.now() - info.registeredAt < CLAUDE_STARTUP_SCREEN_SCAN_MS;
    if (terminal.engine === "codex" || !row || row.state === "waiting" || recentClaudeLaunch) return true;
    const status = (await this.hc?.get(terminal.address))?.status;
    return (status && typeof status === "object" && "state" in status ? status.state : status) === "blocked";
  }

  private async readPromptScreen({ ref, engine, address, instance }: ScreenTerminal): Promise<string> {
    const hc = this.hc, link = this.link_;
    const connection = hc?.state();
    if (!hc || connection?.status !== "ready") throw new OpFailure("hc_unavailable");
    const [term, screen] = await Promise.all([hc.get(address), hc.read(address, { lines: 0 })]);
    const native = term.labels["nexbot.native"];
    if (this.hc !== hc || hc.state().since !== connection.since || this.link_ !== link ||
        term.state !== "live" || term.address !== address || terminalInstance(term) !== instance ||
        term.labels.nexbot !== "1" || term.labels["nexbot.engine"] !== engine ||
        (native !== PENDING_NATIVE_ID && native !== parseCliRef(ref)?.nativeId)) return "";
    if (engine === "codex" && !screen.complete) throw new OpFailure("busy", CODEX_INPUT_HINTS.unstable);
    return screen.text;
  }

  // -- internals: Claude hooks ------------------------------------------------------------------

  /** The hook listener, started on first use. Null when hooks are off, there is no plugin, or the listener cannot start. */
  private ensureHooks(): Promise<HookServer | null> {
    if (this.detached) return Promise.resolve(null);
    const startEpoch = this.scopeEpoch;
    const startScopeKey = this.getScopeKey();
    if (this.hooks && this.hooks.scopeKey === startScopeKey) return Promise.resolve(this.hooks);
    if (this.hooksStarting && this.hooksStartingEpoch === startEpoch) return this.hooksStarting;
    let pending: Promise<HookServer | null> | null = null;
    pending = (async () => {
      let server: HookServer | null = null;
      try {
        if (this.pluginDir === undefined) {
          const located = this.options.pluginDir === undefined ? locateHookPlugin(this.options.env ? { env: this.options.env } : {}) : this.options.pluginDir;
          // Windows terminals get a copy whose hooks run in PowerShell (see platformPlugin)
          this.pluginDir = located ? platformPlugin(located, this.options.dir, this.platform) : located;
        }
        const hookOpts: HookServerOptions = {
          dir: this.options.dir,
          emit: (message) => this.emitRequestMessage(message),
          turns: this.turns,
          active: () => !this.detached && this.scopeEpoch === startEpoch,
          linked: () => this.isReadyToEmitRequests() && this.scopeEpoch === startEpoch,
          nativeLinked: () => !this.detached && this.link_ !== null && this.scopeEpoch === startEpoch,
          isLive: (ref) => this.scopeEpoch === startEpoch && this.nexbotTerminals().has(ref),
          isTeamLive: (ref) => this.scopeEpoch === startEpoch && this.isTeamSessionLive(ref),
          sessionCwd: (ref) => {
            if (this.scopeEpoch !== startEpoch) return undefined;
            const addr = this.addressFor(ref);
            return (addr ? this.terminals.get(addr)?.cwd : undefined) ?? this.discovery.get(ref)?.cwd;
          },
          allowNexInAsk: () => this.teamConfig.allowNexInAsk,
          teamGuard: () => this.teamConfig.dispatchMode !== "off",
          isWorker: (ref) => this.isWorkerSession(ref),
          teamCall: (ref, command, args, requestId, callOptions) => this.callCoreTeam(ref, command, args, requestId, callOptions),
          nativeCall: (command, args, caller, context) => this.handleNativeTeamCall(command, args, caller, context),
          secretCall: (ref, command, args, requestId) => this.callCoreSecret(ref, command, args, requestId),
          todoCall: (ref, command, args, requestId) => this.callCoreTodo(ref, command, args, requestId),
          memoryCall: (ref, command, args, requestId) => this.callCoreMemory(ref, command, args, requestId),
          kbCall: (ref, command, args, requestId) => this.callCoreKb(ref, command, args, requestId),
          platform: this.platform,
          scopeKey: startScopeKey,
          ...(this.options.hookSocketDir ? { socketDir: this.options.hookSocketDir } : {}),
          ...(this.options.hookTtlMs ? { ttlMs: this.options.hookTtlMs } : {}),
          ...(this.options.now ? { now: this.options.now } : {}),
          log: (level, message) => this.log(level, message),
        };
        server = this.options.createHookServer ? this.options.createHookServer(hookOpts) : new HookServer(hookOpts);
        await server.start();
        if (this.detached || this.scopeEpoch !== startEpoch || this.getScopeKey() !== startScopeKey) {
          await server.close();
          return null;
        }
        this.hooks = server;
        return server;
      } catch (error) {
        if (server) {
          await server.close().catch(() => {});
        }
        this.log("warn", `the Claude hooks are off: ${error instanceof Error ? error.message : String(error)}`);
        return null;
      } finally {
        if (this.hooksStarting === pending) {
          this.hooksStarting = null;
          this.hooksStartingEpoch = -1;
        }
      }
    })();
    this.hooksStarting = pending;
    this.hooksStartingEpoch = startEpoch;
    return pending;
  }

  /** What `planLaunch` needs to hook a Claude terminal of this session; undefined when hooks are unavailable. */
  private async hookLaunch(nativeId: string): Promise<{ pluginDir: string; node: string; pipe: string; token: string } | undefined> {
    const server = await this.ensureHooks();
    if (!server || !this.pluginDir) return undefined;
    const ref = cliRef("claude", nativeId);
    return { pluginDir: this.pluginDir, node: this.options.hookNode ?? process.execPath, pipe: server.pipe, token: server.tokenFor(ref) };
  }

  // -- internals: herdr-core ---------------------------------------------------------------

  private binaryPath(): string | null {
    if (this.options.binary !== undefined) return this.options.binary;
    const found = locateHerdrCore(this.options.env ? { env: this.options.env } : {});
    if (!found) return null;
    return stageHerdrCoreForRuntime(found, { platform: this.platform, env: this.options.env, ...(this.options.homedir ? { homedir: this.options.homedir } : {}) });
  }

  private scopeFor(): HcScope {
    const { endpointHash } = deriveScopeKey(this.scope, this.platform);
    return {
      session: `nexbot-${endpointHash}`,
      socket: hcSocketPath({ hash: endpointHash, dataDir: this.options.dir, platform: this.platform, tmpdir: os.tmpdir() }),
      // a backslash path on Windows: herdr-core derives paths from its own, and forward slashes break them
      binary: (() => {
        const binary = this.binaryPath();
        return binary ? path.resolve(binary) : null;
      })(),
    };
  }

  private wakeEndpointWaiters(): void {
    while (this.endpointWaiters.length > 0 && !this.endpointExclusive) {
      const next = this.endpointWaiters.shift();
      next?.();
    }
  }

  private async acquireEndpointShared(): Promise<() => void> {
    while (this.endpointExclusive) {
      await new Promise<void>((resolve) => { this.endpointWaiters.push(resolve); });
    }
    this.endpointUsers += 1;
    let released = false;
    return () => {
      if (released) return;
      released = true;
      this.endpointUsers = Math.max(0, this.endpointUsers - 1);
      if (this.endpointUsers === 0) this.wakeEndpointWaiters();
    };
  }

  private async withEndpointExclusive<T>(work: () => Promise<T>): Promise<T> {
    while (this.endpointExclusive || this.endpointUsers > 0) {
      await new Promise<void>((resolve) => { this.endpointWaiters.push(resolve); });
    }
    this.endpointExclusive = true;
    try {
      return await work();
    } finally {
      this.endpointExclusive = false;
      this.wakeEndpointWaiters();
    }
  }

  private handOverOrphanLockToken(socketKey: string, token: string): void {
    const orphanKey = `${this.lockDbKey}\0${socketKey}`;
    let bucket = orphanedEndpointLockReleases.get(orphanKey);
    if (!bucket) {
      bucket = new Set();
      orphanedEndpointLockReleases.set(orphanKey, bucket);
    }
    bucket.add(token);
  }

  /**
   * Kernel-serialized cross-process endpoint lock backed by SQLite `BEGIN IMMEDIATE` (P1.04 / R6.01 / R7.02 / R9.01).
   * - Single-instance re-entrant via `this.crossProcessLocks`; strictly exclusive across distinct bridge instances/processes.
   * - Crash-safe: if a holder or reclaimer dies mid-transaction, the OS kernel releases SQLite's write lock and rolls back
   *   immediately; if a holder exits while owning the lock, the next instance atomically takes over inside `BEGIN IMMEDIATE`.
   * - Active locks are NEVER released early on `detach()` timeout; only when the operation's `finally` runs does it release
   *   or hand off its token to `orphanedEndpointLockReleases` (if the store already closed).
   */
  private tryAcquireCrossProcessEndpointLock(socket: string): (() => void) | null {
    const key = socket.toLowerCase();
    const existing = this.crossProcessLocks.get(key);
    if (existing) {
      existing.count += 1;
      let released = false;
      return () => {
        if (released) return;
        released = true;
        existing.count -= 1;
        if (existing.count <= 0) {
          if (this.crossProcessLocks.get(key) === existing) this.crossProcessLocks.delete(key);
          existing.release();
          this.maybeCloseDeferredStore();
        }
      };
    }
    if (this.store.isClosed) return null;
    // 1. Retry any deferred release token belonging to THIS bridge instance before acquiring.
    const pendingReleaseToken = this.pendingLockReleases.get(key);
    if (pendingReleaseToken !== undefined) {
      if (!this.store.releaseEndpointLock(key, process.pid, pendingReleaseToken)) {
        return null;
      }
      this.pendingLockReleases.delete(key);
    }
    // 2. Retry any abandoned token handed over by a PREVIOUSLY DETACHED bridge whose op finished cleanly (R7.02 / R9.01).
    const orphanKey = `${this.lockDbKey}\0${key}`;
    const orphaned = orphanedEndpointLockReleases.get(orphanKey);
    if (orphaned && orphaned.size > 0) {
      for (const abandonedToken of Array.from(orphaned)) {
        if (!this.store.releaseEndpointLock(key, process.pid, abandonedToken)) {
          return null;
        }
        orphaned.delete(abandonedToken);
      }
      if (orphaned.size === 0) orphanedEndpointLockReleases.delete(orphanKey);
    }
    const token = randomUUID();
    const ok = this.store.tryAcquireEndpointLock(key, process.pid, token, isPidAlive);
    if (!ok) return null;
    const rawRelease = () => {
      if (this.store.isClosed) {
        // The operation finally settled AFTER detach() closed this store: hand the finished token over so
        // a rebuilt bridge in this process/dataDir can clear it safely (R9.01).
        this.handOverOrphanLockToken(key, token);
        return;
      }
      if (!this.store.releaseEndpointLock(key, process.pid, token)) {
        if (this.detached) {
          this.handOverOrphanLockToken(key, token);
        } else {
          this.pendingLockReleases.set(key, token);
          this.log("warn", `deferred endpoint lock release for ${key} after SQLite failure`);
        }
      }
    };
    const entry = { count: 1, release: rawRelease };
    this.crossProcessLocks.set(key, entry);
    let released = false;
    return () => {
      if (released) return;
      released = true;
      entry.count -= 1;
      if (entry.count <= 0) {
        if (this.crossProcessLocks.get(key) === entry) this.crossProcessLocks.delete(key);
        entry.release();
        this.maybeCloseDeferredStore();
      }
    };
  }

  private async acquireCrossProcessEndpointLock(socket: string, waitMs = 2000): Promise<(() => void) | null> {
    const deadline = Date.now() + waitMs;
    while (true) {
      const release = this.tryAcquireCrossProcessEndpointLock(socket);
      if (release) return release;
      if (this.detached || Date.now() >= deadline) return null;
      await sleep(25);
    }
  }

  private getHc(holdsCrossLock = false): HcLike | null {
    if (this.hc) return this.hc;
    const scope = this.scopeFor();
    const configured = this.options.hc;
    if (!configured && !scope.binary) return null;
    const releaseCross = holdsCrossLock ? null : this.tryAcquireCrossProcessEndpointLock(scope.socket);
    if (!holdsCrossLock && !releaseCross) {
      // Another instance currently holds the cross-process lock on this endpoint (sweep/replace/launch in progress, P1.04).
      return null;
    }
    try {
      this.hcScope = scope;
      this.hcGeneration += 1;
      if (!this.store.isClosed) {
        this.hcRegisteredGen = this.store.registerHcEndpoint(scope.socket, this.getScopeKey(), scope.session);
      } else {
        this.hcRegisteredGen = null;
      }
      if (typeof configured === "function") this.hc = configured(scope);
      else if (configured) this.hc = configured;
      else {
        this.hc = new HerdrCore({
          binary: scope.binary as string,
          session: scope.session,
          socket: scope.socket,
          // the host's own environment (on macOS the login shell's), not this process's minimal one
          ...(this.options.env ? { env: this.options.env } : {}),
          log: (level, message) => this.log(level, `herdr-core: ${message}`),
        }) as unknown as HcLike;
      }
      this.hcWired = false;
      return this.hc;
    } finally {
      releaseCross?.();
    }
  }

  private acquireHcForCleanup(): { hc: HcLike | null; reason: "ready" | "disabled" | "no_binary" | "lock_busy" } {
    if (this.hc) return { hc: this.hc, reason: "ready" };
    const configured = this.options.hc;
    if (!configured && this.options.binary === null && this.hcScope === null) {
      return { hc: null, reason: "disabled" };
    }
    const scope = this.scopeFor();
    if (!configured && !scope.binary) {
      return { hc: null, reason: "no_binary" };
    }
    const releaseCross = this.tryAcquireCrossProcessEndpointLock(scope.socket);
    if (!releaseCross) {
      return { hc: null, reason: "lock_busy" };
    }
    try {
      const hc = this.getHc(true);
      return hc ? { hc, reason: "ready" } : { hc: null, reason: "no_binary" };
    } finally {
      releaseCross();
    }
  }

  private dropHc(): void {
    const hc = this.hc;
    this.hc = null;
    this.hcRegisteredGen = null;
    this.hcGeneration += 1;
    this.hcWired = false;
    this.warming = null;
    this.hcStatus = "starting";
    try {
      hc?.close();
    } catch {
      // closing a broken connection
    }
  }

  /** The connected herdr-core client, or an OpFailure with the reason. */
  private async requireHc(holdsCrossLock = false): Promise<HcLike> {
    let hc = this.hc;
    if (!hc) {
      const targetEpoch = this.scopeEpoch;
      const targetScopeKey = this.getScopeKey();
      const pendingScope = this.scopeFor();
      if (!this.options.hc && !pendingScope.binary) throw new OpFailure("hc_unavailable");
      const releaseCross = holdsCrossLock ? null : await this.acquireCrossProcessEndpointLock(pendingScope.socket, 2000);
      if (!holdsCrossLock && !releaseCross) {
        throw new OpFailure("hc_unavailable", "终端管理器端点正被其他实例占用，请稍后重试");
      }
      try {
        if (this.detached || this.scopeEpoch !== targetEpoch || this.getScopeKey() !== targetScopeKey) {
          throw new OpFailure("paused", "作用域已切换");
        }
        hc = this.getHc(true);
      } finally {
        releaseCross?.();
      }
    }
    if (!hc) throw new OpFailure("hc_unavailable");
    try {
      await hc.ensureStarted();
    } catch (error) {
      this.hcStatus = "error";
      this.hcError = error instanceof Error ? error.message : String(error);
      const code = hcErrorCode(error);
      throw new OpFailure(code === "unknown" ? "hc_unavailable" : code, CLI_ERROR_TEXT[code === "unknown" ? "hc_unavailable" : code]);
    }
    this.hcStatus = "ready";
    this.hcError = "";
    if (!this.hcWired) this.wireHc(hc);
    return hc;
  }

  private wireHc(hc: HcLike): void {
    this.hcWired = true;
    const boundGen = this.hcGeneration;
    const boundScope = this.getScopeKey();
    hc.on("snapshot", (snapshot) => {
      if (this.hc !== hc || this.hcGeneration !== boundGen || this.getScopeKey() !== boundScope) return;
      this.applyTerminals(snapshot.terminals, boundGen, boundScope);
    });
    hc.on("event", (event) => {
      if (this.hc !== hc || this.hcGeneration !== boundGen || this.getScopeKey() !== boundScope) return;
      if (TERMINAL_CHANGES.has(event.type)) this.scheduleRefresh();
    });
    hc.on("state", (state) => {
      if (this.hc !== hc || this.hcGeneration !== boundGen) return;
      if (state.status !== "ready") this.cancelTerminalGuards();
      if (state.status === "ready") {
        this.hcStatus = "ready";
        this.hcError = "";
      } else if (state.status === "unavailable" || state.status === "incompatible") {
        this.hcStatus = "error";
        this.hcError = state.lastError?.message ?? "";
      }
    });
    void hc.subscribe({ labels: { ...HC_LABELS } }).catch((error) => this.log("warn", `subscribing to terminals failed: ${String(error)}`));
  }

  /** Brings herdr-core up in the background and learns which terminals are ours. */
  private warm(): Promise<void> {
    this.warming ??= (async () => {
      try {
        await this.requireHc();
        await this.refreshTerminals();
        this.sweepOtherHerdrCores();
      } catch (error) {
        this.log("warn", `herdr-core is not ready: ${error instanceof Error ? error.message : String(error)}`);
        this.warming = null;
      }
    })();
    return this.warming;
  }

  private scheduleRefresh(): void {
    if (this.refreshTimer || this.detached) return;
    this.refreshTimer = setTimeout(() => {
      this.refreshTimer = null;
      this.track(this.refreshTerminals());
    }, 50);
    this.refreshTimer.unref?.();
  }

  /** A terminal that is not listed yet may still be registering; look again once its grace is over. */
  private scheduleGraceCheck(ms: number): void {
    if (this.graceTimer || this.detached) return;
    this.graceTimer = setTimeout(() => {
      this.graceTimer = null;
      this.track(this.refreshTerminals());
    }, ms);
    this.graceTimer.unref?.();
  }

  private async refreshTerminals(): Promise<void> {
    if (this.refreshing) {
      this.refreshAgain = true;
      return;
    }
    this.refreshing = true;
    try {
      do {
        this.refreshAgain = false;
        const hc = this.getHc();
        if (!hc || this.detached) return;
        const expectedGen = this.hcGeneration;
        const expectedScope = this.getScopeKey();
        const list = await hc.list({ labels: { ...HC_LABELS } });
        // Discard stale responses from a dropped or previous-scope HC instance (P1.02).
        if (this.hc !== hc || this.hcGeneration !== expectedGen || this.getScopeKey() !== expectedScope) continue;
        this.applyTerminals(list.terminals, expectedGen, expectedScope);
      } while (this.refreshAgain);
    } catch (error) {
      this.log("debug", `listing terminals failed: ${String(error)}`);
    } finally {
      this.refreshing = false;
    }
  }

  /** The live nex_bot terminals herdr-core reports: rebuilds the map, notes the ones that ended. */
  private applyTerminals(terminals: HcTerminal[], expectedGen?: number, expectedScope?: string): void {
    if (this.detached) return;
    const activeScopeKey = this.getScopeKey();
    const activeHcGen = expectedGen ?? this.hcGeneration;
    if (expectedGen !== undefined && expectedGen !== this.hcGeneration) return;
    if (expectedScope !== undefined && expectedScope !== activeScopeKey) return;
    const live = new Set<string>();
    const now = this.now();
    const syntheticPidMode = Boolean(this.options.endProcess && !this.options.readProcessCreateTime);
    for (const terminal of terminals) {
      if (terminal.state !== "live") continue;
      const labels = terminal.labels ?? {};
      if (labels.nexbot !== "1") continue;
      // Ignore terminals explicitly labelled for another scope.
      if (labels["nexbot.scope"] && labels["nexbot.scope"] !== activeScopeKey) continue;
      const engine = labels["nexbot.engine"];
      if (!isCliEngine(engine)) continue;
      live.add(terminal.address);
      const known = this.terminals.get(terminal.address);
      const labelLaunchId = typeof labels["nexbot.launchId"] === "string" && labels["nexbot.launchId"] ? labels["nexbot.launchId"] : null;
      const prov = labelLaunchId ? this.store.provenanceByLaunchId(labelLaunchId) : null;
      // Strictly require complete, backfilled, open launch provenance matching scope, launchId, address, pid, and creation identity (P1.06).
      const provenLaunched =
        prov &&
        prov.originSource === "launched" &&
        prov.endedAt === null &&
        prov.scopeKey === activeScopeKey &&
        labels["nexbot.scope"] === activeScopeKey &&
        labels["nexbot.launchId"] === prov.launchId &&
        Boolean(prov.address) &&
        prov.address === terminal.address &&
        prov.pid !== null &&
        terminal.pid === prov.pid &&
        (Boolean(prov.processCreateTime) || syntheticPidMode)
          ? prov
          : null;
      // Only inherit in-memory metadata from `known` when scope, HC generation, AND launchId match the exact same launch (P1.02).
      const reusableKnown =
        known &&
        known.hcGeneration === activeHcGen &&
        (provenLaunched
          ? known.launchId === provenLaunched.launchId && known.scopeKey === activeScopeKey
          : !known.launchId && known.scopeKey === null && known.engine === engine && known.pid === (terminal.pid ?? null))
          ? known
          : undefined;
      let nativeId: string | null = labels["nexbot.native"] ?? null;
      if (!nativeId || nativeId === PENDING_NATIVE_ID) {
        const provNative = provenLaunched?.nativeId && provenLaunched.nativeId !== PENDING_NATIVE_ID ? provenLaunched.nativeId : null;
        const storedRow = !provenLaunched ? this.store.terminal(terminal.address) : null;
        const storedNative = storedRow && (!storedRow.scopeKey || storedRow.scopeKey === activeScopeKey) && storedRow.nativeId !== PENDING_NATIVE_ID
          ? storedRow.nativeId
          : null;
        nativeId = reusableKnown?.nativeId ?? provNative ?? storedNative ?? null;
      }
      const instance = terminalInstance(terminal);
      const storedTerminal = this.store.terminal(terminal.address);
      const sameTerminal = storedTerminal?.instance === instance && storedTerminal.engine === engine && storedTerminal.nativeId === (nativeId ?? PENDING_NATIVE_ID);
      const termEffort = reusableKnown?.effort ?? (sameTerminal ? storedTerminal?.effort : undefined);
      const termPermissions = reusableKnown?.permissions ?? launchedPermissions(engine, terminal.argv ?? []);
      const termAccountId = reusableKnown?.accountId ?? provenLaunched?.accountId ?? null;
      const info: TerminalInfo = {
        address: terminal.address,
        instance,
        engine,
        nativeId,
        cwd: terminal.cwd,
        registeredAt: reusableKnown?.registeredAt ?? 0,
        seen: true,
        accountId: termAccountId,
        launchId: provenLaunched?.launchId ?? null,
        scopeKey: provenLaunched?.scopeKey ?? null,
        originSource: provenLaunched ? "launched" : "scanned",
        provenOwned: Boolean(provenLaunched),
        provisionalRef: provenLaunched?.provisionalRef ?? reusableKnown?.provisionalRef ?? null,
        pid: terminal.pid ?? reusableKnown?.pid ?? null,
        hcGeneration: activeHcGen,
        ...(termEffort ? { effort: termEffort } : {}),
        ...(termPermissions ? { permissions: termPermissions } : {}),
        ...(labels[FIRST_CODEX_INPUT] === "1" ? { firstCodexInput: reusableKnown?.firstCodexInput ?? { confirmed: false } } : {}),
        ...(reusableKnown?.nativeId === nativeId && reusableKnown?.codexStoppedAt ? { codexStoppedAt: reusableKnown.codexStoppedAt } : {}),
        ...(labels[TEAM_RUN_LABEL] ? { teamRun: labels[TEAM_RUN_LABEL] } : {}),
        ...(reusableKnown?.workerContext ? { workerContext: reusableKnown.workerContext } : {}),
        ...(reusableKnown?.usedAt ? { usedAt: reusableKnown.usedAt } : {}),
        ...(labels[RELAY_LABEL] ? { relay: labels[RELAY_LABEL] } : {}),
      };
      this.lostTerminals.delete(terminal.address);
      const launch = this.workerLaunch(info);
      if (launch) info.workerContext = launch.context;
      this.terminals.set(terminal.address, info);
      if (nativeId && terminal.labels[TEAM_RUN_LABEL]) {
        this.workerRefs.add(cliRef(engine, nativeId));
      }
      if (!provenLaunched) {
        // Scanned/legacy/unverified terminals remain read-only and never overwrite launched provenance.
        this.store.upsertScannedTerminal({
          address: terminal.address,
          engine,
          nativeId: nativeId ?? PENDING_NATIVE_ID,
          cwd: terminal.cwd,
          pid: terminal.pid,
        });
      }
    }
    for (const [address, info] of Array.from(this.terminals)) {
      if (live.has(address)) continue;
      if (!info.seen && now - info.registeredAt < REGISTER_GRACE_MS) {
        this.scheduleGraceCheck(REGISTER_GRACE_MS - (now - info.registeredAt) + 50);
        continue;
      }
      this.rememberLostTerminal(info);
      this.terminals.delete(address);
      if (info.nativeId) {
        try {
          const endedRef = cliRef(info.engine, info.nativeId);
          this.cancelAllTeamCalls(
            {
              notSentError: "原会话已停止，暂存请求已取消（未送达）",
              unknownError: "原会话已停止，此前发出的请求结果未知，请运行 `nex status` 或 `nex inbox` 核对",
            },
            { scopeKey: activeScopeKey, ref: endedRef },
          );
        } catch {
          // ignore non-session native id
        }
      }
      if (info.launchId) {
        this.finalizeVanishedProvenance(address, info.launchId, activeScopeKey);
      }
    }
    // Only close DB provenance rows belonging to THIS active scope AFTER verifying tree exit (P1.01 / P1.02).
    // Even if another launch reused `prov.address`, verify the superseded `prov.launchId` independently.
    for (const prov of this.store.openProvenanceForScope(activeScopeKey)) {
      if (!prov.address) continue;
      const liveAtAddr = this.terminals.get(prov.address);
      if (!live.has(prov.address) || !liveAtAddr || liveAtAddr.launchId !== prov.launchId) {
        this.finalizeVanishedProvenance(prov.address, prov.launchId, activeScopeKey);
      }
    }
    this.discovery.reapply({ flush: true });
    this.tryClaims();
    this.scheduleStaleSweep();
  }

  /**
   * Read-only tree-exit check before closing a vanished terminal's `launch_provenance` (P1.01):
   * if HC stopped listing the root terminal while descendants or its process group remain alive,
   * provenance stays OPEN so `stopAllOwned()` still reports it as `unverified`.
   */
  private async confirmVanishedTreeExited(pid: number | null, expectedCreateTime: string | null): Promise<"exited" | "alive_or_unverified"> {
    if (this.options.verifyProcessTreeExited) {
      if (!pid || !Number.isInteger(pid) || pid <= 1) return "alive_or_unverified";
      return this.options.verifyProcessTreeExited(pid, expectedCreateTime).catch(() => "alive_or_unverified");
    }
    // Pure FakeHc test seam with synthetic PIDs and no OS createTime reader has no real OS process table.
    if (this.options.endProcess && !this.options.readProcessCreateTime) return "exited";
    if (!pid || !Number.isInteger(pid) || pid <= 1) return "alive_or_unverified";
    return verifyProcessTreeExited(pid, { platform: this.platform, expectedCreateTime }).catch(() => "alive_or_unverified");
  }

  private async confirmAndFinalizeVanished(
    address: string,
    launchId: string | null,
    scopeKey: string,
    exitCode?: number | null,
  ): Promise<"exited" | "alive_or_unverified"> {
    if (!launchId || this.store.isClosed) return "exited";
    const prov = this.store.provenanceByLaunchId(launchId);
    if (!prov || prov.endedAt !== null || prov.scopeKey !== scopeKey) return "exited";
    const state = await this.confirmVanishedTreeExited(prov.pid, prov.processCreateTime);
    if (state === "exited" && !this.store.isClosed) {
      this.store.endTerminal(address, exitCode ?? null, { launchId, scopeKey });
      this.workerExited(launchId, scopeKey);
    }
    return state;
  }

  private finalizeVanishedProvenance(address: string, launchId: string, scopeKey: string, exitCode?: number | null): void {
    const prov = this.store.isClosed ? null : this.store.provenanceByLaunchId(launchId);
    if (!prov || prov.endedAt !== null || prov.scopeKey !== scopeKey) return;
    if (this.options.endProcess && !this.options.readProcessCreateTime && !this.options.verifyProcessTreeExited) {
      this.store.endTerminal(address, exitCode ?? null, { launchId, scopeKey });
      this.workerExited(launchId, scopeKey);
      return;
    }
    this.track(this.confirmAndFinalizeVanished(address, launchId, scopeKey, exitCode));
  }

  /** Writable / managed terminals verified as launched by THIS authenticated scope (P1.06). */
  private nexbotTerminals(): Map<string, string> {
    const map = new Map<string, string>();
    for (const info of this.terminals.values()) {
      if (!info.provenOwned) continue;
      if (info.nativeId) {
        try {
          map.set(cliRef(info.engine, info.nativeId), info.address);
        } catch {
          // a native id that is no valid ref is not a session we can show
        }
      }
      if (info.provisionalRef) {
        map.set(info.provisionalRef, info.address);
      }
    }
    return map;
  }

  /** All observed live terminals (including read-only scanned/legacy ones), used only for display & conflict checks. */
  private observedTerminals(): Map<string, string> {
    const map = new Map<string, string>();
    for (const info of this.terminals.values()) {
      if (info.nativeId) {
        try {
          map.set(cliRef(info.engine, info.nativeId), info.address);
        } catch {
          // ignore
        }
      }
      if (info.provisionalRef) {
        map.set(info.provisionalRef, info.address);
      }
    }
    return map;
  }

  private addressFor(ref: string): string | null {
    return this.nexbotTerminals().get(ref) ?? null;
  }

  private rememberLostTerminal(owner: TerminalInfo): void {
    if (!owner.nativeId || owner.teamRun || this.streams.hasWriter(owner.address) ||
        (owner.engine !== "codex" && owner.engine !== "claude")) return;
    const ref = cliRef(owner.engine, owner.nativeId);
    const row = this.discovery.get(ref);
    if (!row || row.archived || row.state === "waiting" || row.waitingFor || this.hooks?.pendingFor(ref) ||
        this.screens.hasPendingFor(ref) || this.codexQuestions.hasPendingFor(ref)) return;
    const at = Date.now();
    for (const [key, lost] of this.lostTerminals) {
      if (at - lost.at > 60_000 || (lost.owner.nativeId === owner.nativeId && lost.owner.engine === owner.engine)) this.lostTerminals.delete(key);
    }
    this.lostTerminals.set(owner.address, { owner, at });
  }

  private observedAddressFor(ref: string): string | null {
    return this.observedTerminals().get(ref) ?? null;
  }

  /** Resolves a terminal's accountId strictly from current in-memory info or scoped `launch_provenance` (never unscoped `terminals`, P1.02). */
  private accountIdForTerminal(address: string, ref?: string): string | null {
    const info = this.terminals.get(address);
    if (info?.accountId) return info.accountId;
    if (!this.store.isClosed) {
      const prov = info?.launchId
        ? this.store.provenanceByLaunchId(info.launchId)
        : this.store.provenanceByAddress(address, this.getScopeKey());
      if (prov?.accountId) return prov.accountId;
    }
    return ref ? this.store.getSessionAccount(ref) : null;
  }

  private terminalEnded(
    address: string,
    exitCode: number | undefined,
    launchId?: string | null,
    scopeKey?: string,
    expectedScopeEpoch?: number,
    expectedHcGen?: number,
  ): void {
    const effectiveScopeKey = scopeKey ?? this.getScopeKey();
    const sameEpoch = expectedScopeEpoch === undefined || expectedScopeEpoch === this.scopeEpoch;
    const sameGen = expectedHcGen === undefined || expectedHcGen === this.hcGeneration;
    const info = sameEpoch && sameGen ? this.terminals.get(address) : undefined;
    const targetLaunchId = launchId ?? info?.launchId ?? null;
    if (!this.store.isClosed) {
      this.store.endTerminal(address, exitCode ?? null, { launchId: targetLaunchId, scopeKey: effectiveScopeKey });
      if (targetLaunchId) this.workerExited(targetLaunchId, effectiveScopeKey);
    }
    // Only delete from the live map when the entry still belongs to the exact same launch, HC generation, and scope epoch (P1.02).
    if (sameEpoch && sameGen && info && (!targetLaunchId || info.launchId === targetLaunchId)) {
      if (exitCode) this.rememberLostTerminal(info);
      else this.lostTerminals.delete(address);
      this.terminals.delete(address);
      if (info.nativeId) {
        try {
          const endedRef = cliRef(info.engine, info.nativeId);
          this.cancelAllTeamCalls(
            {
              notSentError: "原会话已停止，暂存请求已取消（未送达）",
              unknownError: "原会话已停止，此前发出的请求结果未知，请运行 `nex status` 或 `nex inbox` 核对",
            },
            { scopeKey: effectiveScopeKey, ref: endedRef },
          );
        } catch {
          // ignore non-session native id
        }
      }
      this.discovery.reapply({ flush: true });
      this.scheduleRefresh();
    }
  }

  // -- internals: Codex session matching (plan 3.5) -------------------------------------------

  private tryClaims(): void {
    if (this.pending.length === 0) return;
    const now = this.now();
    const activeScopeKey = this.getScopeKey();
    const limit = this.options.codexClaimMs ?? 10 * 60_000;
    const mapped = new Set(this.observedTerminals().keys());
    const rows = this.discovery.snapshot().filter((row) => row.engine === "codex");
    let changed = false;
    for (const claim of [...this.pending].sort((a, b) => a.launchedAt - b.launchedAt)) {
      // Drop stale claims belonging to an earlier scope or HC generation (P1.02).
      if (claim.scopeKey !== activeScopeKey || claim.hcGeneration !== this.hcGeneration || !this.terminals.has(claim.address)) {
        this.removePending(claim, null);
        continue;
      }
      if (now - claim.launchedAt > limit) {
        this.removePending(claim, null);
        continue;
      }
      const cwd = normalizeDir(claim.cwd, this.platform);
      const candidates = rows
        .filter((row) => {
          const ref = cliRef("codex", row.nativeId);
          if (mapped.has(ref) || claim.known.has(ref)) return false;
          if (row.liveIn === "desktop" || row.liveIn === "nexbot") return false;
          if (row.lastActivityAt < claim.launchedAt - 2000) return false;
          return normalizeDir(row.cwd, this.platform) === cwd;
        })
        .sort((a, b) => a.lastActivityAt - b.lastActivityAt);
      const chosen = candidates[0];
      if (!chosen) continue;
      const ref = cliRef("codex", chosen.nativeId);
      const info = this.terminals.get(claim.address);
      if (!info || info.launchId !== claim.launchId) {
        this.removePending(claim, null);
        continue;
      }
      info.nativeId = chosen.nativeId;
      this.store.setNativeId(claim.address, chosen.nativeId, { launchId: claim.launchId, scopeKey: claim.scopeKey });
      mapped.add(ref);
      this.removePending(claim, ref);
      changed = true;
    }
    if (changed) this.discovery.reapply({ flush: true });
  }

  private removePending(claim: PendingClaim, ref: CliSessionRef | null): void {
    const index = this.pending.indexOf(claim);
    if (index >= 0) this.pending.splice(index, 1);
    claim.waiter?.(ref);
  }

  private waitClaim(claim: PendingClaim, ms: number): Promise<CliSessionRef | null> {
    return new Promise((resolve) => {
      const timer = setTimeout(() => {
        claim.waiter = undefined;
        resolve(null);
      }, Math.max(0, ms));
      timer.unref?.();
      claim.waiter = (ref) => {
        clearTimeout(timer);
        claim.waiter = undefined;
        resolve(ref);
      };
      this.tryClaims();
      if (!this.pending.includes(claim)) {
        // claimed (or dropped) during the first look; the waiter ran already
      }
    });
  }

  // -- internals: watching transcripts -----------------------------------------------------------

  private closeWatch(watch: Watch): void {
    // close() invalidates unfinished reads; that generation bump isn't a transcript rewind.
    const epoch = this.watchEpoch(watch.ref);
    const previous = this.transcriptEpochs.get(watch.ref);
    const file = watch.starting ? previous?.file : watch.reader?.checkpoint;
    this.transcriptEpochs.delete(watch.ref);
    this.transcriptEpochs.set(watch.ref, { epoch, file, persisted: watch.app?.diff.checkpoint });
    if (this.transcriptEpochs.size > MAX_SESSIONS) this.transcriptEpochs.delete(this.transcriptEpochs.keys().next().value!);
    watch.subscription++;
    watch.compact?.index.close();
    watch.compact = undefined;
    watch.reader?.close();
    if (watch.app?.timer) clearInterval(watch.app.timer);
    watch.app?.close?.();
    watch.app = undefined;
  }

  private closeWatches(): void {
    for (const watch of this.watches.values()) this.closeWatch(watch);
    this.watches.clear();
  }

  private sendItems(
    ref: CliSessionRef,
    items: CliItem[],
    options: { epoch?: number; removeIds?: string[]; reset?: boolean; more?: boolean; view?: "conversation" } = {},
  ): void {
    if (!this.link_) return;
    const messages: CliItem[][] = [];
    let batch: CliItem[] = [];
    let bytes = 0;
    for (const item of items) {
      const size = Buffer.byteLength(JSON.stringify(item)) + 1;
      if (batch.length > 0 && (batch.length >= MAX_ITEMS_PER_MESSAGE || bytes + size > ITEMS_MESSAGE_BYTES)) {
        messages.push(batch);
        batch = [];
        bytes = 0;
      }
      batch.push(item);
      bytes += size;
    }
    if (batch.length > 0 || options.reset) messages.push(batch);
    while (messages.length * MAX_ITEMS_PER_MESSAGE < (options.removeIds?.length ?? 0)) messages.push([]);
    messages.forEach((chunk, index) => {
      const removeIds = options.removeIds?.slice(index * MAX_ITEMS_PER_MESSAGE, (index + 1) * MAX_ITEMS_PER_MESSAGE);
      this.sendJson({
        type: "cli.items",
        ref,
        items: chunk,
        ...(options.view ? { view: options.view } : {}),
        ...(options.epoch !== undefined ? { epoch: options.epoch } : {}),
        ...(removeIds?.length ? { removeIds } : {}),
        ...(options.reset && index === 0 ? { reset: true } : {}),
        ...(options.reset && index + 1 < messages.length ? { continues: true } : {}),
        ...(options.more && index === 0 ? { more: true } : {}),
      });
    });
  }

  private async resetWatch(watch: Watch, page: ReaderPage, epoch: number, subscription = watch.subscription): Promise<void> {
    const current = () => this.watches.get(watch.ref) === watch && watch.subscription === subscription && this.watchEpoch(watch.ref) === epoch;
    if (!current()) return;
    if (watch.view !== "conversation") this.sendItems(watch.ref, page.items, { epoch, reset: true, more: page.more });
    if (!watch.view) return;
    if (!watch.compact || watch.compact.epoch !== epoch) {
      watch.compact?.index.close();
      const source = watch.reader ? { reader: watch.reader } : watch.app ? conversationSource(watch.engine, watch.app.page) : null;
      if (!source) {
        this.sendItems(watch.ref, [], { view: "conversation", epoch, reset: true });
        return;
      }
      const index = new ConversationIndex(source, isActive(this.discovery.get(watch.ref)), { streamThinking: watch.engine !== "claude" && watch.engine !== "codex" });
      watch.compact = { epoch, index, ready: index.load(watch.app ? page : undefined) };
    }
    const compact = watch.compact;
    await compact.ready;
    if (!current() || watch.compact !== compact) return;
    const snapshot = compact.index.snapshot();
    this.sendItems(watch.ref, snapshot.items, { view: "conversation", epoch, reset: true, more: snapshot.more });
  }

  /** Serialize updates behind the initial projection (including long backward
   * reads). An old generation/closed subscription must never publish into a new one. */
  private updateConversation(watch: Watch, update: (index: ConversationIndex) => ConversationDelta | Promise<ConversationDelta>): Promise<void> {
    const compact = watch.compact;
    if (!compact) return Promise.resolve();
    const current = () => this.watches.get(watch.ref) === watch && watch.compact === compact && this.watchEpoch(watch.ref) === compact.epoch;
    const run = compact.ready.then(async () => {
      if (!current()) return;
      const delta = await update(compact.index);
      if (current()) this.sendItems(watch.ref, delta.items, { view: "conversation", epoch: compact.epoch, removeIds: delta.removeIds });
    });
    compact.ready = run.catch(() => {});
    return run;
  }

  /** Poll once for both views. The legacy stream still uses exactly its raw
   * PAGE_SIZE window; the local turn index can seek further behind that page. */
  private async startAppWatch(watch: Watch, source: HarnessWatchSource): Promise<void> {
    const hasOverlays = watch.engine === "pi" || watch.engine === "agy" || watch.engine === "zcode";
    const previous = this.transcriptEpochs.get(watch.ref);
    const checkpoint = previous?.epoch === watch.initialEpoch ? previous.persisted : undefined;
    let marker: string | undefined, polling: Promise<void> | undefined;
    const state: NonNullable<Watch["app"]> = {
      ...chatPages(source), timer: null, diff: new SessionStreamDiff({ hasOverlays, initialEpoch: watch.initialEpoch, checkpoint }),
      poll: () => polling ??= refresh().finally(() => { polling = undefined; }),
    };
    const current = () => watch.app === state && this.watches.get(watch.ref) === watch;
    const refresh = async () => {
      const subscription = watch.subscription;
      const next = await source.db.marker(source.chat.threadId);
      if (!current() || marker === next) return;
      const page = await state.page({ limit: PAGE_SIZE });
      if (!current()) return;
      state.latest = page;
      const update = state.diff.advance(page.items, page.more);
      if (update?.reset && watch.compact?.epoch !== update.epoch) {
        await this.resetWatch(watch, page, update.epoch, subscription);
      } else {
        if (update && watch.view !== "conversation" && watch.subscription === subscription) this.sendItems(watch.ref, update.items, update);
        if (watch.compact) await this.updateConversation(watch, index => index.refresh(page));
      }
      marker = next;
    };
    watch.app = state;
    const starting = state.poll();
    watch.starting = starting;
    try {
      await starting;
      if (!current()) return;
      state.timer = setInterval(() => {
        if (!polling) this.track(state.poll().catch(error => this.log("debug", `reading the App chat failed: ${String(error)}`)));
      }, this.options.readerPollMs ?? 1000);
      state.timer.unref?.();
    } catch (error) {
      if (current()) {
        state.close?.();
        watch.app = undefined;
        watch.compact?.index.close();
        watch.compact = undefined;
      }
      throw error;
    } finally {
      watch.starting = undefined;
    }
  }

  private watchSourceFor(ref: CliSessionRef, row: CliSessionWire): HarnessWatchSource | null {
    return this.driver(row.engine)?.watchSource?.(ref, row) ?? null;
  }

  private async startWatch(watch: Watch): Promise<void> {
    if (watch.reader || watch.app || this.watches.get(watch.ref) !== watch) return;
    const subscription = watch.subscription;
    const row = this.discovery.get(watch.ref);
    const driver = this.driver(watch.engine);
    if (row && driver?.read && driver.watchSource) {
      const source = driver.watchSource(watch.ref, row);
      if (source) {
        await this.startAppWatch(watch, source);
        return;
      }
    }
    const file = this.discovery.transcriptFor(watch.ref);
    if (!file) {
      const source = row ? this.watchSourceFor(watch.ref, row) : null;
      if (source) await this.startAppWatch(watch, source);
      return;
    }
    const current = () => this.watches.get(watch.ref) === watch && watch.reader === reader;
    const reader = new TranscriptReader({
      path: file,
      engine: watch.engine,
      initialEpoch: watch.initialEpoch,
      onItems: (items, epoch) => {
        if (!current()) return;
        if (watch.view !== "conversation") this.sendItems(watch.ref, items, { epoch });
        const compact = watch.compact;
        if (compact?.epoch !== epoch) return;
        // A single disk append can require many 200-item raw wire frames.
        // Project it once, including any final tool results in the same burst.
        if (compact.pending) compact.pending.push(...items);
        else {
          compact.pending = items;
          this.track(this.updateConversation(watch, index => {
            const batch = compact.pending!;
            compact.pending = undefined;
            return index.append(batch);
          }));
        }
      },
      onReset: (page, epoch) => { if (current()) this.track(this.resetWatch(watch, page, epoch)); },
      ...(this.options.readerPollMs === undefined ? {} : { pollMs: this.options.readerPollMs }),
    });
    watch.reader = reader;
    const previous = this.transcriptEpochs.get(watch.ref);
    const starting = reader.start(previous?.epoch === watch.initialEpoch ? previous.file : undefined);
    watch.starting = starting;
    let page: ReaderPage;
    try {
      page = await starting;
    } catch (error) {
      reader.close();
      watch.reader = null;
      throw error;
    } finally {
      watch.starting = undefined;
    }
    if (current()) await this.resetWatch(watch, page, reader.epoch, subscription);
  }

  private async startWaitingWatches(): Promise<void> {
    for (const watch of Array.from(this.watches.values())) {
      if (!watch.reader && !watch.app) await this.startWatch(watch).catch((error) => this.log("warn", `watch failed: ${String(error)}`));
    }
  }

  // -- internals: operations --------------------------------------------------------------------

  private async runOp(message: Extract<CoreCliMessage, { type: "cli.op" }>): Promise<void> {
    const { opId } = message;
    const epoch = this.scopeEpoch;
    const id = this.scopedOpId(opId);
    const running = this.inflight.get(id);
    if (running) {
      this.sendReply(opId, await running, epoch);
      return;
    }
    // A reconnect can assign another op id before the first durable receipt exists.
    const send = message.op === "send" ? message.args : undefined;
    const key = send?.clientMessageId && send.ref.startsWith("codex:") ? JSON.stringify([this.getScopeKey(), send.ref, send.clientMessageId]) : undefined;
    const previous = key ? this.codexSends.get(key) : undefined;
    const work = this.execute(message, id, previous);
    if (key && send && !previous) this.codexSends.set(key, { text: send.text, reply: work });
    this.inflight.set(id, work);
    this.options.onActivityChange?.();
    try {
      this.sendReply(opId, await work, epoch);
    } finally {
      this.inflight.delete(id);
      if (key && this.codexSends.get(key)?.reply === work) this.codexSends.delete(key);
      this.options.onActivityChange?.();
    }
  }

  private async execute(message: Extract<CoreCliMessage, { type: "cli.op" }>, id: string, active?: { text: string; reply: Promise<StoredReply> }): Promise<StoredReply> {
    const { opId, op } = message;
    const epoch = this.scopeEpoch;
    const mutating = CLI_OP_MUTATING.has(op);
    const sendArgs = op === "send" ? message.args as CliOpArgs["send"] : undefined;
    const receiptRef = sendArgs?.clientMessageId ? `${sendArgs.ref}:${this.getScopeKey()}` : undefined;
    if (mutating) {
      // A bare pre-upgrade ID can prevent duplicate execution, but cannot prove who owns its reply.
      const entry = this.store.opEntry(opId) ? this.store.opEntry(id) : this.store.beginOp(id, op);
      if (entry?.state === "done") return entry.reply;
      if (entry?.state !== "new") return { ok: false, error: { code: "unknown", message: CLI_ERROR_TEXT.unknown } };
    }
    if (sendArgs?.clientMessageId && receiptRef) {
      const previous: StoredReply | undefined = this.store.clientMessage(receiptRef, sendArgs.clientMessageId, sendArgs.text)
        ?? (this.store.clientMessage(sendArgs.ref, sendArgs.clientMessageId, sendArgs.text)
          ? { ok: false, error: { code: "unknown", message: CLI_ERROR_TEXT.unknown } }
          : active && (active.text === sendArgs.text ? await active.reply : { ok: false, error: { code: "conflict" } }));
      if (previous) {
        if (mutating && !this.store.isClosed) this.store.finishOp(id, previous);
        return previous;
      }
    }
    let reply: StoredReply;
    let keepRunningInStore = false;
    const trackStoreSettlement = mutating && (op === "start" || op === "continue");
    let handedOffToLateTask = false;
    if (trackStoreSettlement) this.pendingLaunchSettlements += 1;
    try {
      const budget = Math.max(1000, Math.min(message.deadlineMs, CLI_OP_TIMEOUT_MS[op]) - 300);
      const work = this.perform(message, budget);
      try {
        const result = await withDeadline(work, budget);
        const checked = parseCliOpResult(op, result);
        if (!checked) throw new OpFailure("unknown", "the device produced an unusable result");
        reply = { ok: true, result: checked as Record<string, unknown> };
        if (JSON.stringify(reply).length > (op === "file" ? FILE_REPLY_LIMIT : REPLY_RESULT_LIMIT)) reply = { ok: false, error: { code: "too_large", message: CLI_ERROR_TEXT.too_large } };
      } catch (error) {
        if (error instanceof DeadlineError && mutating && op === "start") {
          // Keep `start` running in the local store so its real outcome is persisted and pushed once it finishes.
          keepRunningInStore = true;
          handedOffToLateTask = trackStoreSettlement;
          this.lateInflight.add(id);
          this.options.onActivityChange?.();
          const lateTask = work.then(
            (res) => {
              const checked = parseCliOpResult(op, res);
              return checked
                ? ({ ok: true, result: checked as Record<string, unknown> } as StoredReply)
                : ({ ok: false, error: { code: "unknown", message: "the device produced an unusable result" } } as StoredReply);
            },
            (err) => ({ ok: false, error: this.failure(err) } as StoredReply),
          ).then((late) => {
            // Remove from `lateInflight` BEFORE `sendReply` so if offline right now, the real final outcome
            // IS cached in `pendingReplies` for delivery on next reconnect (S1.08).
            this.lateInflight.delete(id);
            try {
              if (!this.store.isClosed) {
                this.store.finishOp(id, late);
              }
              if (!this.detached) {
                this.sendReply(opId, late, epoch);
              }
            } catch (err) {
              this.log("debug", `late start settlement failed: ${String(err)}`);
            }
          }, () => undefined).finally(() => {
            this.lateInflight.delete(id);
            if (!this.detached) this.options.onActivityChange?.();
            if (handedOffToLateTask) {
              this.pendingLaunchSettlements -= 1;
              this.maybeCloseDeferredStore();
            }
          });
          this.track(lateTask);
        } else {
          // Prevent unhandled rejection if `work` rejects after DeadlineError for non-start ops.
          void work.then(() => undefined, () => undefined);
        }
        reply = { ok: false, error: this.failure(error) };
        if (!(error instanceof OpFailure) && !(error instanceof DeadlineError)) this.log("warn", `${op} failed: ${error instanceof Error ? error.message : String(error)}`);
      }
      if (sendArgs?.clientMessageId && receiptRef && (reply.ok || reply.error?.code === "unknown") && !this.store.isClosed) {
        this.store.rememberClientMessage(receiptRef, sendArgs.clientMessageId, sendArgs.text, reply);
      }
      if (mutating && !keepRunningInStore && !this.store.isClosed) this.store.finishOp(id, reply);
      return reply;
    } finally {
      if (trackStoreSettlement && !handedOffToLateTask) {
        this.pendingLaunchSettlements -= 1;
        this.maybeCloseDeferredStore();
      }
    }
  }

  private failure(error: unknown): { code: CliErrorCode; message: string } {
    if (error instanceof OpFailure || error instanceof PiError || error instanceof AgyError || error instanceof ZcodeError || error instanceof FileReadError) return { code: error.code, message: clipUnits(error.message, CLI_LIMITS.message) };
    if (error instanceof DeadlineError) return { code: "unknown", message: CLI_ERROR_TEXT.unknown };
    if (error instanceof LaunchError) {
      const code: CliErrorCode = error.kind === "invalid_cwd" ? "cwd_missing" : error.kind === "cli_not_found" ? "cli_missing" : "invalid";
      return { code, message: CLI_ERROR_TEXT[code] };
    }
    if (error instanceof InboxError || error instanceof DaemonError) return { code: error.code, message: error.message.slice(0, 200) };
    const code = hcErrorCode(error);
    return { code, message: CLI_ERROR_TEXT[code] };
  }

  private async perform(message: Extract<CoreCliMessage, { type: "cli.op" }>, budget: number): Promise<unknown> {
    const args = message.args as CliOpArgs[CliOp];
    if ("ref" in args && args.ref && this.resumingWorkers.has(this.scopeRefKey(args.ref))) throw new OpFailure("busy");
    // Waiting in the per-session lane consumes the original operation's budget.
    const deadline = Date.now() + budget;
    if (USER_OPS.has(message.op)) this.touch((args as { ref?: unknown }).ref);
    switch (message.op) {
      case "read":
        return this.opRead(args as CliOpArgs["read"]);
      case "history_image":
        return this.opHistoryImage(args as CliOpArgs["history_image"]);
      case "watch":
        return this.opWatch(args as CliOpArgs["watch"]);
      case "unwatch":
        return this.opUnwatch(args as CliOpArgs["unwatch"]);
      case "start":
        return this.opStart(args as CliOpArgs["start"], budget);
      case "continue":
        return this.exclusive((args as CliOpArgs["continue"]).ref, () => this.opContinue(args as CliOpArgs["continue"], budget));
      case "send":
        return this.exclusive(message.args.ref, async () => {
          const { ref, regenerateFrom } = message.args;
          if (Date.now() >= deadline) throw new OpFailure("unknown");
          if (!regenerateFrom) return this.opSend(message.args, deadline);
          if (isAgentMessageDelivery(message.args)) throw new OpFailure("invalid");
          // Raw terminal input bypasses the per-ref operation lock.
          const address = this.addressFor(ref);
          if (address && this.streams.hasWriter(address)) throw new OpFailure("busy");
          this.regenerating.add(ref);
          try {
            return await this.opRegenerate(message.args, regenerateFrom, Date.now() + budget);
          } finally {
            this.regenerating.delete(ref);
          }
        });
      case "steer":
        return this.exclusive(message.args.ref, () => this.opSteer(message.args, deadline));
      case "compact":
        return this.opCompact(message.args, Date.now() + Math.min(budget, message.deadlineMs) - 100);
      case "interrupt": {
        const key = this.scopeRefKey(message.args.ref);
        // Stop cuts a send or a compact short: its text may start a turn the transcript does not show yet.
        const cutsIn = this.busyRefs.has(key) || this.compactions.has(key);
        return this.exclusive(message.args.ref, () => this.opInterrupt(message.args, Date.now() + budget, cutsIn), true);
      }
      case "answer":
        return this.opAnswer(args as CliOpArgs["answer"], budget);
      case "dispatch_checks":
        return dispatchChecks(this.session(message.args.ref).cwd, message.args.items, { env: this.options.env });
      case "git":
        return this.opGit(args as CliOpArgs["git"]);
      case "search":
        return this.opSearch(args as CliOpArgs["search"], budget);
      case "attach":
        return this.opAttach(args as CliOpArgs["attach"], budget);
      case "skills": {
        const query = args as CliOpArgs["skills"];
        const session = query.ref ? this.session(query.ref) : undefined;
        const cwd = session?.cwd || query.cwd || this.options.homedir || os.homedir();
        const skills = await this.driver(query.engine)?.skills?.(session, cwd);
        if (!skills) throw new OpFailure("invalid", "此工具不支持选择技能");
        return skills;
      }
      case "models": {
        const query = args as CliOpArgs["models"];
        const engine = query.engine;
        const deadlineAt = Date.now() + budget;
        if (query.accountId && (!isCliAccountEngine(engine) || !this.accounts.resolveById(query.accountId, engine))) {
          throw new OpFailure("not_found", "账号不存在");
        }
        const custom = this.driver(engine)?.models;
        if (custom) return custom(query.accountId, deadlineAt);
        const resolved = query.accountId ? this.accounts.resolveById(query.accountId, engine) : this.accounts.resolveById(undefined, engine);
        const env = { ...(this.options.env ?? process.env), ...(resolved ? this.accounts.processEnv(resolved, this.options.env) : {}) };
        return cliModels(engine, {
          platform: this.platform, env, ...(this.options.homedir ? { homedir: this.options.homedir } : {}),
          ...(resolved?.row.api ? { launchSettings: this.accountSettings(resolved)?.env, apiModels: this.accounts.apiModels(resolved), apiModel: resolved.row.api.model } : {}),
        });
      }
      case "dirs":
        return listDirs((args as CliOpArgs["dirs"]).path, { platform: this.platform, ...(this.options.homedir ? { homedir: this.options.homedir } : {}) });
      case "branches":
        return this.git.branches((args as CliOpArgs["branches"]).cwd);
      case "archive":
        return this.exclusive((args as CliOpArgs["archive"]).ref, () => this.opArchive(args as CliOpArgs["archive"]));
      case "delete":
        return this.exclusive((args as CliOpArgs["delete"]).ref, () => this.opDelete(args as CliOpArgs["delete"]));
      case "file": {
        const query = args as CliOpArgs["file"];
        const row = this.session(query.ref);
        return readDeviceFile(query.path, { cwd: row.cwd, root: query.root, maxBytes: query.maxBytes, platform: this.platform, homedir: this.options.homedir });
      }
      case "probe":
        return { capability: await this.reprobe() };
      case "harness_status":
        return this.opHarnessStatus((args as CliOpArgs["harness_status"]).refresh === true);
      case "harness_install":
        return this.opHarnessInstall((args as CliOpArgs["harness_install"]).engine, budget);
      case "harness_upgrade":
        return this.opHarnessUpgrade((args as CliOpArgs["harness_upgrade"]).engine, Date.now() + budget);
      case "account_upsert": {
        try {
          const account = await this.accounts.upsert(args as CliOpArgs["account_upsert"], {
            deadlineAt: Date.now() + budget,
            activeLaunchFiles: (targetId) => this.activeClaudeLaunchFiles(targetId),
            onIdentityChange: async (targetId) => {
              this.assertAccountIdle(targetId, "该账号仍有正在运行的会话，无法更改目录配置");
              await this.accountAuth.cancelForAccount(targetId);
              this.assertAccountIdle(targetId, "该账号仍有正在退出的登录或运行中的会话，无法更改目录配置", { includeActiveAuth: true });
            },
            assertIdleBeforeCommit: (targetId) => {
              this.assertAccountIdle(targetId, "该账号仍有正在退出的登录或运行中的会话，无法更改目录配置", { includeActiveAuth: true });
            },
          });
          this.syncAccountRoots();
          return { account };
        } catch (error) {
          if (error instanceof AccountConfigError) throw new OpFailure(error.code, error.message);
          throw error;
        }
      }
      case "account_remove": {
        try {
          const targetId = (args as CliOpArgs["account_remove"]).id;
          await this.accounts.remove(targetId, {
            onBeforeRemove: async (id) => {
              this.assertAccountIdle(id, "该账号仍有正在运行的会话，请先停止后再移除");
              await this.accountAuth.cancelForAccount(id);
            },
            assertIdleBeforeCommit: (id) => {
              this.assertAccountIdle(id, "该账号仍有正在退出的登录或运行中的会话，请先停止后再移除", { includeActiveAuth: true });
            },
          });
          this.syncAccountRoots();
          return { ok: true as const };
        } catch (error) {
          if (error instanceof AccountConfigError) throw new OpFailure(error.code, error.message);
          throw error;
        }
      }
      case "account_set_default": {
        try {
          await this.accounts.setDefault((args as CliOpArgs["account_set_default"]).id);
          return { ok: true as const };
        } catch (error) {
          if (error instanceof AccountConfigError) throw new OpFailure(error.code, error.message);
          throw error;
        }
      }
      case "account_probe": {
        const q = args as CliOpArgs["account_probe"];
        const accounts = await this.accounts.probeAll({
          id: q.id,
          includeQuota: q.includeQuota,
          emit: true,
          force: true,
          deadlineAt: Date.now() + budget,
        });
        return { accounts };
      }
      case "account_shell_scan":
      case "account_shell_import": {
        try {
          if (message.op === "account_shell_scan") return { imports: await this.accounts.scanShell() };
          try {
            const accounts = await this.accounts.importShell((args as CliOpArgs["account_shell_import"]).ids);
            return { accounts };
          } finally {
            this.syncAccountRoots();
          }
        } catch (error) {
          if (error instanceof AccountConfigError) throw new OpFailure(error.code, error.message);
          throw error;
        }
      }
      case "account_pool_scan":
        return await this.accounts.scanAgyPool();
      case "auth_start": {
        try {
          const input = args as CliOpArgs["auth_start"];
          if (this.accounts.usesApi(input.accountId)) throw new OpFailure("invalid", "API 配置不需要登录，请编辑地址或 Key");
          if (this.accounts.resolveById(input.accountId, "agy")?.row.pool) {
            throw new OpFailure("invalid", "账号池请登录本机默认 Antigravity 或重新接入");
          }
          if (input.accountId && this.accounts.resolveById(input.accountId, "agy")) {
            this.assertAccountIdle(input.accountId, "该 Antigravity 账号仍有正在运行的会话，请先停止后再登录");
          }
          const flow = await this.accountAuth.start(input);
          return { flow };
        } catch (error) {
          if (error instanceof OpFailure) throw error;
          throw new OpFailure("invalid", error instanceof Error ? error.message : "无法启动登录");
        }
      }
      case "auth_submit": {
        try {
          const flow = await this.accountAuth.submit(args as CliOpArgs["auth_submit"]);
          return { flow };
        } catch (error) {
          throw new OpFailure("invalid", error instanceof Error ? error.message : "提交失败");
        }
      }
      case "auth_cancel": {
        await this.accountAuth.cancel((args as CliOpArgs["auth_cancel"]).flowId, "cancelled");
        return { ok: true as const };
      }
      case "stop_session": {
        const q = args as CliOpArgs["stop_session"];
        const parsed = parseCliRef(q.ref);
        if (!parsed) throw new OpFailure("invalid");
        return this.exclusive(q.ref, async () => {
          const row = this.discovery.get(q.ref);
          if (row && isExternalCliSession(row)) throw new OpFailure("conflict", "该会话正在外部终端运行，请先在外部结束");
          if (row && (row.state === "running" || row.state === "waiting") && !q.force) {
            throw new OpFailure("busy", "session_busy");
          }
          if (parsed.engine === "pi") {
            await this.pi.stopSession(parsed.nativeId);
            return { stopped: true };
          }
          if (parsed.engine === "agy") {
            const stopped = await this.agy.stopSession(parsed.nativeId, q.force === true);
            if (!stopped && row && row.state !== "stopped") {
              throw new OpFailure("unknown", "无法结束 Antigravity 会话");
            }
            this.cancelAllTeamCalls(
              {
                notSentError: "原会话已停止，暂存请求已取消（未送达）",
                unknownError: "原会话已停止，此前发出的请求结果未知，请运行 `nex status` 或 `nex inbox` 核对",
              },
              { scopeKey: this.getScopeKey(), ref: q.ref },
            );
            return { stopped: true };
          }
          const scopeKey = this.getScopeKey();
          const scopeEpoch = this.scopeEpoch;
          // Preserve pre-refresh launch identity so if HC drops the root terminal while descendants still live,
          // stop_session waits for read-only tree verification instead of returning stopped immediately (P1.01).
          const preRefreshAddress = this.addressFor(q.ref) ?? this.observedAddressFor(q.ref);
          const preRefreshLaunchId = preRefreshAddress ? this.terminals.get(preRefreshAddress)?.launchId ?? null : null;
          const hc = this.getHc();
          if (hc) {
            try {
              const expectedGen = this.hcGeneration;
              const list = await hc.list({ labels: { ...HC_LABELS } });
              this.applyTerminals(list.terminals, expectedGen, scopeKey);
            } catch {
              throw new OpFailure("unknown", "无法查询旧终端状态");
            }
          } else if (!row || (row.state !== "stopped" && row.liveIn === "nexbot")) {
            throw new OpFailure("hc_unavailable", "终端管理器不可用");
          }
          if (this.detached || this.scopeEpoch !== scopeEpoch || this.getScopeKey() !== scopeKey) {
            throw new OpFailure("paused", "作用域已切换，已中止停止操作");
          }
          const stopHcGen = this.hcGeneration;
          let address = this.addressFor(q.ref) ?? this.observedAddressFor(q.ref);
          let expectedLaunchId = address ? this.terminals.get(address)?.launchId ?? null : preRefreshLaunchId;
          if (!address && parsed.engine === "codex" && parsed.nativeId.startsWith("pending-")) {
            const prov = this.store.provenanceByProvisionalRef(q.ref, scopeKey);
            if (prov && prov.endedAt === null) {
              expectedLaunchId = prov.launchId;
              address = prov.address;
              if (!address) {
                throw new OpFailure("unknown", "无法确认待认领终端地址及退出状态");
              }
            }
          }
          if (!address) {
            if (parsed.engine === "codex" && parsed.nativeId.startsWith("pending-")) {
              const prov = this.store.provenanceByProvisionalRef(q.ref, scopeKey);
              if (!prov) throw new OpFailure("unknown", "未找到该待认领终端的启动记录，无法确认已停止");
            }
            await this.verifyOpenProvenancesForSession({
              scopeKey,
              engine: parsed.engine,
              nativeId: parsed.nativeId,
              ref: q.ref,
              preRefreshLaunchId,
              preRefreshAddress,
            });
            this.cancelAllTeamCalls(
              {
                notSentError: "原会话已停止，暂存请求已取消（未送达）",
                unknownError: "原会话已停止，此前发出的请求结果未知，请运行 `nex status` 或 `nex inbox` 核对",
              },
              { scopeKey, ref: q.ref },
            );
            return { stopped: true };
          }
          if (!hc) throw new OpFailure("hc_unavailable", "终端管理器不可用");
          const ended = await this.endOwnedTerminal(hc, address, "stop_session", expectedLaunchId, scopeKey, scopeEpoch);
          if (ended.outcome === "already_exited") {
            // Even when a scanned row without launchId vanished between list() and get(), verify ALL open
            // launched provenances associated with this session/address before reporting stopped (R7.01).
            await this.verifyOpenProvenancesForSession({
              scopeKey,
              engine: parsed.engine,
              nativeId: parsed.nativeId,
              ref: q.ref,
              preRefreshLaunchId,
              preRefreshAddress,
              observedAddress: address,
              excludeLaunchId: expectedLaunchId,
            });
            this.cancelAllTeamCalls(
              {
                notSentError: "原会话已停止，暂存请求已取消（未送达）",
                unknownError: "原会话已停止，此前发出的请求结果未知，请运行 `nex status` 或 `nex inbox` 核对",
              },
              { scopeKey, ref: q.ref },
            );
            return { stopped: true };
          }
          if (ended.outcome === "skipped") {
            throw new OpFailure("conflict", "无法核实该终端归属（旧版或非本实例启动），已跳过停止");
          }
          if (ended.outcome === "failed" || ended.outcome === "unverified") {
            throw new OpFailure("unknown", ended.detail || "无法结束或核实旧终端进程退出");
          }
          let finalState: "gone" | "exited" | "live" | "unknown" = "unknown";
          const deadline = Date.now() + 2500;
          while (Date.now() < deadline) {
            try {
              const after = await hc.get(address);
              if (after.state !== "live") { finalState = "exited"; break; }
              finalState = "live";
            } catch (err) {
              const code = hcErrorCode(err);
              if (code === "stopped" || code === "not_found") { finalState = "gone"; break; }
              finalState = "unknown";
            }
            await sleep(100);
          }
          if (finalState === "live" || finalState === "unknown") {
            throw new OpFailure("unknown", finalState === "live" ? "旧终端进程未能在超时内退出" : "无法确认旧终端进程已退出");
          }
          this.terminalEnded(address, undefined, expectedLaunchId, scopeKey, scopeEpoch, stopHcGen);
          // Also verify any earlier superseded open provenance for this session before reporting stopped (R7.01).
          await this.verifyOpenProvenancesForSession({
            scopeKey,
            engine: parsed.engine,
            nativeId: parsed.nativeId,
            ref: q.ref,
            preRefreshLaunchId,
            preRefreshAddress,
            observedAddress: address,
            excludeLaunchId: expectedLaunchId,
          });
          return { stopped: true };
        }, true);
      }
      default:
        throw new OpFailure("invalid", "this operation is not available on this computer yet");
    }
  }

  /**
   * Read-only verification of every open launched provenance associated with one session/address (P1.01 / R7.01).
   * Never sends signals; throws `OpFailure("unknown")` and keeps provenance open if any tree cannot be proven exited.
   */
  private async verifyOpenProvenancesForSession(input: {
    scopeKey: string;
    engine: CliEngine;
    nativeId: string;
    ref: CliSessionRef;
    preRefreshLaunchId: string | null;
    preRefreshAddress: string | null;
    observedAddress?: string | null;
    excludeLaunchId?: string | null;
  }): Promise<void> {
    if (this.store.isClosed) return;
    const openMatches: Array<ReturnType<CliLocalStore["openProvenanceForScope"]>[number]> = [];
    if (input.preRefreshLaunchId && input.preRefreshLaunchId !== input.excludeLaunchId) {
      const byLaunch = this.store.provenanceByLaunchId(input.preRefreshLaunchId);
      if (byLaunch && byLaunch.endedAt === null && byLaunch.scopeKey === input.scopeKey && byLaunch.originSource === "launched") {
        openMatches.push(byLaunch);
      }
    }
    for (const prov of this.store.openProvenanceForScope(input.scopeKey)) {
      if (prov.originSource !== "launched") continue;
      if (prov.launchId === input.excludeLaunchId) continue;
      if (openMatches.some((m) => m.launchId === prov.launchId)) continue;
      const sameSession =
        (prov.engine === input.engine && prov.nativeId === input.nativeId) ||
        prov.provisionalRef === input.ref ||
        (input.preRefreshAddress !== null && prov.address === input.preRefreshAddress) ||
        (input.observedAddress !== undefined && input.observedAddress !== null && prov.address === input.observedAddress);
      if (sameSession) openMatches.push(prov);
    }
    for (const prov of openMatches) {
      if (!prov.address || !prov.pid) {
        throw new OpFailure("unknown", "存在未回填完整信息的启动记录，无法确认已停止");
      }
      const treeState = await this.confirmVanishedTreeExited(prov.pid, prov.processCreateTime);
      if (treeState !== "exited") {
        throw new OpFailure("unknown", "根终端已消失，但无法确认后代进程或进程组已退出");
      }
      if (!this.store.isClosed) {
        this.store.endTerminal(prov.address, undefined, { launchId: prov.launchId, scopeKey: input.scopeKey });
        this.workerExited(prov.launchId, input.scopeKey);
      }
    }
  }

  private scopeRefKey(ref: string, epoch = this.scopeEpoch): string {
    return `${epoch}:${ref}`;
  }

  private async exclusive<T>(ref: string, work: () => Promise<T>, interrupt = false, explicitEpoch?: number): Promise<T> {
    const key = this.scopeRefKey(ref, explicitEpoch ?? this.scopeEpoch);
    if (!interrupt && this.compactions.has(key)) throw new OpFailure("busy");
    if (interrupt) this.compactions.get(key)?.abort();
    const lane = this.sessionLanes.get(key) ?? { active: null, queue: [] } satisfies SessionLane;
    this.sessionLanes.set(key, lane);
    const controller = new AbortController();
    const promise = new Promise<T>((resolve, reject) => {
      const operation: SessionOperation = {
        controller,
        work,
        resolve: resolve as (value: unknown) => void,
        reject,
      };
      if (interrupt) {
        lane.active?.controller.abort();
        lane.queue.unshift(operation);
      } else {
        lane.queue.push(operation);
      }
      this.drainSessionLane(key, lane);
    });
    return promise;
  }

  private drainSessionLane(key: string, lane: SessionLane): void {
    if (lane.active) return;
    const operation = lane.queue.shift();
    if (!operation) {
      this.sessionLanes.delete(key);
      return;
    }
    lane.active = operation;
    this.busyRefs.add(key);
    let release!: () => void;
    const done = new Promise<void>((r) => { release = r; });
    this.busyPromises.set(key, done);
    this.sessionSignals.set(key, operation.controller.signal);
    void Promise.resolve()
      .then(operation.work)
      .then(operation.resolve, operation.reject)
      .finally(() => {
        if (lane.active === operation) lane.active = null;
        this.busyRefs.delete(key);
        if (this.busyPromises.get(key) === done) this.busyPromises.delete(key);
        release();
        if (this.sessionSignals.get(key) === operation.controller.signal) this.sessionSignals.delete(key);
        this.drainSessionLane(key, lane);
      });
  }

  private sessionSignal(ref: CliSessionRef, explicitEpoch?: number): AbortSignal | undefined {
    return this.sessionSignals.get(this.scopeRefKey(ref, explicitEpoch ?? this.scopeEpoch));
  }

  private throwIfSessionAborted(ref: CliSessionRef, explicitEpoch?: number): void {
    if (this.sessionSignal(ref, explicitEpoch)?.aborted) throw new OpFailure("busy");
  }

  private session(ref: CliSessionRef): CliSessionWire {
    const row = this.discovery.get(ref);
    if (!row) throw new OpFailure("not_found");
    return row;
  }

  /** Releases local watches and idle NexBot-managed terminals before a native archive/delete,
   * and refuses when an active turn or external interactive session would be disrupted. */
  private async prepareSessionMutation(ref: CliSessionRef, row: CliSessionWire, mode: "archive" | "restore" | "delete"): Promise<void> {
    if (mode === "restore") return;
    if (row.state === "running" || row.state === "waiting") {
      throw new OpFailure("busy", mode === "delete" ? "会话正在运行，请先停止后再删除" : "会话正在运行，请先停止后再归档");
    }
    const address = this.addressFor(ref);
    const observedAddress = address ?? this.observedAddressFor(ref);
    if (!address && observedAddress) {
      throw new OpFailure("conflict", "无法核实该终端归属（旧版或非本实例启动），已跳过停止");
    }
    if (!address && row.liveIn && row.state !== "stopped") {
      if (mode === "delete" && row.engine === "claude") {
        throw new OpFailure("open_elsewhere", "会话正在其他窗口打开，请先关闭后再删除");
      }
      if (mode === "delete" && row.engine === "codex" && row.liveIn === "terminal") {
        throw new OpFailure("open_elsewhere", "会话正在终端中打开，请先关闭后再删除");
      }
      if (mode === "archive" && row.engine === "claude" && row.liveIn === "terminal") {
        throw new OpFailure("open_elsewhere", "会话正在终端中打开，请先关闭后再归档");
      }
    }
    const watch = this.watches.get(ref);
    if (watch) {
      this.closeWatch(watch);
      this.watches.delete(ref);
    }
    if (mode === "delete") this.transcriptEpochs.delete(ref);
    this.dropObserved(ref);
    if (address) {
      const hc = this.getHc();
      if (!hc) {
        throw new OpFailure("hc_unavailable", "终端管理器不可用，无法确认旧终端已停止");
      }
      const mutationScopeKey = this.getScopeKey();
      const mutationScopeEpoch = this.scopeEpoch;
      const mutationHcGen = this.hcGeneration;
      const expectedLaunchId = this.terminals.get(address)?.launchId ?? null;
      const ended = await this.endOwnedTerminal(hc, address, mode, expectedLaunchId, mutationScopeKey, mutationScopeEpoch);
      if (ended.outcome === "skipped") {
        throw new OpFailure("conflict", "无法核实该终端归属（旧版或非本实例启动），已跳过停止");
      }
      if (ended.outcome === "failed" || ended.outcome === "unverified") {
        throw new OpFailure("unknown", ended.detail || "无法结束或核实旧终端进程退出");
      }
      this.terminalEnded(address, undefined, expectedLaunchId, mutationScopeKey, mutationScopeEpoch, mutationHcGen);
    }
  }

  // -- internals: disk housekeeping -------------------------------------------------------

  /** Runs the disk cleanup once soon after the first link and then daily. */
  private armHousekeeping(): void {
    if (this.housekeepingTimer || this.detached) return;
    if (!(this.options.housekeeping ?? this.options.hc === undefined)) return;
    const run = () => this.track(this.runHousekeeping());
    const first = setTimeout(run, 60_000);
    first.unref?.();
    this.housekeepingTimer = setInterval(run, 24 * 60 * 60_000);
    this.housekeepingTimer.unref?.();
  }

  private async runHousekeeping(): Promise<void> {
    if (this.detached) return;
    const attachments = await cleanTempAttachments();
    const rows = this.discovery.snapshot().map((row) => ({ cwd: row.cwd, state: row.state, lastActivityAt: row.lastActivityAt, ...(row.archived ? { archived: true } : {}) }));
    const trees = await pruneWorktrees({ rows, platform: this.platform, ...(this.options.env ? { env: this.options.env } : {}) });
    if (attachments.length || trees.removed.length) {
      this.log("info", `housekeeping removed ${attachments.length} attachment copies and ${trees.removed.length} worktrees`);
    }
  }

  // -- internals: idle hibernation --------------------------------------------------------

  /** Someone is using this session now: its terminal is not idle. */
  private touch(ref: unknown): void {
    if (typeof ref !== "string") return;
    const address = this.addressFor(ref);
    const info = address ? this.terminals.get(address) : undefined;
    if (info) info.usedAt = Date.now();
  }

  private armHibernation(): void {
    if (this.hibernateTimer || this.detached || this.options.hibernate === false) return;
    const every = Math.max(1000, this.options.hibernate?.sweepMs ?? HIBERNATE_SWEEP_MS);
    this.hibernateTimer = setInterval(() => this.track(this.sweepIdleSessions()), every);
    this.hibernateTimer.unref?.();
  }

  /** Ends the CLI of NexBot terminals nobody needs: idle for `idleMs`, a worker whose collaboration
   * Core reports closed (after `minIdleMs`), or the longest-idle ones above `maxLive`. Each UI resumes
   * a stopped session with `continue` before it sends, so the next message brings it back. Never touched:
   * a turn that runs or waits for an answer, a terminal someone watches, an op in flight, the lead of an
   * open collaboration, and a worker of an open one. */
  async sweepIdleSessions(now = Date.now()): Promise<string[]> {
    const config = this.options.hibernate;
    if (config === false || this.detached || this.sweepingIdle) return [];
    const idleMs = config?.idleMs ?? HIBERNATE_IDLE_MS;
    const minIdleMs = config?.minIdleMs ?? HIBERNATE_MIN_IDLE_MS;
    const maxLive = config?.maxLive ?? HIBERNATE_MAX_LIVE;
    const hc = this.getHc();
    if (!hc || hc.state().status !== "ready") return [];
    // Pin scope, epoch, HC instance, and HC generation for the entire sweep (R5.02).
    const sweepScopeKey = this.getScopeKey();
    const sweepScopeEpoch = this.scopeEpoch;
    const sweepHc = hc;
    const sweepHcGen = this.hcGeneration;
    const stillSameSweep = () =>
      !this.detached &&
      this.scopeEpoch === sweepScopeEpoch &&
      this.getScopeKey() === sweepScopeKey &&
      this.hc === sweepHc &&
      this.hcGeneration === sweepHcGen;
    this.sweepingIdle = true;
    const ended: string[] = [];
    try {
      const viewed = new Set(this.streams.addresses());
      const live = [...this.terminals.values()].filter((info) => info.seen && info.provenOwned && info.launchId);
      const candidates: Array<{ ref: CliSessionRef; address: string; launchId: string; threshold: number; idleFor: number; due: boolean }> = [];
      for (const info of live) {
        if (!info.nativeId || !info.launchId || viewed.has(info.address)) continue;
        let ref: CliSessionRef;
        try {
          ref = cliRef(info.engine, info.nativeId);
        } catch {
          continue;
        }
        const row = this.discovery.get(ref);
        if (!row || row.state !== "idle" || this.busyRefs.has(this.scopeRefKey(ref, sweepScopeEpoch)) || this.activeLeadRefs.has(ref)) continue;
        let threshold = idleMs;
        if (info.teamRun) {
          // an older Core does not say which runs are open: keep its workers
          if (!this.activeTeamRuns || this.activeTeamRuns.has(info.teamRun)) continue;
          threshold = minIdleMs;
        }
        const idleFor = now - Math.max(info.usedAt ?? info.registeredAt, row.lastActivityAt || 0);
        if (idleFor < minIdleMs) continue;
        candidates.push({ ref, address: info.address, launchId: info.launchId, threshold, idleFor, due: idleFor >= threshold });
      }
      const victims = candidates.filter((candidate) => candidate.due);
      const excess = live.length - victims.length - maxLive;
      if (excess > 0) {
        victims.push(...candidates.filter((candidate) => !candidate.due).sort((a, b) => b.idleFor - a.idleFor).slice(0, excess));
      }
      for (const victim of victims) {
        if (!stillSameSweep()) break;
        try {
          const ok = await this.hibernate(victim.ref, victim.address, {
            launchId: victim.launchId,
            scopeKey: sweepScopeKey,
            scopeEpoch: sweepScopeEpoch,
            hc: sweepHc,
            hcGeneration: sweepHcGen,
            minIdleMs: victim.due ? victim.threshold : minIdleMs,
            now,
          });
          if (ok) ended.push(victim.ref);
        } catch (error) {
          if (!(error instanceof OpFailure && error.code === "busy")) this.log("warn", `hibernating ${victim.ref} failed: ${String(error)}`);
        }
      }
    } finally {
      this.sweepingIdle = false;
    }
    return ended;
  }

  /** Ends one idle terminal's CLI and its children; the transcript stays for `continue`. */
  private hibernate(
    ref: CliSessionRef,
    address: string,
    ctx: { launchId: string; scopeKey: string; scopeEpoch: number; hc: HcLike; hcGeneration: number; minIdleMs: number; now: number },
  ): Promise<boolean> {
    return this.exclusive(ref, async () => {
      // Re-verify exact sweep scope, epoch, HC instance/gen, launchId, idle threshold & exemptions inside exclusive lock (R5.02).
      if (
        this.detached ||
        this.scopeEpoch !== ctx.scopeEpoch ||
        this.getScopeKey() !== ctx.scopeKey ||
        this.hc !== ctx.hc ||
        this.hcGeneration !== ctx.hcGeneration
      ) {
        return false;
      }
      const info = this.terminals.get(address);
      if (
        !info ||
        !info.provenOwned ||
        info.launchId !== ctx.launchId ||
        info.hcGeneration !== ctx.hcGeneration ||
        !info.nativeId
      ) {
        return false;
      }
      let currentRef: CliSessionRef;
      try {
        currentRef = cliRef(info.engine, info.nativeId);
      } catch {
        return false;
      }
      if (currentRef !== ref) return false;
      const row = this.discovery.get(ref);
      if (
        !row ||
        row.state !== "idle" ||
        this.activeLeadRefs.has(ref) ||
        this.streams.addresses().includes(address)
      ) {
        return false;
      }
      if (info.teamRun && (!this.activeTeamRuns || this.activeTeamRuns.has(info.teamRun))) return false;
      const idleFor = ctx.now - Math.max(info.usedAt ?? info.registeredAt, row.lastActivityAt || 0);
      if (idleFor < ctx.minIdleMs) return false;

      const ended = await this.endOwnedTerminal(ctx.hc, address, "hibernate", ctx.launchId, ctx.scopeKey, ctx.scopeEpoch);
      if (ended.outcome === "skipped") return false;
      if (ended.outcome === "failed" || ended.outcome === "unverified") {
        this.log("warn", `idle session ${ref} did not exit (${ended.outcome})`);
        return false;
      }
      if (ended.outcome === "stopped") this.log("info", `hibernated idle session ${ref}`);
      this.terminalEnded(address, undefined, ctx.launchId, ctx.scopeKey, ctx.scopeEpoch, ctx.hcGeneration);
      return ended.outcome === "stopped";
    }, false, ctx.scopeEpoch);
  }

  // -- internals: model relay self-heal ---------------------------------------------------
  //
  // A NexBot terminal's CLI was told the model relay's loopback address once, at launch, and the terminal
  // outlives the client. The relay keeps its port and routes across restarts, so that address normally
  // stays served. When it is not (the port was taken meanwhile, the routes were lost, or an older
  // executor launched the terminal on a port that died with it), the CLI can no longer reach the model:
  // such a session is ended once idle, and the next message resumes it on the relay served now.

  /** Whether this terminal's CLI points at a model relay address this executor does not serve. */
  private modelPathStale(info: TerminalInfo): boolean {
    if (!info.nativeId || info.relay === "off") return false;
    // An older executor's Claude terminals carry no label: all of them were launched through its relay.
    if (info.relay === undefined) return info.engine === "claude" && this.streamObserver.enabled;
    const port = Number(info.relay);
    if (!Number.isInteger(port) || port <= 0) return false;
    let ref: CliSessionRef;
    try {
      ref = cliRef(info.engine, info.nativeId);
    } catch {
      return false;
    }
    return this.streamObserver.routeState(ref, port) === "stale";
  }

  /** Runs the stale-relay sweep soon, and every STALE_SWEEP_MS while a stale terminal is left. */
  private scheduleStaleSweep(): void {
    if (this.detached) return;
    const stale = [...this.terminals.values()].some((info) => info.seen && this.modelPathStale(info));
    if (!stale) {
      if (this.staleTimer) clearInterval(this.staleTimer);
      this.staleTimer = null;
      return;
    }
    if (!this.staleTimer) {
      this.staleTimer = setInterval(() => this.track(this.sweepStaleSessions()), STALE_SWEEP_MS);
      this.staleTimer.unref?.();
    }
    if (this.staleSoon) return;
    this.staleSoon = setTimeout(() => {
      this.staleSoon = null;
      this.track(this.sweepStaleSessions());
    }, 1000);
    this.staleSoon.unref?.();
  }

  /** Ends the idle sessions whose model relay address is stale, so the next message resumes them. A running
   * turn is left to finish (its tools' work is kept; its model calls fail and end it), and so are the lead
   * and workers of an open collaboration, which their next message restarts instead. */
  async sweepStaleSessions(): Promise<string[]> {
    if (this.detached || this.sweepingStale) return [];
    const hc = this.getHc();
    if (!hc || hc.state().status !== "ready") return [];
    const sweepScopeKey = this.getScopeKey();
    const sweepScopeEpoch = this.scopeEpoch;
    const sweepHc = hc;
    const sweepHcGen = this.hcGeneration;
    const stillSameSweep = () =>
      !this.detached &&
      this.scopeEpoch === sweepScopeEpoch &&
      this.getScopeKey() === sweepScopeKey &&
      this.hc === sweepHc &&
      this.hcGeneration === sweepHcGen;
    this.sweepingStale = true;
    const ended: string[] = [];
    try {
      // Snapshot candidates at sweep entry so a mid-sweep setScope() cannot feed new-scope entries into the loop (R5.02).
      const snapshot = [...this.terminals.values()];
      for (const info of snapshot) {
        if (!stillSameSweep()) break;
        if (!info.seen || !info.nativeId || !info.launchId || info.teamRun || !this.modelPathStale(info)) continue;
        let ref: CliSessionRef;
        try {
          ref = cliRef(info.engine, info.nativeId);
        } catch {
          continue;
        }
        if (this.activeLeadRefs.has(ref) || this.discovery.get(ref)?.state !== "idle") continue;
        const ctx = {
          launchId: info.launchId,
          scopeKey: sweepScopeKey,
          scopeEpoch: sweepScopeEpoch,
          hc: sweepHc,
          hcGeneration: sweepHcGen,
        };
        try {
          if (await this.exclusive(ref, () => this.retireStale(ref, info.address, ctx), false, sweepScopeEpoch)) ended.push(ref);
        } catch (error) {
          if (!(error instanceof OpFailure && error.code === "busy")) this.log("warn", `restarting ${ref} on the model relay failed: ${String(error)}`);
        }
      }
    } finally {
      this.sweepingStale = false;
    }
    this.scheduleStaleSweep();
    return ended;
  }

  /** Ends an idle terminal whose model relay address is stale; the transcript stays for `continue`.
   * The caller holds the session (`exclusive`). */
  private async retireStale(
    ref: CliSessionRef,
    address: string,
    ctx?: { launchId: string; scopeKey: string; scopeEpoch: number; hc: HcLike; hcGeneration: number },
  ): Promise<boolean> {
    if (
      ctx &&
      (this.detached ||
        this.scopeEpoch !== ctx.scopeEpoch ||
        this.getScopeKey() !== ctx.scopeKey ||
        this.hc !== ctx.hc ||
        this.hcGeneration !== ctx.hcGeneration)
    ) {
      return false;
    }
    const info = this.terminals.get(address);
    if (
      !info ||
      !info.provenOwned ||
      this.workerLaunches.has(ref) || this.hooks?.hasTeamBinding(ref) ||
      (ctx && (info.launchId !== ctx.launchId || info.hcGeneration !== ctx.hcGeneration)) ||
      !this.modelPathStale(info) ||
      this.discovery.get(ref)?.state !== "idle"
    ) {
      return false;
    }
    const targetHc = ctx?.hc ?? this.getHc();
    if (!targetHc) return false;
    const targetScopeKey = ctx?.scopeKey ?? this.getScopeKey();
    const targetScopeEpoch = ctx?.scopeEpoch ?? this.scopeEpoch;
    const targetHcGen = ctx?.hcGeneration ?? this.hcGeneration;
    const ended = await this.endOwnedTerminal(targetHc, address, "retire_stale", info.launchId, targetScopeKey, targetScopeEpoch);
    if (ended.outcome === "skipped") return false;
    if (ended.outcome === "failed" || ended.outcome === "unverified") {
      this.log("warn", `session ${ref} on a stale model relay address did not exit (${ended.outcome})`);
      return false;
    }
    if (ended.outcome === "stopped") {
      this.log("info", `ended ${ref}: its model relay address is no longer served; the next message resumes it`);
    }
    this.terminalEnded(address, undefined, info.launchId, targetScopeKey, targetScopeEpoch, targetHcGen);
    return ended.outcome === "stopped";
  }

  /** `retireStale`, then waits until herdr-core no longer lists the terminal as live, so a `continue`
   * right after launches a new one instead of reusing it. */
  private async retireStaleNow(ref: CliSessionRef, address: string): Promise<boolean> {
    if (!(await this.retireStale(ref, address))) return false;
    const hc = this.getHc();
    for (let end = Date.now() + 3000; hc && Date.now() < end; ) {
      const term = await hc.get(address).catch(() => null);
      if (term?.state !== "live") break;
      await sleep(100);
    }
    return true;
  }

  /** A message for a session stuck on a stale model relay address: resumes it on the relay served now
   * (keeping the model and permission mode it ran with) before the message goes out. The caller holds the session. */
  private async healStale(ref: CliSessionRef, budget: number): Promise<void> {
    const address = this.addressFor(ref);
    if (!address) return;
    const accountId = this.accountIdForTerminal(address, ref) ?? undefined;
    const permissions = this.terminals.get(address)?.permissions;
    if (!(await this.retireStaleNow(ref, address))) return;
    await this.opContinue({ ref, ...(accountId ? { accountId } : {}), ...(permissions ? { permissions } : {}) }, Math.max(5000, budget));
  }

  private hasActiveLaunches(scopeKey?: string): boolean {
    if (scopeKey) return (this.activeLaunchesByScope.get(scopeKey)?.size ?? 0) > 0;
    for (const set of this.activeLaunchesByScope.values()) if (set.size > 0) return true;
    return false;
  }

  /** Stops only previously registered idle herdr-core servers of THIS EXACT scopeKey under exclusive + cross-process lock (P1.04). */
  private sweepOtherHerdrCores(): void {
    const scopeKey = this.getScopeKey();
    if (this.herdrCoresSwept || this.detached || !this.hcScope || this.stoppingScopes.has(scopeKey) || this.hasActiveLaunches(scopeKey)) return;
    if (this.options.sweepHerdrCores === false || (this.options.sweepHerdrCores === undefined && this.options.hc)) return;
    this.herdrCoresSwept = true;
    this.track(this.withEndpointExclusive(async () => {
      if (this.detached || this.stoppingScopes.has(scopeKey) || this.hasActiveLaunches(scopeKey) || !this.hcScope || this.store.isClosed) return 0;
      if (this.getScopeKey() !== scopeKey) return 0;
      const own = this.hcScope.socket;
      const snapshotRows = this.store.registeredHcEndpoints(scopeKey).filter((row) => row.socket.toLowerCase() !== own.toLowerCase());
      if (snapshotRows.length === 0) return 0;
      let stoppedCount = 0;
      for (const candidate of snapshotRows) {
        if (this.detached || this.stoppingScopes.has(scopeKey) || this.hasActiveLaunches(scopeKey) || this.store.isClosed) break;
        if (this.getScopeKey() !== scopeKey || this.hcScope?.socket.toLowerCase() === candidate.socket.toLowerCase()) continue;
        const releaseCrossLock = this.tryAcquireCrossProcessEndpointLock(candidate.socket);
        if (!releaseCrossLock) continue;
        try {
          // Re-verify endpoint registration & generation right before issuing server.stop inside both locks (P1.04).
          const fresh = this.store.registeredHcEndpoints(scopeKey).find((r) => r.socket === candidate.socket);
          if (!fresh || fresh.generation !== candidate.generation) continue;
          const stopFn = this.options.stopIdleHc ?? ((sock: string, sig?: AbortSignal) => stopHerdrCoreIfIdle(sock, { signal: sig }));
          const outcome = await stopFn(candidate.socket, this.detachAbort.signal).catch((): IdleStopOutcome => "unknown");
          if ((outcome === "stopped" || outcome === "unreachable") && !this.store.isClosed) {
            this.store.retireHcEndpoint(candidate.socket, candidate.generation);
          }
          if (outcome === "stopped") {
            stoppedCount += 1;
            this.log("info", `stopped an idle herdr-core server (${candidate.socket})`);
          }
        } finally {
          releaseCrossLock();
        }
      }
      return stoppedCount;
    }).catch((error) => {
      this.log("debug", `sweeping idle herdr-core servers failed: ${String(error)}`);
      return 0;
    }));
  }

  /** Unified ownership verifier and process-tree terminator used by ALL termination paths (R04 / P0.01 / P1.01 / P1.03). */
  private async endOwnedTerminal(
    hc: HcLike,
    address: string,
    reason: string,
    expectedLaunchId?: string | null,
    explicitScopeKey?: string,
    expectedScopeEpoch?: number,
    stillIdle?: () => boolean,
  ): Promise<{ outcome: "stopped" | "already_exited" | "skipped" | "failed" | "unverified"; rejectReason?: OwnershipRejectReason; detail?: string }> {
    const scopeKey = explicitScopeKey ?? this.getScopeKey();
    const effectiveScopeEpoch = expectedScopeEpoch ?? this.scopeEpoch;
    const sameEpoch = this.scopeEpoch === effectiveScopeEpoch && this.getScopeKey() === scopeKey;
    const trackedLaunchId = expectedLaunchId ?? (sameEpoch ? this.terminals.get(address)?.launchId ?? null : null);
    // Only bind provenance to an explicit launchId; a scanned row without launchId must NEVER resolve or close
    // another launch's provenance by address (P1.01).
    const provenance = this.store.isClosed || !trackedLaunchId ? null : this.store.provenanceByLaunchId(trackedLaunchId);

    const handleNotLive = async (): Promise<{ outcome: "already_exited" | "unverified"; detail?: string }> => {
      if (!trackedLaunchId) {
        // Scanned/unverified entry disappeared: drop ONLY a scanned map entry and NEVER close any `launch_provenance` rows (P1.01).
        if (this.scopeEpoch === effectiveScopeEpoch && this.getScopeKey() === scopeKey) {
          const cur = this.terminals.get(address);
          if (cur && !cur.launchId) {
            this.terminals.delete(address);
            this.discovery.reapply({ flush: true });
            this.scheduleRefresh();
          }
        }
        return { outcome: "already_exited" };
      }
      // Never assume descendant/process-group exit solely from HC reporting stopped/not_found (P1.01).
      if (provenance && provenance.originSource === "launched" && provenance.endedAt === null && provenance.scopeKey === scopeKey) {
        const treeState = await this.confirmVanishedTreeExited(provenance.pid, provenance.processCreateTime);
        if (treeState !== "exited") {
          return {
            outcome: "unverified",
            detail: "root terminal disappeared from herdr-core but descendant/process-group exit could not be verified",
          };
        }
      }
      this.terminalEnded(address, undefined, provenance ? provenance.launchId : trackedLaunchId, scopeKey, effectiveScopeEpoch);
      return { outcome: "already_exited" };
    };

    if (this.detached || this.scopeEpoch !== effectiveScopeEpoch || this.getScopeKey() !== scopeKey) {
      return { outcome: "unverified", detail: "scope switched before inspecting terminal" };
    }
    let term: HcTerminal | null;
    try {
      term = await hc.get(address);
    } catch (error) {
      const code = hcErrorCode(error);
      if (code === "stopped" || code === "not_found") {
        return handleNotLive();
      }
      return { outcome: "failed", detail: "无法查询旧终端状态" };
    }
    if (this.detached || this.scopeEpoch !== effectiveScopeEpoch || this.getScopeKey() !== scopeKey) {
      return { outcome: "unverified", detail: "scope switched while inspecting terminal before termination" };
    }
    if (!term || term.state !== "live") {
      return handleNotLive();
    }
    const verification = await verifyTerminalOwnership({
      expectedScopeKey: scopeKey,
      expectedLaunchId: trackedLaunchId,
      address,
      terminal: term,
      provenance,
      readProcessCreateTime: this.options.readProcessCreateTime,
      skipProcessCreateTimeCheck: Boolean(this.options.endProcess && !this.options.readProcessCreateTime),
    });
    if (this.detached || this.scopeEpoch !== effectiveScopeEpoch || this.getScopeKey() !== scopeKey) {
      return { outcome: "unverified", detail: "scope switched while verifying terminal ownership before termination" };
    }
    if (!verification.owned) {
      if (verification.reason === "not_live") {
        return handleNotLive();
      }
      this.log("warn", `skipped ending terminal ${address} (${reason}): ${verification.reason} (${verification.detail})`);
      return { outcome: "skipped", rejectReason: verification.reason, detail: verification.detail };
    }
    if (stillIdle && !stillIdle()) return { outcome: "skipped" };
    if (this.options.endProcess) {
      const ok = await this.options.endProcess(verification.pid);
      if (!ok) return { outcome: "failed", detail: "无法结束旧终端进程" };
      return { outcome: "stopped" };
    }
    const treeOutcome = await endVerifiedProcessTreeWithOutcome(verification.pid, {
      platform: this.platform,
      expectedCreateTime: verification.provenance.processCreateTime,
      readProcessCreateTime: this.options.readProcessCreateTime,
      // Re-verify scope epoch right before taskkill, initial SIGTERM, and escalated SIGKILL (P1.03).
      shouldAbort: () => this.detached || this.scopeEpoch !== effectiveScopeEpoch || this.getScopeKey() !== scopeKey ||
        stillIdle?.() === false,
    });
    if (treeOutcome === "aborted") {
      return { outcome: "unverified", detail: "scope switched before signalling process tree" };
    }
    if (treeOutcome !== "stopped") return { outcome: "failed", detail: "无法结束旧终端进程" };
    return { outcome: "stopped" };
  }

  private async readTerminalCreateTime(pid: number | null): Promise<string | null> {
    if (!pid || !Number.isInteger(pid) || pid <= 1) return null;
    if (this.options.readProcessCreateTime) {
      return this.options.readProcessCreateTime(pid).catch(() => null);
    }
    if (this.options.endProcess) return null;
    return readProcessCreateTime(pid, { platform: this.platform }).catch(() => null);
  }

  /**
   * Synchronously stops all verified NexBot-owned terminals and embedded runtimes (AGY/ZCode)
   * belonging to the exact snapshotted scope at call entry (P0.01 / P1.01 / P1.03):
   * - Pins `targetScopeKey`, `targetScopeEpoch`, `targetHc`, and `initialTerminals` BEFORE any await;
   * - If `setScope()` switches to another scope while waiting, NEVER touches the new scope's HC,
   *   terminals, or AGY/ZCode runtimes (surfaces scope-switch interruption as `unverified` for the old scope);
   * - NEVER backfills missing launch PID / creation time from live HC listing during cleanup (P0.01);
   * - NEVER bypasses `exclusive()` on busy refs; waits boundedly and reports `unverified` if still busy (P1.03);
   * - Verifies descendant/group exit (read-only) before closing vanished terminals (P1.01).
   */
  async stopAllOwned(): Promise<StopAllOwnedResult> {
    const result: StopAllOwnedResult = {
      stopped: [],
      alreadyExited: [],
      skipped: [],
      failed: [],
      unverified: [],
      hcListStatus: "not_probed",
      runtimesStatus: "verified",
    };
    const targetScopeKey = this.getScopeKey();
    const targetScopeEpoch = this.scopeEpoch;
    this.stoppingScopes.add(targetScopeKey);
    this.cancelAllTeamCalls(
      {
        notSentError: "设备正在停止后台，暂存请求已取消（未送达）",
        unknownError: "设备正在停止后台，操作结果未知，请运行 `nex status` 或 `nex inbox` 核对状态",
      },
      { scopeKey: targetScopeKey },
    );

    // Pin target scope's HC & terminals snapshot BEFORE any await so a mid-cleanup setScope(B) can NEVER redirect cleanup to B (P1.03 / S2.03).
    const hcAcquire = this.acquireHcForCleanup();
    const targetHc = hcAcquire.hc;
    const hadHcConfigured = targetHc !== null || this.hcScope !== null || hcAcquire.reason === "lock_busy";
    const initialTerminals = new Map<string, TerminalInfo>();
    for (const [address, info] of this.terminals.entries()) {
      if (!info.scopeKey || info.scopeKey === targetScopeKey) {
        initialTerminals.set(address, info);
      }
    }

    // Drain ONLY in-flight launches belonging to `targetScopeKey`.
    const scopeLaunches = this.activeLaunchesByScope.get(targetScopeKey);
    if (scopeLaunches && scopeLaunches.size > 0) {
      await Promise.race([
        Promise.allSettled(scopeLaunches),
        sleep(5000),
      ]);
      const remainingLaunches = this.activeLaunchesByScope.get(targetScopeKey)?.size ?? 0;
      if (remainingLaunches > 0) {
        result.unverified.push({
          launchId: "active-launches",
          address: null,
          detail: `${remainingLaunches} in-flight launch(es) for scope did not finish within drain timeout`,
        });
      }
    }

    const stillSameScope = () => !this.detached && this.scopeEpoch === targetScopeEpoch && this.getScopeKey() === targetScopeKey;

    const candidates = new Map<string, { launchId: string | null; ref?: string }>();
    const terminalSource = stillSameScope() ? this.terminals : initialTerminals;
    for (const [address, info] of terminalSource.entries()) {
      if (info.scopeKey && info.scopeKey !== targetScopeKey) continue;
      const ref = info.nativeId ? cliRef(info.engine, info.nativeId) : (info.provisionalRef ?? undefined);
      candidates.set(address, { launchId: info.launchId ?? null, ref });
    }
    const allOpenProvenances = this.store.isClosed ? [] : this.store.openProvenanceForScope(targetScopeKey);
    const runtimeProvenances = allOpenProvenances.filter((prov) => Boolean(prov.address?.startsWith("runtime:")));
    const openProvenances = allOpenProvenances.filter((prov) => !prov.address?.startsWith("runtime:"));
    const pendingWithoutAddress = new Map<string, { launchId: string; engine: string }>();
    for (const prov of openProvenances) {
      if (!prov.address) {
        pendingWithoutAddress.set(prov.launchId, { launchId: prov.launchId, engine: prov.engine });
      }
    }

    // If scope switched while draining, abort cleanup on the superseded scope cleanly so the new scope is NEVER touched (P1.03 / S2.03).
    let hcListOk = false;
    const hcUsable = Boolean(targetHc && stillSameScope());
    if (targetHc && hcUsable) {
      try {
        if (stillSameScope()) await targetHc.ensureStarted();
        if (!stillSameScope()) {
          result.hcListStatus = "unavailable";
          for (const pending of pendingWithoutAddress.values()) {
            result.unverified.push({ launchId: pending.launchId, address: null, detail: "scope switched during cleanup" });
          }
          pendingWithoutAddress.clear();
          result.unverified.push({
            launchId: "scope-hc",
            address: null,
            detail: "scope switched during cleanup; original herdr-core disconnected",
          });
        } else {
          const listed = await targetHc.list({ labels: { ...HC_LABELS } });
          hcListOk = true;
          result.hcListStatus = "verified";
          for (const term of listed.terminals) {
            if (term.state !== "live") continue;
            const tLaunchId = typeof term.labels?.["nexbot.launchId"] === "string" ? term.labels["nexbot.launchId"] : null;
            if (term.labels?.["nexbot.scope"] === targetScopeKey) {
              if (tLaunchId && pendingWithoutAddress.has(tLaunchId)) {
                pendingWithoutAddress.delete(tLaunchId);
                result.unverified.push({
                  launchId: tLaunchId,
                  address: term.address,
                  detail: "launch intent lacks original launch address/PID/creation identity; skipped to prevent PID-reuse kill",
                });
                continue;
              }
              const existing = candidates.get(term.address);
              if (!existing) {
                candidates.set(term.address, { launchId: tLaunchId });
              } else if (tLaunchId && existing.launchId !== tLaunchId) {
                // Live HC reports a newer launch at this address: target the live launch for termination;
                // any superseded open provenance row will be verified independently below (P1.01).
                candidates.set(term.address, { launchId: tLaunchId });
              }
            }
          }
        }
      } catch (error) {
        result.hcListStatus = "unavailable";
        const message = error instanceof Error ? error.message : String(error);
        for (const pending of pendingWithoutAddress.values()) {
          result.unverified.push({ launchId: pending.launchId, address: null, detail: `herdr-core list failed: ${message}` });
        }
        pendingWithoutAddress.clear();
        result.unverified.push({ launchId: "scope-hc", address: null, detail: `herdr-core list failed during cleanup: ${message}` });
      }
    } else if (pendingWithoutAddress.size > 0 || candidates.size > 0 || openProvenances.length > 0 || hadHcConfigured || !stillSameScope()) {
      result.hcListStatus = "unavailable";
      const detail = !stillSameScope()
        ? "scope switched during cleanup; original herdr-core disconnected"
        : hcAcquire.reason === "lock_busy"
          ? "herdr-core endpoint lock held by another instance during cleanup"
          : "herdr-core unavailable during cleanup";
      for (const pending of pendingWithoutAddress.values()) {
        result.unverified.push({ launchId: pending.launchId, address: null, detail: stillSameScope() ? "herdr-core unavailable" : "scope switched during cleanup" });
      }
      pendingWithoutAddress.clear();
      result.unverified.push({
        launchId: "scope-hc",
        address: null,
        detail,
      });
    } else {
      // Binary unavailable without explicit `binary: null` is still `"unavailable"` (NEVER `"verified"`),
      // so prior `herdr_scope` / `herdr_address` failures cannot be falsely cleared (S2.03).
      result.hcListStatus = hcAcquire.reason === "disabled" ? "not_probed" : "unavailable";
    }

    // Enumerate EVERY open launched provenance row by launchId so an earlier open launch L1 at a reused address
    // is NEVER shadowed by a newer launch L2 (or scanned terminal) at the same address (P1.01).
    const supersededOpenProvenances: Array<ReturnType<CliLocalStore["openProvenanceForScope"]>[number]> = [];
    for (const prov of openProvenances) {
      if (!prov.address) continue;
      const ref = prov.nativeId && prov.nativeId !== PENDING_NATIVE_ID
        ? cliRef(prov.engine as CliEngine, prov.nativeId)
        : (prov.provisionalRef ?? undefined);
      const currentAtAddr = candidates.get(prov.address);
      if (!currentAtAddr) {
        candidates.set(prov.address, { launchId: prov.launchId, ref });
      } else if (currentAtAddr.launchId === prov.launchId) {
        if (!currentAtAddr.ref && ref) currentAtAddr.ref = ref;
      } else {
        supersededOpenProvenances.push(prov);
      }
    }

    for (const pending of pendingWithoutAddress.values()) {
      result.unverified.push({
        launchId: pending.launchId,
        address: null,
        detail: hcListOk ? "launch intent had no live terminal in herdr-core" : "herdr-core list unavailable",
      });
    }

    const STOP_ALL_CONCURRENCY = 8;
    const runBoundedConcurrency = async <T>(
      items: readonly T[],
      worker: (item: T) => Promise<void>,
      onError: (item: T, error: unknown) => void,
    ): Promise<void> => {
      if (items.length === 0) return;
      const limit = Math.max(1, Math.min(STOP_ALL_CONCURRENCY, items.length));
      let cursor = 0;
      const runners = Array.from({ length: limit }, async () => {
        for (;;) {
          const index = cursor++;
          if (index >= items.length) return;
          const item = items[index]!;
          try {
            await worker(item);
          } catch (error) {
            onError(item, error);
          }
        }
      });
      await Promise.all(runners);
    };

    // Group candidates sharing the same `meta.ref` into one sequential bucket to preserve per-ref
    // mutual exclusion while stopping independent terminals in parallel (bounded concurrency 8).
    const candidateBuckets: Array<Array<[string, { launchId: string | null; ref?: string }]>> = [];
    const bucketsByRef = new Map<string, Array<[string, { launchId: string | null; ref?: string }]>>();
    for (const entry of candidates.entries()) {
      const ref = entry[1].ref;
      if (ref) {
        let bucket = bucketsByRef.get(ref);
        if (!bucket) {
          bucket = [];
          bucketsByRef.set(ref, bucket);
          candidateBuckets.push(bucket);
        }
        bucket.push(entry);
      } else {
        candidateBuckets.push([entry]);
      }
    }

    const stopCandidate = async ([address, meta]: [string, { launchId: string | null; ref?: string }]): Promise<void> => {
      if (!targetHc || !hcUsable || !stillSameScope()) {
        result.unverified.push({
          launchId: meta.launchId ?? address,
          address,
          detail: stillSameScope() ? "herdr-core unavailable" : "scope switched during cleanup",
        });
        return;
      }
      const stopOne = async () => {
        if (!stillSameScope()) {
          result.unverified.push({
            launchId: meta.launchId ?? address,
            address,
            detail: "scope switched before terminal termination",
          });
          return;
        }
        const ended = await this.endOwnedTerminal(
          targetHc,
          address,
          "stop_all_owned",
          meta.launchId,
          targetScopeKey,
          targetScopeEpoch,
        );
        if (ended.outcome === "stopped") {
          let confirmed = false;
          const deadline = Date.now() + 2500;
          while (Date.now() < deadline) {
            try {
              const after = await targetHc.get(address);
              if (after.state !== "live") { confirmed = true; break; }
            } catch (error) {
              const code = hcErrorCode(error);
              if (code === "stopped" || code === "not_found") { confirmed = true; break; }
            }
            await sleep(80);
          }
          if (confirmed) {
            this.terminalEnded(address, undefined, meta.launchId, targetScopeKey, targetScopeEpoch);
            result.stopped.push(address);
          } else {
            result.failed.push({ address, detail: "terminal still live after signal", ...(meta.launchId ? { launchId: meta.launchId } : {}) });
          }
        } else if (ended.outcome === "already_exited") {
          result.alreadyExited.push(address);
        } else if (ended.outcome === "unverified") {
          result.unverified.push({
            launchId: meta.launchId ?? address,
            address,
            detail: ended.detail ?? "process tree exit unverified",
          });
        } else if (ended.outcome === "skipped") {
          result.skipped.push({
            address,
            reason: ended.rejectReason ?? "unproven_origin",
            detail: ended.detail ?? "unproven terminal",
          });
        } else {
          result.failed.push({ address, detail: ended.detail ?? "stop failed", ...(meta.launchId ? { launchId: meta.launchId } : {}) });
        }
      };
      try {
        if (meta.ref && stillSameScope()) {
          // Wait boundedly for an active exclusive session op on THIS scope epoch instead of bypassing mutual exclusion (P1.03).
          const busyKey = this.scopeRefKey(meta.ref, targetScopeEpoch);
          if (this.busyRefs.has(busyKey)) {
            const busyWait = this.busyPromises.get(busyKey);
            if (busyWait) await Promise.race([busyWait, sleep(2500)]);
          }
          // Re-verify scope epoch immediately after waiting on busyWait (P1.03 / S2.03).
          // NEVER fabricate a `launchId` from `meta.ref` for scanned terminals lacking `launchId`!
          if (!stillSameScope()) {
            result.unverified.push({
              launchId: meta.launchId ?? "",
              address,
              detail: `scope switched while waiting for busy session (${meta.ref}) during cleanup`,
            });
            return;
          }
          if (this.busyRefs.has(busyKey)) {
            result.unverified.push({
              launchId: meta.launchId ?? "",
              address,
              detail: `session (${meta.ref}) remained busy during cleanup; refused to bypass exclusive lock`,
            });
            return;
          }
          try {
            await this.exclusive(meta.ref, stopOne, true, targetScopeEpoch);
          } catch (error) {
            if (error instanceof OpFailure && error.code === "busy") {
              result.unverified.push({
                launchId: meta.launchId ?? "",
                address,
                detail: `session (${meta.ref}) became busy during cleanup`,
              });
            } else {
              throw error;
            }
          }
        } else if (!stillSameScope()) {
          result.unverified.push({
            launchId: meta.launchId ?? "",
            address,
            detail: "scope switched during cleanup",
          });
        } else {
          await stopOne();
        }
      } catch (error) {
        result.failed.push({
          address,
          detail: error instanceof Error ? error.message : String(error),
          ...(meta.launchId ? { launchId: meta.launchId } : {}),
        });
      }
    };

    await runBoundedConcurrency(
      candidateBuckets,
      async (bucket) => {
        for (const entry of bucket) {
          await stopCandidate(entry);
        }
      },
      (bucket, error) => {
        const detail = error instanceof Error ? error.message : String(error);
        for (const [address, meta] of bucket) {
          result.failed.push({
            address,
            detail,
            ...(meta.launchId ? { launchId: meta.launchId } : {}),
          });
        }
      },
    );

    // Independently verify (read-only, never signalling live address) every superseded open launch at a reused address (P1.01).
    await runBoundedConcurrency(
      supersededOpenProvenances,
      async (oldProv) => {
        if (oldProv.originSource !== "launched") return;
        if (!stillSameScope()) {
          result.unverified.push({
            launchId: oldProv.launchId,
            address: oldProv.address,
            detail: "scope switched during cleanup before superseded launch tree could be verified",
          });
          return;
        }
        const treeState = await this.confirmVanishedTreeExited(oldProv.pid, oldProv.processCreateTime);
        if (treeState === "exited") {
          if (!this.store.isClosed && oldProv.address) {
            this.store.endTerminal(oldProv.address, undefined, { launchId: oldProv.launchId, scopeKey: targetScopeKey });
            this.workerExited(oldProv.launchId, targetScopeKey);
          }
          if (oldProv.address) result.alreadyExited.push(oldProv.address);
        } else {
          result.unverified.push({
            launchId: oldProv.launchId,
            address: oldProv.address,
            detail: "earlier launch at reused address still has unverified descendants or process group",
          });
        }
      },
      (oldProv, error) => {
        result.unverified.push({
          launchId: oldProv.launchId,
          address: oldProv.address,
          detail: `superseded launch verification failed: ${error instanceof Error ? error.message : String(error)}`,
        });
      },
    );

    // Only close shared AGY/ZCode/Pi runtimes if scope did NOT switch to another account during cleanup (P1.03 / S2.03).
    let runtimesUnverified = false;
    if (stillSameScope()) {
      const runtimeClosures = await Promise.allSettled([this.agy.close(), this.zcode.close(), this.pi.close()]);
      if (runtimeClosures[0].status === "rejected") {
        runtimesUnverified = true;
        result.failed.push({ address: "runtime:agy", detail: String(runtimeClosures[0].reason) });
      }
      if (runtimeClosures[1].status === "rejected") {
        runtimesUnverified = true;
        result.failed.push({ address: "runtime:zcode", detail: String(runtimeClosures[1].reason) });
      }
      if (runtimeClosures[2].status === "rejected") {
        runtimesUnverified = true;
        result.failed.push({ address: "runtime:pi", detail: String(runtimeClosures[2].reason) });
      }
      let proxyToShutdown = this.stdioProxy;
      if (!proxyToShutdown && this.stdioProxyEnabled) {
        const statePaths = resolveStdioProxyPaths(this.options.dir, targetScopeKey, this.platform);
        if (existsSync(statePaths.statePath)) {
          proxyToShutdown = new StdioProxyClient({
            dir: this.options.dir,
            scopeKey: targetScopeKey,
            platform: this.platform,
            env: this.options.env ?? process.env,
            homedir: this.options.homedir,
            nodePath: this.options.hookNode ?? process.execPath,
          });
        }
      }
      if (proxyToShutdown) {
        const proxyRes = await proxyToShutdown.shutdown().catch((error) => ({
          ok: false,
          unverifiedPids: [] as number[],
          error: String(error),
        }));
        if (!proxyRes.ok) {
          runtimesUnverified = true;
          if (proxyRes.unverifiedPids.length > 0) {
            for (const pid of proxyRes.unverifiedPids) {
              result.unverified.push({
                launchId: `stdio-proxy:${pid}`,
                address: "runtime:stdio-proxy",
                detail: `stdio-proxy-host or managed child pid=${pid} could not be verified exited`,
              });
            }
          } else {
            result.failed.push({
              address: "runtime:stdio-proxy",
              detail: "error" in proxyRes ? proxyRes.error : "stdio-proxy shutdown unverified",
            });
          }
        }
        if (this.stdioProxy === proxyToShutdown && !this.injectedStdioProxy) {
          this.stdioProxy = null;
          this.stdioProxyScopeKey = null;
          this.stdioProxyReclaim = null;
        }
      }
    } else {
      runtimesUnverified = true;
      result.unverified.push({
        launchId: "scope-runtimes",
        address: null,
        detail: "scope switched during cleanup; skipped closing active AGY/ZCode/Pi runtimes",
      });
    }

    // Verify & stop any crash-persisted AGY/ZCode child processes recorded in `cli-agents.db` (S2.07).
    // NEVER signal a bare PID without verified `processCreateTime`; unverified descendants stay `unverified`.
    await runBoundedConcurrency(
      runtimeProvenances,
      async (rtProv) => {
        if (rtProv.originSource !== "launched") return;
        if (!stillSameScope()) {
          runtimesUnverified = true;
          result.unverified.push({
            launchId: rtProv.launchId,
            address: rtProv.address,
            detail: "scope switched during cleanup before runtime process verification",
          });
          return;
        }
        if (!rtProv.pid || !rtProv.processCreateTime) {
          runtimesUnverified = true;
          result.unverified.push({
            launchId: rtProv.launchId,
            address: rtProv.address,
            detail: "persisted runtime process lacks verified PID/createTime; refused bare-PID kill",
          });
          return;
        }
        const outcome = await endVerifiedProcessTreeWithOutcome(rtProv.pid, {
          platform: this.platform,
          expectedCreateTime: rtProv.processCreateTime,
          readProcessCreateTime: this.options.readProcessCreateTime,
          shouldAbort: () => !stillSameScope(),
        });
        if (outcome === "stopped") {
          if (!this.store.isClosed && rtProv.address) {
            this.store.endTerminal(rtProv.address, undefined, { launchId: rtProv.launchId, scopeKey: targetScopeKey });
          }
          if (rtProv.address) result.stopped.push(rtProv.address);
        } else {
          runtimesUnverified = true;
          result.unverified.push({
            launchId: rtProv.launchId,
            address: rtProv.address,
            detail: outcome === "aborted" ? "runtime process stop aborted on scope switch" : "persisted runtime process tree could not be verified exited",
          });
        }
      },
      (rtProv, error) => {
        runtimesUnverified = true;
        result.unverified.push({
          launchId: rtProv.launchId,
          address: rtProv.address,
          detail: `persisted runtime verification failed: ${error instanceof Error ? error.message : String(error)}`,
        });
      },
    );
    result.runtimesStatus = runtimesUnverified ? "unverified" : "verified";
    return result;
  }

  private retainWorkerArchive(ref: CliSessionRef, retain: boolean): void {
    if (this.store.isClosed || this.workerArchiveHints.has(ref) === retain) return;
    const scope = this.getScopeKey();
    this.store.hintWorkerArchive(scope, ref, retain);
    this.workerArchiveHints = this.store.workerArchiveHints(scope);
  }

  private async opArchive({ ref, archived, workerHistoryAt }: CliOpArgs["archive"]): Promise<CliOpResult["archive"]> {
    const epoch = this.scopeEpoch;
    if (workerHistoryAt !== undefined) await this.discovery.refresh({ flush: true });
    const row = this.session(ref);
    const driver = this.driver(row.engine);
    if (!driver?.archive) throw new OpFailure("invalid", "此工具不支持归档会话");
    if (workerHistoryAt !== undefined) {
      // Bulk cleanup must never close a terminal or interrupt a user who has
      // since opened the worker. Both archive and restore require a fresh row.
      const key = this.scopeRefKey(ref, epoch);
      if (this.detached || epoch !== this.scopeEpoch || !this.discovery.lastRefreshOk ||
          row.workerSpace || row.lastActivityAt !== workerHistoryAt || !!row.archived === archived ||
          this.otherWriter(row) !== "no" || row.writerUnknown || row.waitingFor || row.liveIn || row.sendVia ||
          this.addressFor(ref) || this.observedAddressFor(ref) || this.watches.has(ref) ||
          this.activeLeadRefs.has(ref) || this.activeWorkerRefs.has(ref) || this.resumingWorkers.has(key) ||
          this.hooks?.pendingFor(ref) || this.screens.hasPendingFor(ref) || this.codexQuestions.hasPendingFor(ref) ||
          this.sessionLanes.get(key)?.queue.length || this.sessionSignal(ref, epoch)?.aborted) {
        throw new OpFailure("conflict", "工人会话已变化或正在使用，请重新预览");
      }
      // Register before the file moves: a background scan or a late receipt
      // can otherwise drop this entry from a full session directory.
      if (archived) this.retainWorkerArchive(ref, true);
    } else {
      await this.prepareSessionMutation(ref, row, archived ? "archive" : "restore");
    }
    if (archived) this.forgetWorkerDelivery(ref);
    await driver.archive(ref, row, archived);
    if (!archived && epoch === this.scopeEpoch) this.retainWorkerArchive(ref, false);
    await this.discovery.refresh({ flush: true });
    return {};
  }

  private async opDelete({ ref }: CliOpArgs["delete"]): Promise<CliOpResult["delete"]> {
    const epoch = this.scopeEpoch;
    if (!this.discovery.get(ref)) {
      const status = await this.discovery.refreshWithStatus({ flush: true });
      if (!this.discovery.get(ref)) {
        if (!status.ok) {
          throw new OpFailure("unknown", "扫描会话目录失败，无法确认会话状态");
        }
        if (status.truncated || this.discovery.snapshot().length >= MAX_SESSIONS) {
          throw new OpFailure("unknown", "会话列表已达上限，无法确认旧会话是否已从磁盘移除");
        }
      }
    }
    const row = this.session(ref);
    const driver = this.driver(row.engine);
    if (!driver?.deleteSession) throw new OpFailure("invalid", "此工具不支持删除会话");
    this.forgetWorkerDelivery(ref);
    await this.prepareSessionMutation(ref, row, "delete");
    await driver.deleteSession(ref, row);
    if (epoch === this.scopeEpoch) this.retainWorkerArchive(ref, false);
    await this.discovery.refresh({ flush: true });
    return {};
  }

  private async opHistoryImage({ ref, itemId, locator }: CliOpArgs["history_image"]) {
    const row = this.session(ref);
    const file = this.discovery.transcriptFor(ref);
    const live = this.watches.get(ref)?.reader;
    const reader = file && row.engine !== "pi" ? live ?? new TranscriptReader({ path: file, engine: row.engine, watch: false }) : undefined;
    const chat = !reader ? this.watchSourceFor(ref, row) : null;
    try {
      const source = reader ? await reader.imageSource(itemId, locator)
        : await chat?.db.imageSource?.(chat.chat.threadId, itemId, locator);
      if (!source) throw new OpFailure("not_found");
      let bytes: Buffer;
      let isVideo = false;
      if (source.kind === "inline") {
        if (source.value.length > Math.ceil(maxImageSourceBytes / 3) * 4) throw new OpFailure("too_large");
        bytes = Buffer.from(source.value, "base64");
      } else {
        // Reject UNC/device names before any OS call (including Windows network authentication).
        const name = source.value;
        isVideo = isVideoFileName(name);
        if (/^[\\/]{2}/.test(name) || Array.from(name).some(char => char.charCodeAt(0) < 32) || !/\.(?:png|jpe?g|webp|mp4|m4v|webm|mov)$/i.test(name) || /^[a-z]+:(?![\\/])/i.test(name)) throw new OpFailure("invalid");
        const target = path.resolve(row.cwd, name);
        if (/^[\\/]{2}/.test(target)) throw new OpFailure("invalid");
        if (source.kind === "marker" || source.kind === "markdown") {
          // Text links may resolve only within this workspace or this session's image directory.
          const roots = source.kind === "marker" ? [path.resolve(row.configDir, "image-cache", row.nativeId)]
            : [row.cwd, path.resolve(row.configDir, "generated_images", row.nativeId)].filter(Boolean);
          const inside = (candidate: string) => roots.some(root => {
            const rel = path.relative(root, candidate);
            return !!rel && !rel.startsWith("..") && !path.isAbsolute(rel);
          });
          if (!inside(target) || !inside(await realpath(target))) throw new OpFailure("invalid");
        }
        const handle = await open(target, "r");
        try {
          const info = await handle.stat();
          if (!info.isFile() || !info.size) throw new OpFailure("not_found");
          const sizeLimit = isVideo ? CLI_VIDEO_MAX_BYTES : maxImageSourceBytes;
          if (info.size > sizeLimit) throw new OpFailure("too_large");
          bytes = Buffer.alloc(info.size);
          let pos = 0;
          while (pos < bytes.length) {
            const { bytesRead } = await handle.read(bytes, pos, bytes.length - pos, pos);
            if (!bytesRead) throw new OpFailure("not_found");
            pos += bytesRead;
          }
        } finally { await handle.close(); }
      }
      if (isVideo) {
        if (!cliVideoMime(bytes)) throw new OpFailure("invalid", "视频格式不受支持");
        return { data: bytes.toString("base64") };
      }
      const preview = await compressImagePreview(bytes).catch(() => { throw new OpFailure("invalid", "图片压缩失败"); });
      return { data: preview.toString("base64") };
    } catch (error) {
      if (error instanceof OpFailure) throw error;
      throw new OpFailure("not_found");
    } finally { if (reader && reader !== live) reader.close(); }
  }

  private watchEpoch(ref: CliSessionRef, floor = 1): number {
    const watch = this.watches.get(ref);
    return watch?.reader?.epoch ?? watch?.app?.diff.currentEpoch ?? watch?.initialEpoch ?? Math.max(floor, this.transcriptEpochs.get(ref)?.epoch ?? 1);
  }

  /** Reads without a compact subscription borrow the existing source, or open a
   * short-lived one. Never install a watch just to serve a GET. */
  private async readConversation(args: CliOpArgs["read"], row: CliSessionWire, watch: Watch | undefined, epoch: number): Promise<ReaderPage> {
    const options = { ...args, view: args.view! };
    const compact = watch?.compact;
    if (compact?.epoch === epoch) {
      await compact.ready;
      if (watch?.compact !== compact) throw new OpFailure("unknown");
      const page = await compact.index.read(options);
      if (watch.compact !== compact) throw new OpFailure("unknown");
      return page;
    }
    let source: ConversationSource;
    let close: (() => void) | undefined;
    if (watch?.reader) source = { reader: watch.reader };
    else if (watch?.app) source = conversationSource(row.engine, watch.app.page);
    else {
      const file = this.discovery.transcriptFor(args.ref);
      const driver = this.driver(row.engine);
      const chat = !file || driver?.read ? this.watchSourceFor(args.ref, row) : null;
      if (chat) {
        const history = chatPages(chat);
        source = conversationSource(row.engine, history.page);
        close = history.close;
      } else if (file) {
        const reader = new TranscriptReader({ path: file, engine: row.engine, watch: false, initialEpoch: epoch });
        source = { reader };
        close = () => reader.close();
      } else if (driver?.read) {
        source = conversationSource(row.engine, async ({ before, limit }) =>
          await driver.read!(args.ref, row, before, limit) ?? { items: [], more: false });
      } else return { items: [], more: false };
    }
    const index = new ConversationIndex(source, isActive(row), { streamThinking: row.engine !== "claude" && row.engine !== "codex" });
    try { return await index.read(options); } finally { index.close(); close?.(); }
  }

  private async opRead(args: CliOpArgs["read"]): Promise<CliOpResult["read"]> {
    const row = this.session(args.ref);
    const limit = args.activity ? MAX_ITEMS_PER_MESSAGE : args.limit ?? PAGE_SIZE;
    const watch = this.watches.get(args.ref);
    const link = this.link_;
    // The initial read and the watch arrive together. Wait for format detection before mapping any records.
    if (watch?.starting) await watch.starting;
    if (watch?.reader && (!args.before || args.view)) await watch.reader.poll();
    if (watch?.app && args.view) await watch.app.poll();
    const epoch = this.watchEpoch(args.ref, args.epochFloor);
    const current = () => this.link_ === link && this.watches.get(args.ref) === watch && this.watchEpoch(args.ref, args.epochFloor) === epoch;
    if (!current()) throw new OpFailure("unknown");
    if (args.view) {
      const page = await this.readConversation(args, row, watch, epoch);
      if (!current()) throw new OpFailure("unknown");
      if (page.items.length > MAX_ITEMS_PER_MESSAGE || Buffer.byteLength(JSON.stringify(page.items)) > REPLY_RESULT_LIMIT - 256) {
        throw new OpFailure("too_large");
      }
      return { ...page, epoch, view: args.view };
    }
    let page = args.activity && watch?.app
      ? await watch.app.page({ limit })
      : await this.driver(row.engine)?.read?.(args.ref, row, args.before, limit);
    if (!page) {
      const file = this.discovery.transcriptFor(args.ref);
      if (file) {
        const reader = watch?.reader ?? new TranscriptReader({ path: file, engine: row.engine, watch: false, initialEpoch: epoch });
        try {
          page = await reader.page({ before: args.before, limit });
        } finally {
          if (reader !== watch?.reader) reader.close();
        }
      } else {
        const source = this.watchSourceFor(args.ref, row);
        page = source ? await source.db.page(source.chat.threadId, { before: args.before, limit }) : { items: [], more: false };
      }
    }
    if (!current()) throw new OpFailure("unknown");
    // The inspector needs open tasks, not a raw transcript alongside compact pushes.
    if (args.activity) {
      const activity = boundedSessionActivity(page.items.slice(-MAX_ITEMS_PER_MESSAGE), this.discovery.get(args.ref)?.state ?? row.state);
      return { items: [], more: false, epoch, activity };
    }
    return { ...page, epoch };
  }

  private async opWatch(args: CliOpArgs["watch"]): Promise<Record<string, never>> {
    const row = this.session(args.ref);
    const existing = this.watches.get(args.ref);
    const epoch = this.watchEpoch(args.ref);
    if (existing && epoch < (args.epochFloor ?? 1)) {
      this.closeWatch(existing);
    } else if (existing?.reader || existing?.app) {
      // A view change is a subscription change, not a source rewind. Change
      // routing synchronously, before an older reset or a slow DB poll returns.
      const subscription = ++existing.subscription;
      existing.view = args.view;
      if (!args.view) {
        existing.compact?.index.close();
        existing.compact = undefined;
      }
      if (existing.starting) await existing.starting;
      if (existing.subscription !== subscription) return {};
      if (existing.reader) await existing.reader.poll();
      else await existing.app?.poll();
      if (existing.subscription !== subscription) return {};
      const generation = this.watchEpoch(args.ref);
      const page = existing.reader && args.view !== "conversation" ? await existing.reader.page() : existing.app?.latest;
      await this.resetWatch(existing, page ?? { items: [], more: false }, generation, subscription);
      return {};
    }
    const watch: Watch = { ref: args.ref, engine: row.engine, reader: null, initialEpoch: Math.max(epoch, args.epochFloor ?? 1), view: args.view, subscription: 1 };
    this.watches.set(args.ref, watch);
    await this.startWatch(watch);
    if (args.view && this.watches.get(args.ref) === watch && !watch.reader && !watch.app) {
      this.sendItems(watch.ref, [], { view: "conversation", epoch: watch.initialEpoch, reset: true });
    }
    return {};
  }

  private opUnwatch(args: CliOpArgs["unwatch"]): Record<string, never> {
    const watch = this.watches.get(args.ref);
    if (watch) this.closeWatch(watch);
    this.watches.delete(args.ref);
    return {};
  }

  /** The installed CLI, or null. No retry and no cache reset: callers that can live without it use this. */
  private async findCli(engine: CliEngine): Promise<string | null> {
    const find = this.options.resolveCli ?? ((name: CliEngine) => resolveCli(name, { platform: this.platform, ...(this.options.env ? { env: this.options.env } : {}) }));
    try {
      return await find(engine);
    } catch {
      return null;
    }
  }

  private async cliPath(engine: CliEngine): Promise<string> {
    const find = this.options.resolveCli ?? ((name: CliEngine) => resolveCli(name, { platform: this.platform, ...(this.options.env ? { env: this.options.env } : {}) }));
    let file = await find(engine);
    if (!file && !this.options.resolveCli) {
      clearCliCache();
      file = await find(engine);
    }
    if (!file) throw new OpFailure("cli_missing");
    return file;
  }

  /** Claude Code applies user settings over process env, so pass launch overrides in --settings too. */
  private async applyLaunchOverrides(plan: { env: Record<string, string> }): Promise<Record<string, string>> {
    const { networkProxy } = this.teamConfig;
    const proxy = networkProxy === "off" ? {} : await (this.options.systemProxy ?? systemProxyEnvironment)(
      this.platform, this.options.env ?? process.env,
    ).catch(() => ({}));
    plan.env = { ...plan.env, ...proxy };
    return proxy;
  }

  /** Claude Code settings of an API account; null for every other account. */
  private accountSettings(resolved: ResolvedAccount | null): { env: Record<string, string>; dir: string } | null {
    if (!resolved) return null;
    try {
      return this.accounts.claudeLaunchSettings(resolved);
    } catch (error) {
      throw new OpFailure("conflict", error instanceof Error ? error.message : "账号配置不可用");
    }
  }

  private async writeClaudeLaunchSettings(engine: CliEngine, plan: { argv: string[] }, overrides: Record<string, string>, dir = this.options.dir): Promise<string | undefined> {
    const settings = engine === "claude" ? claudeNetworkSettings(overrides) : null;
    if (!settings) return undefined;
    // Concurrent launches can have different overrides before either terminal has read its file.
    const key = createHash("sha256").update(settings).digest("hex").slice(0, 16);
    const file = path.join(dir, `claude-launch-${key}.json`);
    await mkdir(dir, { recursive: true });
    writeFileAtomicIfChanged(file, settings, { mode: 0o600, durable: false });
    plan.argv.push("--settings", file);
    return file;
  }

  private activeClaudeLaunchFiles(targetId: string): Set<string> {
    const keep = new Set<string>();
    for (const [address, info] of this.terminals) {
      if (info.engine !== "claude" || this.accountIdForTerminal(address) !== targetId) continue;
      if (info.nativeId) {
        const file = this.streamObserver.settingsFileFor(cliRef("claude", info.nativeId));
        if (file) keep.add(file);
      }
      if (info.launchSettingsFile) keep.add(info.launchSettingsFile);
    }
    return keep;
  }

  /** Attaches NexBot collaboration system instructions and stdio MCP config to a managed
   * Claude Code session. Both live in private 0600 files so neither Windows argv limits
   * nor `ps` exposure are triggered. */
  private async writeClaudeTeamArgs(
    plan: { argv: string[] },
    ref: CliSessionRef,
    teamEnv: Record<string, string>,
    isWorker: boolean,
  ): Promise<void> {
    if (!isWorker) {
      const prompt = sessionInstruction(this.teamConfig.dispatchMode);
      if (prompt) {
        const key = createHash("sha256").update(prompt).digest("hex").slice(0, 16);
        const file = path.join(this.options.dir, `claude-prompt-${key}.txt`);
        await mkdir(this.options.dir, { recursive: true });
        writeFileAtomicIfChanged(file, prompt, { mode: 0o600, durable: false });
        plan.argv.push("--append-system-prompt-file", file);
      }
    }
    if (teamEnv.NEX_PIPE && teamEnv.NEX_SESSION) {
      const { mcpScript } = this.ensureTeamBinPaths();
      const config = claudeMcpConfigJson({
        node: this.options.hookNode ?? process.execPath,
        mcpScript,
        pipe: teamEnv.NEX_PIPE,
        httpUrl: teamEnv.NEX_HTTP,
        sessionToken: teamEnv.NEX_SESSION,
        isWorker,
      });
      const key = createHash("sha256").update(ref).digest("hex").slice(0, 16);
      const file = path.join(this.options.dir, `claude-mcp-${key}.json`);
      await mkdir(this.options.dir, { recursive: true });
      writeFileAtomicIfChanged(file, config, { mode: 0o600, durable: false });
      plan.argv.push("--mcp-config", file);
    }
  }

  private launchEnvironment(engine: CliEngine, configDir: string | undefined): Record<string, string> {
    const homedir = this.options.homedir ?? os.homedir();
    const env = launchEnv(engine, { platform: this.platform, homedir, ...(this.options.env ? { env: this.options.env } : {}) });
    return { ...env, ...harnessConfigEnv(engine, configDir, homedir, this.platform) };
  }

  private resolvedCodexHome(planEnv: Record<string, string>, fallbackConfigDir?: string): string {
    return (
      planEnv.CODEX_HOME ||
      fallbackConfigDir ||
      this.launchEnvironment("codex", undefined).CODEX_HOME ||
      path.join(this.options.homedir ?? os.homedir(), ".codex")
    );
  }

  /** Reads `[mcp_servers.<name>]` names already declared in the target Codex home's `config.toml`
   * so single-launch `-c mcp_servers.<name>.*` overrides never collide with user-configured servers. */
  private codexTakenMcpNames(planEnv: Record<string, string>, fallbackConfigDir?: string): Set<string> {
    const baseEnv = this.options.env ?? process.env;
    const codexHome = this.resolvedCodexHome(planEnv, fallbackConfigDir);
    return codexConfigMcpServerNames({ ...baseEnv, ...planEnv, CODEX_HOME: codexHome });
  }

  /** Disables NexBot's global native MCP block on managed Codex launches ONLY when `config.toml`
   * under the active `CODEX_HOME` is confirmed to contain our own managed block (never a user table). */
  private codexDisableNativeMcpArgs(planEnv: Record<string, string>, fallbackConfigDir?: string): string[] {
    const codexHome = this.resolvedCodexHome(planEnv, fallbackConfigDir);
    return hasManagedNativeMcp(codexHome)
      ? ["-c", `mcp_servers.${NATIVE_MCP_SERVER}.enabled=false`]
      : [];
  }

  private async launchOptions(
    engine: CliEngine,
    args: CliLaunchOptions,
    configDir?: string,
    sessionModel?: string,
    fallback?: CliPermissionMode,
    resolvedAccount?: ResolvedAccount | null,
  ) {
    let effort = args.effort;
    if (harnessFor(engine)?.features.modelPicker) {
      const env = { ...(this.options.env ?? process.env), ...this.launchEnvironment(engine, configDir) };
      const catalog = await cliModels(engine, {
        platform: this.platform,
        env,
        homedir: this.options.homedir,
        ...(resolvedAccount?.row.api
          ? {
              launchSettings: this.accountSettings(resolvedAccount)?.env,
              apiModels: this.accounts.apiModels(resolvedAccount),
              apiModel: resolvedAccount.row.api.model,
            }
          : {}),
      });
      const model = args.model ?? sessionModel ?? catalog.current ?? "";
      effort = resolveCliEffort(engine, cliModelEfforts(engine, catalog.models, model), effort ?? catalog.currentEffort);
    }
    return { ...launchOptionsOf(args, fallback), ...(effort === undefined ? {} : { effort }) };
  }

  /** Runs the planned terminal; a taken name gets one retry with a fresh one. Returns exact HC + generation used (P1.02 / P1.04 / R4.01). */
  private async runTerminal(
    hc: HcLike,
    engine: CliEngine,
    plan: { argv: string[]; cwd: string; env: Record<string, string>; name: string; labels: Record<string, string> },
    size: { cols: number; rows: number },
    hcContext: { launchId: string; scopeKey: string; scopeEpoch: number; socket: string | null; hcGeneration: number; registeredGen: number | null; holdsCrossLock?: boolean },
    beforeSpawn?: () => void,
  ): Promise<{ terminal: HcTerminal; hc: HcLike; hcGeneration: number }> {
    const assertStillBound = (expectedHc: HcLike, expectedGen: number) => {
      if (
        this.detached ||
        this.scopeEpoch !== hcContext.scopeEpoch ||
        this.getScopeKey() !== hcContext.scopeKey ||
        this.stoppingScopes.has(hcContext.scopeKey) ||
        this.hc !== expectedHc ||
        this.hcGeneration !== expectedGen
      ) {
        throw new OpFailure("paused", "作用域已切换或正在停止，已中止终端启动");
      }
    };
    assertStillBound(hc, hcContext.hcGeneration);
    // Resumed threads can have an older CLI version in their rollout than the terminal that now owns them.
    const version = engine === "codex" ? /^codex-cli (\d+\.\d+\.\d+)$/.exec(this.engines.find((e) => e.engine === engine)?.version ?? "")?.[1] : undefined;
    const labels = engine === "codex" ? { ...plan.labels,
      ...(version ? { "nexbot.codex-version": version } : {}),
      ...(plan.env.CODEX_HOME ? { "nexbot.codex-home": plan.env.CODEX_HOME } : {}),
    } : plan.labels;
    // Apply after the team CLI has prefixed PATH, for new, resumed and forked terminals alike.
    const env = engine === "codex" && this.platform === "win32"
      ? { ...plan.env, ...await windowsCodexShellPath(this.options.env ?? process.env, plan.env) }
      : plan.env;
    const params: HcRunParams = { argv: plan.argv, cwd: plan.cwd, env, name: plan.name, labels, size, keep: false };
    beforeSpawn?.();
    try {
      const terminal = await hc.run(params);
      return { terminal, hc, hcGeneration: hcContext.hcGeneration };
    } catch (error) {
      if (beforeSpawn) throw error; // The one-shot worker binding cannot be retried on another HC.
      const kind = (error as { kind?: string }).kind;
      const message = error instanceof Error ? error.message : String(error);
      if (kind === "name_taken") {
        assertStillBound(hc, hcContext.hcGeneration);
        const terminal = await hc.run({ ...params, name: terminalName(engine, randomBytes(4).toString("hex")) });
        return { terminal, hc, hcGeneration: hcContext.hcGeneration };
      }
      if (kind === "unavailable" && STALE_CORE_BUILD.test(message)) {
        // The stale HC explicitly rejected `run` without spawning anything. Mark this launch as confirmed-no-spawn
        // while replacing the stale HC, and clear it immediately before any retry `hc.run` (R10.01).
        this.confirmedNoSpawnLaunches.add(hcContext.launchId);
        try {
          const replaced = await this.replaceStaleCore(
            hc,
            hcContext.socket,
            hcContext.scopeKey,
            hcContext.scopeEpoch,
            hcContext.registeredGen,
            Boolean(hcContext.holdsCrossLock),
          );
          if (replaced) {
            assertStillBound(replaced.hc, replaced.hcGeneration);
            this.confirmedNoSpawnLaunches.delete(hcContext.launchId);
            const terminal = await replaced.hc.run(params);
            return { terminal, hc: replaced.hc, hcGeneration: replaced.hcGeneration };
          }
          if (this.detached || this.scopeEpoch !== hcContext.scopeEpoch || this.getScopeKey() !== hcContext.scopeKey || this.stoppingScopes.has(hcContext.scopeKey)) {
            throw new OpFailure("paused", "作用域已切换或正在停止，已中止替换旧终端管理器");
          }
          throw new OpFailure("hc_unavailable", "终端组件已更新，需先结束本机正在运行的会话");
        } finally {
          this.confirmedNoSpawnLaunches.delete(hcContext.launchId);
        }
      }
      // nothing started: herdr-core could not spawn the program or has no holder for it
      if (kind === "unavailable" || kind === "spawn_failed") {
        this.log("warn", `herdr-core could not start a terminal: ${message}`);
        throw new OpFailure("hc_unavailable");
      }
      throw error;
    }
  }

  /** herdr-core outlives the client and refuses holders built from a binary other than its own, so a core
   * left from before an update cannot start terminals. Requires exact original HC instance, socket, scope,
   * scopeEpoch, live DB registration matching `expectedRegisteredGen`, and cross-process endpoint lock (P1.04 / R4.01). */
  private async replaceStaleCore(
    staleHc: HcLike,
    staleSocket: string | null,
    staleScopeKey: string,
    staleScopeEpoch: number,
    expectedRegisteredGen: number | null,
    holdsCrossLock = false,
  ): Promise<{ hc: HcLike; hcGeneration: number } | null> {
    if (!staleSocket || expectedRegisteredGen === null || (this.options.hc && !this.options.stopIdleHc) || this.stoppingScopes.has(staleScopeKey)) return null;
    if ((this.activeLaunchesByScope.get(staleScopeKey)?.size ?? 0) > 1) return null;
    if (this.endpointExclusive || this.endpointUsers > 1) return null;
    const stillSameOriginal = () =>
      !this.detached &&
      !this.stoppingScopes.has(staleScopeKey) &&
      this.scopeEpoch === staleScopeEpoch &&
      this.getScopeKey() === staleScopeKey &&
      this.hc === staleHc &&
      this.hcScope?.socket === staleSocket;
    if (!stillSameOriginal()) return null;
    this.endpointExclusive = true;
    try {
      if (!stillSameOriginal() || this.store.isClosed) return null;
      const releaseCrossLock = holdsCrossLock ? null : this.tryAcquireCrossProcessEndpointLock(staleSocket);
      if (!holdsCrossLock && !releaseCrossLock) return null;
      try {
        // Strictly require an active DB registration matching the exact generation this HC instance owned (P1.04).
        const reg = this.store.registeredHcEndpoints(staleScopeKey).find((r) => r.socket === staleSocket);
        if (!reg || reg.generation !== expectedRegisteredGen) {
          this.log("warn", "skipped replacing stale herdr-core: endpoint registration generation changed or missing");
          return null;
        }
        const stopFn = this.options.stopIdleHc ?? ((sock: string, sig?: AbortSignal) => stopHerdrCoreIfIdle(sock, { signal: sig }));
        const outcome = await stopFn(staleSocket, this.detachAbort.signal).catch((): IdleStopOutcome => "unknown");
        if (outcome !== "stopped") {
          this.log("warn", `herdr-core from an older build could not be replaced (${outcome})`);
          return null;
        }
        if (!this.store.isClosed) {
          this.store.retireHcEndpoint(staleSocket, expectedRegisteredGen);
        }
        // Re-check scopeEpoch, scopeKey, and exact HC instance AFTER stopFn returns!
        // If scope switched while waiting, settle only the old endpoint and NEVER drop/touch the new scope's HC (R4.01).
        if (!stillSameOriginal()) {
          this.log("info", "settled stale herdr-core endpoint after scope switched without dropping active HC");
          return null;
        }
        this.log("info", "replaced an idle herdr-core left from an older build");
        this.dropHc();
        const freshHc = await this.requireHc(true);
        if (
          this.detached ||
          this.stoppingScopes.has(staleScopeKey) ||
          this.scopeEpoch !== staleScopeEpoch ||
          this.getScopeKey() !== staleScopeKey ||
          this.hc !== freshHc
        ) {
          return null;
        }
        return { hc: freshHc, hcGeneration: this.hcGeneration };
      } finally {
        releaseCrossLock?.();
      }
    } finally {
      this.endpointExclusive = false;
      this.wakeEndpointWaiters();
    }
  }

  /** Tracks an in-flight launch scoped by `scopeKey` without creating a second unhandled rejection chain (R2.01 / P1.03). */
  private trackLaunch<T>(scopeKey: string, work: () => Promise<T>): Promise<T> {
    let release!: () => void;
    const settled = new Promise<void>((resolve) => { release = resolve; });
    let bucket = this.activeLaunchesByScope.get(scopeKey);
    if (!bucket) {
      bucket = new Set();
      this.activeLaunchesByScope.set(scopeKey, bucket);
    }
    bucket.add(settled);
    if (!this.detached) this.options.onActivityChange?.();
    return work().finally(() => {
      bucket.delete(settled);
      if (bucket.size === 0) this.activeLaunchesByScope.delete(scopeKey);
      if (!this.detached) this.options.onActivityChange?.();
      release();
    });
  }

  private isConfirmedNoSpawnError(error: unknown): boolean {
    if (error instanceof LaunchError) return true;
    if (error instanceof OpFailure && (error.code === "hc_unavailable" || error.code === "paused")) return true;
    const kind = (error as { kind?: unknown } | null)?.kind;
    return kind === "spawn_failed" || kind === "name_taken" || kind === "unavailable";
  }

  private register(
    terminal: HcTerminal,
    engine: CliEngine,
    nativeId: string | null,
    cwd: string,
    accountId?: string | null,
    launchOptions?: CliLaunchOptions,
    ownership?: { launchId: string; scopeKey: string; processCreateTime: string | null; configDir: string; hcGeneration?: number; launchSettingsFile?: string; launchedAt?: number },
  ): TerminalInfo {
    const { permissions, effort } = launchOptions ?? {};
    for (const [address, lost] of this.lostTerminals) {
      if (address === terminal.address || (lost.owner.engine === engine && lost.owner.nativeId === nativeId)) this.lostTerminals.delete(address);
    }
    const now = this.now();
    const syntheticPidMode = Boolean(this.options.endProcess && !this.options.readProcessCreateTime);
    // Only mark provenOwned when complete launch receipt (address, valid pid, and OS createTime in non-synthetic mode) is present (P1.06).
    const hasCompleteReceipt = Boolean(
      ownership &&
      ownership.launchId &&
      ownership.scopeKey &&
      terminal.address &&
      Number.isInteger(terminal.pid) &&
      (terminal.pid as number) > 1 &&
      (Boolean(ownership.processCreateTime) || syntheticPidMode),
    );
    const info: TerminalInfo = {
      address: terminal.address,
      instance: terminalInstance(terminal),
      engine,
      nativeId,
      cwd,
      registeredAt: ownership?.launchedAt ?? now,
      seen: false,
      usedAt: now,
      accountId: accountId ?? null,
      launchId: ownership?.launchId ?? null,
      scopeKey: ownership?.scopeKey ?? null,
      originSource: ownership ? "launched" : null,
      provenOwned: hasCompleteReceipt,
      provisionalRef: null,
      pid: terminal.pid ?? null,
      processCreateTime: ownership?.processCreateTime ?? null,
      hcGeneration: ownership?.hcGeneration ?? this.hcGeneration,
      ...(permissions ? { permissions } : {}),
      ...(effort ? { effort } : {}),
      ...(terminal.labels[FIRST_CODEX_INPUT] === "1" ? { firstCodexInput: { confirmed: false } } : {}),
      ...(terminal.labels[TEAM_RUN_LABEL] ? { teamRun: terminal.labels[TEAM_RUN_LABEL] } : {}),
      ...(terminal.labels[RELAY_LABEL] ? { relay: terminal.labels[RELAY_LABEL] } : {}),
      ...(ownership?.launchSettingsFile ? { launchSettingsFile: ownership.launchSettingsFile } : {}),
    };
    this.terminals.set(terminal.address, info);
    if (nativeId && terminal.labels[TEAM_RUN_LABEL]) {
      this.workerRefs.add(cliRef(engine, nativeId));
    }
    this.store.upsertTerminal({
      address: terminal.address,
      instance: info.instance,
      engine,
      nativeId: nativeId ?? PENDING_NATIVE_ID,
      cwd,
      accountId: accountId ?? null,
      effort,
      ...(ownership
        ? {
            launchId: ownership.launchId,
            scopeKey: ownership.scopeKey,
            originSource: "launched" as const,
            pid: terminal.pid,
            processCreateTime: ownership.processCreateTime,
            configDir: ownership.configDir,
          }
        : {}),
    });
    if (accountId && nativeId && nativeId !== PENDING_NATIVE_ID) {
      this.store.setSessionAccount(cliRef(engine, nativeId), accountId);
    }
    return info;
  }

  private resolveContinueAccount(
    engine: CliEngine,
    ref: CliSessionRef,
    configDir: string,
    explicitAccountId?: string,
  ): ResolvedAccount | null {
    const owner = this.workerAccount(engine, configDir);
    if (owner) {
      const bound = this.store.getSessionAccount(ref);
      if ((explicitAccountId && explicitAccountId !== owner.row.id) || (bound && bound !== owner.row.id)) {
        throw new OpFailure("conflict", "工人会话与所选账号不匹配");
      }
      return owner;
    }
    if (explicitAccountId) {
      const chosen = this.accounts.resolveById(explicitAccountId, engine);
      if (!chosen) throw new OpFailure("not_found", "账号不存在");
      if (configDir && !this.accountMatchesConfigDir(chosen, configDir)) {
        throw new OpFailure("conflict", "目标账号与原会话不共享历史目录，无法直接恢复");
      }
      return chosen;
    }
    const persistedAccId = this.store.getSessionAccount(ref);
    if (persistedAccId) {
      const persisted = this.accounts.resolveById(persistedAccId, engine);
      if (!persisted) throw new OpFailure("not_found", "该会话绑定的账号已被移除");
      if (!configDir || this.accountMatchesConfigDir(persisted, configDir)) return persisted;
      // Persisted binding no longer matches the session's directory: re-resolve strictly from directory.
      const strict = this.accounts.matchByConfigDirStrict(engine, configDir);
      if (strict.kind === "unique") {
        this.store.setSessionAccount(ref, strict.account.row.id);
        return strict.account;
      }
      throw new OpFailure(
        "conflict",
        strict.kind === "ambiguous"
          ? "该目录对应多个共享账号且原绑定已失效，请显式选择账号"
          : "会话历史目录与已绑定账号不一致，无法确认账号隔离环境",
      );
    }
    const strict = this.accounts.matchByConfigDirStrict(engine, configDir);
    if (strict.kind === "unique") return strict.account;
    if (strict.kind === "ambiguous") {
      throw new OpFailure("conflict", "该目录对应多个共享账号且无绑定记录，请显式选择账号");
    }
    return null;
  }

  /** Prepare the account before deriving the worker space. An auth overlay must
   * never be applied to the worker home itself: it would relink user history. */
  private async launchAccount(source: ResolvedAccount | null, isolated: boolean): Promise<ResolvedAccount | null> {
    if (!source) {
      if (isolated) throw new OpFailure("conflict", "无法确认工人会话所属账号");
      return null;
    }
    const { id, engine } = source.row;
    const version = this.accounts.accountVersion(id);
    try {
      if (!source.row.builtIn) await this.accounts.prepareForUse(source);
      if (!isolated) return source;
      const worker = await prepareWorkerHome(this.options.dir, source, this.platform);
      if (!this.workerAccount(engine, worker.effectiveDir)) {
        const { claudeDirs, codexHomes } = this.discoveryRoots();
        this.discovery.setRoots({ claudeDirs, codexHomes });
      }
      if (version !== this.accounts.accountVersion(id) || this.workerAccount(engine, worker.effectiveDir)?.row.id !== id) {
        throw new OpFailure("conflict", "工人账号已变更，请重试");
      }
      return worker;
    } catch (error) {
      if (error instanceof OpFailure) throw error;
      throw new OpFailure("conflict", error instanceof Error ? error.message : "账号目录不可用");
    }
  }

  private assertAccountIdle(targetId: string, message: string, opts?: { includeActiveAuth?: boolean }): void {
    for (const [address] of this.terminals) {
      const acc = this.accountIdForTerminal(address);
      if (acc === targetId) throw new OpFailure("conflict", message);
    }
    if (opts?.includeActiveAuth && this.accountAuth.hasActiveForAccount(targetId)) {
      throw new OpFailure("conflict", message);
    }
    const resolvedAgy = this.accounts.resolveById(targetId, "agy");
    if (
      resolvedAgy
      && (this.agy.hasActiveSessionForDir(resolvedAgy.effectiveDir)
        || (opts?.includeActiveAuth
          ? this.accountAuth.hasActiveForDir(resolvedAgy.effectiveDir, this.platform)
          : this.accountAuth.hasTerminatingForDir(resolvedAgy.effectiveDir, this.platform)))
    ) {
      throw new OpFailure("conflict", message);
    }
  }

  private accountMatchesConfigDir(resolved: ResolvedAccount, configDir: string): boolean {
    if (!configDir) return false;
    const target = normalizeFsKey(configDir, this.platform);
    if (normalizeFsKey(resolved.effectiveDir, this.platform) === target) return true;
    if (resolved.codexLayout && normalizeFsKey(resolved.codexLayout.sharedHomePath, this.platform) === target) return true;
    return false;
  }

  /** Returns true if a terminal's bound CODEX_HOME equals `rowConfigDir` directly or is a configured shadow home sharing it. */
  private codexHomeMatches(boundHome: string, rowConfigDir: string): boolean {
    if (normalizeDir(boundHome, this.platform) === normalizeDir(rowConfigDir, this.platform)) return true;
    const boundKey = normalizeFsKey(boundHome, this.platform);
    const rowKey = normalizeFsKey(rowConfigDir, this.platform);
    return this.accounts.allResolved("codex").some((acc) => (
      acc.codexLayout?.mode === "authOverlay"
      && normalizeFsKey(acc.codexLayout.effectiveHomePath, this.platform) === boundKey
      && normalizeFsKey(acc.codexLayout.sharedHomePath, this.platform) === rowKey
    ));
  }

  /** Only hand this delta to the harness processes. Never include it in the
   * observer settings files, launch receipts, terminal labels or argv. */
  private workerOverrides(account: ResolvedAccount | null): Record<string, string> {
    if (!account) return {};
    const source = this.workerAccount(account.row.engine, account.effectiveDir);
    if (!source) return {};
    return {
      ...workerLaunchEnv(source),
      ...(source.row.engine === "codex" ? { CODEX_SQLITE_HOME: account.effectiveDir } : {}),
    };
  }

  private applyAccountEnv(
    plan: { env: Record<string, string>; argv: string[] },
    engine: CliEngine,
    resolved: ResolvedAccount,
    hasExplicitModel = false,
  ): void {
    const base = this.options.env ?? process.env;
    // Unconditionally clear host session/auth vars because a long-lived herdr-core daemon may hold
    // stale env vars that are absent from the current Node process.env.
    if (engine === "claude") {
      stripEnvVars(plan.env, CLAUDE_STRIP_ENV_VARS, this.platform);
      for (const k of CLAUDE_STRIP_ENV_VARS) plan.env[k] = "";
    }
    if (!resolved.row.builtIn) {
      stripEnvVars(plan.env, HOST_AUTH_STRIP_ENV_VARS, this.platform);
      for (const k of HOST_AUTH_STRIP_ENV_VARS) plan.env[k] = "";
    }
    assignEnvVars(plan.env, this.accounts.processEnv(resolved, base), this.platform);
    if (engine === "codex") {
      const omitModel = hasExplicitModel || plan.argv.some((arg) => arg === "-m" || arg === "--model" || arg.startsWith("--model="));
      plan.argv.push(...this.accounts.extraLaunchArgs(resolved, { omitModel }));
    }
  }

  /** Waits (bounded) until the new session appears in the list, so Core knows it before the reply.
   * When a managed terminal exits during startup, fail immediately instead of returning a dead ref. */
  private async awaitRow(
    ref: CliSessionRef,
    budget: number,
    terminalAddress?: string,
    ownership?: { launchId: string; scopeKey: string; scopeEpoch: number; hcGeneration: number },
  ): Promise<void> {
    const end = Date.now() + Math.max(0, Math.min(this.options.rowWaitMs ?? 5000, budget));
    this.discovery.reapply({ flush: true });
    while (!this.discovery.get(ref) && Date.now() < end && !this.detached) {
      if (ownership && (this.scopeEpoch !== ownership.scopeEpoch || this.getScopeKey() !== ownership.scopeKey || this.hcGeneration !== ownership.hcGeneration)) {
        return;
      }
      if (terminalAddress && this.hc) {
        let finished = false;
        try {
          finished = (await this.hc.get(terminalAddress)).state !== "live";
        } catch (error) {
          finished = hcErrorCode(error) === "stopped";
        }
        if (ownership && (this.scopeEpoch !== ownership.scopeEpoch || this.getScopeKey() !== ownership.scopeKey || this.hcGeneration !== ownership.hcGeneration)) {
          return;
        }
        if (finished) {
          let detail = "";
          try {
            const text = (await this.hc.read(terminalAddress, { lines: 20 })).text;
            const last = text.split(/\r?\n/).map((line) => line.trim()).filter(Boolean).at(-1) ?? "";
            if (last) detail = `：${clipUnits(last, 160)}`;
          } catch {
            // a finished terminal's screen may already be gone
          }
          // Re-verify generation/epoch/launchId AFTER final await before deleting from live map (P1.02).
          if (ownership && (this.scopeEpoch !== ownership.scopeEpoch || this.getScopeKey() !== ownership.scopeKey || this.hcGeneration !== ownership.hcGeneration)) {
            throw new OpFailure("stopped", `会话启动后立即退出${detail}`);
          }
          const launchId = ownership?.launchId ?? this.terminals.get(terminalAddress)?.launchId ?? null;
          const scopeKey = ownership?.scopeKey ?? this.getScopeKey();
          const currentInfo = this.terminals.get(terminalAddress);
          if (!currentInfo || !launchId || currentInfo.launchId === launchId) {
            this.terminals.delete(terminalAddress);
          }
          // Verify whole process tree exit before closing provenance on early exit (P1.01).
          await this.confirmAndFinalizeVanished(terminalAddress, launchId, scopeKey);
          this.discovery.reapply({ flush: true });
          throw new OpFailure("stopped", `会话启动后立即退出${detail}`);
        }
      }
      await this.discovery.refresh({ flush: true });
      if (this.discovery.get(ref)) break;
      await sleep(Math.min(500, Math.max(0, end - Date.now())));
    }
    if (!this.discovery.get(ref) && terminalAddress && this.terminals.has(terminalAddress) && !this.detached) {
      this.track(this.screens.scan());
    }
  }

  /** The session a `start` forks, checked before anything is launched. A fork runs where the parent
   * does (the CLI finds a transcript by its project directory) and, unlike `continue`, may run while
   * the parent is open elsewhere: it only reads the parent's history. */
  private forkSource(args: CliOpArgs["start"]): { nativeId: string; row: CliSessionWire; transcript: string; at?: CliForkPoint } | null {
    if (!args.forkFrom) return null;
    const parent = parseCliRef(args.forkFrom);
    if (!parent || parent.engine !== args.engine) throw new OpFailure("invalid");
    // ZCode and non-forking harnesses have no fork flag; a blank session in its place would look like a fork that lost its context
    if (!harnessFor(args.engine)?.features.fork) throw new OpFailure("invalid", "此入口不支持分叉");
    if (args.worktree) throw new OpFailure("invalid", "分叉不能同时新建工作树");
    const row = this.session(args.forkFrom);
    const transcript = this.discovery.transcriptFor(args.forkFrom);
    if (!transcript) throw new OpFailure("invalid", "此会话没有本地记录，无法分叉");
    return { nativeId: parent.nativeId, row, transcript, ...(args.forkAt ? { at: args.forkAt } : {}) };
  }

  /** A terminal label or a previously discovered row alone is not an ACK.
   * Require an idle TUI and the original thread's native writer in this
   * exact process tree. Shared daemons cannot establish that ownership. */
  private async verifyWorkerTerminal(hc: HcLike, owner: TerminalInfo, home: string, deadline: number): Promise<void> {
    const { address, launchId, nativeId, pid } = owner;
    if (!launchId || !nativeId || !pid || !owner.provenOwned) throw new OpFailure("conflict");
    const provenance = this.store.provenanceByLaunchId(launchId);
    do {
      const [term, screen] = await Promise.all([hc.get(address), hc.read(address, { lines: 0 })]);
      if (term.state !== "live" || term.pid !== pid || terminalInstance(term) !== owner.instance ||
          term.labels["nexbot.native"] !== nativeId || term.labels[TEAM_RUN_LABEL] !== owner.teamRun ||
          !term.argv.includes("--no-daemon") || !term.argv.some((arg, index) => arg === "resume" && term.argv[index + 1] === nativeId) ||
          !term.labels["nexbot.codex-home"] || normalizeDir(term.labels["nexbot.codex-home"], this.platform) !== normalizeDir(home, this.platform)) {
        throw new OpFailure("conflict", "原线程与终端启动记录不一致");
      }
      const state = terminalStatus(term);
      if (CODEX_OPEN_ELSEWHERE_SCREEN.test(screen.text)) throw new OpFailure("open_elsewhere");
      if (screen.complete && isTerminalIdle(state) && !parsePromptScreen(screen.text) &&
          inspectCodexComposer(screen.text, term.cols, "idle", { cwd: term.cwd, nativeId }).frame !== null) {
        const writer = await threadWriter(home, nativeId);
        if (writer) {
          if (writer !== pid) {
            const table = await this.processTableCache.forPid(writer);
            let cursor = writer;
            for (let n = 0; n < 16 && cursor > 1 && cursor !== pid; n++) cursor = table?.get(cursor)?.ppid ?? 0;
            if (cursor !== pid) throw new OpFailure("open_elsewhere");
          }
          const verified = await verifyTerminalOwnership({
            expectedScopeKey: this.getScopeKey(), expectedLaunchId: launchId, address, terminal: term,
            provenance, readProcessCreateTime: this.options.readProcessCreateTime,
          });
          if (!verified.owned || this.terminals.get(address)?.launchId !== launchId ||
              this.store.provenanceByLaunchId(launchId)?.endedAt !== null) throw new OpFailure("conflict", "无法确认受管进程身份");
          return;
        }
      }
      if (Date.now() >= deadline) break;
      await sleep(200);
    } while (!this.detached && this.hc === hc);
    throw new OpFailure("busy", "无法核实原线程的空闲状态及写入进程");
  }

  private async resumeWorker(args: CliOpArgs["start"], team: CliTeamStartMeta, resume: NonNullable<CliTeamStartMeta["resume"]>,
    budget: number): Promise<CliOpResult["start"]> {
    if (!resume || args.engine !== "codex" || !resume.ref.startsWith("codex:") || team.runId === resume.sourceRunId ||
        !Number.isSafeInteger(resume.checkpointAt) || !resume.sourceRunId || !resume.bindingId ||
        args.branch || args.branchCreate || args.branchDirty || args.createDir || args.worktree || args.forkFrom || args.forkAt ||
        args.handoffContext || (args.permissions ?? "full") !== "full") throw new OpFailure("invalid", "原会话的启动条件不匹配");
    const { ref, sourceRunId, bindingId, checkpointAt } = resume;
    const epoch = this.scopeEpoch, scope = this.getScopeKey(), key = this.scopeRefKey(ref, epoch);
    const checkpoints = this.workerCheckpoints, executable = this.resumeExecutable;
    if (!checkpoints || !executable || !this.capability().features?.includes("teamResumeV1")) throw new OpFailure("invalid", "当前设备不支持安全恢复工人");
    if (this.resumingWorkers.has(key)) throw new OpFailure("unknown", "已有恢复请求正在核对，勿重复派工");
    if (this.sessionLanes.has(key) || this.compactions.has(key)) throw new OpFailure("busy");
    const deadline = Date.now() + budget, link = this.link_, generation = this.linkGeneration;
    let bindingStarted = false;
    this.resumingWorkers.add(key);
    try {
      return await this.exclusive(ref, async () => {
        const delivery = checkpoints.get(scope, ref, sourceRunId);
        if (!delivery && checkpoints.consumed(scope, ref, sourceRunId)) throw new OpFailure("unknown", "该交付记录已有启动请求，勿重复派工");
        if (!delivery) throw new OpFailure("conflict", "缺少原工人的有效交付记录");
        const source = this.store.provenanceByLaunchId(delivery.launchId);
        if (!source || source.scopeKey !== scope || source.originSource !== "launched" || source.engine !== "codex" ||
            cliRef("codex", source.nativeId) !== ref || !source.pid || !source.address || !source.processCreateTime ||
            !source.cwd || !source.accountId || source.createdAt > delivery.endedAt || checkpointAt < source.createdAt ||
            normalizeDir(args.cwd, this.platform) !== normalizeDir(source.cwd, this.platform)) {
          throw new OpFailure("conflict", "原工人的设备、目录或交付时间不匹配");
        }
        const { nativeId, cwd, address, launchId, accountId, configDir: home } = source;
        const [hc, server] = await Promise.all([this.requireHc(), this.ensureHooks()]);
        if (!server || typeof server.bindTeamWorker !== "function") throw new OpFailure("conflict", "无法安全切换协作身份");
        const hcGen = this.hcGeneration;
        const sourceAccount = this.accounts.resolveById(args.accountId, "codex");
        const isolated = !!this.workerAccount("codex", home);
        const account = isolated && sourceAccount ? workerHome(this.options.dir, sourceAccount, this.platform) : sourceAccount;
        if (!account || account.row.id !== accountId || account.effectiveDir !== home) throw new OpFailure("conflict", "工人账号已变更");
        const version = this.accounts.accountVersion(accountId);
        const guard = () => {
          if (this.detached || this.store.isClosed || epoch !== this.scopeEpoch || scope !== this.getScopeKey() ||
              !link || this.link_ !== link || generation !== this.linkGeneration || !this.syncedForRound ||
              this.stoppingScopes.has(scope) || this.options.canAcceptNewWork?.() === false || this.hc !== hc || this.hcGeneration !== hcGen ||
              server !== this.hooks || server.scopeKey !== scope || Date.now() >= deadline || this.resumeExecutable !== executable) {
            throw new OpFailure("paused", "设备连接或登录状态已变化");
          }
          if (!this.teamConfigReceivedForLink || !this.teamConfig.activeTeamRuns || !this.teamConfig.activeWorkerRefs ||
              !this.teamConfig.activeLeadRefs || this.teamConfig.dispatchMode === "off" || this.activeTeamRuns?.has(sourceRunId) ||
              this.activeLeadRefs.has(ref) || this.activeWorkerRefs.has(ref) || this.watches.has(ref) || this.openingStreams.has(key) ||
              this.streams.addresses().includes(address) || this.streams.hasWriter(address) || this.sessionSignal(ref, epoch)?.aborted ||
              this.sessionLanes.get(key)?.queue.length || this.teamCallQueue.hasPendingWorkForSession(scope, ref) ||
              [...this.pendingTeamCalls.values()].some(call => call.ref === ref) || server.pendingFor(ref) ||
              this.codexDialogPending(ref) || this.codexQuestions.hasPendingFor(ref) || this.workerReports.has(ref)) {
            throw new OpFailure("busy", "原工人仍在使用、有人查看或有操作待处理");
          }
          const current = this.accounts.resolveById(args.accountId, "codex");
          const selected = isolated && current ? workerHome(this.options.dir, current, this.platform) : current;
          if (this.store.getSessionAccount(ref) !== accountId || this.accounts.accountVersion(accountId) !== version ||
              this.accountAuth.hasActiveForAccount(accountId) || !selected || selected.row.id !== accountId || selected.effectiveDir !== home ||
              workerContext(selected, cwd, team.leadRef, current?.effectiveDir) !== delivery.context) throw new OpFailure("conflict", "工人账号或工作目录已变化");
        };
        guard();
        const list = await hc.list({ labels: { ...HC_LABELS } });
        guard();
        this.applyTerminals(list.terminals, hcGen, scope);
        await this.discovery.refresh({ flush: true });
        const file = this.discovery.transcriptFor(ref);
        if (!file) throw new OpFailure("not_found", "找不到原生会话文件");
        const check = (expected?: string) => {
          guard();
          const row = this.session(ref);
          const matches = [...this.terminals.values()].filter(t => t.engine === "codex" && t.nativeId === nativeId);
          if (!this.discovery.lastRefreshOk || row.archived || row.forkOf || row.waitingFor || row.nativeId !== nativeId ||
              row.lastActivityAt !== delivery.activityAt || row.writerUnknown || normalizeDir(row.cwd, this.platform) !== normalizeDir(cwd, this.platform) ||
              !this.accountMatchesConfigDir(account, row.configDir) || this.codexDaemons.threads(row.configDir)?.has(nativeId) ||
              this.discovery.transcriptFor(ref) !== file || rolloutStamp(file) !== delivery.stamp) {
            throw new OpFailure("conflict", "原生会话状态或交付位置已变化");
          }
          if (expected) {
            const owner = matches[0];
            if (matches.length !== 1 || !owner?.provenOwned || owner.launchId !== expected || owner.accountId !== accountId ||
                owner.hcGeneration !== hcGen || owner.scopeKey !== scope || owner.permissions !== "full" ||
                owner.teamRun !== (expected === launchId ? sourceRunId : team.runId) || row.state !== "idle" || row.liveIn !== "nexbot" ||
                row.terminal !== owner.address || this.streams.addresses().includes(owner.address)) throw new OpFailure("busy");
          } else if (matches.length || row.state !== "stopped" || row.liveIn || row.sendVia ||
              codexWriter(home, nativeId, { platform: this.platform }) !== "no") throw new OpFailure("open_elsewhere");
        };
        const verify = async () => {
          await verifyDelivery(delivery, file, home, nativeId, cwd, checkpointAt, this.options.env)
            .catch(() => { throw new OpFailure("conflict", "无法确认原会话、仓库版本或工作树有未提交修改"); });
          const empty = await (this.options.codexQueueEmpty ?? codexQueueEmpty)({
            codexPath: async () => executable, platform: this.platform,
            env: this.accounts.buildIsolatedEnv(account, this.options.env ?? process.env),
          }, home, cwd, nativeId).catch(() => null);
          if (empty !== true) throw new OpFailure("busy", "无法确认原生消息队列为空");
        };
        const old = this.terminals.get(address);
        if (old?.launchId === launchId) {
          check(launchId);
          await verify();
          await this.verifyWorkerTerminal(hc, old, home, Date.now());
          if (await this.codexAwaitsPickup(old, ref)) throw new OpFailure("busy");
          check(launchId);
          const ended = await this.endOwnedTerminal(hc, address, "team-resume", launchId, scope, epoch, () => {
            try { check(launchId); return true; } catch { return false; }
          });
          if (ended.outcome !== "stopped" && ended.outcome !== "already_exited") throw new OpFailure("busy", "无法确认原工人已停止");
          this.terminalEnded(address, undefined, launchId, scope, epoch, hcGen);
          await this.discovery.refresh({ flush: true });
        }
        check();
        if (await this.confirmVanishedTreeExited(source.pid, source.processCreateTime) !== "exited") throw new OpFailure("busy", "原进程树尚未退出");
        await this.verifyOpenProvenancesForSession({ scopeKey: scope, engine: "codex", nativeId, ref,
          preRefreshLaunchId: launchId, preRefreshAddress: null });
        await verify();
        check();
        const newLaunch = randomUUID();
        try {
          const result = await this.opContinue({ ref, accountId, ...launchOptionsOf(args, "full"), cols: args.cols, rows: args.rows },
            deadline - Date.now(), undefined, {
              runId: team.runId, server, launchId: newLaunch, account, executable,
              check, recheck: verify,
              bind: () => {
                check();
                if (!checkpoints.consume(scope, ref, sourceRunId, delivery)) throw new OpFailure("unknown", "无法独占原工人的交付记录");
                bindingStarted = true;
                server.bindTeamWorker(ref, bindingId);
              },
            });
          const owner = result.terminal ? this.terminals.get(result.terminal) : undefined;
          if (result.ref !== ref || !owner || owner.launchId !== newLaunch) throw new OpFailure("unknown");
          await this.verifyWorkerTerminal(hc, owner, home, deadline - 500);
          await this.discovery.refresh({ flush: true });
          check(newLaunch);
          const registered = this.terminals.get(owner.address);
          if (registered?.launchId !== newLaunch) throw new OpFailure("unknown");
          const launch: WorkerLaunch = {
            ref, launchId: newLaunch, runId: team.runId, bindingId, context: delivery.context,
            since: registered.registeredAt, fileId: rolloutIdentity(file), offset: lstatSync(file).size,
          };
          checkpoints.bind(scope, launch);
          this.workerLaunches.set(ref, launch);
          // Invalidate any unbound in-flight read of the pre-resume file.
          this.codexQuestions.drop(ref);
          this.codexQuestionReads.delete(ref);
          registered.workerContext = delivery.context;
          this.syncCodexTails(this.nexbotTerminals());
          this.publishWorkerSnapshot(launch);
          return { ref, terminal: owner.address, cwd, teamBindingId: bindingId };
        } catch (error) {
          if (!bindingStarted) throw error;
          // Retire only this unacknowledged instance, never the session's
          // current address if a later launch has already taken over.
          const target = [...this.terminals.values()].find(item => item.launchId === newLaunch);
          if (target?.provenOwned && target.scopeKey === scope && target.hcGeneration === hcGen) {
            const unused = () => this.hc === hc && this.hcGeneration === hcGen &&
              this.terminals.get(target.address)?.launchId === newLaunch && !this.streams.addresses().includes(target.address) &&
              !this.watches.has(ref) && !this.activeWorkerRefs.has(ref) && this.discovery.get(ref)?.state === "idle";
            if (unused()) {
              const closed = await this.endOwnedTerminal(hc, target.address, "team-resume-unverified", newLaunch, scope, epoch, unused).catch(() => null);
              if (closed?.outcome === "stopped") this.terminalEnded(target.address, undefined, newLaunch, scope, epoch, hcGen);
            }
          }
          throw error;
        }
      }, false, epoch);
    } catch (error) {
      // Even cleanup may fail. After consuming a binding never downgrade a
      // lost launch receipt to a preflight rejection permitting another writer.
      if (bindingStarted) throw new OpFailure("unknown", "无法确认原会话恢复结果，请核对本次启动，勿重复派工");
      if (error instanceof OpFailure) throw error;
      throw new OpFailure("conflict", "无法核实原工人身份或切换协作绑定");
    } finally {
      this.resumingWorkers.delete(key);
    }
  }

  private async opStart(args: CliOpArgs["start"], budget: number): Promise<CliOpResult["start"]> {
    // Must precede the worktree receipt cache and every fresh-launch path.
    if (args.team?.resume !== undefined) return this.resumeWorker(args, args.team, args.team.resume, budget);
    const requestId = args.worktree?.requestId;
    if (!requestId) return this.runStart(args, budget);
    const storedKey = `${this.getScopeKey()}:start-req:${requestId}`;
    const inflight = this.activeStarts.get(storedKey);
    if (inflight) return inflight;
    const cached = this.store.opEntry(storedKey) ?? this.store.opEntry(`start-req:${requestId}`);
    if (cached?.state === "done" && cached.reply.ok && cached.reply.result) {
      const parsed = parseCliOpResult("start", cached.reply.result);
      if (
        parsed &&
        (!parsed.ref.startsWith("pi:") || this.pi.rows().some(row => cliRef("pi", row.nativeId) === parsed.ref)) &&
        (!parsed.ref.startsWith("agy:") || this.agy.rows().some((row) => cliRef("agy", row.nativeId) === parsed.ref)) &&
        (!parsed.ref.startsWith("zcode:") || this.zcode.rows().some((row) => cliRef("zcode", row.nativeId) === parsed.ref)) &&
        (parsed.ref.startsWith("pi:") || parsed.ref.startsWith("agy:") || parsed.ref.startsWith("zcode:") || !!this.discovery.get(parsed.ref) || !!this.addressFor(parsed.ref))
      ) {
        return parsed;
      }
    }
    const task = this.runStart(args, budget).then((result) => {
      this.store.beginOp(storedKey, "start");
      this.store.finishOp(storedKey, { ok: true, result: result as Record<string, unknown> });
      return result;
    }).finally(() => {
      if (this.activeStarts.get(storedKey) === task) this.activeStarts.delete(storedKey);
    });
    this.activeStarts.set(storedKey, task);
    return task;
  }

  private async runStart(args: CliOpArgs["start"], budget: number): Promise<CliOpResult["start"]> {
    const startScopeKey = this.getScopeKey();
    const startScopeEpoch = this.scopeEpoch;
    if (this.stoppingScopes.has(startScopeKey)) throw new OpFailure("paused", "正在停止本机后台任务");
    refuseUnsupportedLaunchOptions(args.engine, args);
    const fork = this.forkSource(args);
    if (args.team && fork) throw new OpFailure("invalid", "工人不能从个人会话直接分叉");
    if (args.branch && (fork || args.worktree || args.createDir)) {
      throw new OpFailure("invalid", "切换分支不能与分叉、新建目录或新建工作树同时使用");
    }
    if (args.createDir) {
      // a folder typed in the picker that did not exist yet; a worktree needs an existing repository
      if (fork || args.worktree) throw new OpFailure("invalid", "新建目录不能同时分叉或新建工作树");
      try { await ensureDir(args.cwd); } catch (error) { throw new OpFailure("invalid", "无法创建目录：" + String((error as NodeJS.ErrnoException).code ?? "error")); }
    }
    const customStart = this.driver(args.engine)?.start;
    if (customStart) {
      return this.trackLaunch(startScopeKey, async () => {
        if (this.stoppingScopes.has(startScopeKey) || this.scopeEpoch !== startScopeEpoch) throw new OpFailure("paused", "正在停止本机后台任务");
        if (args.engine === "agy") {
          const resolvedAgy = this.accounts.resolveById(args.accountId, "agy");
          if (args.accountId && !resolvedAgy) throw new OpFailure("not_found", "账号不存在");
          if (resolvedAgy && !resolvedAgy.row.builtIn) {
            await this.accounts.prepareForUse(resolvedAgy).catch((error) => {
              throw new OpFailure("conflict", error instanceof Error ? error.message : "账号目录不可用");
            });
          }
        }
        let cwd = fork?.row.cwd ?? args.cwd;
        if (args.worktree) {
          const built = await this.git.worktree(cwd, args.worktree.branch, args.worktree.requestId, {
            platform: this.platform,
            ...(args.worktree.baseBranch ? { baseBranch: args.worktree.baseBranch } : {}),
          });
          if (built.source === "failed" || !built.worktree) throw new OpFailure("invalid", built.error ?? "无法创建工作树");
          cwd = built.worktree;
        }
        cwd = await validateCwd(cwd, { platform: this.platform, env: this.options.env });
        if (args.branch) {
          const switched = await this.git.switchBranch(cwd, args.branch, args.branchDirty, args.branchCreate === true);
          if (!switched.ok) throw new OpFailure("invalid", switched.error);
        }
        if (this.stoppingScopes.has(startScopeKey) || this.scopeEpoch !== startScopeEpoch) throw new OpFailure("paused", "正在停止本机后台任务");
        if (args.accountId || !this.options.claudeDirs || args.engine === "agy") {
          const resolved = this.accounts.resolveById(args.accountId, args.engine);
          if (args.accountId && !resolved) throw new OpFailure("not_found", "账号不存在");
          const version = resolved ? this.accounts.accountVersion(resolved.row.id) : undefined;
          const pinnedDirKey = resolved ? normalizeFsKey(resolved.effectiveDir, this.platform) : undefined;
          if (resolved && !resolved.row.builtIn) {
            await this.accounts.prepareForUse(resolved).catch((error) => {
              throw new OpFailure("conflict", error instanceof Error ? error.message : "账号目录不可用");
            });
          }
          if (this.stoppingScopes.has(startScopeKey) || this.scopeEpoch !== startScopeEpoch) throw new OpFailure("paused", "正在停止本机后台任务");
          let target: AgyAccountTarget | undefined;
          if (resolved) {
            const current = this.accounts.resolveById(resolved.row.id, args.engine);
            if (!current) throw new OpFailure("not_found", "账号不存在");
            if (
              this.accounts.accountVersion(resolved.row.id) !== version
              || normalizeFsKey(current.effectiveDir, this.platform) !== pinnedDirKey
            ) {
              throw new OpFailure("conflict", "账号配置已变更，请重试");
            }
            target = {
              dir: current.effectiveDir,
              builtIn: current.row.builtIn,
              accountId: current.row.id,
              ...(current.row.pool ? { usesPool: true } : {}),
            };
          }
          const started = await customStart(args, cwd, budget, target);
          if (resolved && !this.store.isClosed && this.accounts.resolveById(resolved.row.id, args.engine)) {
            this.store.setSessionAccount(started.ref, resolved.row.id);
          }
          if (args.team?.runId) this.workerTeamRunByRef.set(started.ref, args.team.runId);
          return started;
        }
        const started = await customStart(args, cwd, budget);
        if (args.team?.runId) this.workerTeamRunByRef.set(started.ref, args.team.runId);
        return started;
      });
    }
    if (args.branch) {
      const checkedCwd = await validateCwd(args.cwd, { platform: this.platform, env: this.options.env });
      const switched = await this.git.switchBranch(checkedCwd, args.branch, args.branchDirty, args.branchCreate === true);
      if (!switched.ok) throw new OpFailure("invalid", switched.error);
    }
    const size = clampTermSize(args.cols, args.rows);
    const features = harnessFor(args.engine)?.features;
    const preassigned = features?.hooks === true;
    const claudeFork = !!fork && args.engine === "claude";
    // a Claude branch is a copied transcript under an id chosen here (see copyClaudeTranscript)
    let nativeId: string | undefined = preassigned || claudeFork ? randomUUID() : undefined;
    const newCodex = args.engine === "codex" && !fork;
    const known = new Set<string>();
    // A worktree start builds the tree here first; the requestId dedups so a
    // retried request reuses the tree it already created. Checking out a large
    // repository takes seconds, so the terminal, the CLI and the hooks get ready meanwhile.
    const tree = args.worktree
      ? this.git.worktree(args.cwd, args.worktree.branch, args.worktree.requestId, {
          platform: this.platform,
          ...(args.worktree.baseBranch ? { baseBranch: args.worktree.baseBranch } : {}),
        })
      : null;
    let resolvedAccount: ResolvedAccount | null = null;
    if (fork) {
      const parentRef = cliRef(fork.row.engine, fork.row.nativeId);
      resolvedAccount = this.resolveContinueAccount(fork.row.engine, parentRef, fork.row.configDir, args.accountId);
    } else if (args.team || args.accountId || !this.options.claudeDirs) {
      resolvedAccount = this.accounts.resolveById(args.accountId, args.engine);
      if (args.accountId && !resolvedAccount) throw new OpFailure("not_found", "账号不存在");
    }
    const accountHome = resolvedAccount?.effectiveDir;
    resolvedAccount = await this.launchAccount(resolvedAccount, !!args.team || !!fork?.row.workerSpace);
    const targetConfigDir = resolvedAccount?.effectiveDir ?? fork?.row.configDir;
    const [hc, executable, hooks, launchOptions] = await Promise.all([
      this.requireHc(),
      this.cliPath(args.engine),
      nativeId ? this.hookLaunch(nativeId) : Promise.resolve(undefined),
      this.launchOptions(args.engine, args, targetConfigDir, fork?.row.model, "full", resolvedAccount),
      preassigned || newCodex ? Promise.resolve() : this.discovery.refresh().then(() => {
        for (const row of this.discovery.snapshot()) if (row.engine === args.engine) known.add(cliRef(args.engine, row.nativeId));
      }),
    ]);
    let cwd = fork ? fork.row.cwd : args.cwd;
    if (tree) {
      const built = await tree;
      if (built.source === "failed" || !built.worktree) throw new OpFailure("invalid", built.error ?? "无法创建工作树");
      cwd = built.worktree;
    }
    const workerEnv = this.workerOverrides(resolvedAccount);
    const isolatedBaseEnv = resolvedAccount
      ? this.accounts.buildIsolatedEnv(resolvedAccount, this.options.env ?? process.env)
      : this.options.env;
    if (resolvedAccount && isolatedBaseEnv) assignEnvVars(isolatedBaseEnv, workerEnv, this.platform);
    const launchContext = { platform: this.platform, env: isolatedBaseEnv, homedir: this.options.homedir };
    let noDaemon = false;
    let codexHome: string | undefined;
    if (newCodex) {
      cwd = await validateCwd(cwd, launchContext);
      codexHome = resolvedAccount?.effectiveDir ?? this.launchEnvironment("codex", undefined).CODEX_HOME ?? path.join(this.options.homedir ?? os.homedir(), ".codex");
      [nativeId, noDaemon] = await Promise.all([
        (this.options.prepareCodexThread ?? prepareCodexThread)({ executable, home: codexHome, cwd, ...(resolvedAccount?.row.api ? { modelProvider: "openai" } : {}) }, launchContext),
        (this.options.codexHasNoDaemonFlag ?? codexHasNoDaemonFlag)(executable, launchContext),
      ]);
    }
    // A branch shows the parent's history from its first frame: Claude resumes a copy, Codex an app-server fork.
    // Both CLIs' own fork commands write nothing until the next message, so the branch looked empty (Claude) or never
    // got an id at all (Codex).
    let resumeFork = false;
    if (fork && claudeFork && nativeId) {
      await copyClaudeTranscript(fork.transcript, fork.nativeId, nativeId, fork.at);
      resumeFork = true;
    } else if (fork && args.engine === "codex") {
      cwd = await validateCwd(cwd, launchContext);
      const home = this.launchEnvironment("codex", fork.row.configDir).CODEX_HOME ?? fork.row.configDir;
      // a reply's turn as items carry it: the turn's first item, `<native turn id>:started`
      const lastTurnId = fork.at ? /^(.+):started$/.exec(fork.at.turnId ?? "")?.[1] : undefined;
      if (fork.at && !lastTurnId) throw new OpFailure("not_found", "找不到这条回复所在的轮次");
      const forked = await (this.options.forkCodexThread ?? forkCodexThread)({ executable, home, cwd, parentId: fork.nativeId, ...(lastTurnId ? { lastTurnId } : {}) }, launchContext)
        .catch((error: unknown) => {
          // `codex fork` only copies the whole thread: a branch from one reply cannot fall back to it
          if (lastTurnId) throw new OpFailure("invalid", error instanceof DaemonError ? error.message : "这台电脑的 Codex 不支持从指定回复分支");
          this.log("info", `Codex app-server fork unavailable, using \`codex fork\`: ${String(error)}`);
          return null;
        });
      if (forked) {
        nativeId = forked;
        codexHome = home;
        noDaemon = await (this.options.codexHasNoDaemonFlag ?? codexHasNoDaemonFlag)(executable, launchContext);
        resumeFork = true;
      } else if (resolvedAccount?.row.api) {
        // The shared background server would answer with its own endpoint instead of this account's.
        noDaemon = await (this.options.codexHasNoDaemonFlag ?? codexHasNoDaemonFlag)(executable, launchContext);
      }
    }
    const launchId = randomUUID();
    const scopeKey = this.getScopeKey();
    const plan = await planLaunch(
      {
        engine: args.engine,
        mode: fork && !resumeFork ? "fork" : newCodex || resumeFork ? "resume" : "new",
        nativeId,
        ...(fork && !resumeFork ? { forkFrom: fork.nativeId } : {}),
        key: randomBytes(4).toString("hex"),
        cwd,
        executable,
        ...(hooks ? { hooks } : {}),
        scopeKey,
        launchId,
        ...launchOptions,
      },
      { platform: this.platform, ...(this.options.env ? { env: this.options.env } : {}), ...(this.options.homedir ? { homedir: this.options.homedir } : {}) },
    );
    if (args.engine === "codex") plan.labels[FIRST_CODEX_INPUT] = "1";
    // a worker's terminal is retired once Core reports its collaboration closed
    if (args.team) plan.labels[TEAM_RUN_LABEL] = args.team.runId;
    if (noDaemon) plan.argv.push("--no-daemon");
    if (codexHome) plan.env.CODEX_HOME = codexHome;
    if (resolvedAccount) {
      this.applyAccountEnv(plan, args.engine, resolvedAccount, Boolean(launchOptions.model));
      assignEnvVars(plan.env, workerEnv, this.platform);
    }
    const accountSettings = this.accountSettings(resolvedAccount);
    const overrides = {
      ...await this.applyLaunchOverrides(plan), ...accountSettings?.env,
      ...(args.engine === "claude" && (args.team || fork?.row.workerSpace) && targetConfigDir
        ? { CLAUDE_CONFIG_DIR: targetConfigDir } : {}),
    };
    if (nativeId) {
      const ref = cliRef(args.engine, nativeId);
      const isWorker = Boolean(args.team);
      const teamEnv = await this.teamSessionEnv(ref, isWorker);
      plan.env = { ...plan.env, ...teamEnv };
      if (args.engine === "claude") {
        await this.writeClaudeTeamArgs(plan, ref, teamEnv, isWorker);
      }
      // Codex single-launch overrides: lead instructions + out-of-sandbox MCP bridge (Phase 0 verified).
      if (args.engine === "codex" && !(this.platform === "win32" && isCmdScript(executable))) {
        if (!args.team) {
          const prompt = sessionInstruction(this.teamConfig.dispatchMode);
          if (prompt) plan.argv.push("-c", `developer_instructions=${JSON.stringify(prompt)}`);
        }
        if (teamEnv.NEX_PIPE && teamEnv.NEX_SESSION) {
          const { mcpScript } = this.ensureTeamBinPaths();
          plan.argv.push(...codexMcpArgs({
            node: this.options.hookNode ?? process.execPath,
            mcpScript,
            pipe: teamEnv.NEX_PIPE,
            httpUrl: teamEnv.NEX_HTTP,
            sessionToken: teamEnv.NEX_SESSION,
            isWorker,
            allowInAsk: this.teamConfig.allowNexInAsk,
            takenServerNames: this.codexTakenMcpNames(plan.env, codexHome ?? (fork && !resolvedAccount ? fork.row.configDir : undefined)),
          }));
        }
      }
    }
    // the fork reads the parent from the config home the parent lives in (when no account override resolved it)
    if (fork && !resolvedAccount) plan.env = { ...plan.env, ...this.launchEnvironment(args.engine, fork.row.configDir) };
    if (args.engine === "codex" && !(this.platform === "win32" && isCmdScript(executable))) {
      plan.argv.push(...this.codexDisableNativeMcpArgs(plan.env, codexHome ?? (fork && !resolvedAccount ? fork.row.configDir : undefined)));
    }
    let claudeSettingsWritten = false;
    let relayPort: number | undefined;
    if (nativeId) {
      const observerBase = resolvedAccount
        ? this.accounts.buildIsolatedEnv(resolvedAccount, this.options.env ?? process.env)
        : (this.options.env ?? process.env);
      const observer = await this.streamObserver.sessionLaunchFor(
        args.engine,
        nativeId,
        { ...observerBase, ...plan.env },
        {
          claudeConfigDir: (args.engine === "claude" ? resolvedAccount?.effectiveDir : undefined) ?? fork?.row.configDir,
          cwd: plan.cwd, extraSettingsEnv: overrides, ...apiLaunchContext(accountSettings),
        },
      );
      plan.env = { ...plan.env, ...observer.env };
      relayPort = observer.port;
      if (observer.argv.length) {
        plan.argv.push(...observer.argv);
        claudeSettingsWritten = true;
      }
    }
    plan.labels[RELAY_LABEL] = relayPort ? String(relayPort) : "off";
    let launchSettingsFile: string | undefined;
    if (!claudeSettingsWritten) {
      launchSettingsFile = await this.writeClaudeLaunchSettings(args.engine, plan, overrides, accountSettings?.dir);
    }
    const launchedAt = this.now();
    const launchConfigDir = targetConfigDir ?? codexHome ?? "";
    let context: string | undefined;
    if (newCodex && args.team && resolvedAccount && launchOptions.permissions === "full" &&
        noDaemon && executable === this.resumeExecutable && plan.env.NEX_SESSION && plan.env.NEX_TEAM_ROLE === "worker") {
      try { context = workerContext(resolvedAccount, plan.cwd, args.team.leadRef, accountHome); }
      catch { /* Unverifiable logins can still start fresh workers. */ }
    }
    if (this.stoppingScopes.has(scopeKey) || this.scopeEpoch !== startScopeEpoch) throw new OpFailure("paused", "正在停止本机后台任务");
    let spawnedHcGen = this.hcGeneration;
    const terminal = await this.trackLaunch(scopeKey, async () => {
      const releaseEndpoint = await this.acquireEndpointShared();
      try {
        if (this.stoppingScopes.has(scopeKey) || this.scopeEpoch !== startScopeEpoch || this.hc !== hc) {
          throw new OpFailure("paused", "正在停止本机后台任务");
        }
        const hcSocket = this.hcScope?.socket ?? null;
        const releaseCross = hcSocket ? await this.acquireCrossProcessEndpointLock(hcSocket, 2000) : null;
        if (hcSocket && !releaseCross) {
          throw new OpFailure("hc_unavailable", "终端管理器端点正被其他实例占用，请稍后重试");
        }
        let runResult: { terminal: HcTerminal; hc: HcLike; hcGeneration: number };
        this.pendingLaunchSettlements += 1;
        try {
          try {
            if (this.detached || this.store.isClosed || this.stoppingScopes.has(scopeKey) || this.scopeEpoch !== startScopeEpoch || this.hc !== hc || (hcSocket && this.hcScope?.socket !== hcSocket)) {
              throw new OpFailure("paused", "正在停止本机后台任务");
            }
            if (hcSocket && !this.store.isClosed && this.hcRegisteredGen !== null) {
              const activeReg = this.store.registeredHcEndpoints(scopeKey).find((r) => r.socket === hcSocket);
              if (!activeReg) {
                if (this.hc === hc) this.dropHc();
                throw new OpFailure("hc_unavailable", "终端管理器端点已被回收，请重试");
              }
            }
            const hcContext = {
              launchId,
              scopeKey,
              scopeEpoch: startScopeEpoch,
              socket: hcSocket,
              hcGeneration: this.hcGeneration,
              registeredGen: this.hcRegisteredGen,
              holdsCrossLock: Boolean(releaseCross),
            };
            this.store.recordLaunchIntent({
              launchId,
              scopeKey,
              engine: args.engine,
              nativeId: nativeId ?? PENDING_NATIVE_ID,
              accountId: resolvedAccount?.row.id ?? null,
              cwd: plan.cwd,
              configDir: launchConfigDir,
              createdAt: launchedAt,
            });
            try {
              runResult = await this.runTerminal(hc, args.engine, plan, size, hcContext);
            } catch (error) {
              if (this.isConfirmedNoSpawnError(error) && !this.store.isClosed) {
                this.store.markLaunchEnded(launchId);
              }
              throw error;
            }
          } finally {
            releaseCross?.();
          }
          const spawned = runResult.terminal;
          spawnedHcGen = runResult.hcGeneration;
          const processCreateTime = await this.readTerminalCreateTime(spawned.pid);
          if (!this.store.isClosed) {
            this.store.completeLaunchIntent({
              launchId,
              address: spawned.address,
              pid: spawned.pid,
              processCreateTime,
              ...(nativeId ? { nativeId } : {}),
            });
          }
          // Only register into the live terminals map when the bridge is STILL on the exact same scope epoch & HC generation (P1.02).
          if (!this.detached && this.scopeEpoch === startScopeEpoch && this.getScopeKey() === scopeKey && this.hc === runResult.hc && this.hcGeneration === runResult.hcGeneration) {
            const registered = this.register(spawned, args.engine, nativeId ?? null, plan.cwd, resolvedAccount?.row.id ?? null, launchOptions, {
              launchId,
              scopeKey,
              processCreateTime,
              configDir: launchConfigDir,
              hcGeneration: runResult.hcGeneration,
              launchedAt,
              ...(launchSettingsFile ? { launchSettingsFile } : {}),
            });
            if (context && registered.teamRun === args.team?.runId) registered.workerContext = context;
          }
          return spawned;
        } finally {
          this.pendingLaunchSettlements -= 1;
          this.maybeCloseDeferredStore();
        }
      } finally {
        releaseEndpoint();
      }
    });
    if (this.detached || this.scopeEpoch !== startScopeEpoch || this.getScopeKey() !== scopeKey) {
      throw new OpFailure("paused", "作用域已切换");
    }
    this.discovery.reapply({ flush: true });
    if (nativeId) {
      const ref = cliRef(args.engine, nativeId);
      await this.awaitRow(ref, budget - 1000, terminal.address, { launchId, scopeKey, scopeEpoch: startScopeEpoch, hcGeneration: spawnedHcGen });
      return { ref, terminal: terminal.address, cwd: plan.cwd };
    }
    const claim: PendingClaim = { address: terminal.address, launchId, scopeKey, hcGeneration: spawnedHcGen, cwd: plan.cwd, launchedAt, known };
    this.pending.push(claim);
    this.armExpiry();
    const ref = await this.waitClaim(claim, Math.min(20_000, Math.max(0, budget - 3000)));
    if (ref) {
      if (resolvedAccount && !this.store.isClosed) this.store.setSessionAccount(ref, resolvedAccount.row.id);
      return { ref, terminal: terminal.address, cwd: plan.cwd };
    }
    // No session file yet: persist provisionalRef -> launchId mapping so stop_session can stop it before claim (P1.05).
    const provisionalRef = cliRef("codex", `pending-${randomBytes(4).toString("hex")}`);
    claim.provisionalRef = provisionalRef;
    const termInfo = this.scopeEpoch === startScopeEpoch ? this.terminals.get(terminal.address) : undefined;
    if (termInfo && termInfo.launchId === launchId) termInfo.provisionalRef = provisionalRef;
    if (!this.store.isClosed) this.store.setProvisionalRef(launchId, provisionalRef);
    return { ref: provisionalRef, terminal: terminal.address, cwd: plan.cwd };
  }

  private armExpiry(): void {
    if (this.expiryTimer || this.detached) return;
    this.expiryTimer = setTimeout(() => {
      this.expiryTimer = null;
      this.tryClaims();
      if (this.pending.length > 0) this.armExpiry();
    }, 15_000);
    this.expiryTimer.unref?.();
  }

  private async opContinue(args: CliOpArgs["continue"], budget: number, beforeRecoveryLaunch?: () => void,
    worker?: WorkerResume): Promise<CliOpResult["continue"]> {
    const continueScopeKey = this.getScopeKey();
    const continueScopeEpoch = this.scopeEpoch;
    if (this.stoppingScopes.has(continueScopeKey)) throw new OpFailure("paused", "正在停止本机后台任务");
    const parsed = parseCliRef(args.ref);
    if (!parsed) throw new OpFailure("invalid");
    if (!worker && parsed.engine === "codex") {
      // Covers ordinary continue, stale relay healing and crash recovery.
      // Never mint the last worker's credential for a generic restart.
      const server = await this.ensureHooks();
      if (!server || server.hasTeamBinding(args.ref) || this.workerLaunches.has(args.ref) ||
          server !== this.hooks || continueScopeEpoch !== this.scopeEpoch) {
        throw new OpFailure("conflict", "无法以普通会话身份继续已绑定工人");
      }
    }
    refuseUnsupportedLaunchOptions(parsed.engine, args);
    const existing = this.session(args.ref);
    const customContinueDriver = this.driver(parsed.engine)?.continueSession;
    if (customContinueDriver && !worker) {
      const customResult = await this.trackLaunch(continueScopeKey, async () => {
        if (this.stoppingScopes.has(continueScopeKey) || this.scopeEpoch !== continueScopeEpoch) throw new OpFailure("paused", "正在停止本机后台任务");
        if (parsed.engine === "agy") {
          const chosen = this.resolveContinueAccount("agy", args.ref, this.agy.workerAccountDir(existing.configDir) ?? existing.configDir,
            args.accountId ?? this.agy.workerAccountId(existing.configDir));
          if (chosen && !chosen.row.builtIn) {
            await this.accounts.prepareForUse(chosen).catch((error) => {
              throw new OpFailure("conflict", error instanceof Error ? error.message : "账号目录不可用");
            });
          }
        }
        return customContinueDriver(args, existing, budget);
      });
      if (customResult) return customResult;
    }
    const hc = await this.requireHc();
    await this.refreshTerminals();
    const mapped = this.addressFor(args.ref);
    if (mapped && (beforeRecoveryLaunch || worker)) throw new OpFailure("open_elsewhere");
    // read before the terminal is retired: its replacement keeps the mode unless the user chose another
    const previousPermissions = mapped ? this.terminals.get(mapped)?.permissions : undefined;
    // already running in our terminal: verify the requested account AND permissions are known and match before reusing
    if (mapped && !(await this.retireStaleNow(args.ref, mapped))) {
      const termInfo = this.terminals.get(mapped);
      const boundAcc = this.accountIdForTerminal(mapped, args.ref);
      if (args.accountId && boundAcc !== args.accountId) {
        throw new OpFailure("busy", boundAcc ? "会话仍在旧账号终端运行，请先停止旧会话" : "无法确认运行中终端的账号归属，请先停止旧会话");
      }
      if (args.permissions && termInfo?.permissions !== args.permissions) {
        throw new OpFailure("busy", "运行中终端无法确认或切换权限，请先停止旧会话");
      }
      return { ref: args.ref, terminal: mapped };
    }

    // One more look right before launching: single writer (plan 3.5).
    const detachedCodex = this.platform === "win32" && parsed.engine === "codex" &&
      existing.state === "idle" && !existing.liveIn && !existing.sendVia;
    const originalFile = detachedCodex ? this.discovery.transcriptFor(args.ref) : undefined;
    await this.discovery.refresh({ flush: true });
    const row = this.session(args.ref);
    const writer = this.otherWriter(row);
    if (writer === "yes") throw new OpFailure("open_elsewhere");
    if (detachedCodex && (!originalFile || !this.discovery.lastRefreshOk || writer !== "no" ||
        row.configDir !== existing.configDir || row.cwd !== existing.cwd || row.archived || this.isWorkerSession(args.ref))) {
      throw new OpFailure("stopped");
    }

    const resolvedContinueAccount = await this.launchAccount(
      this.resolveContinueAccount(parsed.engine, args.ref, row.configDir, args.accountId), !!row.workerSpace,
    );
    if (row.workerSpace && resolvedContinueAccount?.effectiveDir !== row.configDir) {
      throw new OpFailure("conflict", "工人会话目录已变更");
    }
    if (worker && (parsed.engine !== "codex" || writer !== "no" || resolvedContinueAccount?.row.id !== worker.account.row.id ||
        resolvedContinueAccount?.effectiveDir !== worker.account.effectiveDir)) throw new OpFailure("conflict");
    const effectiveConfigDir = resolvedContinueAccount?.effectiveDir ?? row.configDir;

    const features = harnessFor(parsed.engine)?.features;
    const size = clampTermSize(undefined, undefined);
    const [executable, hooks, launchOptions, extraEnv] = await Promise.all([
      this.cliPath(parsed.engine),
      features?.hooks ? this.hookLaunch(parsed.nativeId) : Promise.resolve(undefined),
      this.launchOptions(parsed.engine, args, effectiveConfigDir, row.model, previousPermissions, resolvedContinueAccount),
      this.driver(parsed.engine)?.extraEnv?.() ?? Promise.resolve({}),
    ]);
    const launchId = worker?.launchId ?? randomUUID();
    const scopeKey = this.getScopeKey();
    const plan = await planLaunch(
      { engine: parsed.engine, mode: "resume", nativeId: parsed.nativeId, key: worker ? launchId : parsed.nativeId, cwd: row.cwd, executable, ...(hooks ? { hooks } : {}), scopeKey, launchId, ...launchOptions },
      { platform: this.platform, ...(this.options.env ? { env: this.options.env } : {}), ...(this.options.homedir ? { homedir: this.options.homedir } : {}) },
    );
    if (worker) {
      if (executable !== worker.executable || (args.effort && args.effort !== launchOptions.effort) ||
          launchOptions.permissions !== "full") throw new OpFailure("conflict", "Codex 启动配置已变化");
      worker.bind();
      plan.labels[TEAM_RUN_LABEL] = worker.runId;
      plan.argv.push("--no-daemon");
    }
    const isWorker = !!worker || this.isWorkerSession(args.ref);
    const teamEnv = await this.teamSessionEnv(args.ref, isWorker, worker);
    if (worker && (!teamEnv.NEX_SESSION || teamEnv.NEX_TEAM_ROLE !== "worker" || this.hooks !== worker.server ||
        teamEnv.NEX_SESSION !== worker.server.sessionTokenFor(args.ref))) throw new OpFailure("conflict", "无法绑定新工人身份");
    plan.env = { ...plan.env, ...this.launchEnvironment(parsed.engine, effectiveConfigDir), ...extraEnv, ...teamEnv };
    if (resolvedContinueAccount) {
      this.applyAccountEnv(plan, parsed.engine, resolvedContinueAccount, Boolean(launchOptions.model));
      assignEnvVars(plan.env, this.workerOverrides(resolvedContinueAccount), this.platform);
      // A default account normally omits CODEX_HOME. Pin and label it too,
      // matching the new-worker launch and the home whose index we checked.
      if (worker) plan.env.CODEX_HOME = worker.account.effectiveDir;
      // The shared background server would answer with its own endpoint instead of this account's.
      if (!worker && parsed.engine === "codex" && resolvedContinueAccount.row.api &&
          await (this.options.codexHasNoDaemonFlag ?? codexHasNoDaemonFlag)(executable, { platform: this.platform, ...(this.options.env ? { env: this.options.env } : {}) })) {
        plan.argv.push("--no-daemon");
      }
    }
    const accountSettings = this.accountSettings(resolvedContinueAccount);
    const overrides = {
      ...await this.applyLaunchOverrides(plan), ...accountSettings?.env,
      ...(parsed.engine === "claude" && row.workerSpace ? { CLAUDE_CONFIG_DIR: effectiveConfigDir } : {}),
    };
    const observerBase = resolvedContinueAccount
      ? this.accounts.buildIsolatedEnv(resolvedContinueAccount, this.options.env ?? process.env)
      : (this.options.env ?? process.env);
    const observer = await this.streamObserver.sessionLaunchFor(
      parsed.engine,
      parsed.nativeId,
      { ...observerBase, ...plan.env },
      { claudeConfigDir: effectiveConfigDir, cwd: plan.cwd, extraSettingsEnv: overrides, ...apiLaunchContext(accountSettings) },
    );
    plan.env = { ...plan.env, ...observer.env };
    plan.labels[RELAY_LABEL] = observer.port ? String(observer.port) : "off";
    let launchSettingsFile: string | undefined;
    if (observer.argv.length) {
      plan.argv.push(...observer.argv);
    } else {
      launchSettingsFile = await this.writeClaudeLaunchSettings(parsed.engine, plan, overrides, accountSettings?.dir);
    }
    if (parsed.engine === "claude") {
      await this.writeClaudeTeamArgs(plan, args.ref, teamEnv, isWorker);
    }
    if (parsed.engine === "codex" && !(this.platform === "win32" && isCmdScript(executable))) {
      plan.argv.push(...this.codexDisableNativeMcpArgs(plan.env, effectiveConfigDir));
      if (teamEnv.NEX_PIPE && teamEnv.NEX_SESSION) {
        const { mcpScript } = this.ensureTeamBinPaths();
        plan.argv.push(...codexMcpArgs({
          node: this.options.hookNode ?? process.execPath,
          mcpScript,
          pipe: teamEnv.NEX_PIPE,
          httpUrl: teamEnv.NEX_HTTP,
          sessionToken: teamEnv.NEX_SESSION,
          isWorker,
          allowInAsk: this.teamConfig.allowNexInAsk,
          takenServerNames: this.codexTakenMcpNames(plan.env, effectiveConfigDir),
        }));
      }
    }
    const launchConfigDir = effectiveConfigDir ?? "";
    if (worker) {
      worker.check();
      await worker.recheck();
    }
    if (this.stoppingScopes.has(scopeKey) || this.scopeEpoch !== continueScopeEpoch) throw new OpFailure("paused", "正在停止本机后台任务");
    let spawnedHcGen = this.hcGeneration;
    let spawnedHc = hc;
    const terminal = await this.trackLaunch(scopeKey, async () => {
      const releaseEndpoint = await this.acquireEndpointShared();
      try {
        if (this.stoppingScopes.has(scopeKey) || this.scopeEpoch !== continueScopeEpoch || this.hc !== hc) {
          throw new OpFailure("paused", "正在停止本机后台任务");
        }
        const hcSocket = this.hcScope?.socket ?? null;
        const releaseCross = hcSocket ? await this.acquireCrossProcessEndpointLock(hcSocket, 2000) : null;
        if (hcSocket && !releaseCross) {
          throw new OpFailure("hc_unavailable", "终端管理器端点正被其他实例占用，请稍后重试");
        }
        let runResult: { terminal: HcTerminal; hc: HcLike; hcGeneration: number };
        let launchedAt = this.now();
        this.pendingLaunchSettlements += 1;
        try {
          try {
            if (this.detached || this.store.isClosed || this.stoppingScopes.has(scopeKey) || this.scopeEpoch !== continueScopeEpoch || this.hc !== hc || (hcSocket && this.hcScope?.socket !== hcSocket)) {
              throw new OpFailure("paused", "正在停止本机后台任务");
            }
            if (hcSocket && !this.store.isClosed && this.hcRegisteredGen !== null) {
              const activeReg = this.store.registeredHcEndpoints(scopeKey).find((r) => r.socket === hcSocket);
              if (!activeReg) {
                if (this.hc === hc) this.dropHc();
                throw new OpFailure("hc_unavailable", "终端管理器端点已被回收，请重试");
              }
            }
            // Account preparation and endpoint locking can take seconds. A
            // desktop window may have re-opened since the discovery round.
            if (detachedCodex && originalFile) {
              const current = this.session(args.ref);
              if (current.state !== "stopped" || current.sendVia || current.waitingFor || current.archived ||
                  current.configDir !== row.configDir || current.cwd !== row.cwd || this.addressFor(args.ref) ||
                  this.discovery.transcriptFor(args.ref) !== originalFile || this.codexDialogPending(args.ref) ||
                  this.codexQuestions.hasPendingFor(args.ref) || this.codexDaemons.threads(row.configDir)?.has(row.nativeId)) {
                throw new OpFailure("stopped");
              }
              const file = lstatSync(originalFile, { throwIfNoEntry: false });
              if (!file?.isFile()) throw new OpFailure("stopped");
              const owner = codexWriter(row.configDir, row.nativeId, { platform: this.platform, rolloutMtimeMs: file.mtimeMs });
              if (owner !== "no") throw new OpFailure(owner === "yes" ? "open_elsewhere" : "stopped");
            }
            if (worker) {
              worker.check();
              if (plan.env.NEX_SESSION !== worker.server.sessionTokenFor(args.ref) || plan.env.NEX_TEAM_ROLE !== "worker" ||
                  plan.env.CODEX_HOME !== worker.account.effectiveDir) throw new OpFailure("conflict", "工人的启动环境已变化");
            } else beforeRecoveryLaunch?.();
            const hcContext = {
              launchId,
              scopeKey,
              scopeEpoch: continueScopeEpoch,
              socket: hcSocket,
              hcGeneration: this.hcGeneration,
              registeredGen: this.hcRegisteredGen,
              holdsCrossLock: Boolean(releaseCross),
            };
            launchedAt = this.now();
            this.store.recordLaunchIntent({
              launchId,
              scopeKey,
              engine: parsed.engine,
              nativeId: parsed.nativeId,
              accountId: resolvedContinueAccount?.row.id ?? null,
              cwd: plan.cwd,
              configDir: launchConfigDir,
              createdAt: launchedAt,
            });
            try {
              runResult = await this.runTerminal(hc, parsed.engine, plan, clampTermSize(args.cols ?? size.cols, args.rows ?? size.rows), hcContext, worker?.check);
            } catch (error) {
              if (this.isConfirmedNoSpawnError(error) && !this.store.isClosed) {
                this.store.markLaunchEnded(launchId);
              }
              throw error;
            }
          } finally {
            releaseCross?.();
          }
          const spawned = runResult.terminal;
          spawnedHc = runResult.hc;
          spawnedHcGen = runResult.hcGeneration;
          const processCreateTime = await this.readTerminalCreateTime(spawned.pid);
          if (!this.store.isClosed) {
            this.store.completeLaunchIntent({
              launchId,
              address: spawned.address,
              pid: spawned.pid,
              processCreateTime,
              nativeId: parsed.nativeId,
            });
          }
          // Only register into live terminals map when still on the exact same scope epoch & HC generation (P1.02).
          if (!this.detached && this.scopeEpoch === continueScopeEpoch && this.getScopeKey() === scopeKey && this.hc === runResult.hc && this.hcGeneration === runResult.hcGeneration) {
            this.register(spawned, parsed.engine, parsed.nativeId, plan.cwd, resolvedContinueAccount?.row.id ?? null, launchOptions, {
              launchId,
              scopeKey,
              processCreateTime,
              configDir: launchConfigDir,
              hcGeneration: runResult.hcGeneration,
              launchedAt,
              ...(launchSettingsFile ? { launchSettingsFile } : {}),
            });
          }
          return spawned;
        } finally {
          this.pendingLaunchSettlements -= 1;
          this.maybeCloseDeferredStore();
        }
      } finally {
        releaseEndpoint();
      }
    });
    if (this.detached || this.scopeEpoch !== continueScopeEpoch || this.getScopeKey() !== scopeKey) {
      throw new OpFailure("paused", "作用域已切换");
    }
    const ownership = { launchId, scopeKey, scopeEpoch: continueScopeEpoch, hcGeneration: spawnedHcGen };
    if (features?.unknownWriterCheck && writer === "unknown") await this.checkEarlyExit(spawnedHc, terminal.address, ownership);
    await this.awaitRow(args.ref, budget - 1000, terminal.address, ownership);
    this.discovery.reapply({ flush: true });
    return { ref: args.ref, terminal: terminal.address };
  }

  /** Whether another process writes this session. The scan just ran: a running or idle row has a live
   * process or writer lock; a stopped row whose harness lacks locks may still have another writer. */
  private otherWriter(row: CliSessionWire): "yes" | "no" | "unknown" {
    if (row.state !== "stopped") return "yes";
    return harnessFor(row.engine)?.features.unknownWriterCheck && row.writerUnknown === true ? "unknown" : "no";
  }

  /** Codex gives no lock file to check: a terminal that dies at once with a "writer" complaint means someone else has the session. */
  private async checkEarlyExit(
    hc: HcLike,
    address: string,
    ownership?: { launchId: string; scopeKey: string; scopeEpoch: number; hcGeneration: number },
  ): Promise<void> {
    const end = Date.now() + (this.options.settleMs ?? 5000);
    while (Date.now() < end) {
      if (ownership && (this.scopeEpoch !== ownership.scopeEpoch || this.getScopeKey() !== ownership.scopeKey || this.hcGeneration !== ownership.hcGeneration)) {
        return;
      }
      let finished = false;
      try {
        finished = (await hc.get(address)).state !== "live";
      } catch (error) {
        finished = hcErrorCode(error) === "stopped";
      }
      if (ownership && (this.scopeEpoch !== ownership.scopeEpoch || this.getScopeKey() !== ownership.scopeKey || this.hcGeneration !== ownership.hcGeneration)) {
        return;
      }
      if (finished) {
        let screen = "";
        try {
          screen = (await hc.read(address, { lines: 40 })).text;
        } catch {
          // the screen of a finished terminal may be gone
        }
        const launchId = ownership?.launchId ?? this.terminals.get(address)?.launchId ?? null;
        const scopeKey = ownership?.scopeKey ?? this.getScopeKey();
        if (!ownership || (this.scopeEpoch === ownership.scopeEpoch && this.getScopeKey() === ownership.scopeKey && this.hcGeneration === ownership.hcGeneration)) {
          const currentInfo = this.terminals.get(address);
          if (!currentInfo || !launchId || currentInfo.launchId === launchId) {
            this.terminals.delete(address);
          }
          this.discovery.reapply({ flush: true });
        }
        // Verify whole process tree exit before closing provenance on early exit (P1.01).
        await this.confirmAndFinalizeVanished(address, launchId, scopeKey);
        if (/writer|already (in use|open|running)|another (process|instance)|locked|占用|正在使用/i.test(screen)) throw new OpFailure("open_elsewhere");
        throw new OpFailure("unknown", "the session ended right after it started");
      }
      await sleep(250);
    }
  }

  private terminalOf(ref: CliSessionRef): string {
    const address = this.addressFor(ref);
    if (address) return address;
    const row = this.discovery.get(ref);
    if (!row) throw new OpFailure("not_found");
    throw new OpFailure(row.state === "stopped" ? "stopped" : "not_in_terminal");
  }

  /** A session outside nex_bot's terminals that its harness driver can still write to. */
  private async sendOutside(args: CliOpArgs["send"], row: CliSessionWire, steer = false): Promise<CliOpResult["send"]> {
    const sent = await this.driver(row.engine)?.sendOutside?.(args, row, steer);
    if (sent) return sent;
    throw new OpFailure("not_in_terminal");
  }

  private cancelTerminalGuards(): void {
    this.lostTerminals.clear();
    for (const op of this.compactions.values()) op.abort();
    for (const op of this.settingChanges.values()) op.abort();
    this.codexRecovery.abort();
    this.codexRecovery = new AbortController();
  }

  private async opCompact(args: CliOpArgs["compact"], deadline: number): Promise<CliOpResult["compact"]> {
    const key = this.scopeRefKey(args.ref);
    if (this.busyRefs.has(key) || this.compactions.has(key)) throw new OpFailure("busy");
    const op = new AbortController();
    this.compactions.set(key, op);
    const stopped = new Promise<never>((_, reject) => {
      op.signal.addEventListener("abort", () => reject(new OpFailure("unknown", "无法确认压缩结果，请先检查会话记录")), { once: true });
    });
    try {
      // The bridge's outer deadline only stops waiting. Also invalidate a late
      // beforeSend callback and cancel polling on timeout, Stop or disconnect.
      const result = await withDeadline(Promise.race([this.sendCompact(args, deadline, op.signal), stopped]), Math.max(1, deadline - Date.now()));
      this.scheduleRefresh();
      this.track(this.refreshSessions());
      return result;
    } finally {
      op.abort();
      if (this.compactions.get(key) === op) this.compactions.delete(key);
    }
  }

  /** A native command, never a prompt. In particular, no opSend routing, queue,
   * automatic resume or fallback, and never use an ordinary user-message ACK. */
  private async sendCompact({ ref, requestedAt, instructions }: CliOpArgs["compact"], deadline: number, signal: AbortSignal): Promise<CliOpResult["compact"]> {
    const link = this.link_, hc = this.hc;
    if (!link || this.detached) throw new OpFailure("device_offline");
    const row = this.session(ref);
    const { engine, nativeId, configDir } = row;
    const custom = await this.driver(engine)?.compact?.({ ref, requestedAt, instructions }, row, deadline);
    if (custom) return custom;
    if (engine !== "claude" && engine !== "codex") throw new OpFailure("invalid");
    const address = this.terminalOf(ref);
    if (!hc || hc.state().status !== "ready") throw new OpFailure("hc_unavailable");
    const gate = this.terminals.get(address)?.firstCodexInput;
    const file = this.discovery.transcriptFor(ref);
    if (!file) throw new OpFailure("read_only", "无法读取会话记录，请稍后重试");
    const check = (idle: boolean) => {
      signal.throwIfAborted();
      if (Date.now() >= deadline) throw new DeadlineError();
      if (this.detached || this.link_ !== link || this.hc !== hc || hc.state().status !== "ready") throw new OpFailure("device_offline");
      const row = this.discovery.get(ref), owner = this.terminals.get(address);
      if (!row || row.liveIn !== "nexbot" || row.terminal !== address || row.sendVia !== "terminal" || row.configDir !== configDir ||
          row.archived || this.addressFor(ref) !== address || this.discovery.transcriptFor(ref) !== file || owner?.nativeId !== nativeId ||
          owner.firstCodexInput !== gate || this.modelPathStale(owner)) throw new OpFailure("stopped");
      if (idle && (row.waitingFor || this.hooks?.pendingFor(ref) || this.screens.hasPendingFor(ref) || this.codexQuestions.hasPendingFor(ref) ||
          (engine === "codex" && this.codexDaemons.hasPendingFor(nativeId)))) throw new OpFailure("busy", CLI_COMPACT_BUSY_HINTS.blocked);
      if (idle && row.state !== "idle") throw new OpFailure("busy", CLI_COMPACT_BUSY_HINTS.changed);
    };
    let instance: string | undefined;
    const inspect = async (idle: boolean) => {
      check(idle);
      const [term, screen] = await Promise.all([hc.get(address), hc.read(address, { lines: 0 })]);
      check(idle);
      const label = term.labels["nexbot.native"], home = term.labels["nexbot.codex-home"];
      if (term.state !== "live" || term.address !== address || (instance !== undefined && instance !== terminalInstance(term)) || term.labels.nexbot !== "1" ||
          (term.labels["nexbot.scope"] && term.labels["nexbot.scope"] !== this.getScopeKey()) ||
          term.labels["nexbot.engine"] !== engine || (label !== nativeId && !(engine === "codex" && label === PENDING_NATIVE_ID)) ||
          (home && !this.codexHomeMatches(home, configDir))) throw new OpFailure("stopped");
      instance = terminalInstance(term);
      const failed = compactScreenFailure(screen.text);
      if (!idle) return { failed, frame: "", term, state: undefined, screen };
      const state = terminalStatus(term);
      if (state === "blocked" || parsePromptScreen(screen.text)) throw new OpFailure("busy", CLI_COMPACT_BUSY_HINTS.blocked);
      if (!isTerminalIdle(state)) throw new OpFailure("busy", CLI_COMPACT_BUSY_HINTS.changed);
      if (engine === "codex") {
        if (!screen.complete) throw new CodexInputBlocked("unstable");
        const composer = inspectCodexComposer(screen.text, term.cols, "idle", { cwd: term.cwd, nativeId });
        if (composer.frame === null) throw new OpFailure("read_only", CODEX_INPUT_HINTS[composer.reason]);
        return { failed, frame: composer.frame, term, state, screen };
      }
      if (!emptyClaudePrompt(screen.text)) throw new OpFailure("read_only", "请确认 Claude 输入框为空");
      return { failed, frame: "", term, state, screen };
    };
    const first = await inspect(true);
    const poll = await compactReceipt(file, engine, nativeId, requestedAt, signal).catch(() => {
      throw new OpFailure("read_only", "无法核对压缩记录，请稍后重试");
    });
    check(true);
    if (!poll) return { skipped: true };
    const text = engine === "claude" && instructions?.trim() ? `/compact ${instructions.trim()}` : "/compact";
    const giveUpMs = Math.max(1, Math.min(DRAFT_GIVE_UP_MS, Math.floor((deadline - Date.now()) / 2)));
    const skipped = new Error("already compacted");
    const unknown = new OpFailure("unknown", "无法确认压缩结果，请先检查会话记录，不要重复操作");
    const failed = new OpFailure("invalid", "压缩失败，请检查终端后重试");
    let previousFailure = first.failed;
    const daemonOwner = (term: HcTerminal) => engine === "codex" && term.pid != null &&
      term.labels["nexbot.native"] === nativeId && !!term.labels["nexbot.codex-home"] &&
      this.codexHomeMatches(term.labels["nexbot.codex-home"], configDir) && !term.argv.includes("--no-daemon") &&
      !this.terminals.get(address)?.teamRun &&
      ![...this.terminals.values()].some(t => t.address !== address && t.engine === engine && t.nativeId === nativeId);
    const verify = async () => {
      const latest = await inspect(true);
      previousFailure = latest.failed;
      const prior = await poll(true).catch(() => "unknown" as const);
      check(true);
      if (prior === "complete") throw skipped;
      if (prior || latest.frame !== first.frame || latest.term.turn !== first.term.turn) throw new OpFailure("busy", CLI_COMPACT_BUSY_HINTS.changed);
      return latest;
    };
    let native = false;
    if (daemonOwner(first.term) && this.codexDaemons.threads(configDir)?.has(nativeId)) {
      try {
        native = await this.codexDaemons.compactLoaded(configDir, nativeId, async () => {
          const latest = await verify();
          if (!daemonOwner(latest.term) || this.streams.hasWriter(address)) throw new OpFailure("busy", CLI_COMPACT_BUSY_HINTS.changed);
        });
      } catch (error) {
        if (error === skipped) return { skipped: true };
        if (error instanceof DaemonError && error.code === "busy") throw new OpFailure("busy", CLI_COMPACT_BUSY_HINTS.changed);
        throw error;
      }
    }
    // A finished TUI can still be settling. Keep the same command, transcript
    // cursor and deadline. Only retry refusals that guarantee no input was sent.
    const settleMs = [200, 400, 800];
    let rejectedDone = false;
    for (let attempt = 0; !native; attempt++) {
      let attempted = false;
      let checkedDone = false;
      // hc has no "if done"/"if error" predicate. Only relax "if idle" after a proven
      // rejection on the same completed turn. Keep draft and dialog protections.
      const acceptDone = rejectedDone && attempt === settleMs.length - 1 && engine === "codex" &&
        isTerminalEnded(first.state) && first.term.pid != null && Number.isSafeInteger(first.term.turn) &&
        !this.streams.hasWriter(address) && await codexTurnClosed(file).catch(() => false);
      try {
        const params: HcSendParams = { terminal: address, text, if: "idle" };
        await hc.sendGuarded(params, { signal, giveUpMs, beforeSend: async () => {
          await delay(settleMs[attempt], undefined, { signal });
          const latest = await verify();
          checkedDone = isTerminalEnded(latest.state);
          if (acceptDone && checkedDone && !this.streams.hasWriter(address)) delete params.if;
          if (Date.now() + giveUpMs >= deadline) throw new OpFailure("busy", CLI_COMPACT_BUSY_HINTS.settling);
          attempted = true;
        } });
        break;
      } catch (error) {
        if (error === skipped) return { skipped: true };
        if (!attempted) throw error;
        // hc_draft also covers a timeout racing a successful paste.
        if (!(error instanceof HcError)) throw unknown;
        if (error.kind === "blocked") throw new OpFailure("busy", CLI_COMPACT_BUSY_HINTS.blocked);
        const mismatch = error.kind === "status_mismatch";
        rejectedDone = mismatch && checkedDone;
        if (!refusedBeforeTyping(error)) throw unknown;
        const nextWait = settleMs[attempt + 1];
        if (nextWait === undefined || Date.now() + giveUpMs + nextWait >= deadline) {
          throw new OpFailure("busy", mismatch ? CLI_COMPACT_BUSY_HINTS.changed : CLI_COMPACT_BUSY_HINTS.settling);
        }
      }
    }
    // On ConPTY the paste can stick without its Enter. Only complete our own
    // exact, still-visible command once, on the original unchanged rollout.
    let mayFinishPaste = !native && engine === "codex" && !!first.term.pid && Number.isSafeInteger(first.term.turn);
    let nextScreen = Date.now() + 1000;
    try {
      for (;;) {
        const result = await poll();
        check(false);
        if (result === "complete") return { skipped: false };
        if (result === "failed") throw failed;
        if (result === "unknown") throw unknown;
        if (Date.now() >= nextScreen) {
          const current = await inspect(false);
          if (current.failed && !previousFailure) throw failed;
          previousFailure = current.failed;
          if (mayFinishPaste && hc.enterGuarded) {
            mayFinishPaste = false;
            const allow = (term: HcTerminal, screen: string) => {
              check(true);
              const state = terminalStatus(term);
              return isTerminalIdle(state) && term.state === "live" && term.address === address &&
                terminalInstance(term) === instance && term.turn === first.term.turn && term.cols === first.term.cols &&
                term.labels.nexbot === "1" && term.labels["nexbot.engine"] === engine &&
                term.labels["nexbot.native"] === first.term.labels["nexbot.native"] &&
                term.labels["nexbot.codex-home"] === first.term.labels["nexbot.codex-home"] &&
                !this.streams.hasWriter(address) && !parsePromptScreen(screen) &&
                codexComposerContainsDraft(screen, term.cols, text, "idle", { cwd: term.cwd, nativeId }) &&
                poll.unchangedSinceSubmit();
            };
            try {
              if (current.screen.complete && allow(current.term, current.screen.text)) {
                await hc.enterGuarded(address, Math.min(deadline, Date.now() + 750), allow, signal);
              }
            } catch {
              // Keep polling for the original receipt. Never resend or retry the key.
            }
          }
          nextScreen = Date.now() + 1500;
        }
        await delay(300, undefined, { signal });
      }
    } catch (error) {
      throw error === failed ? failed : unknown;
    }
  }

  private codexDialogPending(ref: CliSessionRef): boolean {
    return this.screens.hasPendingFor(ref) || this.codexDaemons.hasPendingFor(ref.slice(ref.indexOf(":") + 1));
  }

  /** Paste once after an owner/state check. Complete a verified stuck paste
   * with a guarded Enter, never by erasing a draft or pasting a second time. */
  private async sendToEmptyCodex(args: CliOpArgs["send"], address: string, gate: { confirmed: boolean } | undefined, deadline: number, { steer = false, validateTerminal, checkQuestion }: { steer?: boolean; validateTerminal?: (current: HcTerminal) => void; checkQuestion?: () => void } = {}): Promise<CliOpResult["send"]> {
    // A lost receipt or a native queue ACK must not restart a 30 s startup
    // window on every follow-up. Neither is permission to skip the screen check.
    const now = Date.now();
    const startup = !validateTerminal && !steer && !gate?.confirmed ? (this.terminals.get(address)?.registeredAt ?? 0) + 30_000 - now : 0;
    // The side connection must close before we give up on the operation. Never
    // let a long steer deadline outlive herdr's 60 s local-draft protection.
    const giveUpMs = Math.max(1, Math.min(DRAFT_GIVE_UP_MS, Math.floor((deadline - now) / 2)));
    const readyBy = Math.min(deadline - giveUpMs - 350, now + (this.options.codexInputReadyMs ?? Math.max(2500, startup)));
    // Codex buffers mid-turn steers in the TUI until the active reasoning or tool step finishes,
    // so steering needs a wider rollout receipt window than an idle send.
    const confirmMs = this.options.codexReceiptMs ?? (steer ? 25_000 : 4000);
    const link = this.link_;
    const recoverySignal = this.codexRecovery.signal;
    const operationSignal = this.sessionSignal(args.ref);
    const sendSignal = operationSignal ? AbortSignal.any([recoverySignal, operationSignal]) : recoverySignal;
    const nativeId = parseCliRef(args.ref)?.nativeId;
    let reason: CodexInputBlock = "unavailable";
    const notReady = (block: CodexInputBlock = reason) => new CodexInputBlocked(block);
    const slash = !steer && /^\/[\w-]+(?:\s|$)/.test(args.text.trimStart());
    const recover = args.recoverTerminal === address && !steer && !slash && !checkQuestion && !args.regenerateFrom;
    if (!plainCodexInput(slash ? args.text.trimStart().slice(1) : args.text)) throw notReady("unsafe");
    type CodexReceiptHandle = Awaited<ReturnType<typeof codexReceipt>>;
    let receipt: CodexReceiptHandle = null;
    const instance = this.terminals.get(address)?.instance;
    let activeHc: HcLike | null = null;
    let pastedIn: HcTerminal | undefined;
    /** The terminal as it was when herdr-core refused a write before typing. */
    let refusedIn: HcTerminal | undefined;
    let attempted = false;
    let expired = false;
    const ownsTerminal = (hc: HcLike) => {
      const known = this.terminals.get(address);
      return !expired && !!link && !this.detached && this.link_ === link && this.hc === hc && !!nativeId &&
        !operationSignal?.aborted &&
        known?.nativeId === nativeId && known.instance === instance && known.firstCodexInput === gate && this.addressFor(args.ref) === address;
    };
    const inspectTerminal = (terminal: HcTerminal) => {
      const label = terminal.labels["nexbot.native"];
      const row = this.discovery.get(args.ref);
      const home = terminal.labels["nexbot.codex-home"];
      if (terminal.address !== address || terminalInstance(terminal) !== instance || terminal.state !== "live" || terminal.labels.nexbot !== "1" ||
          terminal.labels["nexbot.engine"] !== "codex" || (label !== nativeId && label !== PENDING_NATIVE_ID) ||
          (home && row && !this.codexHomeMatches(home, row.configDir))) throw new OpFailure("stopped");
      validateTerminal?.(terminal);
      const state = terminalStatus(terminal);
      return { state, blocked: state === "blocked" || (row?.state === "waiting" && !checkQuestion) || this.codexDialogPending(args.ref) ||
        (recover && (row?.state !== "idle" || !!row.waitingFor || !!this.hooks?.pendingFor(args.ref) || this.codexQuestions.hasPendingFor(args.ref))) };
    };
    const submit = async (afterMismatch: boolean) => {
      const hc = await this.requireHc();
      activeHc = hc;
      const prior = pastedIn;
      const params: HcSendParams = { terminal: address, text: args.text, if: steer ? "working" : "idle" };
      const priorFile = prior && this.discovery.transcriptFor(args.ref);
      const refused = prior ?? refusedIn;
      const refusedFile = priorFile || (refused && this.discovery.transcriptFor(args.ref));
      const acceptDone = afterMismatch && refused && isTerminalEnded(terminalStatus(refused)) && refused.pid != null &&
        Number.isSafeInteger(refused.turn) && refusedFile && await codexTurnClosed(refusedFile).catch(() => false);
      const check = () => {
        if (expired || Date.now() >= readyBy) throw notReady();
        this.throwIfSessionAborted(args.ref);
        if (!ownsTerminal(hc)) throw new OpFailure("stopped");
        checkQuestion?.();
      };
      const rollout = this.discovery.transcriptFor(args.ref);
      const expectedTurn = steer && rollout ? await activeCodexTurn(rollout).catch(() => { throw notReady("receipt"); }) : undefined;
      if (expectedTurn === null) throw new OpFailure("turn_changed");
      return hc.sendGuarded(params, { giveUpMs, signal: sendSignal, beforeSend: async () => {
        let previousFrame: string | null = null;
        let turn: unknown;
        for (;;) {
          check();
          const [terminal, screen] = await Promise.all([hc.get(address), hc.read(address, { lines: 0 })]);
          check();
          const { state, blocked } = inspectTerminal(terminal);
          if (CODEX_OPEN_ELSEWHERE_SCREEN.test(screen.text)) {
            throw new OpFailure("open_elsewhere", "该会话已在另一个 Codex 应用中打开，请先关闭后再操作");
          }
          if (prior && (prior.turn !== terminal.turn || blocked || this.streams.hasWriter(address) ||
              !receipt?.unchangedSinceSubmit() || parsePromptScreen(screen.text))) throw notReady("unstable");
          if (steer && (isTerminalIdle(state) || (turn !== undefined && turn !== terminal.turn))) throw new OpFailure("turn_changed");
          turn = terminal.turn;
          const target = nativeId ? { cwd: terminal.cwd, nativeId } : undefined;
          const composer = inspectCodexComposer(screen.text, terminal.cols, steer ? "working" : "idle", target);
          const ready = steer ? state === "working" : isTerminalIdle(state);
          // Ownership alone says nothing about drafts. Require two complete, stable
          // empty frames, including for an answer to a live asynchronous question.
          const dialog = blocked || !!parsePromptScreen(screen.text);
          reason = dialog ? "dialog" : !steer && state === "working" ? "working" : !ready ? "unavailable" :
            !screen.complete || composer.frame !== null ? "unstable" : composer.reason;
          const frame = !dialog && ready && screen.complete && composer.frame !== null
            ? [terminal.cols, terminal.turn, state, composer.frame].join(":") : null;
          if (frame && frame === previousFrame) {
            // Baseline at the write boundary, not on the first (possibly
            // stale) frame. A receipt that arrived during preflight is old.
            const file = this.discovery.transcriptFor(args.ref);
            if (!file || (prior && file !== priorFile) || (steer && file !== rollout)) throw notReady("receipt");
            receipt ??= await codexReceipt(file, nativeId, expectedTurn);
            if (!receipt) throw notReady("receipt");
            if (steer && await activeCodexTurn(file).catch(() => { throw notReady("receipt"); }) !== expectedTurn) throw new OpFailure("turn_changed");
            if (checkQuestion && !(await this.codexQuestions.check(args.ref, file))) throw notReady("receipt");
            if ((steer || checkQuestion) && !receipt.unchangedSinceSubmit()) throw notReady("unstable");
            if (isTerminalEnded(state) && (
              (acceptDone && terminal.turn === refused.turn) ||
              (checkQuestion && !steer && await codexTurnClosed(file).catch(() => false))
            )) delete params.if;
            pastedIn = terminal;
            break;
          }
          previousFrame = frame;
          await delay(Math.min(frame ? 60 : 200, Math.max(1, readyBy - Date.now())), undefined, { signal: sendSignal });
        }
        // Recheck at the mutation boundary, even if a read / connection finished after the op expired.
        check();
        if (this.codexDialogPending(args.ref)) throw notReady("dialog");
        attempted = true;
      } });
    };
    const receiptForSend = async (): Promise<"confirmed" | "unconfirmed"> => {
      const handle = receipt, hc = activeHc, original = pastedIn;
      if (!handle) return "unconfirmed";
      const activeThread = steer ? nativeId : undefined;
      const confirmUntil = Math.min(deadline - 150, Date.now() + confirmMs);
      // Codex takes an Enter that closely follows typed-looking text for part of a paste, so any message, not only a
      // multi-line one, can stay in the input box and block every later send. Press it again, twice at most, and only
      // while the box still holds exactly this text. Keep looking until the receipt is due: a busy TUI can paint the
      // paste seconds later, and a running turn keeps writing records between a look and the key.
      let presses = 0;
      while (presses < 2 && (steer || Number.isSafeInteger(original?.turn)) && original?.pid != null && hc?.enterGuarded) {
        const firstUntil = Math.min(confirmUntil, Date.now() + Math.min(700, Math.max(1, Math.floor(confirmMs / 2))));
        const first = await handle.poll(args.text, firstUntil, activeThread).catch(() => "unavailable" as const);
        if (first === "confirmed") return "confirmed";
        if (first !== "timeout" || Date.now() >= confirmUntil || !ownsTerminal(hc)) return "unconfirmed";
        // A second live frame must still match after the first read, with no intervening rollout data.
        let pressed = false;
        const owner = this.terminals.get(address);
        const allow = (terminal: HcTerminal, screen: string) => {
          if (!ownsTerminal(hc) || this.terminals.get(address) !== owner || Date.now() >= confirmUntil || terminal.cols !== original.cols ||
              terminal.labels["nexbot.native"] !== original.labels["nexbot.native"] ||
              terminal.labels["nexbot.codex-home"] !== original.labels["nexbot.codex-home"]) return pressed = false;
          const { state, blocked } = inspectTerminal(terminal);
          checkQuestion?.();
          const ready = steer ? state === "working" : isTerminalIdle(state) &&
            !this.streams.hasWriter(address) && !parsePromptScreen(screen) && handle.unchangedSinceSubmit();
          pressed = ready && !blocked && terminal.turn === original.turn &&
            codexComposerContainsDraft(screen, terminal.cols, args.text, steer ? "working" : "idle", nativeId ? { cwd: terminal.cwd, nativeId } : undefined) && handle.unchangedAtEof();
          return pressed;
        };
        try {
          const [terminal, screen] = await withDeadline(Promise.all([hc.get(address), hc.read(address, { lines: 0 })]), confirmUntil - Date.now());
          if (!recoverySignal.aborted && screen.complete && allow(terminal, screen.text)) {
            await hc.enterGuarded(address, confirmUntil, allow, recoverySignal);
          }
        } catch {
          // A failed guard or ambiguous key write can only be resolved by a receipt.
        }
        if (pressed) presses++;
      }
      return await handle.confirmed(args.text, confirmUntil, activeThread).catch(() => false) ? "confirmed" : "unconfirmed";
    };
    const coldStart = startup > 0;
    // Right after Stop the TUI is still leaving the turn: herdr-core can refuse the first try before typing anything.
    const settling = !!validateTerminal;
    const sending = (async () => {
      let retryDone = false;
      for (let attempt = 0; ; attempt++) {
        try {
          return await submit(attempt > 0 && retryDone);
        } catch (error) {
          const maxAttempts = checkQuestion ? 0 : recover ? 2 : coldStart || settling ? 5 : 0;
          if (expired || !maxAttempts || !attempted || !refusedBeforeTyping(error) || attempt >= maxAttempts || Date.now() + 450 >= readyBy) throw error;
          retryDone = (recover || settling) && error.kind === "status_mismatch";
          attempted = false;
          if (!recover) {
            refusedIn = pastedIn;
            pastedIn = undefined;
            const staleReceipt = receipt as CodexReceiptHandle;
            receipt = null;
            await staleReceipt?.close().catch(() => {});
          }
          if (expired) throw error;
          await delay(recover ? 200 : Math.min(500, Math.max(1, readyBy - Date.now())), undefined, { signal: recoverySignal });
        }
      }
    })();
    try {
      // Also bound an unresponsive terminal.read or side connection. If no write began,
      // prevent its pending callback from submitting after the failure reply.
      const result = await withDeadline(sending, Math.max(1, readyBy + giveUpMs + 200 - Date.now()));
      const delivery = await receiptForSend();
      if (steer && delivery !== "confirmed") throw new OpFailure("unknown", "引导已提交，但未收到当前轮次的收件记录，请勿重复发送。");
      const owner = this.terminals.get(address);
      if (gate && delivery === "confirmed" && owner?.firstCodexInput === gate && owner.nativeId === nativeId) gate.confirmed = true;
      return { turn: Number.isSafeInteger(result.turn) && result.turn >= 0 ? result.turn : 0, started: !steer && delivery === "confirmed", delivery };
    } catch (error) {
      // An interrupt can race a successful paste. Never let Core retry it as busy.
      if (operationSignal?.aborted) throw new OpFailure(attempted ? "unknown" : "busy");
      if (error instanceof OpFailure) throw error;
      if (error instanceof HcError) {
        if (error.kind === "status_mismatch") throw steer ? new OpFailure("turn_changed") : notReady("unstable");
        if (error.kind === "blocked") throw notReady("dialog");
        if (error.kind === "unavailable" && /nothing was typed/i.test(`${error.message} ${error.hint}`)) {
          throw steer && !checkQuestion ? new OpFailure("busy", "Codex 终端尚未就绪，引导未发送。") : notReady("unavailable");
        }
      }
      if (!attempted) throw hcErrorCode(error) === "stopped" ? new OpFailure("stopped") : notReady();
      // Once the RPC may have pasted, even a timeout that looks like a draft must not enter
      // the workbench's automatic busy retry path.
      throw new OpFailure("unknown", "无法确认 Codex 是否收到消息。请先检查终端和会话记录，不要重复发送。");
    } finally {
      expired = true;
      // If the RPC timed out during preflight, allow outstanding read-only work to clean up.
      void sending.catch(() => {}).finally(() => receipt?.close().catch(() => {}));
    }
  }

  private async sendManagedCodex(args: CliOpArgs["send"], address: string, deadline: number,
    checkQuestion?: () => void): Promise<CliOpResult["send"] | null> {
    this.throwIfSessionAborted(args.ref);
    const link = this.link_;
    const row = this.discovery.get(args.ref);
    if (!row || row.engine !== "codex") return null;
    const hc = await this.requireHc();
    const terminal = await hc.get(address);
    if (terminal.state !== "live" && args.recoverTerminal === address && !checkQuestion && !args.regenerateFrom) {
      // The list can still be one event behind. No delivery has been attempted.
      await this.refreshTerminals();
      if (!this.addressFor(args.ref)) {
        const replacement = await this.resumeLostTerminal(args.ref, address, deadline);
        return this.opSend({ ref: args.ref, text: args.text }, deadline, false, undefined, replacement);
      }
    }
    const version = terminal.labels["nexbot.codex-version"] ?? row.cliVersion;
    // PATH can point to a different installation after the desktop app restarts.
    const file = terminal.argv[0];
    const paths = this.platform === "win32" ? path.win32 : path.posix;
    const boundHome = terminal.labels["nexbot.codex-home"];
    if (boundHome && !this.codexHomeMatches(boundHome, row.configDir)) throw new OpFailure("stopped", "Codex 会话目录已变化");
    const validate = (current: HcTerminal) => {
      const known = this.terminals.get(address);
      const native = current.labels["nexbot.native"];
      if (!link || this.link_ !== link || this.detached || this.hc !== hc || current.state !== "live" || current.pid !== terminal.pid ||
        current.labels.nexbot !== "1" || current.labels["nexbot.engine"] !== "codex" || known?.nativeId !== row.nativeId ||
        current.address !== address || terminalInstance(current) !== known.instance ||
        (native !== row.nativeId && native !== PENDING_NATIVE_ID) || current.argv[0] !== file || current.labels["nexbot.codex-home"] !== boundHome ||
        this.addressFor(args.ref) !== address || this.discovery.get(args.ref)?.configDir !== row.configDir) throw new OpFailure("stopped");
      checkQuestion?.();
      if (Date.now() >= deadline - 200) throw new CodexInputBlocked("unavailable");
    };
    validate(terminal);
    // An interrupted TUI can acknowledge external queue writes indefinitely without starting a turn.
    // Choose a single delivery route *before* writing. Never use a paste to replay an accepted entry.
    const stoppedAt = this.terminals.get(address)?.codexStoppedAt ?? 0;
    const interrupted = !!args.regenerateFrom || Date.now() - stoppedAt < 5000 || await lastCodexTurnAborted(this.discovery.transcriptFor(args.ref));
    if (checkQuestion && interrupted) throw new OpFailure("turn_changed");
    const onFallback = (reason: string) => this.log("debug", `Codex queue unavailable: ${reason}`);
    if (!file || !paths.isAbsolute(file) || !/^codex(?:\.exe)?$/i.test(paths.basename(file))) {
      onFallback("executable");
      if (interrupted) throw new OpFailure("read_only", CODEX_INPUT_HINTS.queueUnknown);
      return null;
    }
    const effectiveHome = boundHome || row.configDir;
    const termAccId = this.accountIdForTerminal(address, args.ref);
    const resolvedCodex = termAccId ? this.accounts.resolveById(termAccId, "codex") : null;
    const queueEnv = resolvedCodex ? this.accounts.buildIsolatedEnv(resolvedCodex, this.options.env ?? process.env) : this.options.env;
    if (interrupted) {
      // An interrupted TUI may still own a native follow-up. Acknowledging
      // the interrupt says nothing about the queue; never paste over a backlog.
      const empty = await (this.options.codexQueueEmpty ?? codexQueueEmpty)(
        { codexPath: async () => file, platform: this.platform, env: queueEnv }, effectiveHome, terminal.cwd, row.nativeId,
      ).catch(() => null);
      if (empty !== true) throw new CodexInputBlocked(empty === false ? "queuePending" : "queueUnknown");
      validate(await hc.get(address));
      const text = args.text.startsWith("<!-- nexagent-team:") ? TEAM_TERMINAL_INBOX_LINE : args.text;
      // A native queue payload is data. Never reinterpret it as a shell shortcut or terminal control sequence.
      if (!plainCodexInput(text)) throw new OpFailure("read_only", CODEX_INPUT_HINTS.unsafe);
      const result = await this.sendToEmptyCodex({ ...args, text }, address, this.terminals.get(address)?.firstCodexInput, deadline, { validateTerminal: validate });
      const known = this.terminals.get(address);
      if (result.delivery === "confirmed" && known?.nativeId === row.nativeId) delete known.codexStoppedAt;
      return result;
    }
    const queued = await (this.options.managedCodexQueue ?? tryManagedCodexQueue)({
      file, version, home: effectiveHome, threadId: row.nativeId, cwd: terminal.cwd, platform: this.platform, env: queueEnv, text: args.text, onFallback,
    }, async () => {
      this.throwIfSessionAborted(args.ref);
      const current = await hc.get(address);
      if (checkQuestion) {
        // The native queue cannot overwrite a draft, but a card must still
        // respect the same dialog, selection and input protections as a steer.
        const screen = await hc.read(address, { lines: 0 });
        if (!screen.complete) throw new CodexInputBlocked("unstable");
        if (CODEX_OPEN_ELSEWHERE_SCREEN.test(screen.text)) {
          throw new OpFailure("open_elsewhere", "该会话已在另一个 Codex 应用中打开，请先关闭后再操作");
        }
        if (parsePromptScreen(screen.text)) throw new CodexInputBlocked("dialog");
        const composer = inspectCodexComposer(screen.text, current.cols, "idle", { cwd: current.cwd, nativeId: row.nativeId });
        if (composer.frame === null) throw new CodexInputBlocked(composer.reason);
        if (current.turn !== terminal.turn) throw new OpFailure("turn_changed");
        const state = terminalStatus(current);
        if (state === "blocked") throw new CodexInputBlocked("dialog");
        if (!isTerminalIdle(state)) throw new OpFailure("turn_changed");
        // A terminal answer or cancellation may have landed during the screen read.
        const rollout = this.discovery.transcriptFor(args.ref);
        if (!rollout || !(await this.codexQuestions.check(args.ref, rollout))) throw new CodexInputBlocked("receipt");
        checkQuestion();
        if (await lastCodexTurnAborted(rollout)) throw new OpFailure("turn_changed");
      }
      this.throwIfSessionAborted(args.ref);
      validate(current);
      const status = current.status;
      const state = status && typeof status === "object" && "state" in status ? status.state : status;
      if (checkQuestion && state === "blocked") throw new CodexInputBlocked("dialog");
      const known = this.terminals.get(address);
      const rollout = this.discovery.transcriptFor(args.ref);
      if (known) known.codexQueued = { at: Date.now(), offset: rollout ? (await stat(rollout).catch(() => null))?.size ?? 0 : 0 };
      return Math.max(1, Math.min(8_000, deadline - 150 - Date.now()));
    });
    if (queued) return { turn: 0, started: false, delivery: "unconfirmed", nativeQueued: true };
    validate(await hc.get(address));
    return null;
  }

  /** Downloads signed Core media links (from our bound Core origin only) into `<attachDir>/<engine>-<nativeId>`
   * so terminal CLIs (Claude Code, Codex) receive readable local paths instead of remote `?ticket=` URLs. */
  private async localizeCliMedia(ref: CliSessionRef, text: string): Promise<string> {
    if (!text.includes(CLI_IMAGE_PREFIX) || !text.includes("ticket=")) return text;
    const parsed = parseCliRef(ref);
    if (!parsed) return text;
    const boundOrigin = URL.canParse(this.scope.origin) ? new URL(this.scope.origin).origin : "";
    if (!boundOrigin) return text;
    const media = new Map<string, URL>();
    mapCliImageLinks(text, (id, original) => {
      const url = URL.canParse(original) ? new URL(original) : null;
      if (url?.origin === boundOrigin && !url.username && !url.password && url.searchParams.has("ticket")) {
        media.set(id, url);
      }
      return original;
    });
    if (media.size === 0) return text;
    if (media.size > 5) throw new OpFailure("too_large", "最多添加 5 个图片或视频");
    const fetchImpl = this.options.fetch ?? fetch;
    const dir = path.join(this.options.attachDir ?? path.join(os.tmpdir(), "nexbot-attachments"), `${parsed.engine}-${parsed.nativeId}`);
    const downloaded = new Map<string, { kind: "image" | "video"; path: string }>();
    for (const [id, url] of media.entries()) {
      const { bytes, mimeType, isVideo } = await downloadCliMedia(url, fetchImpl).catch(() => {
        throw new OpFailure("invalid", "无法下载媒体文件到电脑，请重新上传");
      });
      await mkdir(dir, { recursive: true });
      const ext = isVideo ? videoExtensionForMime(mimeType) : imageExtensionForMime(mimeType);
      const target = path.join(dir, `${id}.${ext}`);
      await writeFile(target, bytes, { mode: 0o600 });
      downloaded.set(id, { kind: isVideo ? "video" : "image", path: path.resolve(target) });
    }
    return localizeCliImageReferences(text, (id) => downloaded.get(id));
  }

  /** Validate against a fresh, device-local turn under the same per-session lock
   * as the interrupt and replacement. Never edit a native transcript on disk. */
  private async opRegenerate({ ref, text }: CliOpArgs["send"], expected: string, deadline: number): Promise<CliOpResult["send"]> {
    const link = this.link_;
    if (!text.trim() || /^\s*(?:\/[\w-]+(?:\s|$)|<!--\s*nexagent-team:)/.test(text)) throw new OpFailure("invalid");
    if (utf8ByteLength(text) > MAX_SEND_TEXT) throw new OpFailure("too_large");
    // A slow or failed media download must never interrupt the current reply.
    // Read the live turn only after the downloads have finished.
    if (ref.startsWith("claude:") || ref.startsWith("codex:")) text = await this.localizeCliMedia(ref, text);
    if (utf8ByteLength(text) > MAX_SEND_TEXT) throw new OpFailure("too_large");
    const page = await this.opRead({ ref, view: "conversation", limit: 1 });
    const row = this.session(ref);
    const prompt = cliRegenerationTarget(page.items, isActive(row));
    if (!prompt || prompt.id !== expected || !prompt.turnId || link !== this.link_ || Date.now() + 10000 >= deadline) {
      throw new OpFailure("turn_changed");
    }
    const { engine, nativeId, configDir } = row;
    const address = this.addressFor(ref);
    const hc = this.hc;
    const gate = address ? this.terminals.get(address)?.firstCodexInput : undefined;
    const current = () => {
      const live = this.discovery.get(ref);
      if (!link || this.detached || link !== this.link_ || Date.now() + 5000 >= deadline || !live || live.archived ||
          live.configDir !== configDir || live.nativeId !== nativeId || live.sendVia !== row.sendVia || this.addressFor(ref) !== address) return false;
      if (!address) return true;
      const owner = this.terminals.get(address);
      return !!hc && this.hc === hc && live.terminal === address && live.liveIn === "nexbot" && owner?.nativeId === nativeId &&
        owner.firstCodexInput === gate && !this.modelPathStale(owner);
    };
    const guidance = replacementGuidance(text);
    if (utf8ByteLength(guidance) > MAX_SEND_TEXT) throw new OpFailure("too_large");
    if (!current() || page.items.some(item => item.kind === "user" && item.queued)) throw new OpFailure("turn_changed");
    let pid: number | undefined;
    const verifyOwner = address && hc && engine === "codex" && this.codexDaemons.threads(configDir)?.has(nativeId) ? async () => {
      // A daemon connection by itself says nothing about who owns the TUI.
      const term = await hc.get(address);
      const home = term.labels["nexbot.codex-home"];
      if (!current() || term.address !== address || term.state !== "live" || !term.pid || (pid && pid !== term.pid) ||
          term.labels.nexbot !== "1" || term.labels["nexbot.native"] !== nativeId || term.labels["nexbot.engine"] !== engine ||
          !home || normalizeDir(home, this.platform) !== normalizeDir(configDir, this.platform) || term.argv.includes("--no-daemon") ||
          this.terminals.get(address)?.teamRun || this.codexQuestions.hasPendingFor(ref) ||
          [...this.terminals.values()].some(t => t.address !== address && t.engine === engine && t.nativeId === nativeId)) {
        throw new OpFailure("turn_changed");
      }
      pid = term.pid;
    } : undefined;
    // Protocol runtimes prepare attachments before invoking this callback. Their
    // cancel RPCs acknowledge the request before the original turn actually ends.
    const interrupt = async () => {
      if (!current() || this.watchEpoch(ref) !== page.epoch) throw new OpFailure("turn_changed");
      const stopped = new Promise<string>(resolve => this.regenerationStops.set(ref, resolve));
      try {
        await this.opInterrupt({ ref });
        if (await withDeadline(stopped, Math.max(1, Math.min(10000, deadline - Date.now() - 5000))) !== "interrupted") throw new OpFailure("turn_changed");
      } finally {
        this.regenerationStops.delete(ref);
      }
    };
    const handled = await this.driver(engine)?.regenerate?.({ ref, row, address, prompt, guidance, current, interrupt, verifyOwner });
    if (handled) return handled;
    if (!address) throw new OpFailure("read_only");
    if (!current() || this.watchEpoch(ref) !== page.epoch) throw new OpFailure("turn_changed");
    if (engine === "codex") {
      if (!plainCodexInput(guidance)) throw new OpFailure("invalid");
      // The TUI may consume a pending native queue entry as soon as it stops.
      // Check before interrupting and again in sendManagedCodex before pasting.
      const term = await hc!.get(address);
      const file = term.argv[0];
      const paths = this.platform === "win32" ? path.win32 : path.posix;
      if (!file || !paths.isAbsolute(file) || !/^codex(?:\.exe)?$/i.test(paths.basename(file)) ||
          !canConsumeCodexQueue(term.labels["nexbot.codex-version"] ?? row.cliVersion)) throw new OpFailure("read_only");
      const empty = await (this.options.codexQueueEmpty ?? codexQueueEmpty)(
        { codexPath: async () => file, platform: this.platform, env: this.options.env }, configDir, term.cwd, nativeId,
      ).catch(() => null);
      if (empty !== true) throw new OpFailure(empty === false ? "busy" : "read_only");
      const latest = await this.opRead({ ref, view: "conversation", limit: 1 });
      const target = cliRegenerationTarget(latest.items, isActive(this.session(ref)));
      if (!current() || latest.epoch !== page.epoch || target?.id !== expected || target.turnId !== prompt.turnId ||
          target.text !== prompt.text || this.codexDaemons.threads(configDir)?.has(nativeId)) throw new OpFailure("turn_changed");
    }
    const { outcome } = await this.opInterrupt({ ref });
    if (outcome !== "interrupted" || !current()) throw new OpFailure("turn_changed");
    return this.opSend({ ref, text: guidance, regenerateFrom: expected }, deadline);
  }

  /** Resume only the recently crashed owner of an unsent human message. No
   * interrupt, no new thread, no replay after a write or a native queue ACK. */
  private async resumeLostTerminal(ref: CliSessionRef, address: string, deadline: number): Promise<string> {
    const lost = this.lostTerminals.get(address);
    const link = this.link_, hc = this.hc;
    const row = this.session(ref);
    const transcript = this.discovery.transcriptFor(ref);
    if (!lost || !link || !hc || !transcript) throw new OpFailure("stopped");
    const { owner } = lost;
    const check = () => {
      const current = this.discovery.get(ref);
      if (this.detached || link !== this.link_ || this.hc !== hc || hc.state().status !== "ready" ||
          this.lostTerminals.get(address) !== lost || Date.now() - lost.at > 60_000 || deadline - Date.now() < 5000 ||
          this.addressFor(ref) || !current || current.state !== "stopped" || current.archived || current.waitingFor ||
          current.engine !== owner.engine || current.nativeId !== owner.nativeId || current.configDir !== row.configDir ||
          this.discovery.transcriptFor(ref) !== transcript ||
          normalizeDir(current.cwd, this.platform) !== normalizeDir(owner.cwd, this.platform) ||
          this.streams.hasWriter(address) || this.hooks?.pendingFor(ref) || this.screens.hasPendingFor(ref) ||
          this.codexQuestions.hasPendingFor(ref) || this.codexDaemons.hasPendingFor(current.nativeId) ||
          (current.engine === "codex" && this.codexDaemons.threads(current.configDir)?.has(current.nativeId))) throw new OpFailure("stopped");
    };
    check();
    const old = await hc.get(address).catch(() => null);
    const accountId = owner.accountId ?? undefined;
    if (!old || old.address !== address || terminalInstance(old) !== owner.instance ||
        old.labels.nexbot !== "1" || old.labels["nexbot.engine"] !== owner.engine ||
        (old.labels["nexbot.native"] !== owner.nativeId && old.labels["nexbot.native"] !== PENDING_NATIVE_ID) ||
        old.state !== "finished" || !old.exit_code || [130, 143, -1073741510, 3221225786].includes(old.exit_code) ||
        (this.store.getSessionAccount(ref) ?? undefined) !== accountId) throw new OpFailure("stopped");
    check();
    let resumed: CliOpResult["continue"];
    try {
      resumed = await this.opContinue({ ref, accountId, permissions: owner.permissions }, deadline - Date.now() - 3000, () => {
        check();
        this.lostTerminals.delete(address);
      });
    } catch (error) {
      if (error instanceof OpFailure && error.code === "open_elsewhere") throw error;
      throw new OpFailure("stopped");
    }
    const current = this.discovery.get(ref);
    if (this.link_ !== link || this.detached || hc !== this.hc || resumed.ref !== ref || !resumed.terminal ||
        this.addressFor(ref) !== resumed.terminal || current?.configDir !== row.configDir || current.state !== "idle" ||
        current.waitingFor || current.archived || this.hooks?.pendingFor(ref) || this.screens.hasPendingFor(ref) ||
        this.codexQuestions.hasPendingFor(ref) || this.discovery.transcriptFor(ref) !== transcript ||
        Date.now() >= deadline) throw new OpFailure("stopped");
    return resumed.terminal;
  }

  private async opSend(args: CliOpArgs["send"], deadline: number, steer = false, checkQuestion?: () => void, resumedAddress?: string): Promise<CliOpResult["send"]> {
    const link = this.link_;
    const alreadyLocalized = !!resumedAddress;
    if (args.text.length === 0) throw new OpFailure("invalid");
    if (utf8ByteLength(args.text) > MAX_SEND_TEXT) throw new OpFailure("too_large");
    const agentMessage = isAgentMessageDelivery(args);
    if (agentMessage) {
      // Never resume a stopped session, reroute to an external writer or interpret inline media.
      if (!this.isMessageSession(args.ref)) throw new OpFailure("stopped");
      if (!isAgentMessagePrompt(args.text) || !plainCodexInput(args.text) || args.recoverTerminal || args.claudeSettings) {
        throw new OpFailure("invalid");
      }
    }
    // A replacement belongs to the already validated live session. Never restart it.
    if (!agentMessage && !steer && !checkQuestion && !args.regenerateFrom && !resumedAddress) await this.healStale(args.ref, deadline - Date.now() - 5000);
    if (args.recoverTerminal && !steer && !args.regenerateFrom && !checkQuestion && !this.addressFor(args.ref)) {
      resumedAddress = await this.resumeLostTerminal(args.ref, args.recoverTerminal, deadline);
      args = { ref: args.ref, text: args.text, claudeSettings: args.claudeSettings };
    }
    const managedAddress = this.addressFor(args.ref);
    if (resumedAddress && managedAddress !== resumedAddress) throw new OpFailure("stopped");
    const outsideRow = managedAddress ? null : this.discovery.get(args.ref);
    if (!agentMessage && !checkQuestion && !args.regenerateFrom && !alreadyLocalized && (args.ref.startsWith("claude:") || args.ref.startsWith("codex:")) && (managedAddress || (outsideRow && outsideRow.state !== "stopped"))) {
      const localized = await this.localizeCliMedia(args.ref, args.text);
      if (localized !== args.text) args = { ...args, text: localized };
    }
    checkQuestion?.();
    if (args.claudeSettings && !managedAddress) throw new OpFailure("not_in_terminal");
    if (!managedAddress && outsideRow) {
      const sent = await this.driver(outsideRow.engine)?.sendOutside?.(args, outsideRow, false, checkQuestion);
      if (sent) return sent;
      if (checkQuestion) throw new OpFailure("not_in_terminal");
      if (outsideRow.sendVia === "inbox" || outsideRow.sendVia === "daemon" || outsideRow.sendVia === "host") return this.sendOutside(args, outsideRow);
    }
    const address = this.terminalOf(args.ref);
    if (resumedAddress && (address !== resumedAddress || this.link_ !== link)) throw new OpFailure("stopped");
    // The native Claude inbox prepends "用户本人". Never use that route for an agent message,
    // even when the body quotes a team envelope.
    if (!agentMessage && !steer && !args.claudeSettings && args.ref.startsWith("claude:") && !args.text.trimStart().startsWith("/") && utf8ByteLength(args.text) <= 8192) {
      const row = this.discovery.get(args.ref);
      const route = this.discovery.routeFor(args.ref);
      if (row && route?.via === "inbox" && args.text.includes("<!-- nexagent-team:")) {
        try {
          const receipt = await sendToInbox(route, args.text, {
            platform: this.platform,
            transcript: this.discovery.transcriptFor(args.ref),
            state: row.state,
            ...(this.options.inboxConfirmMs === undefined ? {} : { confirmMs: this.options.inboxConfirmMs }),
          });
          return { turn: 0, started: false, delivery: receipt.delivery, ...(receipt.waiting ? { waiting: true } : {}), ...(receipt.held ? { held: true } : {}) };
        } catch (error) {
          // Fall back to terminal only when no connection was established.
          if (!(error instanceof InboxError) || (error.code !== "not_in_terminal" && error.code !== "stopped")) throw error;
        }
      }
    }
    // Slash commands belong to the TUI; queueing one would send the literal command to the model.
    if (!steer && args.ref.startsWith("codex:") && !/^\/[\w-]+(?:\s|$)/.test(args.text.trimStart())) {
      if (this.link_ !== link) throw new OpFailure("stopped");
      const result = await this.sendManagedCodex(args, address, deadline, checkQuestion);
      if (result) return result;
    }
    // Never paste free-form multiline team envelopes into a PTY when native inbox/queue delivery is unavailable;
    // wake the session with the fixed 1-line `nex inbox` pointer so it reads the exact body from the team ledger.
    const terminalText = !steer && args.text.startsWith("<!-- nexagent-team:")
      ? TEAM_TERMINAL_INBOX_LINE
      : args.text;
    // A previous receipt says nothing about today's draft or approval dialog.
    // Restored terminals without a first-input label need the same guard too.
    if (args.ref.startsWith("codex:")) {
      if (this.link_ !== link) throw new OpFailure("stopped");
      const terminalArgs = terminalText === args.text ? args : { ...args, text: terminalText };
      return this.sendToEmptyCodex(terminalArgs, address, this.terminals.get(address)?.firstCodexInput, deadline, { steer, checkQuestion });
    }
    const hc = await this.requireHc();
    const legacy = !steer && !args.regenerateFrom && args.ref.startsWith("claude:") ? legacyClaudeSettings(terminalText) : null;
    const settings = args.claudeSettings ?? legacy;
    if (settings) {
      if (link !== this.link_ || address !== managedAddress) throw new OpFailure("stopped");
      if (legacy && args.claudeSettings) throw new OpFailure("invalid");
      return this.sendWithClaudeSettings(hc, args.ref, address, settings, legacy ? undefined : terminalText, deadline);
    }
    let writingResumed = false;
    try {
      const result = resumedAddress
        ? await hc.sendGuarded({ terminal: address, text: terminalText, if: "idle" }, { beforeSend: async () => {
            const readyBy = Math.min(deadline - DRAFT_GIVE_UP_MS, Date.now() + 2000);
            let ready = false;
            for (;;) {
              const [term, frame] = await Promise.all([hc.get(address), hc.read(address, { lines: 0 })]);
              const session = this.discovery.get(args.ref);
              if (this.detached || this.link_ !== link || this.hc !== hc || this.addressFor(args.ref) !== address ||
                  term.state !== "live" || term.address !== address || terminalInstance(term) !== this.terminals.get(address)?.instance ||
                  !session || session.state !== "idle" || term.labels["nexbot.native"] !== session.nativeId) throw new OpFailure("stopped");
              if (Date.now() >= readyBy || this.streams.hasWriter(address) || this.hooks?.pendingFor(args.ref) ||
                  this.screens.hasPendingFor(args.ref) || parsePromptScreen(frame.text) || terminalStatus(term) === "blocked") throw new OpFailure("read_only");
              const empty = frame.complete && terminalStatus(term) === "idle" && emptyClaudePrompt(frame.text);
              if (empty && ready) break;
              ready = empty;
              await delay(150);
            }
            writingResumed = true;
          } })
        : await hc.sendGuarded({ terminal: address, text: terminalText });
      // Local `/model` and `/effort` switches echo in the PTY without opening an LLM turn.
      const started = !isHiddenQueueCommand(terminalText) && result.started === true;
      return { turn: Number.isSafeInteger(result.turn) && result.turn >= 0 ? result.turn : 0, started };
    } catch (error) {
      if (writingResumed) {
        if (refusedBeforeTyping(error) || (error instanceof HcError && error.kind === "blocked")) throw new OpFailure("read_only");
        throw new OpFailure("unknown");
      }
      if ((error as { kind?: string }).kind === "hc_draft") throw new OpFailure("busy", "电脑上有人正在输入");
      if (hcErrorCode(error) === "stopped") this.scheduleRefresh();
      throw error;
    }
  }

  /** Ends the hold once Claude reports the turn sent at `sentAt`, or without one, that its dialog is closed. */
  private async releaseSettingHold(ref: CliSessionRef, nativeId: string, op: AbortController, sentAt?: number): Promise<void> {
    // An older Claude Code writes no status to wait for.
    const end = this.discovery.claudeLive(nativeId) ? Date.now() + 3000 : 0;
    while (!this.detached && this.settingHolds.get(ref) === op && Date.now() < end) {
      const live = await this.discovery.readClaudeLive(nativeId).catch(() => undefined);
      // Claude can note the closed dialog a moment after the message was typed. That is not yet the new turn's end.
      if (live && (sentAt === undefined ? live.state !== "waiting" : live.state === "running" || live.updatedAt >= sentAt + 200)) break;
      await delay(150);
    }
    // A newer change took over.
    if (this.settingHolds.get(ref) !== op) return;
    this.settingHolds.delete(ref);
    this.discovery.reapply({ flush: true });
    const state = this.discovery.get(ref)?.state;
    if (!state) return;
    this.states.set(ref, state);
    // The turn was over before Claude's status could be read.
    if (sentAt !== undefined && state === "idle") this.armFallback(ref);
  }

  private async sendWithClaudeSettings(
    hc: HcLike, ref: CliSessionRef, address: string, settings: ClaudeSessionSettings, text: string | undefined, deadline: number,
  ): Promise<CliOpResult["send"]> {
    const link = this.link_, owner = this.terminals.get(address), since = hc.state().since;
    const nativeId = parseCliRef(ref)?.nativeId;
    if (!link || !nativeId || owner?.engine !== "claude" || owner.nativeId !== nativeId || !hc.keysGuarded) throw new OpFailure("stopped");
    const op = new AbortController();
    const failed = () => new OpFailure("read_only", CLAUDE_SETTING_HINT);
    const check = (term?: HcTerminal) => {
      if (this.detached || this.link_ !== link || this.hc !== hc || hc.state().status !== "ready" || hc.state().since !== since ||
          op.signal.aborted || Date.now() >= deadline || this.addressFor(ref) !== address || this.terminals.get(address)?.instance !== owner.instance ||
          (term && (term.state !== "live" || term.address !== address || terminalInstance(term) !== owner.instance ||
            term.labels.nexbot !== "1" || term.labels["nexbot.engine"] !== "claude" || term.labels["nexbot.native"] !== nativeId))) throw new OpFailure("stopped");
      if (this.streams.hasWriter(address) || this.hooks?.pendingFor(ref) || this.screens.hasPendingFor(ref)) throw failed();
    };
    const inspect = async () => {
      check();
      const [term, screen] = await Promise.all([hc.get(address), hc.read(address, { lines: 0 })]);
      check(term);
      const state = terminalStatus(term);
      // "error" is a turn that ended on a failed model call, which is exactly when people switch models.
      const ended = state === "done" || state === "error";
      return { text: screen.complete ? screen.text : "", idle: screen.complete && (state === "idle" || ended), ended, turn: term.turn };
    };
    const write = async (input: string, signal = op.signal, typing?: (before: string) => void) => {
      const params: HcSendParams = { terminal: address, text: input, if: "idle" };
      let at = 0;
      // A local command never starts a turn, so herdr-core sits out its full wait (over 5 s, longer in a new terminal).
      const giveUpMs = Math.max(1, Math.min(12_000, deadline - Date.now()));
      const result = await hc.sendGuarded(params, { giveUpMs, signal, beforeSend: async () => {
        // A terminal that was just started or resumed needs a moment, and Claude still redraws its footer hints after a turn.
        const settleBy = Date.now() + 2000;
        for (let previous: Awaited<ReturnType<typeof inspect>> | undefined; ;) {
          const frame = await inspect();
          const ready = readyForClaudeInput(frame);
          if (frame.idle && claudeComposer(frame.text) === "draft") throw new OpFailure("read_only", CLAUDE_SETTING_DRAFT_HINT);
          // herdr has no "if done". Require an unchanged empty composer instead.
          if (ready && (!frame.ended || (previous?.text === frame.text && previous.turn === frame.turn))) {
            if (frame.ended) delete params.if;
            typing?.(frame.text);
            at = Date.now();
            return;
          }
          if (Date.now() >= settleBy || parsePromptScreen(frame.text)) throw failed();
          previous = ready ? frame : undefined;
          await delay(120);
        }
      } });
      return { at, result };
    };
    const submit = (command: string) => new Promise<{ before: string; reply: Promise<unknown>; release(): void }>((resolve, reject) => {
      const waiting = new AbortController();
      const reply = write(command, AbortSignal.any([op.signal, waiting.signal]),
        before => resolve({ before, reply, release: () => waiting.abort() }));
      // Refused before it was typed. Afterwards the caller has `reply` itself.
      reply.catch(reject);
    });
    const press = async (keys: string[], expected: string) => {
      let matched = false;
      await hc.keysGuarded!(address, keys, Math.min(deadline, Date.now() + 2000), (term, screen) => {
        check(term);
        matched = screen === expected;
        return matched;
      }, op.signal);
      return matched;
    };
    const control = { inspect, submit, press, nativeId, transcript: this.discovery.transcriptFor(ref) ?? undefined, deadline };
    const recordEffort = (effort: string | undefined) => {
      const current = this.terminals.get(address);
      if (this.detached || current?.instance !== owner.instance || current.nativeId !== nativeId || current.effort === effort) return;
      this.store.setTerminalEffort(address, current.instance, effort);
      current.effort = effort;
      this.discovery.reapply({ flush: true });
    };
    const timer = setTimeout(() => op.abort(), Math.max(1, deadline - Date.now()));
    this.settingChanges.set(ref, op);
    this.settingHolds.set(ref, op);
    this.discovery.reapply({ flush: true });
    let sentAt: number | undefined;
    try {
      if (settings.model) {
        if (!await applyClaudeSetting(control, { model: settings.model })) throw failed();
        // A model switch can reset the effort even if the subsequent /effort fails.
        recordEffort(undefined);
      }
      if (settings.effort) {
        if (!await applyClaudeSetting(control, { effort: settings.effort })) throw failed();
        recordEffort(settings.effort);
      }
      if (!text) return { started: false, turn: 0 };
      const { at, result } = await write(text);
      if (result.started === true) sentAt = at;
      return { started: result.started === true, turn: Number.isSafeInteger(result.turn) && result.turn >= 0 ? result.turn : 0 };
    } catch (error) {
      if (refusedBeforeTyping(error) || (error instanceof HcError && error.kind === "blocked")) throw failed();
      if (error instanceof HcError && error.kind === "hc_draft") throw new OpFailure("unknown");
      throw error;
    } finally {
      clearTimeout(timer);
      op.abort();
      this.settingChanges.delete(ref);
      this.track(this.releaseSettingHold(ref, nativeId, op, sentAt));
    }
  }

  /** Guidance into a turn that is already running: delegates engine-specific
   * channels (ACP, daemon, inbox, host) to the harness driver, else types into
   * the live managed terminal. */
  private async opSteer(args: CliOpArgs["steer"], deadline: number, checkQuestion?: (running?: string) => void): Promise<CliOpResult["steer"]> {
    if (args.text.length === 0) throw new OpFailure("invalid");
    if (utf8ByteLength(args.text) > MAX_SEND_TEXT) throw new OpFailure("too_large");
    const row = this.discovery.get(args.ref);
    const managedAddress = this.addressFor(args.ref);
    if (!checkQuestion && (args.ref.startsWith("claude:") || args.ref.startsWith("codex:")) && (managedAddress || (row && row.state === "running"))) {
      const localized = await this.localizeCliMedia(args.ref, args.text);
      if (localized !== args.text) args = { ...args, text: localized };
    }
    this.throwIfSessionAborted(args.ref);
    if (Date.now() >= deadline) throw new OpFailure("unknown");
    checkQuestion?.();
    if (row) {
      const steered = await this.driver(row.engine)?.steer?.(args, row, managedAddress, deadline, checkQuestion);
      if (steered) return steered;
    }
    if (managedAddress) {
      const result = await this.opSend(args, deadline, true, checkQuestion);
      return { accepted: true, started: result.started, ...(result.delivery ? { delivery: result.delivery } : {}) };
    }
    throw new OpFailure(row?.state === "running" || row?.state === "waiting" ? "invalid" : "turn_changed");
  }

  /** Stop that arrives after the turn ended has nothing to stop. Esc on Codex's idle input box starts
   * editing the previous message instead, and the next Enter there would rewind the conversation. */
  private async codexTurnOver(hc: HcLike, address: string, ref: CliSessionRef): Promise<boolean> {
    if (this.codexDialogPending(ref)) return false;
    const file = this.discovery.transcriptFor(ref);
    const terminal = file ? await hc.get(address).catch(() => null) : null;
    const state = terminal && terminalStatus(terminal);
    return isTerminalIdle(state) && await codexTurnClosed(file!).catch(() => false);
  }

  /** Codex can take several seconds to pick a message up from its own queue. Until then there is no turn to stop, and
   * the message would run after a Stop that claimed success. */
  private async codexAwaitsPickup(known: TerminalInfo, ref: CliSessionRef): Promise<boolean> {
    if (!known.codexQueued || Date.now() - known.codexQueued.at > 30_000) return false;
    const file = this.discovery.transcriptFor(ref);
    return !file || !(await codexTurnStartedSince(file, known.codexQueued.offset).catch(() => true));
  }

  private async opInterrupt(args: CliOpArgs["interrupt"], settleDeadline = Date.now() + 1500, cutsIn = false): Promise<{ outcome: string }> {
    const address = this.addressFor(args.ref);
    if (!address) {
      const row = this.discovery.get(args.ref);
      if (row) {
        const outcome = await this.driver(row.engine)?.interruptOutside?.(args, row);
        if (outcome) return outcome;
        throw new OpFailure(row.state === "stopped" ? "stopped" : "not_in_terminal");
      }
      throw new OpFailure("not_found");
    }
    const hc = await this.requireHc();
    const known = this.terminals.get(address);
    if (known?.engine === "codex") {
      const pickupBy = settleDeadline - 1500;
      while (Date.now() < pickupBy && await this.codexAwaitsPickup(known, args.ref)) {
        await sleep(150);
        if (Date.now() >= pickupBy) throw new OpFailure("busy", "Codex 还没开始处理这条消息，请稍后再停止");
      }
    }
    if (known?.engine === "codex" && !cutsIn && await this.codexTurnOver(hc, address, args.ref)) {
      this.scheduleRefresh();
      return { outcome: "stopped" };
    }
    const result = await hc.interrupt(address, { timeout: 5 });
    if (known?.engine === "codex" && (result.outcome === "stopped" || result.outcome === "interrupted")) known.codexStoppedAt = Date.now();
    if (known?.engine === "codex" && (result.outcome === "stopped" || result.outcome === "interrupted")) {
      // herdr-core's interrupt reply acknowledges the control request. Give
      // Codex a short settle window before the next message starts, so the
      // following send observes the post-interrupt terminal state instead of
      // racing the stale working frame.
      for (;;) {
        const current = await hc.get(address).catch(() => null);
        const state = current ? terminalStatus(current) : undefined;
        if (!current || isTerminalIdle(state) || Date.now() >= settleDeadline) break;
        await sleep(Math.min(50, Math.max(1, settleDeadline - Date.now())));
      }
      // Until the list says idle, a message sent right after Stop is parked in the queue instead of going out.
      this.scheduleRefresh();
      this.track(this.refreshSessions());
    }
    return { outcome: String(result.outcome ?? "unknown").slice(0, 100) };
  }

  /** The Git snapshot of the session's repository, gathered here. */
  private async opGit(args: CliOpArgs["git"]): Promise<unknown> {
    const row = this.session(args.ref);
    if (args.action === "worktree") return this.git.worktree(row.cwd, args.branch, args.requestId, { platform: this.platform });
    return this.git.info(row.cwd, args.base, args.fingerprint);
  }

  /** Every listed session, newest first, hidden and archived ones included: the
   * transcript file where there is one, else the Codex App or ZCode database. */
  private async opSearch(args: CliOpArgs["search"], budget: number): Promise<{ hits: Array<{ ref: CliSessionRef; snippet: string }> }> {
    const sources: SearchSource[] = [];
    for (const row of this.discovery.snapshot().sort((a, b) => b.lastActivityAt - a.lastActivityAt)) {
      let ref: CliSessionRef;
      try {
        ref = cliRef(row.engine, row.nativeId);
      } catch {
        continue;
      }
      const file = this.discovery.transcriptFor(ref);
      if (file && row.engine !== "pi") {
        sources.push({ ref, engine: row.engine, file });
        continue;
      }
      const chat = this.watchSourceFor(ref, row);
      if (chat) sources.push({ ref, engine: row.engine, items: () => allItems(chat.db, chat.chat.threadId) });
    }
    const hits = await searchSessions(sources, args.query, {
      ...(args.limit === undefined ? {} : { limit: args.limit }),
      budgetMs: Math.max(500, Math.min(this.options.searchBudgetMs ?? 8000, budget - 500)),
    });
    return { hits };
  }

  /** Writes one file the user attached to a session where the CLI can read it:
   * `<tmp>/nexbot-attachments/<engine>-<nativeId>/<8 hex>-<safe name>`. */
  private async opAttach(args: CliOpArgs["attach"], budget: number): Promise<{ path: string }> {
    const parsed = parseCliRef(args.ref);
    if (!parsed) throw new OpFailure("invalid");
    this.session(args.ref);
    const link = this.link_;
    const bytes = args.download
      ? await downloadCliFile(args.download, CLI_ATTACH_MAX_BYTES, AbortSignal.timeout(Math.max(1, budget - 1000)), this.options.fetch).catch(() => {
        throw new OpFailure("invalid", "无法下载或校验附件，请重新上传");
      })
      : Buffer.from(args.data, "base64");
    if (bytes.length > CLI_ATTACH_MAX_BYTES) throw new OpFailure("too_large", "附件不能超过 8 MB");
    if (args.download) {
      if (link !== this.link_ || this.detached) throw new OpFailure("paused");
      this.session(args.ref);
    }
    const dir = path.join(this.options.attachDir ?? path.join(os.tmpdir(), "nexbot-attachments"), `${parsed.engine}-${parsed.nativeId}`);
    await mkdir(dir, { recursive: true });
    const file = path.join(dir, `${randomBytes(4).toString("hex")}-${safeFileName(args.name)}`);
    await writeFile(file, bytes, { flag: "wx", mode: 0o600 });
    return { path: path.resolve(file) };
  }

  /** Core relays the answer to a pending request; delegates to the owning harness driver, screen prompt, or hook server. */
  private async opAnswer(args: CliOpArgs["answer"], budget: number): Promise<{ outcome: string }> {
    const codexRef = this.codexDaemons.refOf(args.id);
    for (const driver of this.drivers.values()) {
      if (driver.hasRequest?.(args.id) && driver.answerRequest) {
        const result = await driver.answerRequest(args);
        if (codexRef) this.screens.noteAnswered(codexRef);
        return result;
      }
    }
    if (args.id.startsWith("codex-ask:") || this.codexQuestions.owns(args.id)) return this.answerCodexQuestion(args, Date.now() + budget);
    if (this.screens.owns(args.id)) {
      try {
        const outcome = await this.screens.answer(args, Date.now() + budget);
        // A terminal permission can have the same tool name as a Claude hook. Only the bridge knows
        // that this dialog accepted keys alone, so Core must deliver any card guidance separately.
        return { outcome: args.decision === "deny" && args.message ? "denied_without_reason" : outcome };
      } catch (error) {
        if (error instanceof ScreenPromptError) throw new OpFailure(error.code, error.code === "not_found" ? "request is closed" : undefined);
        throw error;
      }
    }
    const server = this.hooks ?? (await this.ensureHooks());
    if (!server) throw new OpFailure("not_found");
    const hookRef = server.refOf(args.id);
    try {
      const outcome = server.answer(args);
      if (hookRef) this.screens.noteAnswered(hookRef);
      return { outcome };
    } catch (error) {
      if (error instanceof HookError) throw new OpFailure(error.code, error.code === "not_found" ? "request is closed" : undefined);
      throw error;
    }
  }

  /** Sends the answer to a Codex question the way the Codex app does: as the person's next message, into the running
   * turn when there is one. Dismissing the card sends nothing. */
  private async answerCodexQuestion(args: CliOpArgs["answer"], deadline: number): Promise<{ outcome: string }> {
    // Core retains cards across restarts. An initial scan may still be
    // reading (or waiting for a complete line). not_found retires the card
    // permanently, so use it only for a known closure.
    if (!this.codexQuestions.owns(args.id) && !this.codexQuestions.wasHandled(args.id)) {
      throw new CodexInputBlocked("receipt");
    }
    let reply: { ref: CliSessionRef; text: string } | null;
    try {
      reply = this.codexQuestions.reply(args.id, args.decision, args.answers);
    } catch (error) {
      if (error instanceof CodexQuestionError) throw new OpFailure(error.code, error.code === "not_found" ? "request is closed" : undefined);
      throw error;
    }
    if (!reply) return { outcome: "ok" };
    const { ref, text } = reply;
    const link = this.link_, address = this.addressFor(ref);
    const instance = address ? this.terminals.get(address)?.instance : undefined;
    const file = this.discovery.transcriptFor(ref);
    const checkQuestion = () => {
      this.throwIfSessionAborted(ref);
      if (this.codexQuestions.refOf(args.id) !== ref || !this.codexQuestions.owns(args.id)) throw new OpFailure("not_found", "request is closed");
      if (!link || this.link_ !== link || this.detached || this.addressFor(ref) !== address || this.discovery.transcriptFor(ref) !== file ||
          (address && this.terminals.get(address)?.instance !== instance)) throw new OpFailure("stopped");
      // A waiting session can be waiting for this very answer. A real blocking
      // dialog still takes priority, independently of the session summary.
      if (this.codexDialogPending(ref) || this.hooks?.pendingFor(ref)) throw new CodexInputBlocked("dialog");
      if (Date.now() >= deadline) throw new CodexInputBlocked("unavailable");
    };
    return this.exclusive(ref, async () => {
      if (!file) throw new CodexInputBlocked("receipt");
      const turn = await activeCodexTurn(file).catch(() => { throw new CodexInputBlocked("receipt"); });
      if (!await this.codexQuestions.check(ref, file)) throw new CodexInputBlocked("receipt");
      checkQuestion();
      const row = this.discovery.get(ref);
      if (!row || row.state === "stopped") throw new OpFailure("stopped");
      // Waiting can describe the card itself, including after task_complete.
      // Never steer an unidentified or replacement turn after a daemon join.
      const idle = row.state === "idle" || (row.state === "waiting" && turn === null);
      // Legacy idle daemon rollouts can omit turn markers. The daemon must
      // independently reject an active turn before accepting the new input.
      if (turn === undefined && !(idle && !address && row.sendVia === "daemon")) throw new CodexInputBlocked("receipt");
      // A lagging session summary can briefly disagree with the same live card.
      if (turn !== undefined && idle !== (turn === null)) throw new CodexInputBlocked("unstable");
      const checkSteer = (running?: string) => {
        checkQuestion();
        if (running !== undefined && running !== turn) throw new OpFailure("turn_changed");
      };
      try {
        // Pick one route. A layout refusal, expired turn or lost ACK never
        // authorizes sending this envelope as a second, unrelated message.
        const sent = idle
          ? await this.opSend({ ref, text }, deadline, false, checkQuestion)
          : await this.opSteer({ ref, text }, deadline, checkSteer);
        const queued = "nativeQueued" in sent && sent.nativeQueued;
        if (!queued && (sent.delivery === "unconfirmed" || ("accepted" in sent && !sent.accepted))) {
          throw new OpFailure("unknown", "回答送达待确认，请勿重复发送。");
        }
        this.codexQuestions.settle(args.id);
        this.screens.noteAnswered(ref);
        return { outcome: queued ? "queued" : "ok" };
      } catch (error) {
        // Settle inside the session lane, before a reconnect or queued duplicate can claim the card.
        const code = this.failure(error).code;
        if (code === "unknown" || code === "turn_changed") this.codexQuestions.settle(args.id);
        throw error;
      }
    });
  }

  // -- internals: streams ---------------------------------------------------------------------

  private async openStream(message: Extract<CoreCliMessage, { type: "cli.term.open" }>): Promise<void> {
    if (this.resumingWorkers.has(this.scopeRefKey(message.ref))) {
      this.sendJson({ type: "cli.term.error", sid: message.sid, code: "busy" });
      return;
    }
    const ownedAddress = this.addressFor(message.ref);
    const observedAddress = ownedAddress ?? this.observedAddressFor(message.ref);
    if (!message.observe && !ownedAddress && observedAddress) {
      this.sendJson({ type: "cli.term.error", sid: message.sid, code: "read_only" });
      return;
    }
    const address = message.observe ? observedAddress : ownedAddress;
    if (!address && !this.discovery.get(message.ref)) {
      this.sendJson({ type: "cli.term.error", sid: message.sid, code: "not_found" });
      return;
    }
    if (!message.observe && (this.regenerating.has(message.ref) || this.settingChanges.has(message.ref))) {
      this.sendJson({ type: "cli.term.error", sid: message.sid, code: "busy" });
      return;
    }
    if (!message.observe) this.touch(message.ref);
    const key = this.scopeRefKey(message.ref);
    this.openingStreams.set(key, (this.openingStreams.get(key) ?? 0) + 1);
    try {
      await this.streams.open({ sid: message.sid, ref: message.ref, address, cols: message.cols, rows: message.rows, observe: message.observe });
    } finally {
      const remaining = (this.openingStreams.get(key) ?? 1) - 1;
      if (remaining) this.openingStreams.set(key, remaining);
      else this.openingStreams.delete(key);
    }
  }
}

/** Harnesses without modelPicker refuse model or effort flags instead of silently dropping them. */
function refuseUnsupportedLaunchOptions(engine: CliEngine, args: { model?: string; effort?: string }): void {
  const adapter = harnessFor(engine);
  if (adapter && !adapter.features.modelPicker && (args.model !== undefined || args.effort !== undefined)) {
    throw new OpFailure("invalid", `${adapter.label} 不支持选择模型和推理强度`);
  }
}

/** The launch options of an op. A new session (`start`) runs with full access unless the user chose
 * "ask"; a continued one keeps the CLI's own settings unless the user chose otherwise. */
function launchOptionsOf(args: CliLaunchOptions, fallback?: CliPermissionMode): CliLaunchOptions {
  const permissions = args.permissions ?? fallback;
  return {
    ...(args.model !== undefined ? { model: args.model } : {}),
    ...(args.effort !== undefined ? { effort: args.effort } : {}),
    ...(permissions !== undefined ? { permissions } : {}),
  };
}

/** Up to SEARCH_DB_ITEMS items of a database chat, oldest first. The Codex App
 * database reads the whole chat per page anyway and hands it over at once; ZCode
 * caps a page, so it is read a page at a time. */
const SEARCH_DB_ITEMS = 5000;
async function allItems(db: { page(id: string, o?: { before?: string; limit?: number }): Promise<{ items: CliItem[]; more: boolean }> }, threadId: string): Promise<CliItem[]> {
  const pages: CliItem[][] = [];
  let before: string | undefined;
  let count = 0;
  for (let round = 0; round < 200 && count < SEARCH_DB_ITEMS; round += 1) {
    const page = await db.page(threadId, { ...(before ? { before } : {}), limit: SEARCH_DB_ITEMS - count });
    count += page.items.length;
    pages.unshift(page.items);
    if (!page.more || page.items.length === 0 || page.items[0].id === before) break;
    before = page.items[0].id;
  }
  return pages.flat();
}

/** Resolves the Antigravity account for resuming/sending to a session.
 * Only `explicitAccountId` and persisted `store` bindings are authoritative; an inferred
 * `rowAccountId` from discovery never bypasses `matchByConfigDirStrict` ambiguity checks. */
export function resolveAgyResumeAccount(
  accounts: Pick<CliAccountManager, "resolveById" | "matchByConfigDirStrict">,
  store: Pick<CliLocalStore, "getSessionAccount">,
  platform: NodeJS.Platform,
  ref: CliSessionRef,
  configDir: string,
  explicitAccountId?: string,
  rowAccountId?: string,
): ResolvedAccount | null {
  const matchesDir = (resolved: ResolvedAccount): boolean =>
    !configDir || normalizeFsKey(resolved.effectiveDir, platform) === normalizeFsKey(configDir, platform);

  if (explicitAccountId) {
    const chosen = accounts.resolveById(explicitAccountId, "agy");
    if (!chosen) throw new OpFailure("not_found", "账号不存在");
    if (!matchesDir(chosen)) {
      throw new OpFailure("conflict", "目标账号与原会话不共享历史目录，无法直接恢复");
    }
    return chosen;
  }
  const persistedAccId = store.getSessionAccount(ref) ?? undefined;
  if (persistedAccId) {
    const persisted = accounts.resolveById(persistedAccId, "agy");
    if (!persisted) throw new OpFailure("not_found", "该会话绑定的账号已被移除");
    if (!matchesDir(persisted)) {
      throw new OpFailure("conflict", "会话历史目录与已绑定账号不一致，无法确认账号隔离环境");
    }
    return persisted;
  }
  const strict = accounts.matchByConfigDirStrict("agy", configDir);
  if (strict.kind === "ambiguous") {
    throw new OpFailure("conflict", "该目录对应多个账号且无绑定记录，请显式选择账号");
  }
  if (strict.kind === "unique") {
    if (rowAccountId && rowAccountId !== strict.account.row.id) {
      throw new OpFailure("conflict", "会话账号与目录不匹配，请显式选择账号");
    }
    return strict.account;
  }
  if (rowAccountId) {
    throw new OpFailure("not_found", "账号不存在");
  }
  return null;
}

/** Resolves and prepares the Antigravity account target for resuming a session, then
 * re-verifies existence, version, directory, and strict uniqueness synchronously right
 * before calling `launch` (with zero `await` between re-check and `launch`). */
export async function prepareAgyResume<T>(
  accounts: Pick<CliAccountManager, "resolveById" | "matchByConfigDirStrict" | "accountVersion" | "prepareForUse">,
  store: Pick<CliLocalStore, "getSessionAccount">,
  platform: NodeJS.Platform,
  ref: CliSessionRef,
  configDir: string,
  explicitAccountId: string | undefined,
  rowAccountId: string | undefined,
  launch: (target: AgyAccountTarget | undefined) => Promise<T>,
): Promise<T> {
  const persistedAtStart = explicitAccountId ? undefined : (store.getSessionAccount(ref) ?? undefined);
  const hasAuthoritativeBinding = Boolean(explicitAccountId || persistedAtStart);
  const chosen = resolveAgyResumeAccount(accounts, store, platform, ref, configDir, explicitAccountId, rowAccountId);
  const version = chosen ? accounts.accountVersion(chosen.row.id) : undefined;
  const pinnedDirKey = chosen ? normalizeFsKey(chosen.effectiveDir, platform) : undefined;
  if (chosen && !chosen.row.builtIn) {
    await accounts.prepareForUse(chosen).catch((error) => {
      throw new OpFailure("conflict", error instanceof Error ? error.message : "账号目录不可用");
    });
  }
  let target: AgyAccountTarget | undefined;
  if (chosen) {
    if (!explicitAccountId && (store.getSessionAccount(ref) ?? undefined) !== persistedAtStart) {
      throw new OpFailure("conflict", "账号配置已变更，请重试");
    }
    const current = accounts.resolveById(chosen.row.id, "agy");
    if (!current) throw new OpFailure("not_found", "账号不存在");
    if (
      accounts.accountVersion(chosen.row.id) !== version
      || normalizeFsKey(current.effectiveDir, platform) !== pinnedDirKey
      || (configDir && normalizeFsKey(current.effectiveDir, platform) !== normalizeFsKey(configDir, platform))
    ) {
      throw new OpFailure("conflict", "账号配置已变更，请重试");
    }
    if (!hasAuthoritativeBinding) {
      const strict = accounts.matchByConfigDirStrict("agy", configDir);
      if (strict.kind !== "unique" || strict.account.row.id !== chosen.row.id) {
        throw new OpFailure("conflict", "账号配置已变更，请重试");
      }
    }
    target = {
      dir: current.effectiveDir,
      builtIn: current.row.builtIn,
      accountId: current.row.id,
      ...(current.row.pool ? { usesPool: true } : {}),
    };
  }
  return launch(target);
}

/** A file name that is safe on every platform: letters, digits, `.`, `_` and `-`
 * only, no leading dot, at most 100 characters with the extension kept. */
export function safeFileName(name: string): string {
  const base = name.split(/[\\/]/).pop() ?? "";
  let safe = base.normalize("NFC").replace(/[^\p{L}\p{N}._-]+/gu, "_").replace(/_+/g, "_").replace(/^[._]+/, "").replace(/[._]+$/, "");
  if (safe.length > 100) {
    const dot = safe.lastIndexOf(".");
    const ext = dot > 0 && safe.length - dot <= 16 ? safe.slice(dot) : "";
    safe = safe.slice(0, 100 - ext.length) + ext;
  }
  return safe || "file";
}

class DeadlineError extends Error {}

function withDeadline<T>(work: Promise<T>, ms: number): Promise<T> {
  let timer: NodeJS.Timeout;
  const limit = new Promise<never>((_, reject) => {
    timer = setTimeout(() => reject(new DeadlineError("operation deadline passed")), ms);
    timer.unref?.();
  });
  return Promise.race([work, limit]).finally(() => clearTimeout(timer));
}

function sleep(ms: number): Promise<void> {
  return new Promise((resolve) => {
    const timer = setTimeout(resolve, ms);
    timer.unref?.();
  });
}

// oxlint-disable-next-line eslint/no-control-regex
const HARNESS_ANSI_RE = /\u001b\[[0-9;]*[A-Za-z]/g;

function normalizeHarnessVersion(raw: string): string {
  const trimmed = raw.trim();
  const match = /\d+\.\d+\.\d+[\w.-]*/.exec(trimmed);
  return (match ? match[0] : trimmed).slice(0, 128);
}

function runCliUpdate(
  file: string,
  env: NodeJS.ProcessEnv,
  timeoutMs: number,
): Promise<{ ok: boolean; error?: string; output?: string }> {
  return new Promise((resolve) => {
    let child: ReturnType<typeof spawnCli>;
    try {
      child = spawnCli(file, ["update"], { env, stdio: ["ignore", "pipe", "pipe"] });
    } catch (error) {
      resolve({ ok: false, error: error instanceof Error ? error.message.slice(0, 400) : "无法启动升级进程" });
      return;
    }
    let settled = false;
    let timedOut = false;
    let chunks = "";
    const append = (buf: Buffer | string) => {
      const text = typeof buf === "string" ? buf : buf.toString("utf8");
      chunks = (chunks + text).slice(-16_000);
    };
    child.stdout?.on("data", append);
    child.stderr?.on("data", append);
    const finish = (result: { ok: boolean; error?: string }) => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      const cleaned = chunks.replace(HARNESS_ANSI_RE, "").replace(/\r\n/g, "\n").trim();
      const output = cleaned.length > 4000 ? cleaned.slice(-4000) : cleaned;
      resolve({ ...result, ...(output ? { output } : {}) });
    };
    const timer = setTimeout(() => {
      timedOut = true;
      void killCliTree(child).catch(() => {});
      finish({ ok: false, error: "升级超时" });
    }, timeoutMs);
    timer.unref?.();
    child.on("error", (error) => {
      finish({ ok: false, error: error.message.slice(0, 400) || "升级进程启动失败" });
    });
    child.on("close", (code, signal) => {
      if (timedOut) return;
      if (code === 0) {
        finish({ ok: true });
      } else {
        const cleaned = chunks.replace(HARNESS_ANSI_RE, "").replace(/\r\n/g, "\n").trim();
        const lastLine = cleaned.split("\n").map((line) => line.trim()).filter(Boolean).pop();
        const reason = signal
          ? `升级进程异常退出 (${signal})`
          : lastLine
            ? lastLine.slice(0, 300)
            : `升级失败 (退出码 ${code ?? "未知"})`;
        finish({ ok: false, error: reason });
      }
    });
  });
}
