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
import { execFile } from "node:child_process";
import { createHash, randomBytes, randomUUID } from "node:crypto";
import { mkdir, open, readFile, realpath, writeFile } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import { setTimeout as delay } from "node:timers/promises";
import {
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
  isExternalCliSession,
  isHiddenQueueCommand,
  MAX_ITEMS_PER_MESSAGE,
  MAX_SESSIONS,
  MAX_SEND_TEXT,
  PAGE_SIZE,
  clampTermSize,
  cliModelEfforts,
  cliRef,
  isAbsoluteCwd,
  isCliAccountEngine,
  isCliEngine,
  isCliOpenCommand,
  isNativeOpenSource,
  type CliOpenCommand,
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
  type CliSessionRef,
  type CliSessionWire,
  type CliTeamDeviceConfig,
  type CoreCliMessage,
  type DeviceCliMessage,
} from "../../../shared/cli-agents.ts";
import { DEFAULT_TEAM_DEVICE_CONFIG } from "../../../shared/cli-team.ts";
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
import { AgyError, AgyRuntime, type AgyAccountTarget } from "./agy.ts";
import { agyConfigDir, type agyWriters } from "./agy-native.ts";
import { CodexDaemons, DaemonError, codexQueueEmpty, forkCodexThread, prepareCodexThread, proxyConnector, updateCodexThreadNames, type CodexDaemonOptions } from "./codex-daemon.ts";
import { CodexDesktopQueue } from "./codex-desktop-queue.ts";
import { codexTurnClosed, lastCodexTurnAborted } from "./codex.ts";
import { canConsumeCodexQueue, tryManagedCodexQueue } from "./codex-native-queue.ts";
import { codexComposerContainsDraft, inspectCodexComposer, codexReceipt } from "./codex-first-input.ts";
import { applyClaudeSetting, legacyClaudeSettings, readyForClaudeInput } from "./claude-settings.ts";
import { compactReceipt, compactScreenFailure, emptyClaudePrompt } from "./native-compact.ts";
import { canQueueCodexAnswer, CODEX_INPUT_HINTS, type CodexInputBlock } from "../codex-delivery.ts";
import { dispatchChecks } from "./dispatch-checks.ts";
import { DeviceGit, RepoRoots } from "./device-git.ts";
import { allHarnesses, harnessConfigEnv, harnessFor, type HarnessDriver, type HarnessWatchSource } from "./harness.ts";
import { PiRuntime } from "./pi.ts";
import { PiError } from "./pi-native.ts";
import { createDefaultHarnessDrivers } from "./harness-drivers.ts";
import { replacementGuidance } from "./regeneration.ts";
import { AccountConfigError, CLAUDE_STRIP_ENV_VARS, CliAccountManager, HOST_AUTH_STRIP_ENV_VARS, assignEnvVars, stripEnvVars, type ResolvedAccount } from "./accounts.ts";
import { normalizeFsKey } from "./codex-shadow-home.ts";
import { CliAccountAuth } from "./account-auth.ts";
import { createAccountQuotaProbe } from "./account-quota.ts";
import { HookError, HookServer, TurnTracker, locateHookPlugin, platformPlugin, type HookTeamResult } from "./hooks.ts";
import { ScreenPromptError, ScreenPrompts, parsePromptScreen, type ScreenTerminal } from "./screen-prompts.ts";
import { CODEX_QUESTION_MAX_AGE_MS, CodexQuestionError, CodexQuestions } from "./codex-questions.ts";
import { stopHerdrCoreIfIdle, sweepIdleHerdrCores, type IdleStopOutcome } from "./hc-sweep.ts";
import { cleanTempAttachments, pruneWorktrees } from "./housekeeping.ts";
import { InboxError, sendToInbox } from "./inbox.ts";
import { codexConfigMcpServerNames } from "../../drivers/codex-mcp-names.ts";
import { publishNativeOpen } from "./native-open.ts";
import { codexMcpArgs, ensureTeamBin, prependPath, sessionInstruction, type TeamBinPaths } from "./team-cli.ts";
import { claudeNetworkSettings, systemProxyEnvironment } from "./system-proxy.ts";
import { clipUnits } from "./items.ts";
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
import { LaunchError, PENDING_NATIVE_ID, clearCliCache, cliVersion, codexHasNoDaemonFlag, isCmdScript, launchEnv, planLaunch, resolveCli, terminalName, validateCwd } from "./launch.ts";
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
import { StreamObserver } from "./stream-observer.ts";
import type { ZcodeHostChannel, ZcodeLaunchSpec } from "./zcode.ts";
import { ZcodeError, ZcodeRuntime } from "./zcode-runtime.ts";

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
  /** Only login-backed executors publish a launcher to the local user's harnesses. */
  nativeOpen?: boolean;
  /** The Node runtime the hooks run with. Default: this process (the Electron executor runs it as Node). */
  hookNode?: string;
  /** How long a Claude session must stay idle before the status fallback reports a turn end. Default 3 s. */
  turnFallbackMs?: number;
  /** Directory of the hook socket on Unix and the open request lifetime; tests override them. */
  hookSocketDir?: string;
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
  /** Test seam: ends a terminal's process tree (default: taskkill /T on Windows, SIGTERM elsewhere). */
  endProcess?: (pid: number) => Promise<boolean>;
  /** HTTP transport for signed Core media and private device attachment downloads. */
  fetch?: typeof fetch;
}

const HIBERNATE_IDLE_MS = 2 * 3_600_000;
const HIBERNATE_MAX_LIVE = 20;
const HIBERNATE_MIN_IDLE_MS = 10 * 60_000;
const HIBERNATE_SWEEP_MS = 5 * 60_000;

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
  /** herdr-core has listed it at least once, so a later absence means it ended */
  seen: boolean;
  /** The collaboration run a worker terminal was launched for (kept in its label across client restarts). */
  teamRun?: string;
  /** The model relay port its CLI was launched with, "off" when it talks to its upstream directly;
   * absent on terminals an older executor launched (see `modelPathStale`). */
  relay?: string;
  /** Last send, steer, interrupt, answer or terminal view from a user, for idle hibernation. */
  accountId?: string | null;
  permissions?: CliPermissionMode;
  effort?: string;
  usedAt?: number;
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

interface PendingClaim {
  address: string;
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

const HC_LABELS = { nexbot: "1" } as const;
const FIRST_CODEX_INPUT = "nexbot.codex-first-input";
const TEAM_RUN_LABEL = "nexbot.team-run";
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
  private readonly regenerating = new Set<CliSessionRef>();
  private readonly regenerationStops = new Map<CliSessionRef, (reason: string) => void>();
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
  private readonly pendingReplies = new Map<string, StoredReply>();
  private readonly activeStarts = new Map<string, Promise<CliOpResult["start"]>>();
  private readonly busyRefs = new Set<string>();
  /** One mutation lane per session. Interrupts are control work and are placed
   * ahead of queued messages. The active message is cancelled before the
   * interrupt starts so a late terminal paste cannot race the control write. */
  private readonly sessionLanes = new Map<string, SessionLane>();
  private readonly sessionSignals = new Map<string, AbortSignal>();
  private readonly upgradingHarnesses = new Set<CliEngine>();
  /** Like an exclusive operation, except Stop must still reach the terminal while we await a receipt. */
  private readonly compactions = new Map<string, AbortController>();
  private codexRecovery = new AbortController();
  private readonly tasks = new Set<Promise<unknown>>();
  private engines: Array<{ engine: CliEngine; version: string | null }> = [];
  private agyNeedsUpdate = false;
  private prepared: Promise<void> | null = null;
  /** a `probe` in progress; a second one waits for it */
  private reprobing: Promise<CliAgentsCapability> | null = null;
  private scope: { origin: string; workspaceId: string } = { origin: "local", workspaceId: "local" };
  private hc: HcLike | null = null;
  private hcScope: HcScope | null = null;
  private hcStatus: "starting" | "ready" | "error" = "starting";
  private hcError = "";
  private hcWired = false;
  private warming: Promise<void> | null = null;
  private refreshTimer: NodeJS.Timeout | null = null;
  private refreshing = false;
  private refreshAgain = false;
  private expiryTimer: NodeJS.Timeout | null = null;
  private graceTimer: NodeJS.Timeout | null = null;
  private link_: BridgeLink | null = null;
  private seq = 0;
  private discoveryStarted = false;
  private detached = false;
  private hooks: HookServer | null = null;
  private hooksStarting: Promise<HookServer | null> | null = null;
  private pluginDir: string | null | undefined;
  private teamConfig: CliTeamDeviceConfig = { ...DEFAULT_TEAM_DEVICE_CONFIG };
  private readonly activeLeadRefs = new Set<CliSessionRef>();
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
  private revokeNativeOpen?: () => void;
  private readonly pendingTeamCalls = new Map<string, { resolve: (result: HookTeamResult) => void; timer: NodeJS.Timeout }>();
  private readonly pendingSecretCalls = new Map<string, { resolve: (result: HookTeamResult) => void; timer: NodeJS.Timeout }>();
  private readonly pendingTodoCalls = new Map<string, { resolve: (result: HookTeamResult) => void; timer: NodeJS.Timeout }>();
  private readonly pendingMemoryCalls = new Map<string, { resolve: (result: HookTeamResult) => void; timer: NodeJS.Timeout }>();
  private readonly pendingKbCalls = new Map<string, { resolve: (result: HookTeamResult) => void; timer: NodeJS.Timeout }>();
  private readonly turns: TurnTracker;
  private readonly states = new Map<string, CliSessionWire["state"]>();
  private readonly fallbackTimers = new Map<string, NodeJS.Timeout>();
  private readonly codexTails = new Map<string, TranscriptReader>();
  private readonly codexDaemons: CodexDaemons;
  private readonly codexDesktopQueue: Pick<CodexDesktopQueue, "refresh" | "supports" | "send"> | undefined;
  private readonly screens: ScreenPrompts;
  /** Codex `request_user_input_async` questions read from the session files */
  private readonly codexQuestions: CodexQuestions;
  /** the lastActivityAt each Codex session file was last read for questions at */
  private readonly codexQuestionReads = new Map<string, number>();
  private screenTimer: NodeJS.Timeout | null = null;
  private readonly git: DeviceGit;
  private readonly streamObserver: StreamObserver;
  private readonly accounts: CliAccountManager;
  private accountProbeTimer: NodeJS.Timeout | null = null;
  private readonly accountAuth: CliAccountAuth;
  private readonly drivers: Map<CliEngine, HarnessDriver>;

  constructor(private readonly options: CliAgentBridgeOptions) {
    this.platform = options.platform ?? process.platform;
    this.store = new CliLocalStore(path.join(options.dir, "cli-agents.db"));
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
    this.turns = new TurnTracker((message) => this.sendJson(message));
    this.git = new DeviceGit({ platform: this.platform, ...(options.env ? { env: options.env } : {}) });
    this.streamObserver = new StreamObserver({
      platform: this.platform,
      env: options.env ?? process.env,
      homedir: options.homedir,
      settingsDir: path.join(options.dir, "stream-observer"),
      stateFile: path.join(options.dir, "stream-observer", "relay.json"),
      disabled: Boolean(options.claudeDirs),
      onTelemetry: (ref, telemetry) => this.pushSessionTelemetry(ref, telemetry),
      log: (level, message) => this.log(level, message),
    });
    // Sessions that outlived the previous client call the relay at once, so it does not wait for a launch.
    void this.streamObserver.listen().then(() => this.scheduleStaleSweep());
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
      teamEnv: id => this.teamSessionEnv(cliRef("pi", id)),
      origin: () => this.scope.origin,
      changed: () => this.discovery.reapply({ flush: true }),
      emit: message => { this.sendJson(message); },
      ended: (id, turn, reason, error) => {
        const ref = cliRef("pi", id);
        this.regenerationStops.get(ref)?.(reason);
        this.sendJson({ type: "cli.turn", ref, turn, reason, endedAt: Date.now(),
          ...(error ? { error: clipUnits(error, CLI_LIMITS.turnError) } : {}) });
      },
      onStreamChunk: (id, info) => this.streamObserver.noteExternalChunk(cliRef("pi", id), { engine: "pi", nativeId: id, ...info }),
      onStreamDone: (id, info) => this.streamObserver.finishExternalStream(cliRef("pi", id), { model: info.model, persistToDisk: true }),
    });
    this.agy = new AgyRuntime({
      dir: agyDir, desktopDir, platform: this.platform,
      modelCacheFile: path.join(options.dir, "agy-models-cache.json"),
      writers: options.agyWriters,
      env: options.agyDir ? { ...(options.env ?? process.env), ANTIGRAVITY_CLI_CONFIG_DIR: agyDir } : options.env ?? process.env,
      executable: () => this.cliPath("agy"),
      origin: () => this.scope.origin,
      changed: () => this.discovery.reapply({ flush: true }),
      emit: (message) => { this.sendJson(message); },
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
      teamEnv: (sessionId) => this.teamSessionEnv(cliRef("agy", sessionId)),
      onTeamBound: (pendingId, realId) => {
        this.hooks?.aliasSession(cliRef("agy", pendingId), cliRef("agy", realId));
      },
    });
    this.zcode = new ZcodeRuntime({
      homes: options.zcodeHomes,
      platform: this.platform,
      env: options.env ?? process.env,
      homedir: options.homedir,
      host: options.zcodeHost,
      resolveCli: (engine) => this.findCli(engine),
      resolveLaunch: options.zcodeLaunch,
      nexBin: options.nativeOpen ? () => this.ensureTeamBinPaths().binDir : undefined,
      origin: () => this.scope.origin,
      changed: () => this.discovery.reapply({ flush: true }),
      emit: (message) => { this.sendJson(message); },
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
    });
    this.codexDaemons = new CodexDaemons({
      connect: proxyConnector({ codexPath: () => this.findCli("codex"), ...(options.env ? { env: options.env } : {}), platform: this.platform }),
      emit: (message) => this.sendJson(message),
      onLost: () => this.discovery.reapply({ flush: true }),
      log: (level, message) => this.log(level, `codex daemon: ${message}`),
      ...options.codexDaemon,
    });
    this.codexDesktopQueue = options.codexDesktopQueue ?? (options.codexHomes ? undefined : new CodexDesktopQueue({ platform: this.platform, env: options.env, homedir: options.homedir }));
    this.codexQuestions = new CodexQuestions({
      emit: (message) => this.sendJson(message),
      linked: () => this.link_ !== null && !this.detached,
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
      press: async (address, keys) => {
        // Never wait for a reconnect between checking a menu and pressing Enter.
        const hc = this.hc;
        if (!hc?.keys || hc.state().status !== "ready") throw new OpFailure("hc_unavailable");
        await hc.keys(address, keys);
      },
      emit: (message) => this.sendJson(message),
      linked: () => this.link_ !== null && !this.detached,
      graceMs: (engine, ref) =>
        options.screenPromptGraceMs !== undefined
          ? options.screenPromptGraceMs
          : engine === "claude"
            ? !this.discovery.get(ref) ? 1000 : 4000
            : 1000,
      log: (message) => this.log("debug", message),
    });
    const accountRoots = !options.claudeDirs && !options.codexHomes ? this.accounts.discoveryRoots() : null;
    this.discovery = new SessionDiscovery({
      ...(options.claudeDirs ? { claudeDirs: options.claudeDirs } : accountRoots ? { extraClaudeDirs: accountRoots.claudeDirs } : {}),
      ...(options.codexHomes ? { codexHomes: options.codexHomes } : accountRoots ? { extraCodexHomes: accountRoots.codexHomes } : {}),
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
      nexbotTerminals: () => this.nexbotTerminals(),
      terminalEffort: address => this.terminals.get(address)?.effort,
      resolveAccountId: (row) => {
        const ref = cliRef(row.engine, row.nativeId);
        for (const info of this.terminals.values()) {
          if (info.engine === row.engine && info.nativeId === row.nativeId) {
            if (info.accountId) return info.accountId;
            break;
          }
        }
        const persisted = this.store.getSessionAccount(ref);
        if (persisted) return persisted;
        return this.accounts.matchByConfigDir(row.engine, row.configDir);
      },
      onChange: (diff) => this.onDiscovery(diff),
      onError: (error) => this.log("warn", `scan failed: ${String(error)}`),
    });
    this.streams = new TermStreams({
      attach: async (params) => {
        const hc = await this.requireHc();
        return hc.attach({ ...params, resizeNotifications: params.observe }, { autoAck: false });
      },
      send: (message) => this.sendJson(message),
      sendBinary: (frame) => void this.link_?.binary(frame),
      onExited: (address, exitCode) => this.terminalEnded(address, exitCode),
      errorCode: hcErrorCode,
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
        return { dir: resolved.effectiveDir, builtIn: resolved.row.builtIn, accountId: resolved.row.id };
      },
      prepareAgyResume: (ref, configDir, explicitAccountId, rowAccountId, launch) =>
        prepareAgyResume(this.accounts, this.store, this.platform, ref, configDir, explicitAccountId, rowAccountId, launch),
    });
    if (accountRoots) this.agy.setExtraDirs(accountRoots.agyDirs);
    for (const driver of options.drivers ?? []) this.drivers.set(driver.id, driver);
  }

  private resolveAccountProxyEnv(platform: NodeJS.Platform, env: NodeJS.ProcessEnv): Promise<Record<string, string>> {
    if (this.teamConfig.networkProxy === "off") return Promise.resolve({});
    return (this.options.systemProxy ?? systemProxyEnvironment)(platform, env).catch(() => ({}));
  }

  private syncAccountRoots(): void {
    const roots = this.accounts.discoveryRoots();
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

  private async opHarnessStatus(refresh: boolean): Promise<CliOpResult["harness_status"]> {
    if (refresh) await this.reprobe();
    const runningByEngine = new Map<CliEngine, number>();
    for (const row of this.discovery.snapshot()) {
      if (row.state === "running") {
        runningByEngine.set(row.engine, (runningByEngine.get(row.engine) ?? 0) + 1);
      }
    }
    const harnesses: CliHarnessStatus[] = await Promise.all(
      CLI_ENGINES.map(async (engine) => {
        const probed = await this.probeCli(engine).catch(() => ({ available: false, version: null }));
        const version = probed.version ? normalizeHarnessVersion(probed.version) : undefined;
        return {
          engine,
          installed: probed.available,
          ...(version ? { version } : {}),
          canUpgrade: engine === "pi" || engine === "codex" || engine === "claude" || engine === "agy",
          running: Math.min(runningByEngine.get(engine) ?? 0, MAX_SESSIONS),
        };
      }),
    );
    return { harnesses };
  }

  private async opHarnessUpgrade(engine: CliEngine, deadline: number): Promise<CliHarnessUpgradeResult> {
    if (engine !== "codex" && engine !== "claude" && engine !== "agy" && engine !== "pi") {
      throw new OpFailure("invalid", "该工具暂不支持在线升级，请手动更新");
    }
    if (this.upgradingHarnesses.has(engine)) {
      throw new OpFailure("busy", "该工具正在升级中");
    }
    const file = await this.findCli(engine);
    if (!file) throw new OpFailure("cli_missing", "未检测到该工具");
    this.upgradingHarnesses.add(engine);
    try {
      const before = await this.probeCli(engine).catch(() => ({ available: true, version: null }));
      const previousVersion = before.version ? normalizeHarnessVersion(before.version) : undefined;
      const baseEnv: NodeJS.ProcessEnv = { ...(this.options.env ?? process.env) };
      const proxyEnv = this.teamConfig.networkProxy === "off"
        ? {}
        : await (this.options.systemProxy ?? systemProxyEnvironment)(this.platform, baseEnv).catch(() => ({}));
      const env: NodeJS.ProcessEnv = { ...baseEnv, ...proxyEnv };
      const timeoutMs = Math.max(10_000, Math.min(CLI_OP_TIMEOUT_MS.harness_upgrade - 5000, deadline - Date.now() - 2000));
      const run = await runCliUpdate(file, env, timeoutMs);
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
      await this.reprobe();
      const after = await this.probeCli(engine).catch(() => ({ available: true, version: null }));
      const version = after.version ? normalizeHarnessVersion(after.version) : previousVersion;
      this.scheduleRefresh();
      return {
        engine,
        ok: true,
        upgraded: Boolean(version && previousVersion ? version !== previousVersion : version && !previousVersion),
        ...(previousVersion ? { previousVersion } : {}),
        ...(version ? { version } : {}),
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

  capability(): CliAgentsCapability {
    const available = this.binaryPath() !== null || this.options.hc !== undefined;
    return {
      version: 1,
      turnLedger: 1,
      engines: this.engines.map((entry) => entry.engine),
      forkEngines: this.engines.map((entry) => entry.engine).filter((engine) => harnessFor(engine)?.features.fork === true),
      features: [...CLI_FEATURES],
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
  state(): { hc: "starting" | "ready" | "error"; hcError: string; engines: Array<{ engine: CliEngine; version: string | null }> } {
    const available = this.binaryPath() !== null || this.options.hc !== undefined;
    return { hc: available ? this.hcStatus : "error", hcError: available ? this.hcError : CLI_ERROR_TEXT.hc_unavailable, engines: this.engines.map((entry) => ({ ...entry })) };
  }

  /** The herdr-core session follows the Core and workspace this device belongs to. Call before `link()`. */
  setScope(origin: string, workspaceId: string): void {
    if (this.scope.origin === origin && this.scope.workspaceId === workspaceId) return;
    this.cancelTerminalGuards();
    this.ledger?.close();
    this.ledger = undefined;
    this.transcriptEpochs.clear();
    this.scope = { origin, workspaceId };
    this.teamConfig = { ...DEFAULT_TEAM_DEVICE_CONFIG };
    if (this.hc && this.hcScope) {
      const next = this.scopeFor();
      if (next.session !== this.hcScope.session) this.dropHc();
    }
  }

  // -- the link to Core ----------------------------------------------------------

  /** Core accepted the device: report every session and start watching terminals. */
  link(link: BridgeLink): void {
    if (this.detached) return;
    if (this.link_ && this.link_ !== link) this.cancelTerminalGuards();
    this.ledger?.close();
    this.ledger = undefined;
    this.link_ = link;
    this.seq = 0;
    this.resync();
    this.flushPendingReplies();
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
    // Core dropped its copies of open approvals with the old link
    for (const driver of this.drivers.values()) driver.relink?.();
    // The hook listener comes up with the link, so terminals that survived a client restart keep forwarding;
    // prompts that came while the link was down are announced now.
    void this.ensureHooks().then((hooks) => {
      if (!hooks || this.detached || this.link_ !== link) return;
      hooks.relink();
      if (!this.options.nativeOpen) return;
      try {
        this.revokeNativeOpen?.();
        this.revokeNativeOpen = publishNativeOpen({
          home: this.options.homedir ?? os.homedir(),
          binDir: this.ensureTeamBinPaths().binDir,
          node: this.options.hookNode ?? process.execPath,
          platform: this.platform,
          pipe: hooks.pipe,
          httpUrl: hooks.httpUrl,
          token: hooks.issueOpenToken(),
        });
      } catch (error) {
        this.log("warn", `native nex open unavailable: ${String(error)}`);
      }
    });
    this.screens.relink();
    this.codexQuestions.relink();
    this.armScreens();
    this.armHibernation();
    this.armHousekeeping();
  }

  /** The socket dropped. Streams and watches die with it (Core re-opens what it needs); scanning and herdr-core carry on. */
  unlink(): void {
    this.ledger?.close();
    this.ledger = undefined;
    this.link_ = null;
    this.revokeNativeOpen?.();
    this.revokeNativeOpen = undefined;
    this.cancelTerminalGuards();
    this.streams.closeAll("link_lost");
    this.closeWatches();
    this.hooks?.linkLost();
    this.pi.unlink();
    this.failPendingTeamCalls("设备与 Core 断开连接，请运行 `nex status` 确认状态");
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
    if (!this.discoveryStarted) {
      this.discoveryStarted = true;
      void this.discovery.start().catch((error) => this.log("warn", `discovery failed: ${String(error)}`));
    } else {
      this.discovery.resync();
    }
  }

  /** Closes the bridge for good: streams, watches, scanning and the herdr-core connection. Terminals keep running. */
  async detach(): Promise<void> {
    if (this.detached) return;
    this.detached = true;
    this.link_ = null;
    this.revokeNativeOpen?.();
    this.revokeNativeOpen = undefined;
    this.cancelTerminalGuards();
    this.streams.closeAll("detached");
    this.closeWatches();
    this.ledger?.close();
    this.ledger = undefined;
    this.discovery.stop();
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
    for (const reader of this.codexTails.values()) reader.close();
    this.codexTails.clear();
    const hooks = this.hooks;
    this.hooks = null;
    this.failPendingTeamCalls("本机控制已停止");
    this.failPendingSecretCalls("本机控制已停止");
    this.failPendingTodoCalls("本机控制已停止");
    this.failPendingMemoryCalls("本机控制已停止");
    this.failPendingKbCalls("本机控制已停止");
    if (hooks) this.track(hooks.close());
    for (const claim of this.pending.splice(0)) claim.waiter?.(null);
    for (const driver of this.drivers.values()) {
      const closing = driver.close?.();
      if (closing) this.track(closing);
    }
    this.discovery.closeZcode();
    this.track(this.streamObserver.close());
    this.dropHc();
    await Promise.race([Promise.allSettled(this.tasks), new Promise((resolve) => setTimeout(resolve, 2000).unref?.())]);
    this.store.close();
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
        this.resync();
        if (message.reconcileOps?.length) this.reconcileOps(message.reconcileOps);
        return;
      case "cli.op":
        this.track(this.runOp(message));
        return;
      case "cli.term.open":
        this.track(this.openStream(message));
        return;
      case "cli.term.resize":
        this.streams.resize(message.sid, message.cols, message.rows);
        return;
      case "cli.term.credit":
        this.streams.credit(message.sid, message.bytes);
        return;
      case "cli.term.close":
        this.streams.close(message.sid);
        return;
      case "cli.team.config":
        this.teamConfig = message.config;
        if (message.config.activeLeadRefs !== undefined) {
          this.activeLeadRefs.clear();
          for (const ref of message.config.activeLeadRefs) this.activeLeadRefs.add(ref);
        }
        if (message.config.activeTeamRuns !== undefined) this.activeTeamRuns = new Set(message.config.activeTeamRuns);
        return;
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

  private onTeamResult(message: Extract<CoreCliMessage, { type: "cli.team.result" }>): void {
    const entry = this.pendingTeamCalls.get(message.callId);
    if (!entry) return;
    this.pendingTeamCalls.delete(message.callId);
    clearTimeout(entry.timer);
    entry.resolve({
      ok: message.ok,
      ...(message.uncertain ? { uncertain: true } : {}),
      ...(message.text !== undefined ? { text: message.text } : {}),
      ...(message.data !== undefined ? { data: message.data } : {}),
      ...(message.error !== undefined ? { error: message.error } : {}),
    });
  }

  private failPendingTeamCalls(error: string, uncertain = true): void {
    for (const [callId, entry] of Array.from(this.pendingTeamCalls)) {
      this.pendingTeamCalls.delete(callId);
      clearTimeout(entry.timer);
      entry.resolve({ ok: false, ...(uncertain ? { uncertain: true } : {}), error });
    }
  }

  private isTeamSessionLive(ref: CliSessionRef): boolean {
    if (this.nexbotTerminals().has(ref)) return true;
    if (ref.startsWith("pi:") && this.pi.hasManagedSession(ref.slice(3))) return true;
    if (ref.startsWith("agy:") && this.agy.hasManagedSession(ref.slice(4))) return true;
    return false;
  }

  private async nativeOpen(command: CliOpenCommand, args: Record<string, unknown>): Promise<HookTeamResult> {
    const link = this.link_;
    if (!link || !this.options.nativeOpen || !isAbsoluteCwd(args.sourceCwd)) return { ok: false, error: "本机 NexAgent 不可用" };
    const normalize = (cwd: string) => this.platform === "win32" ? normalizeFsKey(cwd, this.platform) : path.resolve(cwd);
    const key = normalize(args.sourceCwd);
    await this.discovery.refresh({ flush: true });
    const sources = this.discovery.snapshot().filter(isNativeOpenSource);
    let row = sources.find((s) => normalize(s.cwd) === key);
    // A shell reports its physical cwd even when the harness recorded a symlink (e.g. /tmp on macOS).
    if (!row && this.platform !== "win32") {
      for (const source of sources) {
        if (await realpath(source.cwd).catch(() => null) === key) { row = source; break; }
      }
    }
    if (link !== this.link_ || this.detached) return { ok: false, error: "设备连接已变更" };
    if (!row) return { ok: false, error: "未发现当前目录的活跃原生会话，请在原会话项目目录中运行命令" };
    return this.callCoreTeam(null, command, { ...args, sourceCwd: row.cwd });
  }

  private callCoreTeam(ref: CliSessionRef | null, command: string, args: Record<string, unknown>): Promise<HookTeamResult> {
    const caller = ref !== null ? { ref, command } : isCliOpenCommand(command) ? { ref, command } : null;
    if (!caller) return Promise.resolve({ ok: false, error: "原生会话仅支持 nex devices 和 nex open" });
    if (this.detached || !this.link_) {
      return Promise.resolve({ ok: false, error: "当前电脑未连接到 Core" });
    }
    const callId = randomUUID();
    return new Promise((resolve) => {
      const timer = setTimeout(() => {
        if (!this.pendingTeamCalls.delete(callId)) return;
        resolve({ ok: false, uncertain: true, error: "Core 响应超时，请运行 `nex status` 确认状态" });
      }, 60_000);
      timer.unref?.();
      this.pendingTeamCalls.set(callId, { resolve, timer });
      const sent = this.sendJson({ type: "cli.team.call", callId, ...caller, args });
      if (!sent) {
        this.pendingTeamCalls.delete(callId);
        clearTimeout(timer);
        resolve({ ok: false, error: "当前电脑未连接到 Core" });
      }
    });
  }

  private callCoreSecret(ref: CliSessionRef, command: string, args: Record<string, unknown>): Promise<HookTeamResult> {
    if (this.detached || !this.link_) {
      return Promise.resolve({ ok: false, error: "当前电脑未连接到 Core" });
    }
    const callId = randomUUID();
    const waitLong = (command === "request" && args.wait === true) || command === "delete" || (command === "put" && Boolean(args.update || args.itemId));
    const timeoutMs = waitLong ? 550_000 : 60_000;
    return new Promise((resolve) => {
      const timer = setTimeout(() => {
        if (!this.pendingSecretCalls.delete(callId)) return;
        resolve({ ok: false, error: "密钥请求响应超时" });
      }, timeoutMs);
      timer.unref?.();
      this.pendingSecretCalls.set(callId, { resolve, timer });
      const sent = this.sendJson({ type: "cli.secret.call", callId, ref, command, args });
      if (!sent) {
        this.pendingSecretCalls.delete(callId);
        clearTimeout(timer);
        resolve({ ok: false, error: "当前电脑未连接到 Core" });
      }
    });
  }

  private callCoreTodo(ref: CliSessionRef, command: string, args: Record<string, unknown>): Promise<HookTeamResult> {
    if (this.detached || !this.link_) {
      return Promise.resolve({ ok: false, error: "当前电脑未连接到 Core" });
    }
    const callId = randomUUID();
    return new Promise((resolve) => {
      const timer = setTimeout(() => {
        if (!this.pendingTodoCalls.delete(callId)) return;
        resolve({ ok: false, error: "待办请求响应超时" });
      }, 60_000);
      timer.unref?.();
      this.pendingTodoCalls.set(callId, { resolve, timer });
      const sent = this.sendJson({ type: "cli.todo.call", callId, ref, command, args });
      if (!sent) {
        this.pendingTodoCalls.delete(callId);
        clearTimeout(timer);
        resolve({ ok: false, error: "当前电脑未连接到 Core" });
      }
    });
  }

  private callCoreMemory(ref: CliSessionRef, command: string, args: Record<string, unknown>): Promise<HookTeamResult> {
    if (this.detached || !this.link_) {
      return Promise.resolve({ ok: false, error: "当前电脑未连接到 Core" });
    }
    const callId = randomUUID();
    const timeoutMs = command === "delete" ? 550_000 : 60_000;
    return new Promise((resolve) => {
      const timer = setTimeout(() => {
        if (!this.pendingMemoryCalls.delete(callId)) return;
        resolve({ ok: false, error: "记忆请求响应超时" });
      }, timeoutMs);
      timer.unref?.();
      this.pendingMemoryCalls.set(callId, { resolve, timer });
      const sent = this.sendJson({ type: "cli.memory.call", callId, ref, command, args });
      if (!sent) {
        this.pendingMemoryCalls.delete(callId);
        clearTimeout(timer);
        resolve({ ok: false, error: "当前电脑未连接到 Core" });
      }
    });
  }

  private callCoreKb(ref: CliSessionRef, command: string, args: Record<string, unknown>): Promise<HookTeamResult> {
    if (this.detached || !this.link_) {
      return Promise.resolve({ ok: false, error: "当前电脑未连接到 Core" });
    }
    const callId = randomUUID();
    const timeoutMs = command === "delete" ? 550_000 : 60_000;
    return new Promise((resolve) => {
      const timer = setTimeout(() => {
        if (!this.pendingKbCalls.delete(callId)) return;
        resolve({ ok: false, error: "知识库请求响应超时" });
      }, timeoutMs);
      timer.unref?.();
      this.pendingKbCalls.set(callId, { resolve, timer });
      const sent = this.sendJson({ type: "cli.kb.call", callId, ref, command, args });
      if (!sent) {
        this.pendingKbCalls.delete(callId);
        clearTimeout(timer);
        resolve({ ok: false, error: "当前电脑未连接到 Core" });
      }
    });
  }

  private ensureTeamBinPaths(): TeamBinPaths {
    this.teamBin ??= ensureTeamBin(this.options.dir, this.options.hookNode ?? process.execPath, this.platform);
    return this.teamBin;
  }

  private async teamSessionEnv(ref: CliSessionRef): Promise<Record<string, string>> {
    const server = await this.ensureHooks();
    if (!server) return {};
    const { binDir } = this.ensureTeamBinPaths();
    const baseEnv = this.options.env ?? process.env;
    const pathKey = this.platform === "win32"
      ? (Object.keys(baseEnv).find((k) => k.toLowerCase() === "path") ?? "PATH")
      : "PATH";
    const node = this.options.hookNode ?? process.execPath;
    return {
      [pathKey]: prependPath(binDir, baseEnv[pathKey], this.platform),
      NEXBOT_HOOK_NODE: node,
      NEX_PIPE: server.pipe,
      ...(server.httpUrl ? { NEX_HTTP: server.httpUrl } : {}),
      NEX_SESSION: server.sessionTokenFor(ref),
    };
  }

  /** A binary DCP frame from Core: terminal input. */
  binary(frame: Uint8Array): void {
    if (this.detached) return;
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

  private sendReply(opId: string, reply: StoredReply): void {
    const sent = this.sendJson({
      type: "cli.reply",
      opId,
      ok: reply.ok,
      ...(reply.ok ? { result: reply.result ?? {} } : { error: reply.error as { code: CliErrorCode; message?: string } }),
    });
    if (sent) {
      this.pendingReplies.delete(opId);
      return;
    }
    if (!this.pendingReplies.has(opId) && this.pendingReplies.size >= 200) {
      const oldest = this.pendingReplies.keys().next().value;
      if (oldest !== undefined) this.pendingReplies.delete(oldest);
    }
    this.pendingReplies.set(opId, reply);
  }

  private flushPendingReplies(): void {
    if (!this.link_ || this.pendingReplies.size === 0) return;
    for (const [opId, reply] of Array.from(this.pendingReplies.entries())) {
      this.sendReply(opId, reply);
      if (!this.link_) break;
    }
  }

  private reconcileOps(opIds: string[]): void {
    for (const opId of opIds) {
      if (this.inflight.has(opId)) continue;
      const entry = this.store.opEntry(opId);
      if (entry?.state === "done") {
        this.pendingReplies.delete(opId);
        this.sendReply(opId, entry.reply);
      }
    }
  }

  private pushSessionTelemetry(ref: CliSessionRef, telemetry: NonNullable<CliSessionWire["telemetry"]>): void {
    if (!this.link_ || this.detached) return;
    const row = this.discovery.get(ref);
    if (!row) return;
    this.sendJson({
      type: "cli.sessions",
      full: false,
      upserts: [{ ...row, telemetry }],
      removes: [],
      seq: ++this.seq,
    });
  }

  private onDiscovery(diff: SessionsDiff): void {
    if (this.link_) {
      const upserts = diff.upserts.map((row) => {
        const telemetry = this.streamObserver.snapshot(cliRef(row.engine, row.nativeId));
        return telemetry ? { ...row, telemetry } : row;
      });
      this.sendJson({ type: "cli.sessions", full: diff.full, upserts, removes: diff.removes, seq: ++this.seq });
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

  /** Reads the end of a Codex session file again when the session changed, for questions waiting on the person. */
  private observeCodexQuestions(diff: SessionsDiff): void {
    for (const ref of diff.removes) {
      this.codexQuestionReads.delete(ref);
      this.codexQuestions.drop(ref as CliSessionRef);
    }
    const now = Date.now();
    for (const row of diff.upserts) {
      if (row.engine !== "codex" || now - row.lastActivityAt > CODEX_QUESTION_MAX_AGE_MS) continue;
      const ref = cliRef(row.engine, row.nativeId);
      if (this.codexQuestionReads.get(ref) === row.lastActivityAt) continue;
      const file = this.discovery.transcriptFor(ref);
      if (!file) continue;
      this.codexQuestionReads.set(ref, row.lastActivityAt);
      this.track(this.codexQuestions.check(ref, file));
    }
  }

  // -- internals: turn ends ---------------------------------------------------------------------

  /** Claude: a nex_bot session that was running and stays idle reports a turn end, in case no Stop hook did.
   * Codex: the session file tells (see `syncCodexTails`). */
  private observeTurns(diff: SessionsDiff): void {
    for (const ref of diff.removes) this.dropObserved(ref);
    const mine = this.nexbotTerminals();
    for (const row of diff.upserts) {
      if (!harnessFor(row.engine)?.features.statusTurnFallback) continue;
      const ref = cliRef(row.engine, row.nativeId);
      const before = this.states.get(ref);
      this.states.set(ref, row.state);
      if (row.state === "running") this.cancelFallback(ref);
      else if (before === "running" && row.state === "idle" && mine.has(ref)) this.armFallback(ref);
      else if (row.state === "stopped") this.cancelFallback(ref);
    }
    this.syncCodexTails(mine);
  }

  private dropObserved(ref: string): void {
    this.states.delete(ref);
    this.cancelFallback(ref);
    this.codexTails.get(ref)?.close();
    this.codexTails.delete(ref);
  }

  private cancelFallback(ref: string): void {
    const timer = this.fallbackTimers.get(ref);
    if (timer) clearTimeout(timer);
    this.fallbackTimers.delete(ref);
  }

  private armFallback(ref: CliSessionRef): void {
    if (this.detached || this.fallbackTimers.has(ref)) return;
    const timer = setTimeout(() => {
      this.fallbackTimers.delete(ref);
      if (this.detached || this.discovery.get(ref)?.state !== "idle") return;
      this.turns.report(ref, "end", "status");
    }, this.options.turnFallbackMs ?? 3000);
    timer.unref?.();
    this.fallbackTimers.set(ref, timer);
  }

  /** Follows the rollout of every Codex session in a nex_bot terminal for its turn ends and aborts. */
  private syncCodexTails(mine: ReadonlyMap<string, string>): void {
    for (const [ref, reader] of Array.from(this.codexTails)) {
      if (mine.has(ref)) continue;
      reader.close();
      this.codexTails.delete(ref);
    }
    for (const ref of mine.keys()) {
      const parsed = parseCliRef(ref);
      if (!parsed || !harnessFor(parsed.engine)?.features.transcriptTurnTails || this.codexTails.has(ref)) continue;
      const file = this.discovery.transcriptFor(ref);
      if (!file) continue;
      const reader = new TranscriptReader({
        path: file,
        engine: parsed.engine,
        onItems: (items) => {
          for (const item of items) {
            if (item.kind !== "turn" || item.phase === "started") continue;
            this.turns.report(ref as CliSessionRef, item.phase === "aborted" ? "interrupted" : "end", "codex", { endedAt: item.ts });
          }
        },
        ...(this.options.readerPollMs === undefined ? {} : { pollMs: this.options.readerPollMs }),
      });
      this.codexTails.set(ref, reader);
      this.track(
        reader.start().then(
          () => undefined,
          (error) => {
            this.log("warn", `following ${ref} for turn ends failed: ${String(error)}`);
            if (this.codexTails.get(ref) === reader) this.codexTails.delete(ref);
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
    for (const [ref, address] of this.nexbotTerminals()) {
      const info = this.terminals.get(address);
      if (info && harnessFor(info.engine)?.features.screenPrompts) {
        out.push({ ref: ref as CliSessionRef, engine: info.engine, address, instance: info.instance });
      }
    }
    return out;
  }

  private async maybeWaiting(terminal: ScreenTerminal): Promise<boolean> {
    // A live Codex terminal can be at a startup menu even when the last turn
    // is idle or done. Only Claude has a separate waiting signal we can use.
    const row = this.discovery.get(terminal.ref);
    if (terminal.engine === "codex" || !row || row.state === "waiting") return true;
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
    if (this.hooks) return Promise.resolve(this.hooks);
    this.hooksStarting ??= (async () => {
      try {
        if (this.pluginDir === undefined) {
          const located = this.options.pluginDir === undefined ? locateHookPlugin(this.options.env ? { env: this.options.env } : {}) : this.options.pluginDir;
          // Windows terminals get a copy whose hooks run in PowerShell (see platformPlugin)
          this.pluginDir = located ? platformPlugin(located, this.options.dir, this.platform) : located;
        }
        const server = new HookServer({
          dir: this.options.dir,
          emit: (message) => this.sendJson(message),
          turns: this.turns,
          active: () => !this.detached,
          linked: () => this.link_ !== null && !this.detached,
          isLive: (ref) => this.nexbotTerminals().has(ref),
          isTeamLive: (ref) => this.isTeamSessionLive(ref),
          sessionCwd: (ref) => {
            const addr = this.addressFor(ref);
            return (addr ? this.terminals.get(addr)?.cwd : undefined) ?? this.discovery.get(ref)?.cwd;
          },
          allowNexInAsk: () => this.teamConfig.allowNexInAsk,
          teamCall: (ref, command, args) => this.callCoreTeam(ref, command, args),
          nativeOpen: (command, args) => this.nativeOpen(command, args),
          secretCall: (ref, command, args) => this.callCoreSecret(ref, command, args),
          todoCall: (ref, command, args) => this.callCoreTodo(ref, command, args),
          memoryCall: (ref, command, args) => this.callCoreMemory(ref, command, args),
          kbCall: (ref, command, args) => this.callCoreKb(ref, command, args),
          platform: this.platform,
          ...(this.options.hookSocketDir ? { socketDir: this.options.hookSocketDir } : {}),
          ...(this.options.hookTtlMs ? { ttlMs: this.options.hookTtlMs } : {}),
          log: (level, message) => this.log(level, message),
        });
        await server.start();
        if (this.detached) {
          await server.close();
          return null;
        }
        this.hooks = server;
        return server;
      } catch (error) {
        this.log("warn", `the Claude hooks are off: ${error instanceof Error ? error.message : String(error)}`);
        return null;
      } finally {
        this.hooksStarting = null;
      }
    })();
    return this.hooksStarting;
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
    const hash = createHash("sha256").update(`${this.scope.origin}\n${this.scope.workspaceId}`).digest("hex").slice(0, 8);
    return {
      session: `nexbot-${hash}`,
      socket: hcSocketPath({ hash, dataDir: this.options.dir, platform: this.platform, tmpdir: os.tmpdir() }),
      // a backslash path on Windows: herdr-core derives paths from its own, and forward slashes break them
      binary: (() => {
        const binary = this.binaryPath();
        return binary ? path.resolve(binary) : null;
      })(),
    };
  }

  private getHc(): HcLike | null {
    if (this.hc) return this.hc;
    const scope = this.scopeFor();
    const configured = this.options.hc;
    if (!configured && !scope.binary) return null;
    this.hcScope = scope;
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
  }

  private dropHc(): void {
    const hc = this.hc;
    this.hc = null;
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
  private async requireHc(): Promise<HcLike> {
    const hc = this.getHc();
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
    hc.on("snapshot", (snapshot) => this.applyTerminals(snapshot.terminals));
    hc.on("event", (event) => {
      if (TERMINAL_CHANGES.has(event.type)) this.scheduleRefresh();
    });
    hc.on("state", (state) => {
      if (this.hc === hc && state.status !== "ready") this.cancelTerminalGuards();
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
        const list = await hc.list({ labels: { ...HC_LABELS } });
        this.applyTerminals(list.terminals);
      } while (this.refreshAgain);
    } catch (error) {
      this.log("debug", `listing terminals failed: ${String(error)}`);
    } finally {
      this.refreshing = false;
    }
  }

  /** The live nex_bot terminals herdr-core reports: rebuilds the map, notes the ones that ended. */
  private applyTerminals(terminals: HcTerminal[]): void {
    if (this.detached) return;
    const live = new Set<string>();
    const now = Date.now();
    for (const terminal of terminals) {
      if (terminal.state !== "live") continue;
      const labels = terminal.labels ?? {};
      if (labels.nexbot !== "1") continue;
      const engine = labels["nexbot.engine"];
      if (!isCliEngine(engine)) continue;
      live.add(terminal.address);
      let nativeId: string | null = labels["nexbot.native"] ?? null;
      const known = this.terminals.get(terminal.address);
      const storedRow = this.store.terminal(terminal.address);
      if (!nativeId || nativeId === PENDING_NATIVE_ID) {
        const stored = storedRow?.nativeId;
        nativeId = known?.nativeId ?? (stored && stored !== PENDING_NATIVE_ID ? stored : null);
      }
      const termAccountId = known?.accountId ?? storedRow?.accountId ?? null;
      const instance = terminalInstance(terminal);
      const sameTerminal = storedRow?.instance === instance && storedRow.engine === engine && storedRow.nativeId === (nativeId ?? PENDING_NATIVE_ID);
      const info: TerminalInfo = { address: terminal.address, instance, engine, nativeId, cwd: terminal.cwd, registeredAt: known?.registeredAt ?? 0, seen: true, accountId: termAccountId,
        ...(sameTerminal && storedRow.effort ? { effort: storedRow.effort } : {}),
        ...(known?.permissions ? { permissions: known.permissions } : {}),
        ...(labels[FIRST_CODEX_INPUT] === "1" ? { firstCodexInput: known?.firstCodexInput ?? { confirmed: false } } : {}),
        ...(known?.nativeId === nativeId && known?.codexStoppedAt ? { codexStoppedAt: known.codexStoppedAt } : {}),
        ...(labels[TEAM_RUN_LABEL] ? { teamRun: labels[TEAM_RUN_LABEL] } : {}),
        ...(known?.usedAt ? { usedAt: known.usedAt } : {}),
        ...(labels[RELAY_LABEL] ? { relay: labels[RELAY_LABEL] } : {}),
      };
      this.lostTerminals.delete(terminal.address);
      this.terminals.set(terminal.address, info);
      if (!sameTerminal) {
        this.store.upsertTerminal({ address: terminal.address, instance, engine, nativeId: nativeId ?? PENDING_NATIVE_ID, cwd: terminal.cwd });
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
      this.store.endTerminal(address);
    }
    for (const row of this.store.openTerminals()) {
      if (!live.has(row.address) && !this.terminals.has(row.address)) this.store.endTerminal(row.address);
    }
    this.discovery.reapply({ flush: true });
    this.tryClaims();
    this.scheduleStaleSweep();
  }

  private nexbotTerminals(): Map<string, string> {
    const map = new Map<string, string>();
    for (const info of this.terminals.values()) {
      if (!info.nativeId) continue;
      try {
        map.set(cliRef(info.engine, info.nativeId), info.address);
      } catch {
        // a native id that is no valid ref is not a session we can show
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

  private terminalEnded(address: string, exitCode: number | undefined): void {
    const owner = this.terminals.get(address);
    if (owner && exitCode) this.rememberLostTerminal(owner);
    else this.lostTerminals.delete(address);
    this.store.endTerminal(address, exitCode ?? null);
    this.terminals.delete(address);
    this.discovery.reapply({ flush: true });
    this.scheduleRefresh();
  }

  // -- internals: Codex session matching (plan 3.5) -------------------------------------------

  private tryClaims(): void {
    if (this.pending.length === 0) return;
    const now = Date.now();
    const limit = this.options.codexClaimMs ?? 10 * 60_000;
    const mapped = new Set(this.nexbotTerminals().keys());
    const rows = this.discovery.snapshot().filter((row) => row.engine === "codex");
    let changed = false;
    for (const claim of [...this.pending].sort((a, b) => a.launchedAt - b.launchedAt)) {
      if (!this.terminals.has(claim.address)) {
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
      if (info) info.nativeId = chosen.nativeId;
      this.store.setNativeId(claim.address, chosen.nativeId);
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
      const index = new ConversationIndex(source, isActive(this.discovery.get(watch.ref)), { streamThinking: watch.engine !== "claude" });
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
    const running = this.inflight.get(opId);
    if (running) {
      this.sendReply(opId, await running);
      return;
    }
    const work = this.execute(message);
    this.inflight.set(opId, work);
    try {
      this.sendReply(opId, await work);
    } finally {
      this.inflight.delete(opId);
    }
  }

  private async execute(message: Extract<CoreCliMessage, { type: "cli.op" }>): Promise<StoredReply> {
    const { opId, op } = message;
    const mutating = CLI_OP_MUTATING.has(op);
    const sendArgs = op === "send" ? message.args as CliOpArgs["send"] : undefined;
    if (mutating) {
      const entry = this.store.beginOp(opId, op);
      if (entry.state === "done") return entry.reply;
      if (entry.state === "running") return { ok: false, error: { code: "unknown", message: CLI_ERROR_TEXT.unknown } };
    }
    if (sendArgs?.clientMessageId) {
      const previous = this.store.clientMessage(sendArgs.ref, sendArgs.clientMessageId);
      if (previous) {
        if (mutating) this.store.finishOp(opId, previous);
        return previous;
      }
    }
    let reply: StoredReply;
    let keepRunningInStore = false;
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
        const lateTask = work.then(
          (res) => {
            const checked = parseCliOpResult(op, res);
            return checked
              ? ({ ok: true, result: checked as Record<string, unknown> } as StoredReply)
              : ({ ok: false, error: { code: "unknown", message: "the device produced an unusable result" } } as StoredReply);
          },
          (err) => ({ ok: false, error: this.failure(err) } as StoredReply),
        ).then((late) => {
          try {
            if (!this.store.isClosed) {
              this.store.finishOp(opId, late);
            }
            if (!this.detached) {
              this.sendReply(opId, late);
            }
          } catch (err) {
            this.log("debug", `late start settlement failed: ${String(err)}`);
          }
        }, () => undefined);
        this.track(lateTask);
      } else {
        // Prevent unhandled rejection if `work` rejects after DeadlineError for non-start ops.
        void work.then(() => undefined, () => undefined);
      }
      reply = { ok: false, error: this.failure(error) };
      if (!(error instanceof OpFailure) && !(error instanceof DeadlineError)) this.log("warn", `${op} failed: ${error instanceof Error ? error.message : String(error)}`);
    }
    if (sendArgs?.clientMessageId && (reply.ok || reply.error?.code === "unknown")) {
      this.store.rememberClientMessage(sendArgs.ref, sendArgs.clientMessageId, sendArgs.text, reply);
    }
    if (mutating && !keepRunningInStore) this.store.finishOp(opId, reply);
    return reply;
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
          if (!regenerateFrom) return this.opSend(message.args, Date.now() + budget);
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
        return this.exclusive((args as CliOpArgs["steer"]).ref, () => this.opSteer(args as CliOpArgs["steer"], Date.now() + budget));
      case "compact":
        return this.opCompact(message.args, Date.now() + Math.min(budget, message.deadlineMs) - 100);
      case "interrupt":
        return this.exclusive(message.args.ref, () => this.opInterrupt(message.args, Date.now() + budget), true);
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
        return cliModels(engine, { platform: this.platform, env, ...(this.options.homedir ? { homedir: this.options.homedir } : {}) });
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
      case "harness_upgrade":
        return this.opHarnessUpgrade((args as CliOpArgs["harness_upgrade"]).engine, Date.now() + budget);
      case "account_upsert": {
        try {
          const account = await this.accounts.upsert(args as CliOpArgs["account_upsert"], {
            deadlineAt: Date.now() + budget,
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
      case "auth_start": {
        try {
          const input = args as CliOpArgs["auth_start"];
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
            const stopped = await this.agy.stopSession(parsed.nativeId);
            if (!stopped && row && row.state !== "stopped") {
              throw new OpFailure("unknown", "无法结束 Antigravity 会话");
            }
            return { stopped: true };
          }
          const hc = this.getHc();
          if (hc) {
            try {
              const list = await hc.list({ labels: { ...HC_LABELS } });
              this.applyTerminals(list.terminals);
            } catch {
              throw new OpFailure("unknown", "无法查询旧终端状态");
            }
          } else if (!row || (row.state !== "stopped" && row.liveIn === "nexbot")) {
            throw new OpFailure("hc_unavailable", "终端管理器不可用");
          }
          const address = this.addressFor(q.ref);
          if (!address) return { stopped: true };
          if (!hc) throw new OpFailure("hc_unavailable", "终端管理器不可用");
          const term = await hc.get(address).catch((err) => {
            if (hcErrorCode(err) === "stopped") return null;
            throw new OpFailure("unknown", "无法查询旧终端状态");
          });
          if (!term || term.state !== "live") {
            this.terminalEnded(address, undefined);
            return { stopped: true };
          }
          if (!term.pid) throw new OpFailure("unknown", "无法获取旧终端进程号");
          const ok = await (this.options.endProcess ?? endProcessTree)(term.pid);
          if (!ok) throw new OpFailure("unknown", "无法结束旧终端进程");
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
          this.terminalEnded(address, undefined);
          return { stopped: true };
        }, true);
      }
      default:
        throw new OpFailure("invalid", "this operation is not available on this computer yet");
    }
  }

  private async exclusive<T>(ref: string, work: () => Promise<T>, interrupt = false): Promise<T> {
    if (!interrupt && this.compactions.has(ref)) throw new OpFailure("busy");
    if (interrupt) this.compactions.get(ref)?.abort();
    const lane = this.sessionLanes.get(ref) ?? { active: null, queue: [] } satisfies SessionLane;
    this.sessionLanes.set(ref, lane);
    const controller = new AbortController();
    const promise = new Promise<T>((resolve, reject) => {
      const operation: SessionOperation = {
        controller, work,
        resolve: resolve as (value: unknown) => void,
        reject,
      };
      if (interrupt) {
        lane.active?.controller.abort();
        lane.queue.unshift(operation);
      } else {
        lane.queue.push(operation);
      }
      this.drainSessionLane(ref, lane);
    });
    return promise;
  }

  private drainSessionLane(ref: string, lane: SessionLane): void {
    if (lane.active) return;
    const operation = lane.queue.shift();
    if (!operation) {
      this.sessionLanes.delete(ref);
      return;
    }
    lane.active = operation;
    this.busyRefs.add(ref);
    this.sessionSignals.set(ref, operation.controller.signal);
    void Promise.resolve()
      .then(operation.work)
      .then(operation.resolve, operation.reject)
      .finally(() => {
        if (lane.active === operation) lane.active = null;
        this.busyRefs.delete(ref);
        if (this.sessionSignals.get(ref) === operation.controller.signal) this.sessionSignals.delete(ref);
        this.drainSessionLane(ref, lane);
      });
  }

  private sessionSignal(ref: CliSessionRef): AbortSignal | undefined {
    return this.sessionSignals.get(ref);
  }

  private throwIfSessionAborted(ref: CliSessionRef): void {
    if (this.sessionSignal(ref)?.aborted) throw new OpFailure("busy");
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
      if (hc) {
        const term = await hc.get(address).catch(() => null);
        if (term?.state === "live" && term.pid) await (this.options.endProcess ?? endProcessTree)(term.pid);
      }
      this.terminals.delete(address);
      this.store.endTerminal(address);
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
    this.sweepingIdle = true;
    const ended: string[] = [];
    try {
      const viewed = new Set(this.streams.addresses());
      const live = [...this.terminals.values()].filter((info) => info.seen);
      const candidates: Array<{ ref: CliSessionRef; address: string; idleFor: number; due: boolean }> = [];
      for (const info of live) {
        if (!info.nativeId || viewed.has(info.address)) continue;
        let ref: CliSessionRef;
        try {
          ref = cliRef(info.engine, info.nativeId);
        } catch {
          continue;
        }
        const row = this.discovery.get(ref);
        if (!row || row.state !== "idle" || this.busyRefs.has(ref) || this.activeLeadRefs.has(ref)) continue;
        let threshold = idleMs;
        if (info.teamRun) {
          // an older Core does not say which runs are open: keep its workers
          if (!this.activeTeamRuns || this.activeTeamRuns.has(info.teamRun)) continue;
          threshold = minIdleMs;
        }
        const idleFor = now - Math.max(info.usedAt ?? info.registeredAt, row.lastActivityAt || 0);
        if (idleFor < minIdleMs) continue;
        candidates.push({ ref, address: info.address, idleFor, due: idleFor >= threshold });
      }
      const victims = candidates.filter((candidate) => candidate.due);
      const excess = live.length - victims.length - maxLive;
      if (excess > 0) {
        victims.push(...candidates.filter((candidate) => !candidate.due).sort((a, b) => b.idleFor - a.idleFor).slice(0, excess));
      }
      for (const victim of victims) {
        if (this.detached) break;
        try {
          if (await this.hibernate(victim.ref, victim.address)) ended.push(victim.ref);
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
  private hibernate(ref: CliSessionRef, address: string): Promise<boolean> {
    return this.exclusive(ref, async () => {
      // the last look: nothing may have started on it since the sweep picked it
      if (!this.terminals.has(address) || this.discovery.get(ref)?.state !== "idle" || this.streams.addresses().includes(address)) return false;
      const hc = this.getHc();
      const term = hc ? await hc.get(address).catch(() => null) : null;
      if (term?.state !== "live" || !term.pid) return false;
      if (!(await (this.options.endProcess ?? endProcessTree)(term.pid))) {
        this.log("warn", `idle session ${ref} did not exit`);
        return false;
      }
      this.log("info", `hibernated idle session ${ref}`);
      this.terminalEnded(address, undefined);
      return true;
    });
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
    this.sweepingStale = true;
    const ended: string[] = [];
    try {
      // ending a terminal deletes its entry, which a Map iterator tolerates
      for (const info of this.terminals.values()) {
        if (this.detached) break;
        if (!info.seen || !info.nativeId || info.teamRun || !this.modelPathStale(info)) continue;
        let ref: CliSessionRef;
        try {
          ref = cliRef(info.engine, info.nativeId);
        } catch {
          continue;
        }
        if (this.activeLeadRefs.has(ref) || this.discovery.get(ref)?.state !== "idle") continue;
        try {
          if (await this.exclusive(ref, () => this.retireStale(ref, info.address))) ended.push(ref);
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
  private async retireStale(ref: CliSessionRef, address: string): Promise<boolean> {
    const info = this.terminals.get(address);
    if (!info || !this.modelPathStale(info) || this.discovery.get(ref)?.state !== "idle") return false;
    const hc = this.getHc();
    const term = hc ? await hc.get(address).catch(() => null) : null;
    if (term?.state !== "live" || !term.pid) return false;
    if (!(await (this.options.endProcess ?? endProcessTree)(term.pid))) {
      this.log("warn", `session ${ref} on a stale model relay address did not exit`);
      return false;
    }
    this.log("info", `ended ${ref}: its model relay address is no longer served; the next message resumes it`);
    this.terminalEnded(address, undefined);
    return true;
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
   * (keeping the model it ran with) before the message goes out. The caller holds the session. */
  private async healStale(ref: CliSessionRef, budget: number): Promise<void> {
    const address = this.addressFor(ref);
    if (!address) return;
    const accountId = this.store.terminal(address)?.accountId ?? this.store.getSessionAccount(ref) ?? undefined;
    if (!(await this.retireStaleNow(ref, address))) return;
    await this.opContinue({ ref, ...(accountId ? { accountId } : {}) }, Math.max(5000, budget));
  }

  /** Once per bridge: other scopes' herdr-core servers without live terminals are stopped. */
  private sweepOtherHerdrCores(): void {
    if (this.herdrCoresSwept || this.detached || !this.hcScope) return;
    if (this.options.sweepHerdrCores === false || (this.options.sweepHerdrCores === undefined && this.options.hc)) return;
    this.herdrCoresSwept = true;
    this.track(sweepIdleHerdrCores({
      platform: this.platform,
      dataDir: this.options.dir,
      tmpdir: os.tmpdir(),
      own: this.hcScope.socket,
      log: (level, message) => this.log(level, message),
    }).catch((error) => {
      this.log("debug", `sweeping idle herdr-core servers failed: ${String(error)}`);
      return 0;
    }));
  }

  private async opArchive({ ref, archived }: CliOpArgs["archive"]): Promise<CliOpResult["archive"]> {
    const row = this.session(ref);
    const driver = this.driver(row.engine);
    if (!driver?.archive) throw new OpFailure("invalid", "此工具不支持归档会话");
    await this.prepareSessionMutation(ref, row, archived ? "archive" : "restore");
    await driver.archive(ref, row, archived);
    await this.discovery.refresh({ flush: true });
    return {};
  }

  private async opDelete({ ref }: CliOpArgs["delete"]): Promise<CliOpResult["delete"]> {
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
    await this.prepareSessionMutation(ref, row, "delete");
    await driver.deleteSession(ref, row);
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
    const index = new ConversationIndex(source, isActive(row), { streamThinking: row.engine !== "claude" });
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

  private async writeClaudeLaunchSettings(engine: CliEngine, plan: { argv: string[] }, overrides: Record<string, string>): Promise<void> {
    const settings = engine === "claude" ? claudeNetworkSettings(overrides) : null;
    if (!settings) return;
    // Concurrent launches can have different overrides before either terminal has read its file.
    const key = createHash("sha256").update(settings).digest("hex").slice(0, 16);
    const file = path.join(this.options.dir, `claude-launch-${key}.json`);
    await mkdir(this.options.dir, { recursive: true });
    writeFileAtomicIfChanged(file, settings, { mode: 0o600, durable: false });
    plan.argv.push("--settings", file);
  }

  private launchEnvironment(engine: CliEngine, configDir: string | undefined): Record<string, string> {
    const homedir = this.options.homedir ?? os.homedir();
    const env = launchEnv(engine, { platform: this.platform, homedir, ...(this.options.env ? { env: this.options.env } : {}) });
    return { ...env, ...harnessConfigEnv(engine, configDir, homedir, this.platform) };
  }

  /** Reads `[mcp_servers.<name>]` names already declared in the target Codex home's `config.toml`
   * so single-launch `-c mcp_servers.<name>.*` overrides never collide with user-configured servers. */
  private codexTakenMcpNames(planEnv: Record<string, string>, fallbackConfigDir?: string): Set<string> {
    const baseEnv = this.options.env ?? process.env;
    const codexHome =
      planEnv.CODEX_HOME ||
      fallbackConfigDir ||
      this.launchEnvironment("codex", undefined).CODEX_HOME ||
      path.join(this.options.homedir ?? os.homedir(), ".codex");
    return codexConfigMcpServerNames({ ...baseEnv, ...planEnv, CODEX_HOME: codexHome });
  }

  private async launchOptions(engine: CliEngine, args: CliLaunchOptions, configDir?: string, sessionModel?: string, fallback?: CliPermissionMode) {
    let effort = args.effort;
    if (harnessFor(engine)?.features.modelPicker) {
      const env = { ...(this.options.env ?? process.env), ...this.launchEnvironment(engine, configDir) };
      const catalog = await cliModels(engine, { platform: this.platform, env, homedir: this.options.homedir });
      const model = args.model ?? sessionModel ?? catalog.current ?? "";
      effort = resolveCliEffort(engine, cliModelEfforts(engine, catalog.models, model), effort);
    }
    return { ...launchOptionsOf(args, fallback), ...(effort === undefined ? {} : { effort }) };
  }

  /** Runs the planned terminal; a taken name gets one retry with a fresh one. */
  private async runTerminal(
    hc: HcLike,
    engine: CliEngine,
    plan: { argv: string[]; cwd: string; env: Record<string, string>; name: string; labels: Record<string, string> },
    size: { cols: number; rows: number },
  ): Promise<HcTerminal> {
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
    try {
      return await hc.run(params);
    } catch (error) {
      const kind = (error as { kind?: string }).kind;
      const message = error instanceof Error ? error.message : String(error);
      if (kind === "name_taken") return hc.run({ ...params, name: terminalName(engine, randomBytes(4).toString("hex")) });
      if (kind === "unavailable" && STALE_CORE_BUILD.test(message)) {
        const fresh = await this.replaceStaleCore();
        if (fresh) return fresh.run(params);
        throw new OpFailure("hc_unavailable", "终端组件已更新，需先结束本机正在运行的会话");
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
   * left from before an update cannot start terminals. An idle one is stopped and the current binary
   * started instead; one with live terminals keeps running for them. Returns the new client, or null. */
  private async replaceStaleCore(): Promise<HcLike | null> {
    const socket = this.hcScope?.socket;
    if (!socket || this.options.hc) return null;
    const outcome = await stopHerdrCoreIfIdle(socket).catch((): IdleStopOutcome => "unknown");
    if (outcome !== "stopped") {
      this.log("warn", `herdr-core from an older build could not be replaced (${outcome})`);
      return null;
    }
    this.log("info", "replaced an idle herdr-core left from an older build");
    this.dropHc();
    return this.requireHc();
  }

  private register(terminal: HcTerminal, engine: CliEngine, nativeId: string | null, cwd: string, accountId: string | null, { permissions, effort }: CliLaunchOptions): TerminalInfo {
    for (const [address, lost] of this.lostTerminals) {
      if (address === terminal.address || (lost.owner.engine === engine && lost.owner.nativeId === nativeId)) this.lostTerminals.delete(address);
    }
    const now = Date.now();
    const info: TerminalInfo = { address: terminal.address, instance: terminalInstance(terminal), engine, nativeId, cwd, registeredAt: now, seen: false, usedAt: now, accountId: accountId ?? null,
      ...(permissions ? { permissions } : {}),
      ...(effort ? { effort } : {}),
      ...(terminal.labels[FIRST_CODEX_INPUT] === "1" ? { firstCodexInput: { confirmed: false } } : {}),
      ...(terminal.labels[TEAM_RUN_LABEL] ? { teamRun: terminal.labels[TEAM_RUN_LABEL] } : {}),
      ...(terminal.labels[RELAY_LABEL] ? { relay: terminal.labels[RELAY_LABEL] } : {}),
    };
    this.terminals.set(terminal.address, info);
    this.store.upsertTerminal({ address: terminal.address, instance: info.instance, engine, nativeId: nativeId ?? PENDING_NATIVE_ID, cwd, accountId, effort });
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

  private assertAccountIdle(targetId: string, message: string, opts?: { includeActiveAuth?: boolean }): void {
    for (const [address, info] of this.terminals) {
      const acc = info.accountId ?? this.store.terminal(address)?.accountId;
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

  private applyAccountEnv(plan: { env: Record<string, string>; argv: string[] }, engine: CliEngine, resolved: ResolvedAccount): void {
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
      plan.argv.push(...this.accounts.extraLaunchArgs(resolved));
    }
  }

  /** Waits (bounded) until the new session appears in the list, so Core knows it before the reply.
   * When a managed terminal exits during startup, fail immediately instead of returning a dead ref. */
  private async awaitRow(ref: CliSessionRef, budget: number, terminalAddress?: string): Promise<void> {
    const end = Date.now() + Math.max(0, Math.min(this.options.rowWaitMs ?? 5000, budget));
    this.discovery.reapply({ flush: true });
    while (!this.discovery.get(ref) && Date.now() < end && !this.detached) {
      if (terminalAddress && this.hc) {
        let finished = false;
        try {
          finished = (await this.hc.get(terminalAddress)).state !== "live";
        } catch (error) {
          finished = hcErrorCode(error) === "stopped";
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
          this.terminals.delete(terminalAddress);
          this.store.endTerminal(terminalAddress);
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

  private async opStart(args: CliOpArgs["start"], budget: number): Promise<CliOpResult["start"]> {
    const requestId = args.worktree?.requestId;
    if (!requestId) return this.runStart(args, budget);
    const inflight = this.activeStarts.get(requestId);
    if (inflight) return inflight;
    const storedKey = `start-req:${requestId}`;
    const cached = this.store.opEntry(storedKey);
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
      if (this.activeStarts.get(requestId) === task) this.activeStarts.delete(requestId);
    });
    this.activeStarts.set(requestId, task);
    return task;
  }

  private async runStart(args: CliOpArgs["start"], budget: number): Promise<CliOpResult["start"]> {
    refuseUnsupportedLaunchOptions(args.engine, args);
    const fork = this.forkSource(args);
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
          target = { dir: current.effectiveDir, builtIn: current.row.builtIn, accountId: current.row.id };
        }
        const started = await customStart(args, cwd, budget, target);
        if (resolved && this.accounts.resolveById(resolved.row.id, args.engine)) {
          this.store.setSessionAccount(started.ref, resolved.row.id);
        }
        return started;
      }
      return customStart(args, cwd, budget);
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
    } else if (args.accountId || !this.options.claudeDirs) {
      resolvedAccount = this.accounts.resolveById(args.accountId, args.engine);
      if (args.accountId && !resolvedAccount) throw new OpFailure("not_found", "账号不存在");
    }
    if (resolvedAccount && !resolvedAccount.row.builtIn) {
      await this.accounts.prepareForUse(resolvedAccount).catch((error) => {
        throw new OpFailure("conflict", error instanceof Error ? error.message : "账号目录不可用");
      });
    }
    const targetConfigDir = resolvedAccount?.effectiveDir ?? fork?.row.configDir;
    const [hc, executable, hooks, launchOptions] = await Promise.all([
      this.requireHc(),
      this.cliPath(args.engine),
      nativeId ? this.hookLaunch(nativeId) : Promise.resolve(undefined),
      this.launchOptions(args.engine, args, targetConfigDir, fork?.row.model, "full"),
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
    const isolatedBaseEnv = resolvedAccount
      ? this.accounts.buildIsolatedEnv(resolvedAccount, this.options.env ?? process.env)
      : this.options.env;
    const launchContext = { platform: this.platform, env: isolatedBaseEnv, homedir: this.options.homedir };
    let noDaemon = false;
    let codexHome: string | undefined;
    if (newCodex) {
      cwd = await validateCwd(cwd, launchContext);
      codexHome = resolvedAccount?.effectiveDir ?? this.launchEnvironment("codex", undefined).CODEX_HOME ?? path.join(this.options.homedir ?? os.homedir(), ".codex");
      [nativeId, noDaemon] = await Promise.all([
        (this.options.prepareCodexThread ?? prepareCodexThread)({ executable, home: codexHome, cwd }, launchContext),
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
      }
    }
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
      this.applyAccountEnv(plan, args.engine, resolvedAccount);
    }
    const overrides = await this.applyLaunchOverrides(plan);
    if (nativeId) {
      const ref = cliRef(args.engine, nativeId);
      const teamEnv = await this.teamSessionEnv(ref);
      plan.env = { ...plan.env, ...teamEnv };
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
            allowInAsk: this.teamConfig.allowNexInAsk,
            takenServerNames: this.codexTakenMcpNames(plan.env, codexHome ?? (fork && !resolvedAccount ? fork.row.configDir : undefined)),
          }));
        }
      }
    }
    // the fork reads the parent from the config home the parent lives in (when no account override resolved it)
    if (fork && !resolvedAccount) plan.env = { ...plan.env, ...this.launchEnvironment(args.engine, fork.row.configDir) };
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
        { claudeConfigDir: (args.engine === "claude" ? resolvedAccount?.effectiveDir : undefined) ?? fork?.row.configDir, cwd: plan.cwd, extraSettingsEnv: overrides },
      );
      plan.env = { ...plan.env, ...observer.env };
      relayPort = observer.port;
      if (observer.argv.length) {
        plan.argv.push(...observer.argv);
        claudeSettingsWritten = true;
      }
    }
    plan.labels[RELAY_LABEL] = relayPort ? String(relayPort) : "off";
    if (!claudeSettingsWritten) {
      await this.writeClaudeLaunchSettings(args.engine, plan, overrides);
    }
    const launchedAt = Date.now();
    const terminal = await this.runTerminal(hc, args.engine, plan, size);
    this.register(terminal, args.engine, nativeId ?? null, plan.cwd, resolvedAccount?.row.id ?? null, launchOptions);
    this.discovery.reapply({ flush: true });
    if (nativeId) {
      const ref = cliRef(args.engine, nativeId);
      await this.awaitRow(ref, budget - 1000, terminal.address);
      return { ref, terminal: terminal.address, cwd: plan.cwd };
    }
    const claim: PendingClaim = { address: terminal.address, cwd: plan.cwd, launchedAt, known };
    this.pending.push(claim);
    this.armExpiry();
    const ref = await this.waitClaim(claim, Math.min(20_000, Math.max(0, budget - 3000)));
    if (ref) {
      if (resolvedAccount) this.store.setSessionAccount(ref, resolvedAccount.row.id);
      return { ref, terminal: terminal.address, cwd: plan.cwd };
    }
    // No session file yet: the terminal runs and is claimed once the file shows up.
    return { ref: cliRef("codex", `pending-${randomBytes(4).toString("hex")}`), terminal: terminal.address, cwd: plan.cwd };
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

  private async opContinue(args: CliOpArgs["continue"], budget: number, beforeRecoveryLaunch?: () => void): Promise<CliOpResult["continue"]> {
    const parsed = parseCliRef(args.ref);
    if (!parsed) throw new OpFailure("invalid");
    refuseUnsupportedLaunchOptions(parsed.engine, args);
    const existing = this.session(args.ref);
    const customContinueDriver = this.driver(parsed.engine)?.continueSession;
    if (customContinueDriver) {
      const customContinue = await customContinueDriver(args, existing, budget);
      if (customContinue) return customContinue;
    }
    const hc = await this.requireHc();
    await this.refreshTerminals();
    const mapped = this.addressFor(args.ref);
    if (mapped && beforeRecoveryLaunch) throw new OpFailure("open_elsewhere");
    // already running in our terminal: verify the requested account AND permissions are known and match before reusing
    if (mapped && !(await this.retireStaleNow(args.ref, mapped))) {
      const termInfo = this.terminals.get(mapped);
      const boundAcc = termInfo?.accountId ?? this.store.terminal(mapped)?.accountId ?? this.store.getSessionAccount(args.ref);
      if (args.accountId && boundAcc !== args.accountId) {
        throw new OpFailure("busy", boundAcc ? "会话仍在旧账号终端运行，请先停止旧会话" : "无法确认运行中终端的账号归属，请先停止旧会话");
      }
      if (args.permissions && termInfo?.permissions !== args.permissions) {
        throw new OpFailure("busy", "运行中终端无法确认或切换权限，请先停止旧会话");
      }
      return { ref: args.ref, terminal: mapped };
    }

    // One more look right before launching: single writer (plan 3.5).
    await this.discovery.refresh({ flush: true });
    const row = this.session(args.ref);
    const writer = this.otherWriter(row);
    if (writer === "yes") throw new OpFailure("open_elsewhere");

    const resolvedContinueAccount = this.resolveContinueAccount(parsed.engine, args.ref, row.configDir, args.accountId);
    if (resolvedContinueAccount && !resolvedContinueAccount.row.builtIn) {
      await this.accounts.prepareForUse(resolvedContinueAccount).catch((error) => {
        throw new OpFailure("conflict", error instanceof Error ? error.message : "账号目录不可用");
      });
    }
    const effectiveConfigDir = resolvedContinueAccount?.effectiveDir ?? row.configDir;

    const features = harnessFor(parsed.engine)?.features;
    const size = clampTermSize(undefined, undefined);
    const [executable, hooks, launchOptions, extraEnv] = await Promise.all([
      this.cliPath(parsed.engine),
      features?.hooks ? this.hookLaunch(parsed.nativeId) : Promise.resolve(undefined),
      this.launchOptions(parsed.engine, args, effectiveConfigDir, row.model),
      this.driver(parsed.engine)?.extraEnv?.() ?? Promise.resolve({}),
    ]);
    const plan = await planLaunch(
      { engine: parsed.engine, mode: "resume", nativeId: parsed.nativeId, key: parsed.nativeId, cwd: row.cwd, executable, ...(hooks ? { hooks } : {}), ...launchOptions },
      { platform: this.platform, ...(this.options.env ? { env: this.options.env } : {}), ...(this.options.homedir ? { homedir: this.options.homedir } : {}) },
    );
    const teamEnv = await this.teamSessionEnv(args.ref);
    plan.env = { ...plan.env, ...this.launchEnvironment(parsed.engine, effectiveConfigDir), ...extraEnv, ...teamEnv };
    if (resolvedContinueAccount) {
      this.applyAccountEnv(plan, parsed.engine, resolvedContinueAccount);
    }
    const overrides = await this.applyLaunchOverrides(plan);
    const observerBase = resolvedContinueAccount
      ? this.accounts.buildIsolatedEnv(resolvedContinueAccount, this.options.env ?? process.env)
      : (this.options.env ?? process.env);
    const observer = await this.streamObserver.sessionLaunchFor(
      parsed.engine,
      parsed.nativeId,
      { ...observerBase, ...plan.env },
      { claudeConfigDir: effectiveConfigDir, cwd: plan.cwd, extraSettingsEnv: overrides },
    );
    plan.env = { ...plan.env, ...observer.env };
    plan.labels[RELAY_LABEL] = observer.port ? String(observer.port) : "off";
    if (observer.argv.length) {
      plan.argv.push(...observer.argv);
    } else {
      await this.writeClaudeLaunchSettings(parsed.engine, plan, overrides);
    }
    if (parsed.engine === "codex" && !(this.platform === "win32" && isCmdScript(executable)) && teamEnv.NEX_PIPE && teamEnv.NEX_SESSION) {
      const { mcpScript } = this.ensureTeamBinPaths();
      plan.argv.push(...codexMcpArgs({
        node: this.options.hookNode ?? process.execPath,
        mcpScript,
        pipe: teamEnv.NEX_PIPE,
        httpUrl: teamEnv.NEX_HTTP,
        sessionToken: teamEnv.NEX_SESSION,
        allowInAsk: this.teamConfig.allowNexInAsk,
        takenServerNames: this.codexTakenMcpNames(plan.env, effectiveConfigDir),
      }));
    }
    beforeRecoveryLaunch?.();
    const terminal = await this.runTerminal(hc, parsed.engine, plan, clampTermSize(args.cols ?? size.cols, args.rows ?? size.rows));
    this.register(terminal, parsed.engine, parsed.nativeId, plan.cwd, resolvedContinueAccount?.row.id ?? null, launchOptions);
    if (features?.unknownWriterCheck && writer === "unknown") await this.checkEarlyExit(hc, terminal.address);
    await this.awaitRow(args.ref, budget - 1000, terminal.address);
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
  private async checkEarlyExit(hc: HcLike, address: string): Promise<void> {
    const end = Date.now() + (this.options.settleMs ?? 5000);
    while (Date.now() < end) {
      let finished = false;
      try {
        finished = (await hc.get(address)).state !== "live";
      } catch (error) {
        finished = hcErrorCode(error) === "stopped";
      }
      if (finished) {
        let screen = "";
        try {
          screen = (await hc.read(address, { lines: 40 })).text;
        } catch {
          // the screen of a finished terminal may be gone
        }
        this.terminals.delete(address);
        this.store.endTerminal(address);
        this.discovery.reapply({ flush: true });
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
    if (this.busyRefs.has(args.ref) || this.compactions.has(args.ref)) throw new OpFailure("busy");
    const op = new AbortController();
    this.compactions.set(args.ref, op);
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
      this.compactions.delete(args.ref);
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
          term.labels["nexbot.engine"] !== engine || (label !== nativeId && !(engine === "codex" && label === PENDING_NATIVE_ID)) ||
          (home && !this.codexHomeMatches(home, configDir))) throw new OpFailure("stopped");
      instance = terminalInstance(term);
      const failed = compactScreenFailure(screen.text);
      if (!idle) return { failed, frame: "", term, state: undefined, screen };
      const state = terminalStatus(term);
      if (state === "blocked" || parsePromptScreen(screen.text)) throw new OpFailure("busy", CLI_COMPACT_BUSY_HINTS.blocked);
      if (state !== "idle" && state !== "done") throw new OpFailure("busy", CLI_COMPACT_BUSY_HINTS.changed);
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
      // hc has no "if done" predicate. Only relax "if idle" after a proven
      // rejection on the same completed turn. Keep draft and dialog protections.
      const acceptDone = rejectedDone && attempt === settleMs.length - 1 && engine === "codex" &&
        first.state === "done" && first.term.pid != null && Number.isSafeInteger(first.term.turn) &&
        !this.streams.hasWriter(address) && await codexTurnClosed(file).catch(() => false);
      try {
        const params: HcSendParams = { terminal: address, text, if: "idle" };
        await hc.sendGuarded(params, { signal, giveUpMs, beforeSend: async () => {
          await delay(settleMs[attempt], undefined, { signal });
          const latest = await verify();
          checkedDone = latest.state === "done";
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
              return (state === "idle" || state === "done") && term.state === "live" && term.address === address &&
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
   * with one guarded Enter, never by erasing a draft or pasting a second time. */
  private async sendToEmptyCodex(args: CliOpArgs["send"], address: string, gate: { confirmed: boolean } | undefined, deadline: number, { steer = false, validateTerminal, checkQuestion }: { steer?: boolean; validateTerminal?: (current: HcTerminal) => void; checkQuestion?: () => void } = {}): Promise<CliOpResult["send"]> {
    // A lost receipt or a native queue ACK must not restart a 30 s startup
    // window on every follow-up. Neither is permission to skip the screen check.
    const now = Date.now();
    const startup = !validateTerminal && !steer && !gate?.confirmed ? (this.terminals.get(address)?.registeredAt ?? 0) + 30_000 - now : 0;
    // The side connection must close before we give up on the operation. Never
    // let a long steer deadline outlive herdr's 60 s local-draft protection.
    const giveUpMs = Math.max(1, Math.min(DRAFT_GIVE_UP_MS, Math.floor((deadline - now) / 2)));
    const readyBy = Math.min(deadline - giveUpMs - 350, now + (this.options.codexInputReadyMs ?? Math.max(2500, startup)));
    const confirmMs = this.options.codexReceiptMs ?? 4000;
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
      return { state, blocked: state === "blocked" || row?.state === "waiting" || this.codexDialogPending(args.ref) ||
        (recover && (row?.state !== "idle" || !!row.waitingFor || !!this.hooks?.pendingFor(args.ref) || this.codexQuestions.hasPendingFor(args.ref))) };
    };
    const submit = async (afterMismatch: boolean) => {
      const hc = await this.requireHc();
      activeHc = hc;
      const prior = pastedIn;
      const params: HcSendParams = { terminal: address, text: args.text, if: steer ? "working" : "idle" };
      const priorFile = prior && this.discovery.transcriptFor(args.ref);
      const acceptDone = afterMismatch && prior && terminalStatus(prior) === "done" && prior.pid != null &&
        Number.isSafeInteger(prior.turn) && priorFile && await codexTurnClosed(priorFile).catch(() => false);
      const check = () => {
        if (expired || Date.now() >= readyBy) throw notReady();
        this.throwIfSessionAborted(args.ref);
        if (!ownsTerminal(hc)) throw new OpFailure("stopped");
        checkQuestion?.();
      };
      return hc.sendGuarded(params, { giveUpMs, signal: sendSignal, beforeSend: async () => {
        let turn: unknown;
        for (;;) {
          check();
          const [terminal, screen] = await Promise.all([hc.get(address), hc.read(address, { lines: 0 })]);
          check();
          const { state, blocked } = inspectTerminal(terminal);
          if (prior && (prior.turn !== terminal.turn || blocked || this.streams.hasWriter(address) ||
              !receipt?.unchangedSinceSubmit() || parsePromptScreen(screen.text))) throw notReady("unstable");
          if (steer && (state === "idle" || state === "done" || (turn !== undefined && turn !== terminal.turn))) throw new OpFailure("turn_changed");
          turn = terminal.turn;
          const target = nativeId ? { cwd: terminal.cwd, nativeId } : undefined;
          const composer = inspectCodexComposer(screen.text, terminal.cols, steer ? "working" : "idle", target);
          const ready = steer ? state === "working" : state === "idle" || state === "done";
          const composerReason = composer.frame === null ? composer.reason : undefined;
          const hardBlock = composerReason === "draft" || composerReason === "dialog" || composerReason === "selection"
            || (composerReason === "working" && state !== "idle" && state !== "done");
          if (prior && (composer.frame === null && hardBlock)) throw notReady(composer.reason);
          // Persona's terminal path fences the write to the owning process and
          // checks the live process state at the mutation boundary. A Codex
          // screen may still be repainting while the process is already idle.
          // Do not make a second identical screen frame a prerequisite for sending.
          // request_user_input_async answers are already tied to a live Codex
          // question card. A stale prompt-shaped frame can be the TUI's
          // follow-up-input overlay, so let the owner/process and hard-block
          // checks decide while preserving definite draft/dialog/selection vetoes.
          const asyncQuestionReply = checkQuestion && args.text.includes("<send_user_message_question_reply>");
          const screenSafe = (!parsePromptScreen(screen.text) || asyncQuestionReply) && !hardBlock;
          const frame = !blocked && ready && screenSafe
            ? `${terminal.cols}:${terminal.turn}:${state}:${composer.frame ?? "screen-refreshing"}`
            : null;
          reason = blocked ? "dialog" : !steer && state === "working" ? "working" : !ready ? "unavailable" :
            !screenSafe ? (composerReason ?? "unstable") : "unstable";
          if (frame) {
            // Baseline at the write boundary, not on the first (possibly
            // stale) frame. A receipt that arrived during preflight is old.
            const file = this.discovery.transcriptFor(args.ref);
            if (prior && file !== priorFile) throw notReady("receipt");
            if (checkQuestion && (!file || !(await this.codexQuestions.check(args.ref, file)))) throw notReady("receipt");
            receipt ??= await codexReceipt(file, nativeId);
            if (!receipt) throw notReady("receipt");
            if (acceptDone && state === "done") delete params.if;
            pastedIn = terminal;
            break;
          }
          await delay(Math.min(200, Math.max(1, readyBy - Date.now())), undefined, { signal: sendSignal });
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
      if (((steer && args.text.trim().includes("\n")) || (recover && Number.isSafeInteger(original?.turn))) &&
          original?.pid != null && hc?.enterGuarded) {
        const firstUntil = Math.min(confirmUntil, Date.now() + Math.min(1000, Math.max(1, Math.floor(confirmMs / 2))));
        const first = await handle.poll(args.text, firstUntil, activeThread).catch(() => "unavailable" as const);
        if (first === "confirmed") return "confirmed";
        if (first !== "timeout" || Date.now() >= confirmUntil || !ownsTerminal(hc)) return "unconfirmed";
        // ConPTY can leave PasteBurst's Enter in the draft. A second live frame
        // must still match after the first read, with no intervening rollout data.
        const owner = this.terminals.get(address);
        const allow = (terminal: HcTerminal, screen: string) => {
          if (!ownsTerminal(hc) || this.terminals.get(address) !== owner || Date.now() >= confirmUntil || terminal.cols !== original.cols ||
              terminal.labels["nexbot.native"] !== original.labels["nexbot.native"] ||
              terminal.labels["nexbot.codex-home"] !== original.labels["nexbot.codex-home"]) return false;
          const { state, blocked } = inspectTerminal(terminal);
          checkQuestion?.();
          const ready = steer ? state === "working" : (state === "idle" || state === "done") &&
            !this.streams.hasWriter(address) && !parsePromptScreen(screen) && handle.unchangedSinceSubmit();
          return ready && !blocked && terminal.turn === original.turn &&
            codexComposerContainsDraft(screen, terminal.cols, args.text, steer ? "working" : "idle", nativeId ? { cwd: terminal.cwd, nativeId } : undefined) && handle.unchangedAtEof();
        };
        try {
          const [terminal, screen] = await withDeadline(Promise.all([hc.get(address), hc.read(address, { lines: 0 })]), confirmUntil - Date.now());
          if (!recoverySignal.aborted && screen.complete && allow(terminal, screen.text)) {
            await hc.enterGuarded(address, confirmUntil, allow, recoverySignal);
          }
        } catch {
          // A failed guard or ambiguous key write can only be resolved by a receipt.
        }
      }
      return await handle.confirmed(args.text, confirmUntil, activeThread).catch(() => false) ? "confirmed" : "unconfirmed";
    };
    const coldStart = startup > 0;
    const sending = (async () => {
      let retryDone = false;
      for (let attempt = 0; ; attempt++) {
        try {
          return await submit(recover && attempt > 0 && retryDone);
        } catch (error) {
          const maxAttempts = recover ? 2 : coldStart ? 5 : 0;
          if (expired || !maxAttempts || !attempted || !refusedBeforeTyping(error) || attempt >= maxAttempts || Date.now() + 450 >= readyBy) throw error;
          retryDone = recover && error.kind === "status_mismatch";
          attempted = false;
          if (!recover) {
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
      if (operationSignal?.aborted) throw new OpFailure("busy");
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
    { checkQuestion, queueOnly = false }: { checkQuestion?: () => void; queueOnly?: boolean } = {}): Promise<CliOpResult["send"] | null> {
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
    if (queueOnly && interrupted) return null;
    const onFallback = (reason: string) => this.log("debug", `Codex queue unavailable: ${reason}`);
    if (!file || !paths.isAbsolute(file) || !/^codex(?:\.exe)?$/i.test(paths.basename(file))) {
      onFallback("executable");
      if (interrupted) throw new OpFailure("read_only", CODEX_INPUT_HINTS.queueUnknown);
      return null;
    }
    const effectiveHome = boundHome || row.configDir;
    const termAccId = this.store.terminal(address)?.accountId;
    const resolvedCodex = termAccId ? this.accounts.resolveById(termAccId, "codex") : null;
    const queueEnv = resolvedCodex ? this.accounts.buildIsolatedEnv(resolvedCodex, this.options.env ?? process.env) : this.options.env;
    if (interrupted) {
      // The interrupted turn and the user's previous acknowledged message are the
      // ownership proof for a personal NexAgent session. Do not perform a
      // second app-server queue probe here. That probe can take several seconds
      // and was the old gate that stranded follow-up messages. The native queue
      // or the guarded terminal send below owns the only write attempt, and its
      // receipt decides whether delivery is confirmed.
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
      if (checkQuestion) {
        const file = this.discovery.transcriptFor(args.ref);
        if (!file || !(await this.codexQuestions.check(args.ref, file))) throw new CodexInputBlocked("receipt");
        if (await lastCodexTurnAborted(file)) throw new OpFailure("turn_changed");
      }
      const current = await hc.get(address);
      validate(current);
      const status = current.status;
      const state = status && typeof status === "object" && "state" in status ? status.state : status;
      if (checkQuestion && state === "blocked") throw new CodexInputBlocked("dialog");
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
    // A replacement belongs to the already validated live session. Never restart it.
    if (!steer && !args.regenerateFrom && !resumedAddress) await this.healStale(args.ref, deadline - Date.now() - 5000);
    if (args.recoverTerminal && !steer && !args.regenerateFrom && !checkQuestion && !this.addressFor(args.ref)) {
      resumedAddress = await this.resumeLostTerminal(args.ref, args.recoverTerminal, deadline);
      args = { ref: args.ref, text: args.text, claudeSettings: args.claudeSettings };
    }
    const managedAddress = this.addressFor(args.ref);
    if (resumedAddress && managedAddress !== resumedAddress) throw new OpFailure("stopped");
    const outsideRow = managedAddress ? null : this.discovery.get(args.ref);
    if (!args.regenerateFrom && !alreadyLocalized && (args.ref.startsWith("claude:") || args.ref.startsWith("codex:")) && (managedAddress || (outsideRow && outsideRow.state !== "stopped"))) {
      const localized = await this.localizeCliMedia(args.ref, args.text);
      if (localized !== args.text) args = { ...args, text: localized };
    }
    checkQuestion?.();
    if (args.claudeSettings && !managedAddress) throw new OpFailure("not_in_terminal");
    if (!managedAddress && outsideRow) {
      const sent = await this.driver(outsideRow.engine)?.sendOutside?.(args, outsideRow);
      if (sent) return sent;
      if (outsideRow.sendVia === "inbox" || outsideRow.sendVia === "daemon" || outsideRow.sendVia === "host") return this.sendOutside(args, outsideRow);
    }
    const address = this.terminalOf(args.ref);
    if (resumedAddress && (address !== resumedAddress || this.link_ !== link)) throw new OpFailure("stopped");
    // Managed Claude sessions with a live native inbox can receive multiline/team messages directly without PTY paste (Phase 0 verified).
    if (!steer && !args.claudeSettings && args.ref.startsWith("claude:") && !args.text.trimStart().startsWith("/") && utf8ByteLength(args.text) <= 8192) {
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
      const result = await this.sendManagedCodex(args, address, deadline, { checkQuestion });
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
      if (!screen.complete) throw failed();
      const state = terminalStatus(term);
      return { text: screen.text, idle: state === "idle" || state === "done", done: state === "done", turn: term.turn };
    };
    const write = async (input: string) => {
      const params: HcSendParams = { terminal: address, text: input, if: "idle" };
      let before = "";
      const result = await hc.sendGuarded(params, { signal: op.signal, beforeSend: async () => {
        const frame = await inspect();
        if (!readyForClaudeInput(frame)) throw failed();
        // herdr has no "if done". Require a stable completed turn and an unchanged empty composer.
        if (frame.done) {
          await delay(120);
          const current = await inspect();
          if (!readyForClaudeInput(current) || current.text !== frame.text || current.turn !== frame.turn) throw failed();
          if (current.done) delete params.if;
        }
        before = frame.text;
      } });
      return { before, result };
    };
    const submit = async (command: string) => (await write(command)).before;
    const press = async (keys: string[], expected: string) => {
      let matched = false;
      await hc.keysGuarded!(address, keys, Math.min(deadline, Date.now() + 2000), (term, screen) => {
        check(term);
        matched = screen === expected;
        return matched;
      }, op.signal);
      if (!matched) throw failed();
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
      const { result } = await write(text);
      return { started: result.started === true, turn: Number.isSafeInteger(result.turn) && result.turn >= 0 ? result.turn : 0 };
    } catch (error) {
      if (refusedBeforeTyping(error) || (error instanceof HcError && error.kind === "blocked")) throw failed();
      if (error instanceof HcError && error.kind === "hc_draft") throw new OpFailure("unknown");
      throw error;
    } finally {
      clearTimeout(timer);
      op.abort();
      this.settingChanges.delete(ref);
    }
  }

  /** Guidance into a turn that is already running: delegates engine-specific
   * channels (ACP, daemon, inbox, host) to the harness driver, else types into
   * the live managed terminal. */
  private async opSteer(args: CliOpArgs["steer"], deadline: number, checkQuestion?: () => void): Promise<CliOpResult["steer"]> {
    if (args.text.length === 0) throw new OpFailure("invalid");
    if (utf8ByteLength(args.text) > MAX_SEND_TEXT) throw new OpFailure("too_large");
    const row = this.discovery.get(args.ref);
    const managedAddress = this.addressFor(args.ref);
    if ((args.ref.startsWith("claude:") || args.ref.startsWith("codex:")) && (managedAddress || (row && row.state === "running"))) {
      const localized = await this.localizeCliMedia(args.ref, args.text);
      if (localized !== args.text) args = { ...args, text: localized };
    }
    checkQuestion?.();
    if (row) {
      const steered = await this.driver(row.engine)?.steer?.(args, row, managedAddress, deadline);
      if (steered) return steered;
    }
    if (managedAddress) {
      const result = await this.opSend(args, deadline, true, checkQuestion);
      return { accepted: true, started: result.started, ...(result.delivery ? { delivery: result.delivery } : {}) };
    }
    throw new OpFailure(row?.state === "running" || row?.state === "waiting" ? "invalid" : "turn_changed");
  }

  private async opInterrupt(args: CliOpArgs["interrupt"], settleDeadline = Date.now() + 1500): Promise<{ outcome: string }> {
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
    const result = await hc.interrupt(address, { timeout: 5 });
    const known = this.terminals.get(address);
    if (known?.engine === "codex" && (result.outcome === "stopped" || result.outcome === "interrupted")) known.codexStoppedAt = Date.now();
    if (known?.engine === "codex" && (result.outcome === "stopped" || result.outcome === "interrupted")) {
      // herdr-core's interrupt reply acknowledges the control request. Give
      // Codex a short settle window before the next message starts, so the
      // following send observes the post-interrupt terminal state instead of
      // racing the stale working frame.
      for (;;) {
        const current = await hc.get(address).catch(() => null);
        const state = current ? terminalStatus(current) : undefined;
        if (!current || state === "idle" || state === "done" || Date.now() >= settleDeadline) break;
        await sleep(Math.min(50, Math.max(1, settleDeadline - Date.now())));
      }
    }
    return { outcome: String(result.outcome ?? "unknown").slice(0, 100) };
  }

  /** The Git snapshot of the session's repository, gathered here. */
  private async opGit(args: CliOpArgs["git"]): Promise<unknown> {
    const row = this.session(args.ref);
    if (args.action === "worktree") return this.git.worktree(row.cwd, args.branch, args.requestId, { platform: this.platform });
    return this.git.info(row.cwd, args.base);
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
    if (this.codexQuestions.owns(args.id)) return this.answerCodexQuestion(args, Date.now() + budget);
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
    const checkQuestion = () => {
      if (!this.codexQuestions.owns(args.id)) throw new OpFailure("not_found", "request is closed");
      if (!link || this.link_ !== link || this.detached || this.addressFor(ref) !== address ||
          (address && this.terminals.get(address)?.instance !== instance)) throw new OpFailure("stopped");
      if (this.codexDialogPending(ref) || this.discovery.get(ref)?.state === "waiting") throw new CodexInputBlocked("dialog");
      if (Date.now() >= deadline) throw new CodexInputBlocked("unavailable");
    };
    const outcome = await this.exclusive(ref, async () => {
      checkQuestion();
      const state = this.discovery.get(ref)?.state;
      if (state === "running" || state === "waiting") {
        try {
          await this.opSteer({ ref, text }, deadline, checkQuestion);
          return "ok";
        } catch (error) {
          // An async answer names its call and can arrive next turn. A steer or a permission
          // cannot. Never change routes once a paste might have reached the terminal.
          if (address && error instanceof CodexInputBlocked && canQueueCodexAnswer(error.message)) {
            checkQuestion();
            const queued = await this.sendManagedCodex({ ref, text }, address, deadline, { checkQuestion, queueOnly: true });
            if (queued?.nativeQueued) return "queued";
            // The queue probe may be unavailable on an otherwise writable
            // managed terminal. The first steer failed before typing, so one
            // owner-fenced retry is safe and lets the async answer use the
            // same guarded terminal path as a normal follow-up.
            try {
              await this.opSteer({ ref, text }, deadline, checkQuestion);
              return "ok";
            } catch (retryError) {
              if (retryError instanceof OpFailure && retryError.code === "unknown") throw retryError;
            }
            throw error;
          }
          if (!(error instanceof OpFailure) || !["turn_changed", "invalid", "not_in_terminal"].includes(error.code)) throw error;
        }
      }
      checkQuestion();
      const sent = await this.opSend({ ref, text }, deadline, false, checkQuestion);
      if (sent.nativeQueued) return "queued";
      if (sent.delivery === "unconfirmed") throw new OpFailure("unknown", "回答已提交，收件结果待确认，请勿重复发送。");
      return "ok";
    });
    this.codexQuestions.settle(args.id);
    return { outcome };
  }

  // -- internals: streams ---------------------------------------------------------------------

  private async openStream(message: Extract<CoreCliMessage, { type: "cli.term.open" }>): Promise<void> {
    const address = this.addressFor(message.ref);
    if (!address && !this.discovery.get(message.ref)) {
      this.sendJson({ type: "cli.term.error", sid: message.sid, code: "not_found" });
      return;
    }
    if (!message.observe && (this.regenerating.has(message.ref) || this.settingChanges.has(message.ref))) {
      this.sendJson({ type: "cli.term.error", sid: message.sid, code: "busy" });
      return;
    }
    if (!message.observe) this.touch(message.ref);
    await this.streams.open({ sid: message.sid, ref: message.ref, address, cols: message.cols, rows: message.rows, observe: message.observe });
  }
}

/** Ends a terminal's program and everything it started (MCP servers, tool processes) and waits for it
 * to go. Windows: `taskkill /T`, since the children would outlive a plain kill. Elsewhere SIGTERM, then
 * SIGKILL after 3 s. Signals use this computer's own platform, not the bridge's configured one. */
async function endProcessTree(pid: number): Promise<boolean> {
  if (!Number.isInteger(pid) || pid <= 1 || pid === process.pid) return false;
  const alive = () => {
    try {
      process.kill(pid, 0);
      return true;
    } catch (error) {
      return (error as NodeJS.ErrnoException).code === "EPERM";
    }
  };
  if (process.platform === "win32") {
    await new Promise<void>((resolve) => {
      execFile("taskkill", ["/PID", String(pid), "/T", "/F"], { windowsHide: true }, () => resolve());
    });
  } else {
    try {
      process.kill(pid, "SIGTERM");
    } catch {
      return !alive();
    }
  }
  const until = Date.now() + 3000;
  while (alive() && Date.now() < until) await sleep(50);
  if (alive() && process.platform !== "win32") {
    try { process.kill(pid, "SIGKILL"); } catch { /* gone meanwhile */ }
    await sleep(200);
  }
  if (alive() && process.platform === "win32") {
    try { process.kill(pid); } catch { /* gone meanwhile */ }
    await sleep(200);
  }
  return !alive();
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
    target = { dir: current.effectiveDir, builtIn: current.row.builtIn, accountId: current.row.id };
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
