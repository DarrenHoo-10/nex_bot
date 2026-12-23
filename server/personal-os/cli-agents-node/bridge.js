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
import { CLAUDE_SETTING_DRAFT_HINT, CLAUDE_SETTING_HINT, CLI_ATTACH_MAX_BYTES, CLI_COMPACT_BUSY_HINTS, CLI_ENGINES, CLI_ERROR_TEXT, CLI_FEATURES, cliRegenerationTarget, CLI_LIMITS, CLI_OP_MUTATING, CLI_OP_TIMEOUT_MS, HERDR_CORE_VERSION, isHiddenQueueCommand, MAX_ITEMS_PER_MESSAGE, MAX_SESSIONS, MAX_SEND_TEXT, PAGE_SIZE, clampTermSize, cliModelEfforts, cliRef, isCliAccountEngine, isCliEngine, parseCliOpResult, parseCliRef, parseCoreCliMessage, resolveCliEffort, utf8ByteLength, } from "../../../shared/cli-agents.ts";
import { DEFAULT_TEAM_DEVICE_CONFIG } from "../../../shared/cli-team.ts";
import { boundedSessionActivity } from "../../../shared/cli-session-activity.ts";
import { CLI_IMAGE_PREFIX, CLI_VIDEO_MAX_BYTES, cliVideoMime, imageExtensionForMime, isVideoFileName, localizeCliImageReferences, mapCliImageLinks, videoExtensionForMime, } from "../../../shared/cli-images.ts";
import { decodeTermFrame } from "../../../shared/cli-agent-frames.ts";
import { killCliTree, spawnCli } from "../../procs.ts";
import { AgyError, AgyRuntime } from "./agy.ts";
import { agyConfigDir } from "./agy-native.ts";
import { CodexDaemons, DaemonError, codexQueueEmpty, forkCodexThread, prepareCodexThread, proxyConnector, updateCodexThreadNames } from "./codex-daemon.ts";
import { CodexDesktopQueue } from "./codex-desktop-queue.ts";
import { activeCodexTurn, codexTurnClosed, codexTurnStartedSince, lastCodexTurnAborted } from "./codex.ts";
import { canConsumeCodexQueue, tryManagedCodexQueue } from "./codex-native-queue.ts";
import { codexComposerContainsDraft, inspectCodexComposer, codexReceipt } from "./codex-first-input.ts";
import { applyClaudeSetting, legacyClaudeSettings, readyForClaudeInput } from "./claude-settings.ts";
import { claudeComposer, compactReceipt, compactScreenFailure, emptyClaudePrompt } from "./native-compact.ts";
import { CODEX_INPUT_HINTS } from "../codex-delivery.ts";
import { dispatchChecks } from "./dispatch-checks.ts";
import { DeviceGit, RepoRoots } from "./device-git.ts";
import { allHarnesses, harnessConfigEnv, harnessFor } from "./harness.ts";
import { canInstallHarness, HarnessInstallError, installHarness } from "./harness-install.ts";
import { harnessUpdateAvailable, latestHarnessVersion, verifyHarnessUpdate } from "./harness-versions.ts";
import { createDefaultHarnessDrivers } from "./harness-drivers.ts";
import { replacementGuidance } from "./regeneration.ts";
import { AccountConfigError, CLAUDE_STRIP_ENV_VARS, CliAccountManager, HOST_AUTH_STRIP_ENV_VARS, assignEnvVars, stripEnvVars } from "./accounts.ts";
import { normalizeFsKey } from "./codex-shadow-home.ts";
import { CliAccountAuth } from "./account-auth.ts";
import { createAccountQuotaProbe } from "./account-quota.ts";
import { HookError, HookServer, TurnTracker, locateHookPlugin, platformPlugin } from "./hooks.ts";
import { ScreenPromptError, ScreenPrompts, parsePromptScreen } from "./screen-prompts.ts";
import { CODEX_QUESTION_MAX_AGE_MS, CodexQuestionError, CodexQuestions } from "./codex-questions.ts";
import { stopHerdrCoreIfIdle } from "./hc-sweep.ts";
import { codexWriterPid, isPidAlive } from "./liveness.ts";
import { currentOsUser, deriveScopeKey, endVerifiedProcessTreeWithOutcome, readProcessCreateTime, verifyProcessTreeExited, verifyTerminalOwnership, } from "./ownership.ts";
import { cleanTempAttachments, pruneWorktrees } from "./housekeeping.ts";
import { InboxError, sendToInbox } from "./inbox.ts";
import { codexConfigMcpServerNames } from "../../drivers/codex-mcp-names.ts";
import { hasManagedNativeMcp, NATIVE_MCP_SERVER, publishNativeNex } from "./native-nex.ts";
import { ProcessTableCache, resolveNativeCaller, } from "./native-identity.ts";
import { claudeMcpConfigJson, codexMcpArgs, ensureTeamBin, ensureTeamGuard, prependPath, sessionInstruction, writeTeamGuardMode, } from "./team-cli.ts";
import { claudeNetworkSettings, systemProxyEnvironment } from "./system-proxy.ts";
import { clipUnits } from "./items.ts";
import { TurnLedger } from "./turn-ledger.ts";
import { SessionDiscovery } from "./discovery.ts";
import { HerdrCore, HcError, DRAFT_GIVE_UP_MS, hcSocketPath, locateHerdrCore, stageHerdrCoreForRuntime, } from "./hc.ts";
import { LaunchError, PENDING_NATIVE_ID, clearCliCache, cliVersion, codexHasNoDaemonFlag, isCmdScript, launchEnv, launchedPermissions, planLaunch, resolveCli, terminalName, validateCwd } from "./launch.ts";
import { CliLocalStore } from "./local-store.ts";
import { compressImagePreview, maxImageSourceBytes } from "../image-preview.ts";
import { TranscriptReader } from "./reader.ts";
import { ConversationIndex } from "./conversation-index.ts";
import { SessionStreamDiff } from "./session-ledger.ts";
import { searchSessions } from "./search.ts";
import { cliModels } from "./models.ts";
import { ensureDir, listDirs } from "./dirs.ts";
import { refreshWindowsPath, windowsCodexShellPath } from "./windows-path.ts";
import { FileReadError, readDeviceFile } from "./file-read.ts";
import { TermStreams, hcErrorCode } from "./streams.ts";
import { StreamObserver } from "./stream-observer.ts";
import { ZcodeError, ZcodeRuntime } from "./zcode-runtime.ts";
/** Operations allowed on a `syncProtocol=2` link before Core sends `synced` (cancel/stop/observe only, S1.05). */
const CLI_SYNC_ALLOWED_BRIDGE_OPS = new Set(["watch", "unwatch", "interrupt", "stop_session"]);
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
const orphanedEndpointLockReleases = new Map();
class OpFailure extends Error {
    code;
    constructor(code, message) {
        super(message ?? CLI_ERROR_TEXT[code]);
        this.code = code;
    }
}
class CodexInputBlocked extends OpFailure {
    constructor(reason) {
        super("read_only", CODEX_INPUT_HINTS[reason]);
    }
}
function terminalInstance(terminal) {
    return `${terminal.created_ms}:${terminal.pid}`;
}
function terminalStatus(terminal) {
    const { status } = terminal;
    return status && typeof status === "object" && "state" in status ? status.state : status;
}
function refusedBeforeTyping(error) {
    return error instanceof HcError && (error.kind === "status_mismatch" ||
        (error.kind === "unavailable" && /nothing was typed/i.test(`${error.message} ${error.hint}`)));
}
function chatPages({ db, chat }) {
    return db.openHistory?.(chat.threadId) ?? { page: options => db.page(chat.threadId, options) };
}
function conversationSource(engine, page) {
    return { page, codex: engine === "codex" };
}
function isActive(row) {
    return row?.state === "running" || row?.state === "waiting";
}
function isNexBotManagedSession(row) {
    return row.liveIn === "nexbot" || row.liveIn === "background" || row.sendVia === "acp";
}
const HC_LABELS = { nexbot: "1" };
const FIRST_CODEX_INPUT = "nexbot.codex-first-input";
const TEAM_RUN_LABEL = "nexbot.team-run";
const READ_ONLY_TEAM_COMMANDS = new Set(["guide", "devices", "agents", "models", "status", "inbox", "read", "task", "pull"]);
/** The model relay port a terminal's CLI was launched with ("off": none). It lives on the terminal, so a
 * restarted client knows which running sessions it still serves. */
const RELAY_LABEL = "nexbot.relay";
/** While a terminal's model relay address is stale, idle ones are looked at this often. */
const STALE_SWEEP_MS = 10_000;
/** herdr-core's refusal of a holder whose binary differs from its own (an update replaced the file). */
const STALE_CORE_BUILD = /not current for core build/i;
/** Ops that mean someone is using the session now; background reads and scans do not count. */
const USER_OPS = new Set(["continue", "send", "steer", "compact", "interrupt", "answer", "attach"]);
/** herdr-core events after which the list of terminals may differ; status, title and size do not matter here */
const TERMINAL_CHANGES = new Set(["created", "lost", "restarted", "finished", "removed"]);
const REGISTER_GRACE_MS = 5000;
const REPLY_RESULT_LIMIT = 900_000;
/** `file` carries the file itself (base64), up to CLI_FILE_MAX_BYTES. */
const FILE_REPLY_LIMIT = 12 * 1024 * 1024;
const ITEMS_MESSAGE_BYTES = 1024 * 1024;
function plainCodexInput(text) {
    return !/^[!/]/.test(text.trimStart()) && !/\p{Cc}/u.test(text.replace(/\r\n|[\n\t]/g, ""));
}
const TEAM_TERMINAL_INBOX_LINE = "[NexAgent] You have a new team message. Run `nex inbox`.";
const normalizeDir = (dir, platform) => {
    const resolved = (platform === "win32" ? path.win32 : path.posix).resolve(dir).replace(/[\\/]+$/, "");
    return platform === "win32" ? resolved.toLowerCase() : resolved;
};
/** Claude's `--fork-session` writes the branch's transcript only with the next message, so a new branch showed an empty
 * conversation. Write the records under the branch id ourselves (what the CLI would write then) and resume that copy:
 * the history is there at once, and messages the parent adds later stay out of the branch. */
async function copyClaudeTranscript(parentFile, parentId, childId, at) {
    const text = await readFile(parentFile, "utf8");
    // a record the CLI is still appending is left out
    let complete = text.slice(0, text.lastIndexOf("\n") + 1);
    if (at)
        complete = claudeRecordsThrough(complete, at.itemId);
    if (!complete.trim())
        throw new OpFailure("invalid", "此会话还没有可分叉的记录");
    const body = complete.split(`"sessionId":"${parentId}"`).join(`"sessionId":"${childId}"`);
    await writeFile(path.join(path.dirname(parentFile), `${childId}.jsonl`), body, { flag: "wx" });
}
/** The records up to and including the one a reply item came from: user items are the record's uuid, assistant
 * blocks `<uuid>:<index>`. The branch resumes from there, so the CLI continues after that reply. */
function claudeRecordsThrough(text, itemId) {
    const uuid = itemId.split(":", 1)[0];
    if (!uuid)
        throw new OpFailure("not_found", "找不到这条回复");
    const lines = text.split("\n");
    let cut = -1;
    for (let i = 0; i < lines.length; i++) {
        if (!lines[i].includes(uuid))
            continue;
        try {
            const record = JSON.parse(lines[i]);
            if (record?.uuid === uuid)
                cut = i;
        }
        catch {
            // not a whole record
        }
    }
    if (cut < 0)
        throw new OpFailure("not_found", "找不到这条回复");
    return lines.slice(0, cut + 1).join("\n") + "\n";
}
export class CliAgentBridge {
    options;
    platform;
    store;
    settingChanges = new Map();
    /** Sessions reported as running because of such a change. Outlasts it until Claude's own status has caught up. */
    settingHolds = new Map();
    regenerating = new Set();
    regenerationStops = new Map();
    lockDbKey;
    agy;
    zcode;
    ledger;
    discovery;
    streams;
    watches = new Map();
    transcriptEpochs = new Map();
    terminals = new Map();
    /** Recent owners are only candidates. A missing list entry alone cannot authorize a resume. */
    lostTerminals = new Map();
    pending = [];
    inflight = new Map();
    codexSends = new Map();
    pendingReplies = new Map();
    activeStarts = new Map();
    busyRefs = new Set();
    /** One mutation lane per scoped session. Interrupts are control work and are placed
     * ahead of queued messages. The active message is cancelled before the
     * interrupt starts so a late terminal paste cannot race the control write. */
    sessionLanes = new Map();
    sessionSignals = new Map();
    upgradingHarnesses = new Set();
    installingHarness;
    installAttempts = [];
    busyPromises = new Map();
    /** Like an exclusive operation, except Stop must still reach the terminal while we await a receipt. */
    compactions = new Map();
    codexRecovery = new AbortController();
    tasks = new Set();
    engines = [];
    agyNeedsUpdate = false;
    prepared = null;
    /** a `probe` in progress; a second one waits for it */
    reprobing = null;
    scope;
    scopeEpoch = 0;
    hc = null;
    hcScope = null;
    hcGeneration = 0;
    hcRegisteredGen = null;
    hcStatus = "starting";
    hcError = "";
    hcWired = false;
    endpointUsers = 0;
    endpointExclusive = false;
    endpointWaiters = [];
    crossProcessLocks = new Map();
    /** Tokens whose SQLite DELETE failed on release; retried before re-acquiring, NEVER treated as active re-entrant locks (R7.02). */
    pendingLockReleases = new Map();
    streamContexts = new WeakMap();
    warming = null;
    refreshTimer = null;
    refreshing = false;
    refreshAgain = false;
    expiryTimer = null;
    graceTimer = null;
    link_ = null;
    linkSyncRoundId = null;
    syncedForRound = true;
    fullSessionsSentForLink = false;
    reconcilePagesDoneForRound = false;
    cliSyncDoneSentForRound = false;
    discoveryRetryTimer = null;
    discoveryRetryAttempt = 0;
    discoveryDegraded = false;
    lateInflight = new Set();
    activeSessionRefs = new Set();
    /** Subset of `activeSessionRefs` that belong to NexBot-managed runtimes (excludes external desktop/terminal apps). */
    activeManagedSessionRefs = new Set();
    seq = 0;
    discoveryStarted = false;
    detached = false;
    /** Aborted synchronously on `detach()` so pre-stop idle HC probes cancel before sending `server.stop` (R9.01). */
    detachAbort = new AbortController();
    /** Count of in-flight launch / op settlements that still need to write their final result to `this.store` (R10.01). */
    pendingLaunchSettlements = 0;
    /** Set when `detach()` times out while active launch settlements or endpoint locks are still running; closes `store` once all finish. */
    closeStoreDeferred = false;
    /** Launch IDs whose initial `hc.run` was explicitly rejected by a stale HC and have not started any retry `hc.run` (R10.01). */
    confirmedNoSpawnLaunches = new Set();
    hooks = null;
    hooksStarting = null;
    hooksStartingEpoch = -1;
    inFlightGoneFlush = null;
    pendingGoneIdsByScope = new Map();
    gonePersistDirty = false;
    lastGonePersistError = null;
    goneDurableUnverified = false;
    pluginDir;
    teamConfig = { ...DEFAULT_TEAM_DEVICE_CONFIG };
    activeLeadRefs = new Set();
    /** True once the current link received an authoritative `cli.team.config.activeLeadRefs` list from Core. */
    activeLeadRefsKnown = false;
    activeWorkerRefs = new Set();
    workerTeamRunByRef = new Map();
    /** Runs Core still holds open on this device; null until a Core that reports them says so. */
    activeTeamRuns = null;
    hibernateTimer = null;
    /** Repeats the stale-relay sweep while a terminal still points at an address this relay does not serve. */
    staleTimer = null;
    staleSoon = null;
    sweepingStale = false;
    housekeepingTimer = null;
    sweepingIdle = false;
    herdrCoresSwept = false;
    teamBin = null;
    teamGuard = null;
    workerRefs = new Set();
    revokeNativeNex;
    processTableCache;
    pendingTeamCalls = new Map();
    pendingSecretCalls = new Map();
    pendingTodoCalls = new Map();
    pendingMemoryCalls = new Map();
    pendingKbCalls = new Map();
    turns;
    states = new Map();
    fallbackTimers = new Map();
    codexTails = new Map();
    codexDaemons;
    codexDesktopQueue;
    screens;
    /** Codex `request_user_input_async` questions read from the session files */
    codexQuestions;
    /** the lastActivityAt each Codex session file was last read for questions at */
    codexQuestionReads = new Map();
    screenTimer = null;
    git;
    streamObserver;
    streamObserverScopeKey = null;
    activeMetricsDir;
    stoppingScopes = new Set();
    activeLaunchesByScope = new Map();
    runtimeLaunchByPid = new Map();
    storeCloseWaiters = [];
    accounts;
    accountProbeTimer = null;
    accountAuth;
    drivers;
    constructor(options) {
        this.options = options;
        this.platform = options.platform ?? process.platform;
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
            }
            catch (error) {
                if (error?.code !== "ENOENT")
                    throw error;
            }
        }
        this.lockDbKey = this.platform === "win32" || this.platform === "darwin" ? dbFile.toLowerCase() : dbFile;
        this.store = new CliLocalStore(dbFile);
        const agyDir = options.agyDir ?? agyConfigDir(options.env, options.homedir, this.platform);
        const defaultGeminiDir = path.join(options.homedir ?? os.homedir(), ".gemini");
        const desktopDir = options.agyDesktopDir ?? (!options.claudeDirs && !options.agyDir && agyDir === path.join(defaultGeminiDir, "antigravity-cli")
            ? path.join(defaultGeminiDir, "antigravity") : undefined);
        const reservedAgyDirs = [agyDir, desktopDir].filter((dir) => Boolean(dir));
        const accountProxy = (platform, env) => this.resolveAccountProxyEnv(platform, env);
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
            isWorker: (sessionId) => this.isWorkerSession(cliRef("agy", sessionId)),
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
            onProcessSpawned: (pid) => { this.recordOwnedRuntimeProcess("zcode", pid); },
            onProcessExited: (pid) => { this.markOwnedRuntimeProcessExited("zcode", pid); },
        });
        this.codexDaemons = new CodexDaemons({
            connect: proxyConnector({ codexPath: () => this.findCli("codex"), ...(options.env ? { env: options.env } : {}), platform: this.platform }),
            emit: (message) => this.sendJson(message),
            onLost: () => this.discovery.reapply({ flush: true }),
            onTurnCompleted: (ref, reason, endedAt) => { this.turns.report(ref, reason, "codex", { endedAt }); },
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
            reported: (ref, prompt) => (this.hooks?.pendingFor(ref) ?? 0) > 0 ||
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
                if (!hc || hc.state().status !== "ready")
                    throw new OpFailure("hc_unavailable");
                if (!hc.keys)
                    throw new OpFailure("not_found");
                if (this.detached || this.getScopeKey() !== expectedScopeKey || this.hcGeneration !== expectedGen) {
                    throw new OpFailure("conflict", "终端作用域或连接代次已变更，已拒绝发送审批按键");
                }
                let liveTerm;
                try {
                    liveTerm = await hc.get(address);
                }
                catch {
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
            emit: (message) => this.sendJson(message),
            linked: () => this.link_ !== null && !this.detached,
            graceMs: (engine, ref) => options.screenPromptGraceMs !== undefined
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
            codex: { updateNames: (home, names) => updateCodexThreadNames({ codexPath: () => this.findCli("codex"), platform: this.platform, env: this.options.env }, home, names, () => this.link_ !== null && !this.detached) },
            agy: this.agy,
            // the real machine only when the Claude directories are the default ones: tests that name their own stay hermetic
            ...(options.claudeDirs ? {} : { repoRoots: new RepoRoots({ platform: this.platform, ...(options.homedir ? { home: options.homedir } : {}) }) }),
            codexDaemon: { threads: (home) => this.codexDaemons.threads(home), refresh: (home) => this.codexDaemons.refresh(home) },
            ...(this.codexDesktopQueue ? { codexDesktopQueue: this.codexDesktopQueue } : {}),
            ...options.discovery,
            extraSources: [this.zcode, ...(options.discovery?.extraSources ?? [])],
            activeLeadRefs: () => this.activeLeadRefs,
            nexbotTerminals: () => this.nexbotTerminals(),
            terminalEffort: address => this.terminals.get(address)?.effort,
            changingSettings: ref => this.settingHolds.has(ref),
            resolveAccountId: (row) => {
                const ref = cliRef(row.engine, row.nativeId);
                for (const info of this.terminals.values()) {
                    if (info.engine === row.engine && info.nativeId === row.nativeId) {
                        if (info.accountId)
                            return info.accountId;
                        break;
                    }
                }
                const persisted = this.store.getSessionAccount(ref);
                if (persisted)
                    return persisted;
                return this.accounts.matchByConfigDir(row.engine, row.configDir);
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
                let closedDuringAttach = null;
                stream.on("close", (reason) => {
                    if (!closedDuringAttach)
                        closedDuringAttach = reason;
                });
                const rejectStream = (code, message) => {
                    try {
                        stream.close();
                    }
                    catch { /* ignore */ }
                    throw new OpFailure(code, message);
                };
                const assertStreamOpen = () => {
                    if (stream.closed || closedDuringAttach !== null) {
                        const code = closedDuringAttach?.reason === "exited" || closedDuringAttach?.reason === "killed" ? "stopped" : "hc_unavailable";
                        rejectStream(code, "终端流在归属核验期间已断开");
                    }
                };
                assertStreamOpen();
                // Refuse and silently close stale stream if scope, HC, or generation changed while awaiting hc.attach() (P1.02).
                if (this.detached ||
                    this.scopeEpoch !== expectedEpoch ||
                    this.getScopeKey() !== expectedScope ||
                    this.hc !== hc ||
                    this.hcGeneration !== gen) {
                    rejectStream("paused", "作用域已切换");
                }
                // For writable streams, verify the ACTUAL attached terminal receipt (`stream.terminal`) matches the exact
                // expected `(scopeKey, launchId, address, pid)` and live ownership provenance before publishing `opened` (P1.02).
                if (!params.observe) {
                    const attached = stream.terminal;
                    const attachedLabels = attached?.labels;
                    if (!attached ||
                        attached.address !== params.terminal ||
                        typeof attached.pid !== "number" ||
                        attached.pid !== expectedPid ||
                        !attachedLabels ||
                        attachedLabels.nexbot !== "1" ||
                        attachedLabels["nexbot.scope"] !== expectedScope ||
                        attachedLabels["nexbot.launchId"] !== launchId) {
                        rejectStream("conflict", "实际连接的终端身份与预期启动不一致，已拒绝打开可写流");
                    }
                    const prov = this.store.isClosed || !launchId ? null : this.store.provenanceByLaunchId(launchId);
                    const verification = await verifyTerminalOwnership({
                        expectedScopeKey: expectedScope,
                        expectedLaunchId: launchId,
                        address: params.terminal,
                        terminal: {
                            address: attached.address,
                            state: attached.state ?? "live",
                            pid: attached.pid ?? null,
                            labels: attachedLabels,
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
                    if (this.detached ||
                        this.scopeEpoch !== expectedEpoch ||
                        this.getScopeKey() !== expectedScope ||
                        this.hc !== hc ||
                        this.hcGeneration !== gen ||
                        !postInfo?.provenOwned ||
                        postInfo.launchId !== launchId ||
                        postInfo.pid !== expectedPid) {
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
                if (stream)
                    this.streamContexts.delete(stream);
                if (!ctx ||
                    ctx.address !== address ||
                    ctx.scopeEpoch !== this.scopeEpoch ||
                    ctx.scopeKey !== this.getScopeKey() ||
                    ctx.hcGeneration !== this.hcGeneration) {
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
                if (accountId && !resolved)
                    throw new OpFailure("not_found", "账号不存在");
                return resolved?.effectiveDir;
            },
            resolveAccountTarget: (engine, accountId) => {
                const resolved = this.accounts.resolveById(accountId, engine);
                if (accountId && !resolved)
                    throw new OpFailure("not_found", "账号不存在");
                if (!resolved)
                    return undefined;
                return { dir: resolved.effectiveDir, builtIn: resolved.row.builtIn, accountId: resolved.row.id };
            },
            prepareAgyResume: (ref, configDir, explicitAccountId, rowAccountId, launch) => prepareAgyResume(this.accounts, this.store, this.platform, ref, configDir, explicitAccountId, rowAccountId, launch),
        });
        if (accountRoots)
            this.agy.setExtraDirs(accountRoots.agyDirs);
        for (const driver of options.drivers ?? [])
            this.drivers.set(driver.id, driver);
    }
    resolveAccountProxyEnv(platform, env) {
        if (this.teamConfig.networkProxy === "off")
            return Promise.resolve({});
        return (this.options.systemProxy ?? systemProxyEnvironment)(platform, env).catch(() => ({}));
    }
    syncAccountRoots() {
        const roots = this.accounts.discoveryRoots();
        this.discovery.setRoots({ claudeDirs: roots.claudeDirs, codexHomes: roots.codexHomes });
        this.agy.setExtraDirs(roots.agyDirs);
        if (this.discoveryStarted)
            void this.discovery.refresh({ flush: true }).catch(() => { });
    }
    driver(engine) {
        return this.drivers.get(engine);
    }
    async probeCli(engine) {
        const find = this.options.resolveCli ?? ((name) => resolveCli(name, { platform: this.platform, ...(this.options.env ? { env: this.options.env } : {}) }));
        const version = this.options.cliVersion ?? ((file) => cliVersion(file, { platform: this.platform, timeoutMs: 3000, ...(this.options.env ? { env: this.options.env } : {}) }));
        const file = await find(engine);
        if (!file)
            return { available: false, version: null };
        return { available: true, version: await version(file).catch(() => null) };
    }
    canInstall(engine) {
        return canInstallHarness(engine, this.platform) && (!this.options.resolveCli || !!this.options.installHarness);
    }
    harnessStatus(engine, probed, rows = this.discovery.snapshot()) {
        const version = probed.version ? normalizeHarnessVersion(probed.version) : undefined;
        const running = rows.filter((row) => row.engine === engine && row.state === "running").length;
        return {
            engine,
            installed: probed.available,
            ...(version ? { version } : {}),
            canInstall: !probed.available && this.canInstall(engine),
            canUpgrade: engine === "codex" || engine === "claude" || engine === "agy",
            running: Math.min(running, MAX_SESSIONS),
        };
    }
    async opHarnessStatus(refresh) {
        const capability = refresh ? await this.reprobe() : undefined;
        const rows = this.discovery.snapshot();
        const harnesses = await Promise.all(CLI_ENGINES.map(async (engine) => {
            const fresh = refresh && this.engines.find((entry) => entry.engine === engine);
            if (fresh)
                return this.harnessStatus(engine, { available: true, version: fresh.version }, rows);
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
    async latestVersion(engine, env) {
        if (this.options.resolveCli && !this.options.latestHarnessVersion)
            return undefined;
        return (this.options.latestHarnessVersion ?? latestHarnessVersion)(engine, env);
    }
    async harnessEnv() {
        const env = this.options.env ?? process.env;
        return { ...env, ...await this.resolveAccountProxyEnv(this.platform, env) };
    }
    async opHarnessInstall(engine, budget) {
        if (!this.canInstall(engine))
            throw new OpFailure("invalid", "该设备不支持自动安装此工具");
        if (this.installingHarness || this.upgradingHarnesses.size)
            throw new OpFailure("busy", "设备正在安装或升级工具");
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
                if (this.installAttempts.length >= 6)
                    throw new OpFailure("busy", "安装过于频繁，请稍后再试");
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
        }
        catch (error) {
            if (error instanceof OpFailure)
                throw error;
            if (timeout.aborted)
                throw new OpFailure("unknown", "安装超时，请刷新后重试");
            if (signal.aborted)
                throw new OpFailure("unknown", "安装已中断");
            throw new OpFailure("unknown", error instanceof HarnessInstallError ? error.message : "无法运行安装程序，请检查设备环境");
        }
        finally {
            this.installingHarness = undefined;
        }
    }
    async opHarnessUpgrade(engine, deadline) {
        if (engine !== "codex" && engine !== "claude" && engine !== "agy") {
            throw new OpFailure("invalid", "该工具暂不支持在线升级，请手动更新");
        }
        if (this.installingHarness || this.upgradingHarnesses.has(engine)) {
            throw new OpFailure("busy", "设备正在安装或升级工具");
        }
        this.upgradingHarnesses.add(engine);
        try {
            clearCliCache();
            const file = await this.findCli(engine);
            if (!file)
                throw new OpFailure("cli_missing", "未检测到该工具");
            const before = await this.probeCli(engine).catch(() => ({ available: true, version: null }));
            const previousVersion = before.version ? normalizeHarnessVersion(before.version) : undefined;
            const env = await this.harnessEnv();
            const latest = await this.latestVersion(engine, env);
            if (harnessUpdateAvailable(previousVersion, latest) === false) {
                return { engine, ok: true, upgraded: false, current: true, previousVersion, version: previousVersion };
            }
            const timeoutMs = deadline - Date.now() - 8000;
            if (timeoutMs <= 0)
                throw new OpFailure("busy", "检查版本超时，请稍后重试");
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
        }
        finally {
            this.upgradingHarnesses.delete(engine);
        }
    }
    // -- what the device tells Core about itself ---------------------------------
    /** Finds the installed CLIs via registered harness adapters and drivers. Never throws. */
    prepare() {
        this.prepared ??= (async () => {
            const found = [];
            await Promise.all(allHarnesses().map(async (adapter) => {
                try {
                    const custom = this.driver(adapter.id)?.probe;
                    const probed = custom
                        ? await custom()
                        : adapter.features.probe === "cli"
                            ? await this.probeCli(adapter.id)
                            : { available: false, version: null };
                    if (probed.available)
                        found.push({ engine: adapter.id, version: probed.version });
                }
                catch (error) {
                    this.log("warn", `looking for ${adapter.id} failed: ${String(error)}`);
                }
            }));
            this.engines = found.sort((a, b) => a.engine.localeCompare(b.engine));
        })();
        return this.prepared;
    }
    /** Looks for the CLIs again, so one installed or updated since the computer connected shows up. On Windows the PATH an
     * installer wrote to the registry is read first (this process still has the PATH it started with). Never throws. */
    reprobe() {
        this.reprobing ??= (async () => {
            try {
                if (this.platform === "win32" && process.platform === "win32" && !this.options.env)
                    await refreshWindowsPath();
                clearCliCache();
                this.prepared = null;
                await this.prepare();
                if (!this.detached)
                    void this.discovery.refresh().catch(() => { });
                return this.capability();
            }
            finally {
                this.reprobing = null;
            }
        })();
        return this.reprobing;
    }
    capability() {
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
    state() {
        const available = this.binaryPath() !== null || this.options.hc !== undefined;
        return {
            hc: available ? this.hcStatus : "error",
            hcError: available ? this.hcError : CLI_ERROR_TEXT.hc_unavailable,
            engines: this.engines.map((entry) => ({ ...entry })),
            ...(this.discoveryDegraded ? { discoveryDegraded: true } : {}),
        };
    }
    /** True when initial or resync discovery failed and is awaiting a clean full retry (S1.06). */
    isDiscoveryDegraded() {
        return this.discoveryDegraded;
    }
    /** Effective StreamObserver metrics output directory (aligned with CollectorSidecar). */
    streamMetricsDir() {
        return this.streamObserver.getMetricsDir();
    }
    /** Full authenticated scope key derived from (osUser, profileDir, origin, workspaceCoreId, deviceId). */
    getScopeKey() {
        return deriveScopeKey(this.scope, this.platform).scopeKey;
    }
    activateScopedStreamObserver(scopeKey, endpointHash, metricsDir) {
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
            onTelemetry: (ref, telemetry) => this.pushSessionTelemetry(ref, telemetry),
            log: (level, message) => this.log(level, message),
        });
        this.track(prev.close());
        void this.streamObserver.listen().then(() => this.scheduleStaleSweep());
    }
    /** The herdr-core session follows the authenticated user, profile, Core, workspace and device. Call before `link()`. */
    setScope(origin, workspaceCoreId, extra = {}) {
        const nextScope = {
            osUser: extra.osUser ?? this.scope.osUser,
            profileDir: extra.profileDir ?? this.scope.profileDir,
            origin,
            workspaceCoreId,
            deviceId: extra.deviceId ?? "",
        };
        const nextDerived = deriveScopeKey(nextScope, this.platform);
        if (this.scope.osUser === nextScope.osUser &&
            this.scope.profileDir === nextScope.profileDir &&
            this.scope.origin === nextScope.origin &&
            this.scope.workspaceCoreId === nextScope.workspaceCoreId &&
            this.scope.deviceId === nextScope.deviceId) {
            this.activateScopedStreamObserver(nextDerived.scopeKey, nextDerived.endpointHash, extra.metricsDir);
            return;
        }
        this.cancelTerminalGuards();
        this.streams.closeAll("detached");
        this.screens.clear();
        this.ledger?.close();
        this.ledger = undefined;
        this.transcriptEpochs.clear();
        this.terminals.clear();
        for (const claim of this.pending.splice(0))
            claim.waiter?.(null);
        this.scopeEpoch += 1;
        this.hcGeneration += 1;
        this.scope = nextScope;
        this.teamConfig = { ...DEFAULT_TEAM_DEVICE_CONFIG };
        this.activeLeadRefsKnown = false;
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
        if (this.hc && this.hcScope) {
            const next = this.scopeFor();
            if (next.session !== this.hcScope.session)
                this.dropHc();
        }
    }
    /** Persists owned AGY/ZCode runtime process identity in `cli-agents.db` for crash-safe cleanup verification (S2.07). */
    recordOwnedRuntimeProcess(engine, pid) {
        if (this.store.isClosed || !Number.isInteger(pid) || pid <= 1)
            return;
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
        }
        catch {
            return;
        }
        const reader = this.options.readProcessCreateTime ?? ((p) => readProcessCreateTime(p, { platform: this.platform }));
        this.track(reader(pid)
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
            .catch(() => { }));
    }
    markOwnedRuntimeProcessExited(engine, pid) {
        const mapKey = `${engine}:${pid}`;
        const entry = this.runtimeLaunchByPid.get(mapKey);
        if (!entry)
            return;
        this.runtimeLaunchByPid.delete(mapKey);
        if (!this.store.isClosed) {
            try {
                this.store.endTerminal(entry.address, undefined, { launchId: entry.launchId, scopeKey: entry.scopeKey });
            }
            catch { /* ignore */ }
        }
    }
    goneRequestsFile() {
        return path.join(this.options.dir, "gone-requests.json");
    }
    /** Most recent gone-request persistence error (observable when disk persistence fails and awaits retry, S2.35). */
    get goneRequestPersistError() {
        return this.lastGonePersistError;
    }
    /** True when closed approval request IDs could NOT be persisted to EITHER `gone-requests.json` OR `cli-agents.db` (S2.35). */
    hasUnpersistedGoneRequests() {
        return this.goneDurableUnverified;
    }
    /** Exact per-launch persisted provenance lookup used to verify exit of carried unverified targets (S2.03). */
    provenanceStatus(launchId) {
        if (this.store.isClosed)
            return { found: false, scopeKey: null, endedAt: null };
        const row = this.store.provenanceByLaunchId(launchId);
        if (!row)
            return { found: false, scopeKey: null, endedAt: null };
        return { found: true, scopeKey: row.scopeKey, endedAt: row.endedAt };
    }
    /** True when `cli-agents.db` still has an open launched provenance row for `(scopeKey, address)` (S2.03). */
    hasOpenProvenanceForAddress(scopeKey, address) {
        return this.store.hasOpenProvenanceForAddress(scopeKey, address);
    }
    readGoneRequestsDisk() {
        const file = this.goneRequestsFile();
        if (!existsSync(file))
            return { ok: true, map: {} };
        try {
            const parsed = JSON.parse(readFileSync(file, "utf8"));
            if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) {
                return { ok: false, error: "gone-requests.json is not an object" };
            }
            const out = {};
            for (const [k, v] of Object.entries(parsed)) {
                if (!Array.isArray(v))
                    continue;
                const clean = Array.from(new Set(v.filter((item) => typeof item === "string" && item.length > 0)));
                if (clean.length > 0)
                    out[k] = clean;
            }
            return { ok: true, map: out };
        }
        catch (error) {
            return { ok: false, error: error instanceof Error ? error.message : String(error) };
        }
    }
    writeGoneRequestsDisk(map) {
        const file = this.goneRequestsFile();
        const tmp = `${file}.${process.pid}.${randomBytes(4).toString("hex")}.tmp`;
        try {
            if (Object.keys(map).length === 0) {
                if (existsSync(file))
                    unlinkSync(file);
            }
            else {
                mkdirSync(path.dirname(file), { recursive: true, mode: 0o700 });
                writeFileSync(tmp, JSON.stringify(map), { encoding: "utf8", mode: 0o600 });
                renameSync(tmp, file);
            }
            this.gonePersistDirty = false;
            this.lastGonePersistError = null;
            return true;
        }
        catch (error) {
            try {
                unlinkSync(tmp);
            }
            catch { /* ignore */ }
            this.gonePersistDirty = true;
            this.lastGonePersistError = error instanceof Error ? error.message : String(error);
            this.log("warn", `failed to persist gone approval requests (retained in memory for retry): ${this.lastGonePersistError}`);
            return false;
        }
    }
    persistGoneRequestIds(scopeKey, ids) {
        if (ids.length === 0)
            return true;
        let bucket = this.pendingGoneIdsByScope.get(scopeKey);
        if (!bucket) {
            bucket = new Set();
            this.pendingGoneIdsByScope.set(scopeKey, bucket);
        }
        for (const id of ids) {
            if (typeof id === "string" && id)
                bucket.add(id);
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
            if (merged.length > 0)
                map[k] = merged;
        }
        // NEVER truncate unconfirmed IDs (removed `.slice(-200)`, S2.35)!
        const diskOk = this.writeGoneRequestsDisk(map);
        this.goneDurableUnverified = !diskOk && !dbOk;
        return diskOk || dbOk;
    }
    prunePersistedGoneRequestIds(scopeKey, confirmedIds) {
        if (confirmedIds.size === 0)
            return;
        const mem = this.pendingGoneIdsByScope.get(scopeKey);
        if (mem) {
            for (const id of confirmedIds)
                mem.delete(id);
            if (mem.size === 0)
                this.pendingGoneIdsByScope.delete(scopeKey);
        }
        this.store.deletePendingGoneRequests(scopeKey, confirmedIds);
        const disk = this.readGoneRequestsDisk();
        if (!disk.ok)
            return;
        const map = disk.map;
        const dbRemaining = this.store.listPendingGoneRequests(scopeKey);
        const remaining = Array.from(new Set([...(map[scopeKey] ?? []), ...dbRemaining, ...(this.pendingGoneIdsByScope.get(scopeKey) ?? [])])).filter((id) => typeof id === "string" && id && !confirmedIds.has(id));
        if (remaining.length === 0) {
            delete map[scopeKey];
        }
        else {
            map[scopeKey] = remaining;
        }
        const wrote = this.writeGoneRequestsDisk(map);
        if (wrote && this.pendingGoneIdsByScope.size === 0) {
            this.goneDurableUnverified = false;
        }
    }
    flushPersistedGoneRequests() {
        if (!this.link_ || this.detached)
            return;
        const scopeKey = this.getScopeKey();
        const dbIds = this.store.listPendingGoneRequests(scopeKey);
        if ((this.gonePersistDirty || dbIds.length > 0) && (this.pendingGoneIdsByScope.size > 0 || dbIds.length > 0)) {
            const toHeal = Array.from(new Set([...dbIds, ...(this.pendingGoneIdsByScope.get(scopeKey) ?? [])]));
            if (toHeal.length > 0)
                this.persistGoneRequestIds(scopeKey, toHeal);
        }
        const disk = this.readGoneRequestsDisk();
        const diskIds = disk.ok ? (disk.map[scopeKey] ?? []) : [];
        const memIds = Array.from(this.pendingGoneIdsByScope.get(scopeKey) ?? []);
        const ids = Array.from(new Set([...diskIds, ...dbIds, ...memIds]));
        if (ids.length === 0)
            return;
        const sent = new Set();
        for (const id of ids) {
            if (typeof id !== "string" || !id)
                continue;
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
    async waitForClosed(timeoutMs = 10_000) {
        if (this.store.isClosed)
            return true;
        return await new Promise((resolve) => {
            let done = false;
            const onClosed = () => {
                if (done)
                    return;
                done = true;
                clearTimeout(timer);
                resolve(this.store.isClosed);
            };
            const timer = setTimeout(() => {
                if (done)
                    return;
                done = true;
                const idx = this.storeCloseWaiters.indexOf(onClosed);
                if (idx >= 0)
                    this.storeCloseWaiters.splice(idx, 1);
                resolve(this.store.isClosed);
            }, timeoutMs);
            timer.unref?.();
            this.storeCloseWaiters.push(onClosed);
        });
    }
    notifyStoreClosed() {
        for (const fn of this.storeCloseWaiters.splice(0)) {
            try {
                fn();
            }
            catch { /* ignore */ }
        }
    }
    // -- the link to Core ----------------------------------------------------------
    /** Active CLI sessions/operations count on this bridge (drives DC battery keep-awake). */
    activeSessionCount() {
        let activeLaunches = 0;
        for (const bucket of this.activeLaunchesByScope.values())
            activeLaunches += bucket.size;
        return this.activeSessionRefs.size + this.inflight.size + this.lateInflight.size + this.pendingTeamCalls.size + activeLaunches;
    }
    /** Active NexBot-managed CLI sessions/operations count (drives update draining safepoint; ignores external desktop/terminal apps). */
    handoffActiveSessionCount() {
        let activeLaunches = 0;
        for (const bucket of this.activeLaunchesByScope.values())
            activeLaunches += bucket.size;
        let managedSessions = 0;
        for (const ref of this.activeManagedSessionRefs) {
            const row = this.discovery.get(ref);
            if (row && (row.state === "running" || row.state === "waiting") && isNexBotManagedSession(row)) {
                managedSessions += 1;
            }
        }
        return managedSessions + this.inflight.size + this.lateInflight.size + this.pendingTeamCalls.size + activeLaunches;
    }
    /** Whether this scope currently has live or persisted herdr-core managed terminals that rely on fixed relay/hook endpoints (R09). */
    hasLiveHerdrTerminals() {
        if (this.terminals.size > 0)
            return true;
        return this.openOwnedProvenance().some((row) => row.engine === "claude" || row.engine === "codex");
    }
    /** Structured reclamation status for `StreamObserver` & `HookServer` fixed endpoints (R09). */
    endpointStatus() {
        const streamObserver = this.streamObserver.endpointStatus();
        const hookServer = this.hooks ? this.hooks.endpointStatus() : null;
        const hasLiveHerdrTerminals = this.hasLiveHerdrTerminals();
        const streamNeedsReclaim = streamObserver.enabled && (streamObserver.expectedPort !== null || streamObserver.hasPersistedRoutes || hasLiveHerdrTerminals);
        const streamOk = !streamNeedsReclaim || streamObserver.reclaimed;
        const hookNeedsReclaim = hookServer !== null ||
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
    /** Proactively binds & verifies reclamation of `StreamObserver` and `HookServer` endpoints on startup/handoff (even offline, R09). */
    async ensureEndpointsReclaimed() {
        if (!this.detached) {
            await this.streamObserver.listen().catch(() => null);
            const needsHooks = this.hooks !== null ||
                this.hasLiveHerdrTerminals() ||
                existsSync(path.join(this.options.dir, "hook-secret")) ||
                existsSync(path.join(this.options.dir, "hook-http.json"));
            if (needsHooks) {
                await this.ensureHooks().catch(() => null);
            }
        }
        return this.endpointStatus();
    }
    /** Pending approval card count across hooks, screen prompts and Codex questions. */
    pendingApprovalCount() {
        return (this.hooks?.pendingCount ?? 0) + this.screens.openCount + this.codexQuestions.openCount;
    }
    /** Live in-memory approval count that blocks update handoff (excludes stateless file-backed `codexQuestions` from disk rollouts). */
    handoffPendingApprovalCount() {
        return (this.hooks?.pendingCount ?? 0) + this.screens.openCount;
    }
    /** Closes all pending approval cards as `gone` and persists closures until Core confirms delivery (R06 / F01 / S2.35). */
    closePendingApprovalsGone() {
        const ids = [
            ...(this.hooks?.resolveAllAsGoneIds() ?? []),
            ...this.screens.resolveAllAsGoneIds(),
            ...this.codexQuestions.resolveAllAsGoneIds(),
        ];
        if (ids.length > 0) {
            // Always persist regardless of `this.link_`: `sendJson` can return false on a dying socket, or the
            // connection can drop right after `ws.send()` before Core processes the frame (S2.35).
            this.persistGoneRequestIds(this.getScopeKey(), ids);
        }
        return ids.length;
    }
    /** Invalidates cached Windows system proxy in StreamObserver on network recovery / wake (R09). */
    notifyNetworkChange(online) {
        if (online)
            this.streamObserver.invalidateProxyCache();
    }
    notifySystemWake() {
        this.streamObserver.invalidateProxyCache();
    }
    /** Lists currently open `launched` provenance rows for this scope (used by cleanup-only ledger snapshots, F01). */
    openOwnedProvenance() {
        if (this.store.isClosed)
            return [];
        return this.store.openProvenanceForScope(this.getScopeKey()).map((row) => ({
            launchId: row.launchId,
            scopeKey: row.scopeKey,
            engine: row.engine,
            address: row.address,
            pid: row.pid,
            processCreateTime: row.processCreateTime,
        }));
    }
    resetCrossDeviceCapability() {
        this.activeLeadRefsKnown = false;
        if (this.teamConfig.crossDevice !== undefined) {
            const { crossDevice: _drop, ...rest } = this.teamConfig;
            this.teamConfig = rest;
        }
    }
    /** Core accepted the device: report every session and start watching terminals. */
    link(link, options) {
        if (this.detached)
            return;
        if (this.link_ && this.link_ !== link)
            this.cancelTerminalGuards();
        this.resetCrossDeviceCapability();
        this.hooks?.revokeNativeToken();
        this.revokeNativeNex?.();
        this.revokeNativeNex = undefined;
        this.ledger?.close();
        this.ledger = undefined;
        this.link_ = link;
        this.linkSyncRoundId = options?.syncRoundId ?? null;
        this.syncedForRound = this.linkSyncRoundId === null;
        this.fullSessionsSentForLink = false;
        this.reconcilePagesDoneForRound = false;
        this.cliSyncDoneSentForRound = false;
        this.discoveryRetryAttempt = 0;
        if (this.discoveryRetryTimer) {
            clearTimeout(this.discoveryRetryTimer);
            this.discoveryRetryTimer = null;
        }
        this.seq = 0;
        this.resync();
        this.flushPendingReplies();
        void this.warm();
        if (!this.options.claudeDirs) {
            this.sendJson({ type: "cli.accounts", accounts: this.accounts.listViews() });
            void this.accounts.probeAll({ includeQuota: true, emit: true }).catch(() => { });
            if (this.accountProbeTimer)
                clearInterval(this.accountProbeTimer);
            this.accountProbeTimer = setInterval(() => {
                if (this.link_ && !this.detached) {
                    void this.accounts.probeAll({ includeQuota: true, emit: true, force: true }).catch(() => { });
                }
            }, 30 * 60_000);
            this.accountProbeTimer.unref?.();
        }
        // Core dropped its copies of open approvals with the old link
        for (const driver of this.drivers.values())
            driver.relink?.();
        // The hook listener comes up with the link, so terminals that survived a client restart keep forwarding;
        // prompts that came while the link was down are announced now.
        this.flushPersistedGoneRequests();
        void this.ensureHooks().then((hooks) => {
            if (!hooks || this.detached || this.link_ !== link)
                return;
            hooks.relink();
            if (!this.options.nativeNex)
                return;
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
                });
            }
            catch (error) {
                hooks.revokeNativeToken();
                this.log("warn", `native nex launcher unavailable: ${String(error)}`);
            }
        });
        this.screens.relink();
        this.codexQuestions.relink();
        this.armScreens();
        this.armHibernation();
        this.armHousekeeping();
    }
    /** Core confirmed both DCP and CLI sync completed for `syncRoundId`; unblocks new dispatches and writable streams (S1.05). */
    markSynced(syncRoundId) {
        if (this.detached || !this.link_ || !syncRoundId)
            return;
        if (this.linkSyncRoundId !== syncRoundId)
            return;
        this.syncedForRound = true;
        const pendingGone = this.inFlightGoneFlush;
        if (pendingGone && pendingGone.syncRoundId === syncRoundId && pendingGone.scopeKey === this.getScopeKey()) {
            this.inFlightGoneFlush = null;
            this.prunePersistedGoneRequestIds(pendingGone.scopeKey, pendingGone.ids);
        }
    }
    /** The socket dropped. Streams and watches die with it (Core re-opens what it needs); scanning and herdr-core carry on. */
    unlink() {
        this.installingHarness?.abort();
        this.resetCrossDeviceCapability();
        this.ledger?.close();
        this.ledger = undefined;
        this.link_ = null;
        this.revokeNativeNex?.();
        this.revokeNativeNex = undefined;
        this.linkSyncRoundId = null;
        this.inFlightGoneFlush = null;
        this.syncedForRound = false;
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
        this.failPendingTeamCalls("设备与 Core 断开连接，操作结果未知，请勿重复派发，请运行 `nex status` 或 `nex inbox` 核对状态");
        this.failPendingSecretCalls("设备与 Core 断开连接");
        this.failPendingTodoCalls("设备与 Core 断开连接");
        this.failPendingMemoryCalls("设备与 Core 断开连接");
        this.failPendingKbCalls("设备与 Core 断开连接");
        if (this.accountProbeTimer) {
            clearInterval(this.accountProbeTimer);
            this.accountProbeTimer = null;
        }
        void this.accountAuth.dispose().catch(() => { });
    }
    /** Core asked for the whole list again, or the link was just re-established. */
    resync() {
        if (this.detached)
            return;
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
        }
        else if (!this.discovery.lastRefreshOk) {
            // Previous scan was incomplete: arm forceFull and run a fresh scan instead of emitting stale/empty data.
            this.discovery.resync();
            void this.discovery.refresh({ flush: true }).catch((error) => {
                this.discoveryDegraded = true;
                this.log("warn", `discovery refresh failed: ${String(error)}`);
                this.scheduleDiscoveryRetry();
            });
        }
        else {
            this.discovery.resync();
        }
    }
    scheduleDiscoveryRetry() {
        if (this.detached || !this.link_ || this.fullSessionsSentForLink || this.discoveryRetryTimer)
            return;
        const baseDelay = Math.max(50, this.options.discovery?.coalesceMs ?? 250);
        const delay = Math.min(30_000, baseDelay * (2 ** Math.min(this.discoveryRetryAttempt, 6)));
        this.discoveryRetryAttempt += 1;
        this.discoveryRetryTimer = setTimeout(() => {
            this.discoveryRetryTimer = null;
            if (this.detached || !this.link_ || this.fullSessionsSentForLink)
                return;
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
    maybeSendCliSyncDone() {
        if (!this.link_ ||
            !this.linkSyncRoundId ||
            !this.fullSessionsSentForLink ||
            !this.reconcilePagesDoneForRound ||
            this.cliSyncDoneSentForRound) {
            return;
        }
        this.cliSyncDoneSentForRound = true;
        this.sendJson({ type: "cli.sync.done", syncRoundId: this.linkSyncRoundId });
    }
    /** Closes the bridge for good: streams, watches, scanning and the herdr-core connection. Terminals keep running. */
    async detach() {
        if (this.detached)
            return;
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
        if (this.discoveryRetryTimer) {
            clearTimeout(this.discoveryRetryTimer);
            this.discoveryRetryTimer = null;
        }
        if (this.accountProbeTimer) {
            clearInterval(this.accountProbeTimer);
            this.accountProbeTimer = null;
        }
        await this.accountAuth.dispose().catch(() => { });
        this.accounts.dispose();
        if (this.refreshTimer)
            clearTimeout(this.refreshTimer);
        if (this.expiryTimer)
            clearTimeout(this.expiryTimer);
        if (this.graceTimer)
            clearTimeout(this.graceTimer);
        this.refreshTimer = this.expiryTimer = this.graceTimer = null;
        for (const timer of this.fallbackTimers.values())
            clearTimeout(timer);
        this.fallbackTimers.clear();
        if (this.screenTimer)
            clearInterval(this.screenTimer);
        this.screenTimer = null;
        if (this.hibernateTimer)
            clearInterval(this.hibernateTimer);
        this.hibernateTimer = null;
        if (this.staleTimer)
            clearInterval(this.staleTimer);
        if (this.staleSoon)
            clearTimeout(this.staleSoon);
        this.staleTimer = this.staleSoon = null;
        if (this.housekeepingTimer)
            clearInterval(this.housekeepingTimer);
        this.housekeepingTimer = null;
        this.screens.clear();
        this.codexQuestions.clear();
        this.codexQuestionReads.clear();
        for (const reader of this.codexTails.values())
            reader.close();
        this.codexTails.clear();
        const hooks = this.hooks;
        this.hooks = null;
        this.hooksStarting = null;
        this.hooksStartingEpoch = -1;
        this.inFlightGoneFlush = null;
        this.failPendingTeamCalls("本机控制已停止，操作结果未知，请勿重复派发，请运行 `nex status` 或 `nex inbox` 核对状态");
        this.failPendingSecretCalls("本机控制已停止");
        this.failPendingTodoCalls("本机控制已停止");
        this.failPendingMemoryCalls("本机控制已停止");
        this.failPendingKbCalls("本机控制已停止");
        if (hooks)
            this.track(hooks.close());
        for (const claim of this.pending.splice(0))
            claim.waiter?.(null);
        for (const driver of this.drivers.values()) {
            const closing = driver.close?.();
            if (closing)
                this.track(closing);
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
        }
        else {
            this.store.close();
            this.notifyStoreClosed();
        }
    }
    flushPendingLockReleases() {
        if (this.store.isClosed)
            return;
        for (const [key, token] of Array.from(this.pendingLockReleases.entries())) {
            if (this.store.releaseEndpointLock(key, process.pid, token)) {
                this.pendingLockReleases.delete(key);
            }
            else {
                this.handOverOrphanLockToken(key, token);
                this.pendingLockReleases.delete(key);
            }
        }
    }
    maybeCloseDeferredStore() {
        if (!this.closeStoreDeferred || this.store.isClosed)
            return;
        if (this.pendingLaunchSettlements > 0 || this.crossProcessLocks.size > 0)
            return;
        this.flushPendingLockReleases();
        this.store.close();
        this.notifyStoreClosed();
    }
    // -- messages from Core ----------------------------------------------------------
    /** A parsed `cli.*` JSON message from Core. Never throws. */
    handle(raw) {
        if (this.detached)
            return;
        const message = parseCoreCliMessage(raw);
        if (!message) {
            const loose = raw;
            if (loose && loose.type === "cli.op" && typeof loose.opId === "string")
                this.sendReply(loose.opId, { ok: false, error: { code: "invalid" } });
            else
                this.log("warn", "dropped an invalid cli message from Core");
            return;
        }
        switch (message.type) {
            case "cli.resync":
                if (message.turnLedger && !this.ledger) {
                    const scope = createHash("sha256").update(JSON.stringify(this.scope)).digest("hex");
                    this.ledger = new TurnLedger(path.join(this.options.dir, "turn-ledger", scope), (ref, turns) => this.sendJson({ type: "cli.turns", ref, turns, deviceNow: Date.now() }));
                }
                if (message.syncRoundId) {
                    if (this.linkSyncRoundId === null) {
                        this.linkSyncRoundId = message.syncRoundId;
                        this.syncedForRound = false;
                    }
                    if (this.linkSyncRoundId !== message.syncRoundId)
                        return;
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
                this.resync();
                if (message.reconcileOps?.length)
                    this.reconcileOps(message.reconcileOps);
                return;
            case "cli.op": {
                const allowDuringDrain = (() => {
                    if (this.options.canContinueActiveTurn?.() !== true)
                        return false;
                    // During update `draining`, allow follow-up approval/question answers and active-turn steers so accepted turns finish cleanly (R09).
                    if (message.op === "answer")
                        return true;
                    if (message.op === "steer") {
                        const ref = message.args.ref;
                        if (!ref)
                            return false;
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
                if (!this.syncedForRound || this.options.canAcceptNewWork?.() === false)
                    return;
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
                try {
                    writeTeamGuardMode(this.options.dir, this.teamConfig.dispatchMode);
                }
                catch { /* best effort */ }
                let leadsChanged = false;
                if (message.config.activeLeadRefs !== undefined) {
                    this.activeLeadRefsKnown = true;
                    const prev = new Set(this.activeLeadRefs);
                    this.activeLeadRefs.clear();
                    for (const ref of message.config.activeLeadRefs)
                        this.activeLeadRefs.add(ref);
                    if (prev.size !== this.activeLeadRefs.size || [...this.activeLeadRefs].some((ref) => !prev.has(ref))) {
                        leadsChanged = true;
                    }
                }
                if (message.config.activeWorkerRefs !== undefined) {
                    this.activeWorkerRefs.clear();
                    for (const ref of message.config.activeWorkerRefs)
                        this.activeWorkerRefs.add(ref);
                }
                if (message.config.activeTeamRuns !== undefined) {
                    this.activeTeamRuns = new Set(message.config.activeTeamRuns);
                    for (const [workerRef, runId] of this.workerTeamRunByRef) {
                        if (!this.activeTeamRuns.has(runId))
                            this.workerTeamRunByRef.delete(workerRef);
                    }
                }
                if (leadsChanged && this.discoveryStarted) {
                    this.discovery.reapply();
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
    onSecretResult(message) {
        const entry = this.pendingSecretCalls.get(message.callId);
        if (!entry)
            return;
        this.pendingSecretCalls.delete(message.callId);
        clearTimeout(entry.timer);
        entry.resolve({
            ok: message.ok,
            ...(message.text !== undefined ? { text: message.text } : {}),
            ...(message.data !== undefined ? { data: message.data } : {}),
            ...(message.error !== undefined ? { error: message.error } : {}),
        });
    }
    failPendingSecretCalls(error) {
        for (const [callId, entry] of Array.from(this.pendingSecretCalls)) {
            this.pendingSecretCalls.delete(callId);
            clearTimeout(entry.timer);
            entry.resolve({ ok: false, error });
        }
    }
    onTodoResult(message) {
        const entry = this.pendingTodoCalls.get(message.callId);
        if (!entry)
            return;
        this.pendingTodoCalls.delete(message.callId);
        clearTimeout(entry.timer);
        entry.resolve({
            ok: message.ok,
            ...(message.text !== undefined ? { text: message.text } : {}),
            ...(message.data !== undefined ? { data: message.data } : {}),
            ...(message.error !== undefined ? { error: message.error } : {}),
        });
    }
    failPendingTodoCalls(error) {
        for (const [callId, entry] of Array.from(this.pendingTodoCalls)) {
            this.pendingTodoCalls.delete(callId);
            clearTimeout(entry.timer);
            entry.resolve({ ok: false, error });
        }
    }
    onMemoryResult(message) {
        const entry = this.pendingMemoryCalls.get(message.callId);
        if (!entry)
            return;
        this.pendingMemoryCalls.delete(message.callId);
        clearTimeout(entry.timer);
        entry.resolve({
            ok: message.ok,
            ...(message.text !== undefined ? { text: message.text } : {}),
            ...(message.data !== undefined ? { data: message.data } : {}),
            ...(message.error !== undefined ? { error: message.error } : {}),
        });
    }
    failPendingMemoryCalls(error) {
        for (const [callId, entry] of Array.from(this.pendingMemoryCalls)) {
            this.pendingMemoryCalls.delete(callId);
            clearTimeout(entry.timer);
            entry.resolve({ ok: false, error });
        }
    }
    onKbResult(message) {
        const entry = this.pendingKbCalls.get(message.callId);
        if (!entry)
            return;
        this.pendingKbCalls.delete(message.callId);
        clearTimeout(entry.timer);
        entry.resolve({
            ok: message.ok,
            ...(message.text !== undefined ? { text: message.text } : {}),
            ...(message.data !== undefined ? { data: message.data } : {}),
            ...(message.error !== undefined ? { error: message.error } : {}),
        });
    }
    failPendingKbCalls(error) {
        for (const [callId, entry] of Array.from(this.pendingKbCalls)) {
            this.pendingKbCalls.delete(callId);
            clearTimeout(entry.timer);
            entry.resolve({ ok: false, error });
        }
    }
    onTeamResult(message) {
        const entry = this.pendingTeamCalls.get(message.callId);
        if (!entry)
            return;
        this.pendingTeamCalls.delete(message.callId);
        clearTimeout(entry.timer);
        this.options.onActivityChange?.();
        const requestId = message.requestId ?? entry.requestId;
        entry.resolve({
            ok: message.ok,
            ...(message.text !== undefined ? { text: message.text } : {}),
            ...(message.data !== undefined ? { data: message.data } : {}),
            ...(message.status !== undefined ? { status: message.status } : {}),
            ...(message.uncertain !== undefined ? { uncertain: message.uncertain } : {}),
            ...(requestId ? { requestId } : {}),
            ...(message.error !== undefined ? { error: message.error } : {}),
        });
    }
    failPendingTeamCalls(error, uncertain = true) {
        const hadAny = this.pendingTeamCalls.size > 0;
        for (const [callId, entry] of Array.from(this.pendingTeamCalls)) {
            this.pendingTeamCalls.delete(callId);
            clearTimeout(entry.timer);
            const withId = entry.requestId ? `${error}（requestId: ${entry.requestId}）` : error;
            entry.resolve({
                ok: false,
                ...(uncertain ? { status: "unknown", uncertain: true } : {}),
                ...(entry.requestId ? { requestId: entry.requestId } : {}),
                error: withId,
            });
        }
        if (hadAny)
            this.options.onActivityChange?.();
    }
    isTeamSessionLive(ref) {
        if (this.nexbotTerminals().has(ref))
            return true;
        if (ref.startsWith("agy:") && this.agy.hasManagedSession(ref.slice(4)))
            return true;
        return false;
    }
    hasActiveTeamOwnershipForDraining(ref, command) {
        if (this.activeLeadRefs.has(ref))
            return true;
        // Only an already-active lead owning an active/paused run may dispatch `start` during draining.
        if (command === "start")
            return false;
        if (this.activeWorkerRefs.has(ref))
            return true;
        const mappedRun = this.workerTeamRunByRef.get(ref);
        if (mappedRun && (this.activeTeamRuns === null || this.activeTeamRuns.has(mappedRun))) {
            return true;
        }
        for (const info of this.terminals.values()) {
            if (!info.nativeId || !info.teamRun)
                continue;
            let termRef;
            try {
                termRef = cliRef(info.engine, info.nativeId);
            }
            catch {
                continue;
            }
            if (termRef === ref && (this.activeTeamRuns === null || this.activeTeamRuns.has(info.teamRun))) {
                return true;
            }
        }
        return false;
    }
    managedProcessInfos() {
        const out = [];
        const seen = new Set();
        const add = (pid, createTime) => {
            if (typeof pid !== "number" || !Number.isInteger(pid) || pid <= 1 || seen.has(pid))
                return;
            seen.add(pid);
            out.push(createTime ? { pid, createTime } : { pid });
        };
        for (const info of this.terminals.values()) {
            if (!info.pid)
                continue;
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
        return out;
    }
    nativeSessionMembership() {
        const managedTerminalRefs = new Set();
        const workerTerminalRefs = new Set();
        for (const info of this.terminals.values()) {
            if (info.nativeId) {
                try {
                    const ref = cliRef(info.engine, info.nativeId);
                    managedTerminalRefs.add(ref);
                    if (info.provenOwned && info.teamRun)
                        workerTerminalRefs.add(ref);
                }
                catch {
                    // ignore invalid native id
                }
            }
            if (info.provisionalRef) {
                managedTerminalRefs.add(info.provisionalRef);
            }
        }
        return { managedTerminalRefs, workerTerminalRefs };
    }
    async handleNativeTeamCall(command, args, caller, context) {
        const { requestId, isTokenValid } = context;
        const startLink = this.link_;
        const startScopeEpoch = this.scopeEpoch;
        const isStillValid = () => !this.detached &&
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
        if (this.teamConfig.crossDevice !== true) {
            return {
                ok: false,
                error: "Core 尚未启用统一协作能力或版本过旧，暂不支持原生会话协作，请先升级 Core。",
                ...(requestId ? { requestId } : {}),
            };
        }
        // Cheap no-active-run short-circuit for UserPromptSubmit pull/pull-ack:
        // avoids full OS process-table scans, AGY/discovery refreshes, and Core RPCs on everyday sessions
        // once the current link has received `activeLeadRefs`. Never used to relax auth when a lead IS active.
        if ((command === "pull" || command === "pull-ack") && this.activeLeadRefsKnown) {
            const hasCodexHint = Boolean(caller.hints?.codexThreadId);
            const hasClaudeHint = Boolean(caller.hints?.claudeSessionId);
            if (hasCodexHint !== hasClaudeHint) {
                const candidateRef = caller.source === "codex-hook" && caller.hints?.codexThreadId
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
        const isManagedSession = (ref, row) => membership.managedTerminalRefs.has(ref) ||
            row.liveIn === "nexbot" ||
            (row.engine === "agy" && this.agy.hasManagedSession(row.nativeId)) ||
            // External ZCode Desktop sessions also use `sendVia: "host"`, so distinguish managed
            // ZCode runs strictly by `zcode.hasManagedSession(nativeId)`.
            (row.engine === "zcode" && this.zcode.hasManagedSession(row.nativeId));
        const isWorkerSession = (ref) => this.workerRefs.has(ref) || this.activeWorkerRefs.has(ref) || membership.workerTerminalRefs.has(ref);
        const needsAgyRefresh = caller.source === "cli" && !caller.hints?.codexThreadId && !caller.hints?.claudeSessionId;
        const resolved = await resolveNativeCaller(caller, {
            localRows: () => this.discovery.localRows(),
            localRow: (ref) => this.discovery.localRow(ref),
            refreshDiscovery: async () => {
                if (needsAgyRefresh)
                    await this.agy.refreshWritersNow().catch(() => { });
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
        if (this.teamConfig.crossDevice !== true) {
            return {
                ok: false,
                error: "Core 尚未启用统一协作能力或版本过旧，暂不支持原生会话协作，请先升级 Core。",
                ...(requestId ? { requestId } : {}),
            };
        }
        if (!resolved.ok) {
            return { ok: false, error: resolved.error, ...(requestId ? { requestId } : {}) };
        }
        return this.callCoreTeam(resolved.ref, command, args, requestId, { native: true });
    }
    callCoreTeam(ref, command, args, requestId, options) {
        const native = options?.native === true;
        if (native) {
            if (this.teamConfig.crossDevice !== true) {
                return Promise.resolve({
                    ok: false,
                    error: "Core 尚未启用统一协作能力或版本过旧，暂不支持原生会话协作，请先升级 Core。",
                    ...(requestId ? { requestId } : {}),
                });
            }
            if ("ref" in args || "native" in args) {
                return Promise.resolve({
                    ok: false,
                    error: "原生协作调用不允许通过参数传递会话身份",
                    ...(requestId ? { requestId } : {}),
                });
            }
        }
        if ((command === "start" || command === "agents" || command === "models") &&
            args.device !== undefined &&
            this.teamConfig.crossDevice !== true) {
            return Promise.resolve({
                ok: false,
                error: "Core 版本过旧，不支持跨设备 `--device`，请先升级 Core。",
                ...(requestId ? { requestId } : {}),
            });
        }
        const isReadOnlyCommand = READ_ONLY_TEAM_COMMANDS.has(command);
        if (this.options.canAcceptNewWork?.() === false) {
            if (this.options.canContinueActiveTurn?.() === true) {
                // S3.03 (draining): allow read-only queries and mutating writes ONLY from an active lead
                // or active team run participant; reject idle leads & unrelated sessions with retryable error (R09).
                if (!isReadOnlyCommand && !this.hasActiveTeamOwnershipForDraining(ref, command)) {
                    return Promise.resolve({
                        ok: false,
                        error: "设备正在更新排空，已拒绝非活跃会话的协作写入",
                        data: { retryable: true },
                        ...(requestId ? { requestId } : {}),
                    });
                }
            }
            else {
                return Promise.resolve({
                    ok: false,
                    error: "设备正在停止后台，已拒绝协作请求",
                    ...(requestId ? { requestId } : {}),
                });
            }
        }
        if (this.detached || !this.link_) {
            return Promise.resolve({
                ok: false,
                error: "当前电脑未连接到 Core",
                data: { retryable: true },
                ...(requestId ? { requestId } : {}),
            });
        }
        // `callId` is strictly a per-hop DCP correlation ID; durable deduplication uses the caller's invariant `requestId` (R09).
        const callId = randomUUID();
        return new Promise((resolve) => {
            const timer = setTimeout(() => {
                if (!this.pendingTeamCalls.delete(callId))
                    return;
                this.options.onActivityChange?.();
                const hint = requestId
                    ? `Core 响应超时，结果未知（requestId: ${requestId}），请运行 \`nex status\` 或 \`nex inbox\` 核对，不要盲目重试`
                    : "Core 响应超时，请运行 `nex status` 确认状态";
                resolve({ ok: false, status: "unknown", uncertain: true, ...(requestId ? { requestId } : {}), error: hint });
            }, 60_000);
            timer.unref?.();
            this.pendingTeamCalls.set(callId, { resolve, timer, requestId });
            this.options.onActivityChange?.();
            const sent = this.sendJson({
                type: "cli.team.call",
                callId,
                ...(requestId ? { requestId } : {}),
                ref,
                command,
                args,
                ...(native ? { native: true } : {}),
            });
            if (!sent) {
                this.pendingTeamCalls.delete(callId);
                clearTimeout(timer);
                this.options.onActivityChange?.();
                resolve({
                    ok: false,
                    error: "当前电脑未连接到 Core",
                    data: { retryable: true },
                    ...(requestId ? { requestId } : {}),
                });
            }
        });
    }
    callCoreSecret(ref, command, args, requestId) {
        if (this.detached || !this.link_) {
            return Promise.resolve({ ok: false, error: "当前电脑未连接到 Core", data: { retryable: true }, ...(requestId ? { requestId } : {}) });
        }
        const callId = randomUUID();
        const waitLong = (command === "request" && args.wait === true) || command === "delete" || (command === "put" && Boolean(args.update || args.itemId));
        const timeoutMs = waitLong ? 550_000 : 60_000;
        return new Promise((resolve) => {
            const timer = setTimeout(() => {
                if (!this.pendingSecretCalls.delete(callId))
                    return;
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
    callCoreTodo(ref, command, args, requestId) {
        if (this.detached || !this.link_) {
            return Promise.resolve({ ok: false, error: "当前电脑未连接到 Core", data: { retryable: true }, ...(requestId ? { requestId } : {}) });
        }
        const callId = randomUUID();
        return new Promise((resolve) => {
            const timer = setTimeout(() => {
                if (!this.pendingTodoCalls.delete(callId))
                    return;
                resolve({ ok: false, ...(requestId ? { requestId } : {}), error: "待办请求响应超时" });
            }, 60_000);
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
    callCoreMemory(ref, command, args, requestId) {
        if (this.detached || !this.link_) {
            return Promise.resolve({ ok: false, error: "当前电脑未连接到 Core", data: { retryable: true }, ...(requestId ? { requestId } : {}) });
        }
        const callId = randomUUID();
        const timeoutMs = command === "delete" ? 550_000 : 60_000;
        return new Promise((resolve) => {
            const timer = setTimeout(() => {
                if (!this.pendingMemoryCalls.delete(callId))
                    return;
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
    callCoreKb(ref, command, args, requestId) {
        if (this.detached || !this.link_) {
            return Promise.resolve({ ok: false, error: "当前电脑未连接到 Core", data: { retryable: true }, ...(requestId ? { requestId } : {}) });
        }
        const callId = randomUUID();
        const timeoutMs = command === "delete" ? 550_000 : 60_000;
        return new Promise((resolve) => {
            const timer = setTimeout(() => {
                if (!this.pendingKbCalls.delete(callId))
                    return;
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
    ensureTeamBinPaths() {
        this.teamBin ??= ensureTeamBin(this.options.dir, this.options.hookNode ?? process.execPath, this.platform);
        return this.teamBin;
    }
    ensureTeamGuardPaths() {
        this.teamGuard ??= ensureTeamGuard(this.options.dir, this.options.hookNode ?? process.execPath, this.teamConfig.dispatchMode, this.platform);
        return this.teamGuard;
    }
    isWorkerSession(ref) {
        if (this.workerRefs.has(ref) || this.activeWorkerRefs.has(ref))
            return true;
        const addr = this.addressFor(ref);
        return Boolean(addr && this.terminals.get(addr)?.teamRun);
    }
    async teamSessionEnv(ref, isWorker = false) {
        const server = await this.ensureHooks();
        if (!server)
            return {};
        const { binDir } = this.ensureTeamBinPaths();
        const { guardDir } = this.ensureTeamGuardPaths();
        const worker = isWorker || this.isWorkerSession(ref);
        if (worker)
            this.workerRefs.add(ref);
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
    binary(frame) {
        if (this.detached || !this.syncedForRound || this.options.canAcceptNewWork?.() === false)
            return;
        if (!decodeTermFrame(frame)) {
            this.log("warn", "dropped an invalid terminal frame from Core");
            return;
        }
        this.streams.input(frame);
    }
    // -- test and status helpers ---------------------------------------------------------
    /** Sessions as last computed. */
    sessions() {
        return this.discovery.snapshot();
    }
    /** Scans now and reports the difference at once. */
    refreshSessions() {
        return this.discovery.refresh({ flush: true });
    }
    streamCount() {
        return this.streams.count;
    }
    // -- internals: plumbing --------------------------------------------------------------
    log(level, message) {
        try {
            this.options.log?.(level, message);
        }
        catch {
            // logging must not break the bridge
        }
    }
    track(promise) {
        const task = promise.catch((error) => this.log("error", `unexpected failure: ${String(error)}`));
        this.tasks.add(task);
        void task.finally(() => this.tasks.delete(task));
    }
    sendJson(message) {
        return this.link_?.json(message) ?? false;
    }
    sendReply(opId, reply) {
        const sent = this.sendJson({
            type: "cli.reply",
            opId,
            ok: reply.ok,
            ...(reply.ok ? { result: reply.result ?? {} } : { error: reply.error }),
        });
        if (sent) {
            this.pendingReplies.delete(opId);
            return;
        }
        // Never cache a temporary timeout `unknown` for a `start` still running in `lateInflight`:
        // on reconnect `reconcileOps` reports explicit `in_flight` until the real final outcome arrives (S1.08).
        if (this.lateInflight.has(opId))
            return;
        if (!this.pendingReplies.has(opId) && this.pendingReplies.size >= 200) {
            const oldest = this.pendingReplies.keys().next().value;
            if (oldest !== undefined)
                this.pendingReplies.delete(oldest);
        }
        this.pendingReplies.set(opId, reply);
    }
    flushPendingReplies() {
        if (!this.link_ || this.pendingReplies.size === 0)
            return;
        for (const [opId, reply] of Array.from(this.pendingReplies.entries())) {
            if (this.inflight.has(opId) || this.lateInflight.has(opId)) {
                this.pendingReplies.delete(opId);
                continue;
            }
            this.sendReply(opId, reply);
            if (!this.link_)
                break;
        }
    }
    reconcileOps(opIds, reportMissing = false) {
        const missing = [];
        for (const opId of opIds) {
            if (this.inflight.has(opId) || this.lateInflight.has(opId)) {
                // Explicitly account for still-executing ops in the batch so Core can verify completeness and settle later (S1.08).
                if (reportMissing) {
                    missing.push({ opId, status: "unknown", reason: "in_flight" });
                }
                continue;
            }
            const entry = this.store.isClosed ? null : this.store.opEntry(opId);
            if (entry?.state === "done") {
                this.pendingReplies.delete(opId);
                this.sendReply(opId, entry.reply);
            }
            else if (reportMissing) {
                missing.push({
                    opId,
                    status: "unknown",
                    reason: entry?.state === "running" ? "interrupted_local_record" : "missing_local_record",
                });
            }
        }
        return missing;
    }
    pushSessionTelemetry(ref, telemetry) {
        if (!this.link_ || this.detached)
            return;
        const row = this.discovery.get(ref);
        if (!row)
            return;
        this.sendJson({
            type: "cli.sessions",
            full: false,
            upserts: [{ ...row, telemetry }],
            removes: [],
            seq: ++this.seq,
        });
    }
    onDiscovery(diff) {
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
            if (active)
                this.activeSessionRefs.add(ref);
            else
                this.activeSessionRefs.delete(ref);
            if (active && isNexBotManagedSession(row))
                this.activeManagedSessionRefs.add(ref);
            else
                this.activeManagedSessionRefs.delete(ref);
        }
        if (this.activeSessionRefs.size !== prevActive)
            this.options.onActivityChange?.();
        if (diff.full && !diff.ok) {
            // Scan encountered errors: never declare an authoritative full snapshot or wipe Core's cached sessions/requests (S1.06).
            this.discoveryDegraded = true;
            this.log("warn", "discovery scan incomplete; preserving Core sessions and scheduling retry");
            if (this.link_) {
                if (diff.upserts.length > 0) {
                    const upserts = diff.upserts.map((row) => {
                        const telemetry = this.streamObserver.snapshot(cliRef(row.engine, row.nativeId));
                        return telemetry ? { ...row, telemetry } : row;
                    });
                    this.sendJson({ type: "cli.sessions", full: false, upserts, removes: [], seq: ++this.seq });
                }
                this.scheduleDiscoveryRetry();
            }
        }
        else {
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
                    return telemetry ? { ...row, telemetry } : row;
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
                }
                // An unmarked reply can become final on idle without another byte on disk.
                for (const row of diff.upserts) {
                    const watch = this.watches.get(cliRef(row.engine, row.nativeId));
                    if (!watch)
                        continue;
                    const active = isActive(row);
                    if (watch.compact)
                        this.track(this.updateConversation(watch, index => index.state(active)));
                    if (watch.app)
                        this.track(watch.app.poll().catch(() => { }));
                    else if (active && watch.reader)
                        this.track(watch.reader.poll().catch(() => { }));
                }
            }
        }
        if (this.ledger)
            for (const row of diff.upserts) {
                const ref = cliRef(row.engine, row.nativeId);
                const file = this.discovery.transcriptFor(ref);
                const app = file ? null : this.discovery.appChatFor(ref) ?? this.discovery.zcodeChatFor(ref);
                if (file || app)
                    this.ledger.offer({ ref, activity: row.lastActivityAt, engine: row.engine,
                        ...(file ? { file } : {}), ...(app ? { app } : {}) });
            }
        this.tryClaims();
        this.track(this.startWaitingWatches());
        this.observeTurns(diff);
        this.observeCodexQuestions(diff);
    }
    /** Reads the end of a Codex session file again when the session changed, for questions waiting on the person. */
    observeCodexQuestions(diff) {
        for (const ref of diff.removes) {
            this.codexQuestionReads.delete(ref);
            this.codexQuestions.drop(ref);
        }
        const now = Date.now();
        for (const row of diff.upserts) {
            if (row.engine !== "codex" || now - row.lastActivityAt > CODEX_QUESTION_MAX_AGE_MS)
                continue;
            const ref = cliRef(row.engine, row.nativeId);
            if (this.codexQuestionReads.get(ref) === row.lastActivityAt)
                continue;
            const file = this.discovery.transcriptFor(ref);
            if (!file)
                continue;
            this.codexQuestionReads.set(ref, row.lastActivityAt);
            this.track(this.codexQuestions.check(ref, file));
        }
    }
    // -- internals: turn ends ---------------------------------------------------------------------
    /** Claude: a nex_bot session that was running and stays idle reports a turn end, in case no Stop hook did.
     * Codex: the session file tells (see `syncCodexTails`). */
    observeTurns(diff) {
        for (const ref of diff.removes)
            this.dropObserved(ref);
        const mine = this.nexbotTerminals();
        for (const row of diff.upserts) {
            if (!harnessFor(row.engine)?.features.statusTurnFallback)
                continue;
            const ref = cliRef(row.engine, row.nativeId);
            // Running for a settings change is not a turn: neither its start nor its end may count as one.
            if (this.settingHolds.has(ref))
                continue;
            const before = this.states.get(ref);
            this.states.set(ref, row.state);
            if (row.state === "running")
                this.cancelFallback(ref);
            else if (before === "running" && row.state === "idle" && mine.has(ref))
                this.armFallback(ref);
            else if (row.state === "stopped")
                this.cancelFallback(ref);
        }
        this.syncCodexTails(mine);
    }
    dropObserved(ref) {
        this.states.delete(ref);
        this.cancelFallback(ref);
        this.codexTails.get(ref)?.close();
        this.codexTails.delete(ref);
    }
    cancelFallback(ref) {
        const timer = this.fallbackTimers.get(ref);
        if (timer)
            clearTimeout(timer);
        this.fallbackTimers.delete(ref);
    }
    armFallback(ref) {
        if (this.detached || this.fallbackTimers.has(ref))
            return;
        const timer = setTimeout(() => {
            this.fallbackTimers.delete(ref);
            const row = this.discovery.get(ref);
            // The turn before a settings change still ended.
            const idle = row && this.settingHolds.has(ref) ? this.discovery.claudeLive(row.nativeId)?.state !== "running" : row?.state === "idle";
            if (this.detached || !idle)
                return;
            this.turns.report(ref, "end", "status");
        }, this.options.turnFallbackMs ?? 3000);
        timer.unref?.();
        this.fallbackTimers.set(ref, timer);
    }
    /** Follows the rollout of every Codex session in a nex_bot terminal for its turn ends and aborts. */
    syncCodexTails(mine) {
        for (const [ref, reader] of Array.from(this.codexTails)) {
            if (mine.has(ref))
                continue;
            reader.close();
            this.codexTails.delete(ref);
        }
        for (const ref of mine.keys()) {
            const parsed = parseCliRef(ref);
            if (!parsed || !harnessFor(parsed.engine)?.features.transcriptTurnTails || this.codexTails.has(ref))
                continue;
            const file = this.discovery.transcriptFor(ref);
            if (!file)
                continue;
            const reader = new TranscriptReader({
                path: file,
                engine: parsed.engine,
                onItems: (items) => {
                    for (const item of items) {
                        if (item.kind !== "turn" || item.phase === "started")
                            continue;
                        this.turns.report(ref, item.phase === "aborted" ? "interrupted" : "end", "codex", { endedAt: item.ts });
                    }
                },
                ...(this.options.readerPollMs === undefined ? {} : { pollMs: this.options.readerPollMs }),
            });
            this.codexTails.set(ref, reader);
            this.track(reader.start().then(() => undefined, (error) => {
                this.log("warn", `following ${ref} for turn ends failed: ${String(error)}`);
                if (this.codexTails.get(ref) === reader)
                    this.codexTails.delete(ref);
                reader.close();
            }));
        }
    }
    // -- internals: approval dialogs on the screen ------------------------------------------------
    /** Starts looking at the screens of nex_bot's terminals for dialogs no hook or daemon reported. */
    armScreens() {
        const every = this.options.screenPromptMs ?? 1500;
        if (this.screenTimer || this.detached || every <= 0)
            return;
        this.screenTimer = setInterval(() => {
            // nothing to look at until herdr-core runs a terminal of ours
            if (this.detached || !this.hc || this.terminals.size === 0)
                return;
            this.track(this.screens.scan());
        }, every);
        this.screenTimer.unref?.();
    }
    screenTerminals() {
        const out = [];
        const scopeKey = this.getScopeKey();
        const hcGeneration = this.hcGeneration;
        for (const info of this.terminals.values()) {
            // Only verified current-scope owned launches may produce interactive screen-approval prompts (P1.06).
            if (!info.provenOwned || !info.launchId || info.scopeKey !== scopeKey || !info.nativeId || !harnessFor(info.engine)?.features.screenPrompts)
                continue;
            try {
                out.push({
                    ref: cliRef(info.engine, info.nativeId),
                    engine: info.engine,
                    address: info.address,
                    instance: info.instance,
                    launchId: info.launchId,
                    scopeKey,
                    hcGeneration,
                });
            }
            catch {
                // not a session we can show
            }
        }
        return out;
    }
    async maybeWaiting(terminal) {
        // A live Codex terminal can be at a startup menu even when the last turn
        // is idle or done. A newly launched Claude can do the same before its
        // first-run configuration has been saved.
        const row = this.discovery.get(terminal.ref);
        const info = this.terminals.get(terminal.address);
        const recentClaudeLaunch = terminal.engine === "claude" && info?.originSource === "launched" &&
            info.registeredAt > 0 && Date.now() - info.registeredAt < CLAUDE_STARTUP_SCREEN_SCAN_MS;
        if (terminal.engine === "codex" || !row || row.state === "waiting" || recentClaudeLaunch)
            return true;
        const status = (await this.hc?.get(terminal.address))?.status;
        return (status && typeof status === "object" && "state" in status ? status.state : status) === "blocked";
    }
    async readPromptScreen({ ref, engine, address, instance }) {
        const hc = this.hc, link = this.link_;
        const connection = hc?.state();
        if (!hc || connection?.status !== "ready")
            throw new OpFailure("hc_unavailable");
        const [term, screen] = await Promise.all([hc.get(address), hc.read(address, { lines: 0 })]);
        const native = term.labels["nexbot.native"];
        if (this.hc !== hc || hc.state().since !== connection.since || this.link_ !== link ||
            term.state !== "live" || term.address !== address || terminalInstance(term) !== instance ||
            term.labels.nexbot !== "1" || term.labels["nexbot.engine"] !== engine ||
            (native !== PENDING_NATIVE_ID && native !== parseCliRef(ref)?.nativeId))
            return "";
        if (engine === "codex" && !screen.complete)
            throw new OpFailure("busy", CODEX_INPUT_HINTS.unstable);
        return screen.text;
    }
    // -- internals: Claude hooks ------------------------------------------------------------------
    /** The hook listener, started on first use. Null when hooks are off, there is no plugin, or the listener cannot start. */
    ensureHooks() {
        if (this.detached)
            return Promise.resolve(null);
        const startEpoch = this.scopeEpoch;
        const startScopeKey = this.getScopeKey();
        if (this.hooks && this.hooks.scopeKey === startScopeKey)
            return Promise.resolve(this.hooks);
        if (this.hooksStarting && this.hooksStartingEpoch === startEpoch)
            return this.hooksStarting;
        let pending = null;
        pending = (async () => {
            let server = null;
            try {
                if (this.pluginDir === undefined) {
                    const located = this.options.pluginDir === undefined ? locateHookPlugin(this.options.env ? { env: this.options.env } : {}) : this.options.pluginDir;
                    // Windows terminals get a copy whose hooks run in PowerShell (see platformPlugin)
                    this.pluginDir = located ? platformPlugin(located, this.options.dir, this.platform) : located;
                }
                const hookOpts = {
                    dir: this.options.dir,
                    emit: (message) => this.sendJson(message),
                    turns: this.turns,
                    active: () => !this.detached && this.scopeEpoch === startEpoch,
                    linked: () => this.link_ !== null && !this.detached && this.scopeEpoch === startEpoch,
                    isLive: (ref) => this.scopeEpoch === startEpoch && this.nexbotTerminals().has(ref),
                    isTeamLive: (ref) => this.scopeEpoch === startEpoch && this.isTeamSessionLive(ref),
                    sessionCwd: (ref) => {
                        if (this.scopeEpoch !== startEpoch)
                            return undefined;
                        const addr = this.addressFor(ref);
                        return (addr ? this.terminals.get(addr)?.cwd : undefined) ?? this.discovery.get(ref)?.cwd;
                    },
                    allowNexInAsk: () => this.teamConfig.allowNexInAsk,
                    teamGuard: () => this.teamConfig.dispatchMode !== "off",
                    isWorker: (ref) => this.isWorkerSession(ref),
                    teamCall: (ref, command, args, requestId) => this.callCoreTeam(ref, command, args, requestId),
                    nativeCall: (command, args, caller, context) => this.handleNativeTeamCall(command, args, caller, context),
                    secretCall: (ref, command, args, requestId) => this.callCoreSecret(ref, command, args, requestId),
                    todoCall: (ref, command, args, requestId) => this.callCoreTodo(ref, command, args, requestId),
                    memoryCall: (ref, command, args, requestId) => this.callCoreMemory(ref, command, args, requestId),
                    kbCall: (ref, command, args, requestId) => this.callCoreKb(ref, command, args, requestId),
                    platform: this.platform,
                    scopeKey: startScopeKey,
                    ...(this.options.hookSocketDir ? { socketDir: this.options.hookSocketDir } : {}),
                    ...(this.options.hookTtlMs ? { ttlMs: this.options.hookTtlMs } : {}),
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
            }
            catch (error) {
                if (server) {
                    await server.close().catch(() => { });
                }
                this.log("warn", `the Claude hooks are off: ${error instanceof Error ? error.message : String(error)}`);
                return null;
            }
            finally {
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
    async hookLaunch(nativeId) {
        const server = await this.ensureHooks();
        if (!server || !this.pluginDir)
            return undefined;
        const ref = cliRef("claude", nativeId);
        return { pluginDir: this.pluginDir, node: this.options.hookNode ?? process.execPath, pipe: server.pipe, token: server.tokenFor(ref) };
    }
    // -- internals: herdr-core ---------------------------------------------------------------
    binaryPath() {
        if (this.options.binary !== undefined)
            return this.options.binary;
        const found = locateHerdrCore(this.options.env ? { env: this.options.env } : {});
        if (!found)
            return null;
        return stageHerdrCoreForRuntime(found, { platform: this.platform, env: this.options.env, ...(this.options.homedir ? { homedir: this.options.homedir } : {}) });
    }
    scopeFor() {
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
    wakeEndpointWaiters() {
        while (this.endpointWaiters.length > 0 && !this.endpointExclusive) {
            const next = this.endpointWaiters.shift();
            next?.();
        }
    }
    async acquireEndpointShared() {
        while (this.endpointExclusive) {
            await new Promise((resolve) => { this.endpointWaiters.push(resolve); });
        }
        this.endpointUsers += 1;
        let released = false;
        return () => {
            if (released)
                return;
            released = true;
            this.endpointUsers = Math.max(0, this.endpointUsers - 1);
            if (this.endpointUsers === 0)
                this.wakeEndpointWaiters();
        };
    }
    async withEndpointExclusive(work) {
        while (this.endpointExclusive || this.endpointUsers > 0) {
            await new Promise((resolve) => { this.endpointWaiters.push(resolve); });
        }
        this.endpointExclusive = true;
        try {
            return await work();
        }
        finally {
            this.endpointExclusive = false;
            this.wakeEndpointWaiters();
        }
    }
    handOverOrphanLockToken(socketKey, token) {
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
    tryAcquireCrossProcessEndpointLock(socket) {
        const key = socket.toLowerCase();
        const existing = this.crossProcessLocks.get(key);
        if (existing) {
            existing.count += 1;
            let released = false;
            return () => {
                if (released)
                    return;
                released = true;
                existing.count -= 1;
                if (existing.count <= 0) {
                    if (this.crossProcessLocks.get(key) === existing)
                        this.crossProcessLocks.delete(key);
                    existing.release();
                    this.maybeCloseDeferredStore();
                }
            };
        }
        if (this.store.isClosed)
            return null;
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
            if (orphaned.size === 0)
                orphanedEndpointLockReleases.delete(orphanKey);
        }
        const token = randomUUID();
        const ok = this.store.tryAcquireEndpointLock(key, process.pid, token, isPidAlive);
        if (!ok)
            return null;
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
                }
                else {
                    this.pendingLockReleases.set(key, token);
                    this.log("warn", `deferred endpoint lock release for ${key} after SQLite failure`);
                }
            }
        };
        const entry = { count: 1, release: rawRelease };
        this.crossProcessLocks.set(key, entry);
        let released = false;
        return () => {
            if (released)
                return;
            released = true;
            entry.count -= 1;
            if (entry.count <= 0) {
                if (this.crossProcessLocks.get(key) === entry)
                    this.crossProcessLocks.delete(key);
                entry.release();
                this.maybeCloseDeferredStore();
            }
        };
    }
    async acquireCrossProcessEndpointLock(socket, waitMs = 2000) {
        const deadline = Date.now() + waitMs;
        while (true) {
            const release = this.tryAcquireCrossProcessEndpointLock(socket);
            if (release)
                return release;
            if (this.detached || Date.now() >= deadline)
                return null;
            await sleep(25);
        }
    }
    getHc(holdsCrossLock = false) {
        if (this.hc)
            return this.hc;
        const scope = this.scopeFor();
        const configured = this.options.hc;
        if (!configured && !scope.binary)
            return null;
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
            }
            else {
                this.hcRegisteredGen = null;
            }
            if (typeof configured === "function")
                this.hc = configured(scope);
            else if (configured)
                this.hc = configured;
            else {
                this.hc = new HerdrCore({
                    binary: scope.binary,
                    session: scope.session,
                    socket: scope.socket,
                    // the host's own environment (on macOS the login shell's), not this process's minimal one
                    ...(this.options.env ? { env: this.options.env } : {}),
                    log: (level, message) => this.log(level, `herdr-core: ${message}`),
                });
            }
            this.hcWired = false;
            return this.hc;
        }
        finally {
            releaseCross?.();
        }
    }
    acquireHcForCleanup() {
        if (this.hc)
            return { hc: this.hc, reason: "ready" };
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
        }
        finally {
            releaseCross();
        }
    }
    dropHc() {
        const hc = this.hc;
        this.hc = null;
        this.hcRegisteredGen = null;
        this.hcGeneration += 1;
        this.hcWired = false;
        this.warming = null;
        this.hcStatus = "starting";
        try {
            hc?.close();
        }
        catch {
            // closing a broken connection
        }
    }
    /** The connected herdr-core client, or an OpFailure with the reason. */
    async requireHc(holdsCrossLock = false) {
        let hc = this.hc;
        if (!hc) {
            const targetEpoch = this.scopeEpoch;
            const targetScopeKey = this.getScopeKey();
            const pendingScope = this.scopeFor();
            if (!this.options.hc && !pendingScope.binary)
                throw new OpFailure("hc_unavailable");
            const releaseCross = holdsCrossLock ? null : await this.acquireCrossProcessEndpointLock(pendingScope.socket, 2000);
            if (!holdsCrossLock && !releaseCross) {
                throw new OpFailure("hc_unavailable", "终端管理器端点正被其他实例占用，请稍后重试");
            }
            try {
                if (this.detached || this.scopeEpoch !== targetEpoch || this.getScopeKey() !== targetScopeKey) {
                    throw new OpFailure("paused", "作用域已切换");
                }
                hc = this.getHc(true);
            }
            finally {
                releaseCross?.();
            }
        }
        if (!hc)
            throw new OpFailure("hc_unavailable");
        try {
            await hc.ensureStarted();
        }
        catch (error) {
            this.hcStatus = "error";
            this.hcError = error instanceof Error ? error.message : String(error);
            const code = hcErrorCode(error);
            throw new OpFailure(code === "unknown" ? "hc_unavailable" : code, CLI_ERROR_TEXT[code === "unknown" ? "hc_unavailable" : code]);
        }
        this.hcStatus = "ready";
        this.hcError = "";
        if (!this.hcWired)
            this.wireHc(hc);
        return hc;
    }
    wireHc(hc) {
        this.hcWired = true;
        const boundGen = this.hcGeneration;
        const boundScope = this.getScopeKey();
        hc.on("snapshot", (snapshot) => {
            if (this.hc !== hc || this.hcGeneration !== boundGen || this.getScopeKey() !== boundScope)
                return;
            this.applyTerminals(snapshot.terminals, boundGen, boundScope);
        });
        hc.on("event", (event) => {
            if (this.hc !== hc || this.hcGeneration !== boundGen || this.getScopeKey() !== boundScope)
                return;
            if (TERMINAL_CHANGES.has(event.type))
                this.scheduleRefresh();
        });
        hc.on("state", (state) => {
            if (this.hc !== hc || this.hcGeneration !== boundGen)
                return;
            if (state.status !== "ready")
                this.cancelTerminalGuards();
            if (state.status === "ready") {
                this.hcStatus = "ready";
                this.hcError = "";
            }
            else if (state.status === "unavailable" || state.status === "incompatible") {
                this.hcStatus = "error";
                this.hcError = state.lastError?.message ?? "";
            }
        });
        void hc.subscribe({ labels: { ...HC_LABELS } }).catch((error) => this.log("warn", `subscribing to terminals failed: ${String(error)}`));
    }
    /** Brings herdr-core up in the background and learns which terminals are ours. */
    warm() {
        this.warming ??= (async () => {
            try {
                await this.requireHc();
                await this.refreshTerminals();
                this.sweepOtherHerdrCores();
            }
            catch (error) {
                this.log("warn", `herdr-core is not ready: ${error instanceof Error ? error.message : String(error)}`);
                this.warming = null;
            }
        })();
        return this.warming;
    }
    scheduleRefresh() {
        if (this.refreshTimer || this.detached)
            return;
        this.refreshTimer = setTimeout(() => {
            this.refreshTimer = null;
            this.track(this.refreshTerminals());
        }, 50);
        this.refreshTimer.unref?.();
    }
    /** A terminal that is not listed yet may still be registering; look again once its grace is over. */
    scheduleGraceCheck(ms) {
        if (this.graceTimer || this.detached)
            return;
        this.graceTimer = setTimeout(() => {
            this.graceTimer = null;
            this.track(this.refreshTerminals());
        }, ms);
        this.graceTimer.unref?.();
    }
    async refreshTerminals() {
        if (this.refreshing) {
            this.refreshAgain = true;
            return;
        }
        this.refreshing = true;
        try {
            do {
                this.refreshAgain = false;
                const hc = this.getHc();
                if (!hc || this.detached)
                    return;
                const expectedGen = this.hcGeneration;
                const expectedScope = this.getScopeKey();
                const list = await hc.list({ labels: { ...HC_LABELS } });
                // Discard stale responses from a dropped or previous-scope HC instance (P1.02).
                if (this.hc !== hc || this.hcGeneration !== expectedGen || this.getScopeKey() !== expectedScope)
                    continue;
                this.applyTerminals(list.terminals, expectedGen, expectedScope);
            } while (this.refreshAgain);
        }
        catch (error) {
            this.log("debug", `listing terminals failed: ${String(error)}`);
        }
        finally {
            this.refreshing = false;
        }
    }
    /** The live nex_bot terminals herdr-core reports: rebuilds the map, notes the ones that ended. */
    applyTerminals(terminals, expectedGen, expectedScope) {
        if (this.detached)
            return;
        const activeScopeKey = this.getScopeKey();
        const activeHcGen = expectedGen ?? this.hcGeneration;
        if (expectedGen !== undefined && expectedGen !== this.hcGeneration)
            return;
        if (expectedScope !== undefined && expectedScope !== activeScopeKey)
            return;
        const live = new Set();
        const now = Date.now();
        const syntheticPidMode = Boolean(this.options.endProcess && !this.options.readProcessCreateTime);
        for (const terminal of terminals) {
            if (terminal.state !== "live")
                continue;
            const labels = terminal.labels ?? {};
            if (labels.nexbot !== "1")
                continue;
            // Ignore terminals explicitly labelled for another scope.
            if (labels["nexbot.scope"] && labels["nexbot.scope"] !== activeScopeKey)
                continue;
            const engine = labels["nexbot.engine"];
            if (!isCliEngine(engine))
                continue;
            live.add(terminal.address);
            const known = this.terminals.get(terminal.address);
            const labelLaunchId = typeof labels["nexbot.launchId"] === "string" && labels["nexbot.launchId"] ? labels["nexbot.launchId"] : null;
            const prov = labelLaunchId ? this.store.provenanceByLaunchId(labelLaunchId) : null;
            // Strictly require complete, backfilled, open launch provenance matching scope, launchId, address, pid, and creation identity (P1.06).
            const provenLaunched = prov &&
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
            const reusableKnown = known &&
                known.hcGeneration === activeHcGen &&
                (provenLaunched
                    ? known.launchId === provenLaunched.launchId && known.scopeKey === activeScopeKey
                    : !known.launchId && known.scopeKey === null && known.engine === engine && known.pid === (terminal.pid ?? null))
                ? known
                : undefined;
            let nativeId = labels["nexbot.native"] ?? null;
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
            const info = {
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
                ...(reusableKnown?.usedAt ? { usedAt: reusableKnown.usedAt } : {}),
                ...(labels[RELAY_LABEL] ? { relay: labels[RELAY_LABEL] } : {}),
            };
            this.lostTerminals.delete(terminal.address);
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
            if (live.has(address))
                continue;
            if (!info.seen && now - info.registeredAt < REGISTER_GRACE_MS) {
                this.scheduleGraceCheck(REGISTER_GRACE_MS - (now - info.registeredAt) + 50);
                continue;
            }
            this.rememberLostTerminal(info);
            this.terminals.delete(address);
            if (info.launchId) {
                this.finalizeVanishedProvenance(address, info.launchId, activeScopeKey);
            }
        }
        // Only close DB provenance rows belonging to THIS active scope AFTER verifying tree exit (P1.01 / P1.02).
        // Even if another launch reused `prov.address`, verify the superseded `prov.launchId` independently.
        for (const prov of this.store.openProvenanceForScope(activeScopeKey)) {
            if (!prov.address)
                continue;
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
    async confirmVanishedTreeExited(pid, expectedCreateTime) {
        if (this.options.verifyProcessTreeExited) {
            if (!pid || !Number.isInteger(pid) || pid <= 1)
                return "alive_or_unverified";
            return this.options.verifyProcessTreeExited(pid, expectedCreateTime).catch(() => "alive_or_unverified");
        }
        // Pure FakeHc test seam with synthetic PIDs and no OS createTime reader has no real OS process table.
        if (this.options.endProcess && !this.options.readProcessCreateTime)
            return "exited";
        if (!pid || !Number.isInteger(pid) || pid <= 1)
            return "alive_or_unverified";
        return verifyProcessTreeExited(pid, { platform: this.platform, expectedCreateTime }).catch(() => "alive_or_unverified");
    }
    async confirmAndFinalizeVanished(address, launchId, scopeKey, exitCode) {
        if (!launchId || this.store.isClosed)
            return "exited";
        const prov = this.store.provenanceByLaunchId(launchId);
        if (!prov || prov.endedAt !== null || prov.scopeKey !== scopeKey)
            return "exited";
        const state = await this.confirmVanishedTreeExited(prov.pid, prov.processCreateTime);
        if (state === "exited" && !this.store.isClosed) {
            this.store.endTerminal(address, exitCode ?? null, { launchId, scopeKey });
        }
        return state;
    }
    finalizeVanishedProvenance(address, launchId, scopeKey, exitCode) {
        const prov = this.store.isClosed ? null : this.store.provenanceByLaunchId(launchId);
        if (!prov || prov.endedAt !== null || prov.scopeKey !== scopeKey)
            return;
        if (this.options.endProcess && !this.options.readProcessCreateTime && !this.options.verifyProcessTreeExited) {
            this.store.endTerminal(address, exitCode ?? null, { launchId, scopeKey });
            return;
        }
        this.track(this.confirmAndFinalizeVanished(address, launchId, scopeKey, exitCode));
    }
    /** Writable / managed terminals verified as launched by THIS authenticated scope (P1.06). */
    nexbotTerminals() {
        const map = new Map();
        for (const info of this.terminals.values()) {
            if (!info.provenOwned)
                continue;
            if (info.nativeId) {
                try {
                    map.set(cliRef(info.engine, info.nativeId), info.address);
                }
                catch {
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
    observedTerminals() {
        const map = new Map();
        for (const info of this.terminals.values()) {
            if (info.nativeId) {
                try {
                    map.set(cliRef(info.engine, info.nativeId), info.address);
                }
                catch {
                    // ignore
                }
            }
            if (info.provisionalRef) {
                map.set(info.provisionalRef, info.address);
            }
        }
        return map;
    }
    addressFor(ref) {
        return this.nexbotTerminals().get(ref) ?? null;
    }
    rememberLostTerminal(owner) {
        if (!owner.nativeId || owner.teamRun || this.streams.hasWriter(owner.address) ||
            (owner.engine !== "codex" && owner.engine !== "claude"))
            return;
        const ref = cliRef(owner.engine, owner.nativeId);
        const row = this.discovery.get(ref);
        if (!row || row.archived || row.state === "waiting" || row.waitingFor || this.hooks?.pendingFor(ref) ||
            this.screens.hasPendingFor(ref) || this.codexQuestions.hasPendingFor(ref))
            return;
        const at = Date.now();
        for (const [key, lost] of this.lostTerminals) {
            if (at - lost.at > 60_000 || (lost.owner.nativeId === owner.nativeId && lost.owner.engine === owner.engine))
                this.lostTerminals.delete(key);
        }
        this.lostTerminals.set(owner.address, { owner, at });
    }
    observedAddressFor(ref) {
        return this.observedTerminals().get(ref) ?? null;
    }
    /** Resolves a terminal's accountId strictly from current in-memory info or scoped `launch_provenance` (never unscoped `terminals`, P1.02). */
    accountIdForTerminal(address, ref) {
        const info = this.terminals.get(address);
        if (info?.accountId)
            return info.accountId;
        if (!this.store.isClosed) {
            const prov = info?.launchId
                ? this.store.provenanceByLaunchId(info.launchId)
                : this.store.provenanceByAddress(address, this.getScopeKey());
            if (prov?.accountId)
                return prov.accountId;
        }
        return ref ? this.store.getSessionAccount(ref) : null;
    }
    terminalEnded(address, exitCode, launchId, scopeKey, expectedScopeEpoch, expectedHcGen) {
        const effectiveScopeKey = scopeKey ?? this.getScopeKey();
        const sameEpoch = expectedScopeEpoch === undefined || expectedScopeEpoch === this.scopeEpoch;
        const sameGen = expectedHcGen === undefined || expectedHcGen === this.hcGeneration;
        const info = sameEpoch && sameGen ? this.terminals.get(address) : undefined;
        const targetLaunchId = launchId ?? info?.launchId ?? null;
        if (!this.store.isClosed) {
            this.store.endTerminal(address, exitCode ?? null, { launchId: targetLaunchId, scopeKey: effectiveScopeKey });
        }
        // Only delete from the live map when the entry still belongs to the exact same launch, HC generation, and scope epoch (P1.02).
        if (sameEpoch && sameGen && info && (!targetLaunchId || info.launchId === targetLaunchId)) {
            if (exitCode)
                this.rememberLostTerminal(info);
            else
                this.lostTerminals.delete(address);
            this.terminals.delete(address);
            this.discovery.reapply({ flush: true });
            this.scheduleRefresh();
        }
    }
    // -- internals: Codex session matching (plan 3.5) -------------------------------------------
    tryClaims() {
        if (this.pending.length === 0)
            return;
        const now = Date.now();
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
                if (mapped.has(ref) || claim.known.has(ref))
                    return false;
                if (row.liveIn === "desktop" || row.liveIn === "nexbot")
                    return false;
                if (row.lastActivityAt < claim.launchedAt - 2000)
                    return false;
                return normalizeDir(row.cwd, this.platform) === cwd;
            })
                .sort((a, b) => a.lastActivityAt - b.lastActivityAt);
            const chosen = candidates[0];
            if (!chosen)
                continue;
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
        if (changed)
            this.discovery.reapply({ flush: true });
    }
    removePending(claim, ref) {
        const index = this.pending.indexOf(claim);
        if (index >= 0)
            this.pending.splice(index, 1);
        claim.waiter?.(ref);
    }
    waitClaim(claim, ms) {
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
    closeWatch(watch) {
        // close() invalidates unfinished reads; that generation bump isn't a transcript rewind.
        const epoch = this.watchEpoch(watch.ref);
        const previous = this.transcriptEpochs.get(watch.ref);
        const file = watch.starting ? previous?.file : watch.reader?.checkpoint;
        this.transcriptEpochs.delete(watch.ref);
        this.transcriptEpochs.set(watch.ref, { epoch, file, persisted: watch.app?.diff.checkpoint });
        if (this.transcriptEpochs.size > MAX_SESSIONS)
            this.transcriptEpochs.delete(this.transcriptEpochs.keys().next().value);
        watch.subscription++;
        watch.compact?.index.close();
        watch.compact = undefined;
        watch.reader?.close();
        if (watch.app?.timer)
            clearInterval(watch.app.timer);
        watch.app?.close?.();
        watch.app = undefined;
    }
    closeWatches() {
        for (const watch of this.watches.values())
            this.closeWatch(watch);
        this.watches.clear();
    }
    sendItems(ref, items, options = {}) {
        if (!this.link_)
            return;
        const messages = [];
        let batch = [];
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
        if (batch.length > 0 || options.reset)
            messages.push(batch);
        while (messages.length * MAX_ITEMS_PER_MESSAGE < (options.removeIds?.length ?? 0))
            messages.push([]);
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
    async resetWatch(watch, page, epoch, subscription = watch.subscription) {
        const current = () => this.watches.get(watch.ref) === watch && watch.subscription === subscription && this.watchEpoch(watch.ref) === epoch;
        if (!current())
            return;
        if (watch.view !== "conversation")
            this.sendItems(watch.ref, page.items, { epoch, reset: true, more: page.more });
        if (!watch.view)
            return;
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
        if (!current() || watch.compact !== compact)
            return;
        const snapshot = compact.index.snapshot();
        this.sendItems(watch.ref, snapshot.items, { view: "conversation", epoch, reset: true, more: snapshot.more });
    }
    /** Serialize updates behind the initial projection (including long backward
     * reads). An old generation/closed subscription must never publish into a new one. */
    updateConversation(watch, update) {
        const compact = watch.compact;
        if (!compact)
            return Promise.resolve();
        const current = () => this.watches.get(watch.ref) === watch && watch.compact === compact && this.watchEpoch(watch.ref) === compact.epoch;
        const run = compact.ready.then(async () => {
            if (!current())
                return;
            const delta = await update(compact.index);
            if (current())
                this.sendItems(watch.ref, delta.items, { view: "conversation", epoch: compact.epoch, removeIds: delta.removeIds });
        });
        compact.ready = run.catch(() => { });
        return run;
    }
    /** Poll once for both views. The legacy stream still uses exactly its raw
     * PAGE_SIZE window; the local turn index can seek further behind that page. */
    async startAppWatch(watch, source) {
        const hasOverlays = watch.engine === "agy" || watch.engine === "zcode";
        const previous = this.transcriptEpochs.get(watch.ref);
        const checkpoint = previous?.epoch === watch.initialEpoch ? previous.persisted : undefined;
        let marker, polling;
        const state = {
            ...chatPages(source), timer: null, diff: new SessionStreamDiff({ hasOverlays, initialEpoch: watch.initialEpoch, checkpoint }),
            poll: () => polling ??= refresh().finally(() => { polling = undefined; }),
        };
        const current = () => watch.app === state && this.watches.get(watch.ref) === watch;
        const refresh = async () => {
            const subscription = watch.subscription;
            const next = await source.db.marker(source.chat.threadId);
            if (!current() || marker === next)
                return;
            const page = await state.page({ limit: PAGE_SIZE });
            if (!current())
                return;
            state.latest = page;
            const update = state.diff.advance(page.items, page.more);
            if (update?.reset && watch.compact?.epoch !== update.epoch) {
                await this.resetWatch(watch, page, update.epoch, subscription);
            }
            else {
                if (update && watch.view !== "conversation" && watch.subscription === subscription)
                    this.sendItems(watch.ref, update.items, update);
                if (watch.compact)
                    await this.updateConversation(watch, index => index.refresh(page));
            }
            marker = next;
        };
        watch.app = state;
        const starting = state.poll();
        watch.starting = starting;
        try {
            await starting;
            if (!current())
                return;
            state.timer = setInterval(() => {
                if (!polling)
                    this.track(state.poll().catch(error => this.log("debug", `reading the App chat failed: ${String(error)}`)));
            }, this.options.readerPollMs ?? 1000);
            state.timer.unref?.();
        }
        catch (error) {
            if (current()) {
                state.close?.();
                watch.app = undefined;
                watch.compact?.index.close();
                watch.compact = undefined;
            }
            throw error;
        }
        finally {
            watch.starting = undefined;
        }
    }
    watchSourceFor(ref, row) {
        return this.driver(row.engine)?.watchSource?.(ref, row) ?? null;
    }
    async startWatch(watch) {
        if (watch.reader || watch.app || this.watches.get(watch.ref) !== watch)
            return;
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
            if (source)
                await this.startAppWatch(watch, source);
            return;
        }
        const current = () => this.watches.get(watch.ref) === watch && watch.reader === reader;
        const reader = new TranscriptReader({
            path: file,
            engine: watch.engine,
            initialEpoch: watch.initialEpoch,
            onItems: (items, epoch) => {
                if (!current())
                    return;
                if (watch.view !== "conversation")
                    this.sendItems(watch.ref, items, { epoch });
                const compact = watch.compact;
                if (compact?.epoch !== epoch)
                    return;
                // A single disk append can require many 200-item raw wire frames.
                // Project it once, including any final tool results in the same burst.
                if (compact.pending)
                    compact.pending.push(...items);
                else {
                    compact.pending = items;
                    this.track(this.updateConversation(watch, index => {
                        const batch = compact.pending;
                        compact.pending = undefined;
                        return index.append(batch);
                    }));
                }
            },
            onReset: (page, epoch) => { if (current())
                this.track(this.resetWatch(watch, page, epoch)); },
            ...(this.options.readerPollMs === undefined ? {} : { pollMs: this.options.readerPollMs }),
        });
        watch.reader = reader;
        const previous = this.transcriptEpochs.get(watch.ref);
        const starting = reader.start(previous?.epoch === watch.initialEpoch ? previous.file : undefined);
        watch.starting = starting;
        let page;
        try {
            page = await starting;
        }
        catch (error) {
            reader.close();
            watch.reader = null;
            throw error;
        }
        finally {
            watch.starting = undefined;
        }
        if (current())
            await this.resetWatch(watch, page, reader.epoch, subscription);
    }
    async startWaitingWatches() {
        for (const watch of Array.from(this.watches.values())) {
            if (!watch.reader && !watch.app)
                await this.startWatch(watch).catch((error) => this.log("warn", `watch failed: ${String(error)}`));
        }
    }
    // -- internals: operations --------------------------------------------------------------------
    async runOp(message) {
        const { opId } = message;
        const running = this.inflight.get(opId);
        if (running) {
            this.sendReply(opId, await running);
            return;
        }
        // A reconnect can assign another op id before the first durable receipt exists.
        const send = message.op === "send" ? message.args : undefined;
        const key = send?.clientMessageId && send.ref.startsWith("codex:") ? JSON.stringify([send.ref, send.clientMessageId]) : undefined;
        const previous = key ? this.codexSends.get(key) : undefined;
        const work = this.execute(message, previous);
        if (key && send && !previous)
            this.codexSends.set(key, { text: send.text, reply: work });
        this.inflight.set(opId, work);
        this.options.onActivityChange?.();
        try {
            this.sendReply(opId, await work);
        }
        finally {
            this.inflight.delete(opId);
            if (key && this.codexSends.get(key)?.reply === work)
                this.codexSends.delete(key);
            this.options.onActivityChange?.();
        }
    }
    async execute(message, active) {
        const { opId, op } = message;
        const mutating = CLI_OP_MUTATING.has(op);
        const sendArgs = op === "send" ? message.args : undefined;
        if (mutating) {
            const entry = this.store.beginOp(opId, op);
            if (entry.state === "done")
                return entry.reply;
            if (entry.state === "running")
                return { ok: false, error: { code: "unknown", message: CLI_ERROR_TEXT.unknown } };
        }
        if (sendArgs?.clientMessageId) {
            const previous = this.store.clientMessage(sendArgs.ref, sendArgs.clientMessageId, sendArgs.text)
                ?? (active && (active.text === sendArgs.text ? await active.reply : { ok: false, error: { code: "conflict" } }));
            if (previous) {
                if (mutating && !this.store.isClosed)
                    this.store.finishOp(opId, previous);
                return previous;
            }
        }
        let reply;
        let keepRunningInStore = false;
        const trackStoreSettlement = mutating && (op === "start" || op === "continue");
        let handedOffToLateTask = false;
        if (trackStoreSettlement)
            this.pendingLaunchSettlements += 1;
        try {
            const budget = Math.max(1000, Math.min(message.deadlineMs, CLI_OP_TIMEOUT_MS[op]) - 300);
            const work = this.perform(message, budget);
            try {
                const result = await withDeadline(work, budget);
                const checked = parseCliOpResult(op, result);
                if (!checked)
                    throw new OpFailure("unknown", "the device produced an unusable result");
                reply = { ok: true, result: checked };
                if (JSON.stringify(reply).length > (op === "file" ? FILE_REPLY_LIMIT : REPLY_RESULT_LIMIT))
                    reply = { ok: false, error: { code: "too_large", message: CLI_ERROR_TEXT.too_large } };
            }
            catch (error) {
                if (error instanceof DeadlineError && mutating && op === "start") {
                    // Keep `start` running in the local store so its real outcome is persisted and pushed once it finishes.
                    keepRunningInStore = true;
                    handedOffToLateTask = trackStoreSettlement;
                    this.lateInflight.add(opId);
                    this.options.onActivityChange?.();
                    const lateTask = work.then((res) => {
                        const checked = parseCliOpResult(op, res);
                        return checked
                            ? { ok: true, result: checked }
                            : { ok: false, error: { code: "unknown", message: "the device produced an unusable result" } };
                    }, (err) => ({ ok: false, error: this.failure(err) })).then((late) => {
                        // Remove from `lateInflight` BEFORE `sendReply` so if offline right now, the real final outcome
                        // IS cached in `pendingReplies` for delivery on next reconnect (S1.08).
                        this.lateInflight.delete(opId);
                        try {
                            if (!this.store.isClosed) {
                                this.store.finishOp(opId, late);
                            }
                            if (!this.detached) {
                                this.sendReply(opId, late);
                            }
                        }
                        catch (err) {
                            this.log("debug", `late start settlement failed: ${String(err)}`);
                        }
                    }, () => undefined).finally(() => {
                        this.lateInflight.delete(opId);
                        if (!this.detached)
                            this.options.onActivityChange?.();
                        if (handedOffToLateTask) {
                            this.pendingLaunchSettlements -= 1;
                            this.maybeCloseDeferredStore();
                        }
                    });
                    this.track(lateTask);
                }
                else {
                    // Prevent unhandled rejection if `work` rejects after DeadlineError for non-start ops.
                    void work.then(() => undefined, () => undefined);
                }
                reply = { ok: false, error: this.failure(error) };
                if (!(error instanceof OpFailure) && !(error instanceof DeadlineError))
                    this.log("warn", `${op} failed: ${error instanceof Error ? error.message : String(error)}`);
            }
            if (sendArgs?.clientMessageId && (reply.ok || reply.error?.code === "unknown") && !this.store.isClosed) {
                this.store.rememberClientMessage(sendArgs.ref, sendArgs.clientMessageId, sendArgs.text, reply);
            }
            if (mutating && !keepRunningInStore && !this.store.isClosed)
                this.store.finishOp(opId, reply);
            return reply;
        }
        finally {
            if (trackStoreSettlement && !handedOffToLateTask) {
                this.pendingLaunchSettlements -= 1;
                this.maybeCloseDeferredStore();
            }
        }
    }
    failure(error) {
        if (error instanceof OpFailure || error instanceof AgyError || error instanceof ZcodeError || error instanceof FileReadError)
            return { code: error.code, message: clipUnits(error.message, CLI_LIMITS.message) };
        if (error instanceof DeadlineError)
            return { code: "unknown", message: CLI_ERROR_TEXT.unknown };
        if (error instanceof LaunchError) {
            const code = error.kind === "invalid_cwd" ? "cwd_missing" : error.kind === "cli_not_found" ? "cli_missing" : "invalid";
            return { code, message: CLI_ERROR_TEXT[code] };
        }
        if (error instanceof InboxError || error instanceof DaemonError)
            return { code: error.code, message: error.message.slice(0, 200) };
        const code = hcErrorCode(error);
        return { code, message: CLI_ERROR_TEXT[code] };
    }
    async perform(message, budget) {
        const args = message.args;
        // Waiting in the per-session lane consumes the original operation's budget.
        const deadline = Date.now() + budget;
        if (USER_OPS.has(message.op))
            this.touch(args.ref);
        switch (message.op) {
            case "read":
                return this.opRead(args);
            case "history_image":
                return this.opHistoryImage(args);
            case "watch":
                return this.opWatch(args);
            case "unwatch":
                return this.opUnwatch(args);
            case "start":
                return this.opStart(args, budget);
            case "continue":
                return this.exclusive(args.ref, () => this.opContinue(args, budget));
            case "send":
                return this.exclusive(message.args.ref, async () => {
                    const { ref, regenerateFrom } = message.args;
                    if (Date.now() >= deadline)
                        throw new OpFailure("unknown");
                    if (!regenerateFrom)
                        return this.opSend(message.args, deadline);
                    // Raw terminal input bypasses the per-ref operation lock.
                    const address = this.addressFor(ref);
                    if (address && this.streams.hasWriter(address))
                        throw new OpFailure("busy");
                    this.regenerating.add(ref);
                    try {
                        return await this.opRegenerate(message.args, regenerateFrom, Date.now() + budget);
                    }
                    finally {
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
                return this.opAnswer(args, budget);
            case "dispatch_checks":
                return dispatchChecks(this.session(message.args.ref).cwd, message.args.items, { env: this.options.env });
            case "git":
                return this.opGit(args);
            case "search":
                return this.opSearch(args, budget);
            case "attach":
                return this.opAttach(args, budget);
            case "skills": {
                const query = args;
                const session = query.ref ? this.session(query.ref) : undefined;
                const cwd = session?.cwd || query.cwd || this.options.homedir || os.homedir();
                const skills = await this.driver(query.engine)?.skills?.(session, cwd);
                if (!skills)
                    throw new OpFailure("invalid", "此工具不支持选择技能");
                return skills;
            }
            case "models": {
                const query = args;
                const engine = query.engine;
                const deadlineAt = Date.now() + budget;
                if (query.accountId && (!isCliAccountEngine(engine) || !this.accounts.resolveById(query.accountId, engine))) {
                    throw new OpFailure("not_found", "账号不存在");
                }
                const custom = this.driver(engine)?.models;
                if (custom)
                    return custom(query.accountId, deadlineAt);
                const resolved = query.accountId ? this.accounts.resolveById(query.accountId, engine) : this.accounts.resolveById(undefined, engine);
                const env = { ...(this.options.env ?? process.env), ...(resolved ? this.accounts.processEnv(resolved, this.options.env) : {}) };
                return cliModels(engine, { platform: this.platform, env, ...(this.options.homedir ? { homedir: this.options.homedir } : {}) });
            }
            case "dirs":
                return listDirs(args.path, { platform: this.platform, ...(this.options.homedir ? { homedir: this.options.homedir } : {}) });
            case "branches":
                return this.git.branches(args.cwd);
            case "archive":
                return this.exclusive(args.ref, () => this.opArchive(args));
            case "delete":
                return this.exclusive(args.ref, () => this.opDelete(args));
            case "file": {
                const query = args;
                const row = this.session(query.ref);
                return readDeviceFile(query.path, { cwd: row.cwd, root: query.root, maxBytes: query.maxBytes, platform: this.platform, homedir: this.options.homedir });
            }
            case "probe":
                return { capability: await this.reprobe() };
            case "harness_status":
                return this.opHarnessStatus(args.refresh === true);
            case "harness_install":
                return this.opHarnessInstall(args.engine, budget);
            case "harness_upgrade":
                return this.opHarnessUpgrade(args.engine, Date.now() + budget);
            case "account_upsert": {
                try {
                    const account = await this.accounts.upsert(args, {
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
                }
                catch (error) {
                    if (error instanceof AccountConfigError)
                        throw new OpFailure(error.code, error.message);
                    throw error;
                }
            }
            case "account_remove": {
                try {
                    const targetId = args.id;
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
                    return { ok: true };
                }
                catch (error) {
                    if (error instanceof AccountConfigError)
                        throw new OpFailure(error.code, error.message);
                    throw error;
                }
            }
            case "account_set_default": {
                try {
                    await this.accounts.setDefault(args.id);
                    return { ok: true };
                }
                catch (error) {
                    if (error instanceof AccountConfigError)
                        throw new OpFailure(error.code, error.message);
                    throw error;
                }
            }
            case "account_probe": {
                const q = args;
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
                    const input = args;
                    if (input.accountId && this.accounts.resolveById(input.accountId, "agy")) {
                        this.assertAccountIdle(input.accountId, "该 Antigravity 账号仍有正在运行的会话，请先停止后再登录");
                    }
                    const flow = await this.accountAuth.start(input);
                    return { flow };
                }
                catch (error) {
                    if (error instanceof OpFailure)
                        throw error;
                    throw new OpFailure("invalid", error instanceof Error ? error.message : "无法启动登录");
                }
            }
            case "auth_submit": {
                try {
                    const flow = await this.accountAuth.submit(args);
                    return { flow };
                }
                catch (error) {
                    throw new OpFailure("invalid", error instanceof Error ? error.message : "提交失败");
                }
            }
            case "auth_cancel": {
                await this.accountAuth.cancel(args.flowId, "cancelled");
                return { ok: true };
            }
            case "stop_session": {
                const q = args;
                const parsed = parseCliRef(q.ref);
                if (!parsed)
                    throw new OpFailure("invalid");
                return this.exclusive(q.ref, async () => {
                    const row = this.discovery.get(q.ref);
                    const externalRunning = row && row.liveIn !== "nexbot" && row.sendVia !== "acp" && row.state !== "stopped";
                    if (externalRunning)
                        throw new OpFailure("conflict", "该会话正在外部终端运行，请先在外部结束");
                    if (row && (row.state === "running" || row.state === "waiting") && !q.force) {
                        throw new OpFailure("busy", "session_busy");
                    }
                    if (parsed.engine === "agy") {
                        const stopped = await this.agy.stopSession(parsed.nativeId);
                        if (!stopped && row && row.state !== "stopped") {
                            throw new OpFailure("unknown", "无法结束 Antigravity 会话");
                        }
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
                        }
                        catch {
                            throw new OpFailure("unknown", "无法查询旧终端状态");
                        }
                    }
                    else if (!row || (row.state !== "stopped" && row.liveIn === "nexbot")) {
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
                            if (!prov)
                                throw new OpFailure("unknown", "未找到该待认领终端的启动记录，无法确认已停止");
                        }
                        await this.verifyOpenProvenancesForSession({
                            scopeKey,
                            engine: parsed.engine,
                            nativeId: parsed.nativeId,
                            ref: q.ref,
                            preRefreshLaunchId,
                            preRefreshAddress,
                        });
                        return { stopped: true };
                    }
                    if (!hc)
                        throw new OpFailure("hc_unavailable", "终端管理器不可用");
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
                        return { stopped: true };
                    }
                    if (ended.outcome === "skipped") {
                        throw new OpFailure("conflict", "无法核实该终端归属（旧版或非本实例启动），已跳过停止");
                    }
                    if (ended.outcome === "failed" || ended.outcome === "unverified") {
                        throw new OpFailure("unknown", ended.detail || "无法结束或核实旧终端进程退出");
                    }
                    let finalState = "unknown";
                    const deadline = Date.now() + 2500;
                    while (Date.now() < deadline) {
                        try {
                            const after = await hc.get(address);
                            if (after.state !== "live") {
                                finalState = "exited";
                                break;
                            }
                            finalState = "live";
                        }
                        catch (err) {
                            const code = hcErrorCode(err);
                            if (code === "stopped" || code === "not_found") {
                                finalState = "gone";
                                break;
                            }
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
    async verifyOpenProvenancesForSession(input) {
        if (this.store.isClosed)
            return;
        const openMatches = [];
        if (input.preRefreshLaunchId && input.preRefreshLaunchId !== input.excludeLaunchId) {
            const byLaunch = this.store.provenanceByLaunchId(input.preRefreshLaunchId);
            if (byLaunch && byLaunch.endedAt === null && byLaunch.scopeKey === input.scopeKey && byLaunch.originSource === "launched") {
                openMatches.push(byLaunch);
            }
        }
        for (const prov of this.store.openProvenanceForScope(input.scopeKey)) {
            if (prov.originSource !== "launched")
                continue;
            if (prov.launchId === input.excludeLaunchId)
                continue;
            if (openMatches.some((m) => m.launchId === prov.launchId))
                continue;
            const sameSession = (prov.engine === input.engine && prov.nativeId === input.nativeId) ||
                prov.provisionalRef === input.ref ||
                (input.preRefreshAddress !== null && prov.address === input.preRefreshAddress) ||
                (input.observedAddress !== undefined && input.observedAddress !== null && prov.address === input.observedAddress);
            if (sameSession)
                openMatches.push(prov);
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
            }
        }
    }
    scopeRefKey(ref, epoch = this.scopeEpoch) {
        return `${epoch}:${ref}`;
    }
    async exclusive(ref, work, interrupt = false, explicitEpoch) {
        const key = this.scopeRefKey(ref, explicitEpoch ?? this.scopeEpoch);
        if (!interrupt && this.compactions.has(key))
            throw new OpFailure("busy");
        if (interrupt)
            this.compactions.get(key)?.abort();
        const lane = this.sessionLanes.get(key) ?? { active: null, queue: [] };
        this.sessionLanes.set(key, lane);
        const controller = new AbortController();
        const promise = new Promise((resolve, reject) => {
            const operation = {
                controller,
                work,
                resolve: resolve,
                reject,
            };
            if (interrupt) {
                lane.active?.controller.abort();
                lane.queue.unshift(operation);
            }
            else {
                lane.queue.push(operation);
            }
            this.drainSessionLane(key, lane);
        });
        return promise;
    }
    drainSessionLane(key, lane) {
        if (lane.active)
            return;
        const operation = lane.queue.shift();
        if (!operation) {
            this.sessionLanes.delete(key);
            return;
        }
        lane.active = operation;
        this.busyRefs.add(key);
        let release;
        const done = new Promise((r) => { release = r; });
        this.busyPromises.set(key, done);
        this.sessionSignals.set(key, operation.controller.signal);
        void Promise.resolve()
            .then(operation.work)
            .then(operation.resolve, operation.reject)
            .finally(() => {
            if (lane.active === operation)
                lane.active = null;
            this.busyRefs.delete(key);
            if (this.busyPromises.get(key) === done)
                this.busyPromises.delete(key);
            release();
            if (this.sessionSignals.get(key) === operation.controller.signal)
                this.sessionSignals.delete(key);
            this.drainSessionLane(key, lane);
        });
    }
    sessionSignal(ref, explicitEpoch) {
        return this.sessionSignals.get(this.scopeRefKey(ref, explicitEpoch ?? this.scopeEpoch));
    }
    throwIfSessionAborted(ref, explicitEpoch) {
        if (this.sessionSignal(ref, explicitEpoch)?.aborted)
            throw new OpFailure("busy");
    }
    session(ref) {
        const row = this.discovery.get(ref);
        if (!row)
            throw new OpFailure("not_found");
        return row;
    }
    /** Releases local watches and idle NexBot-managed terminals before a native archive/delete,
     * and refuses when an active turn or external interactive session would be disrupted. */
    async prepareSessionMutation(ref, row, mode) {
        if (mode === "restore")
            return;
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
        if (mode === "delete")
            this.transcriptEpochs.delete(ref);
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
    armHousekeeping() {
        if (this.housekeepingTimer || this.detached)
            return;
        if (!(this.options.housekeeping ?? this.options.hc === undefined))
            return;
        const run = () => this.track(this.runHousekeeping());
        const first = setTimeout(run, 60_000);
        first.unref?.();
        this.housekeepingTimer = setInterval(run, 24 * 60 * 60_000);
        this.housekeepingTimer.unref?.();
    }
    async runHousekeeping() {
        if (this.detached)
            return;
        const attachments = await cleanTempAttachments();
        const rows = this.discovery.snapshot().map((row) => ({ cwd: row.cwd, state: row.state, lastActivityAt: row.lastActivityAt, ...(row.archived ? { archived: true } : {}) }));
        const trees = await pruneWorktrees({ rows, platform: this.platform, ...(this.options.env ? { env: this.options.env } : {}) });
        if (attachments.length || trees.removed.length) {
            this.log("info", `housekeeping removed ${attachments.length} attachment copies and ${trees.removed.length} worktrees`);
        }
    }
    // -- internals: idle hibernation --------------------------------------------------------
    /** Someone is using this session now: its terminal is not idle. */
    touch(ref) {
        if (typeof ref !== "string")
            return;
        const address = this.addressFor(ref);
        const info = address ? this.terminals.get(address) : undefined;
        if (info)
            info.usedAt = Date.now();
    }
    armHibernation() {
        if (this.hibernateTimer || this.detached || this.options.hibernate === false)
            return;
        const every = Math.max(1000, this.options.hibernate?.sweepMs ?? HIBERNATE_SWEEP_MS);
        this.hibernateTimer = setInterval(() => this.track(this.sweepIdleSessions()), every);
        this.hibernateTimer.unref?.();
    }
    /** Ends the CLI of NexBot terminals nobody needs: idle for `idleMs`, a worker whose collaboration
     * Core reports closed (after `minIdleMs`), or the longest-idle ones above `maxLive`. Each UI resumes
     * a stopped session with `continue` before it sends, so the next message brings it back. Never touched:
     * a turn that runs or waits for an answer, a terminal someone watches, an op in flight, the lead of an
     * open collaboration, and a worker of an open one. */
    async sweepIdleSessions(now = Date.now()) {
        const config = this.options.hibernate;
        if (config === false || this.detached || this.sweepingIdle)
            return [];
        const idleMs = config?.idleMs ?? HIBERNATE_IDLE_MS;
        const minIdleMs = config?.minIdleMs ?? HIBERNATE_MIN_IDLE_MS;
        const maxLive = config?.maxLive ?? HIBERNATE_MAX_LIVE;
        const hc = this.getHc();
        if (!hc || hc.state().status !== "ready")
            return [];
        // Pin scope, epoch, HC instance, and HC generation for the entire sweep (R5.02).
        const sweepScopeKey = this.getScopeKey();
        const sweepScopeEpoch = this.scopeEpoch;
        const sweepHc = hc;
        const sweepHcGen = this.hcGeneration;
        const stillSameSweep = () => !this.detached &&
            this.scopeEpoch === sweepScopeEpoch &&
            this.getScopeKey() === sweepScopeKey &&
            this.hc === sweepHc &&
            this.hcGeneration === sweepHcGen;
        this.sweepingIdle = true;
        const ended = [];
        try {
            const viewed = new Set(this.streams.addresses());
            const live = [...this.terminals.values()].filter((info) => info.seen && info.provenOwned && info.launchId);
            const candidates = [];
            for (const info of live) {
                if (!info.nativeId || !info.launchId || viewed.has(info.address))
                    continue;
                let ref;
                try {
                    ref = cliRef(info.engine, info.nativeId);
                }
                catch {
                    continue;
                }
                const row = this.discovery.get(ref);
                if (!row || row.state !== "idle" || this.busyRefs.has(this.scopeRefKey(ref, sweepScopeEpoch)) || this.activeLeadRefs.has(ref))
                    continue;
                let threshold = idleMs;
                if (info.teamRun) {
                    // an older Core does not say which runs are open: keep its workers
                    if (!this.activeTeamRuns || this.activeTeamRuns.has(info.teamRun))
                        continue;
                    threshold = minIdleMs;
                }
                const idleFor = now - Math.max(info.usedAt ?? info.registeredAt, row.lastActivityAt || 0);
                if (idleFor < minIdleMs)
                    continue;
                candidates.push({ ref, address: info.address, launchId: info.launchId, threshold, idleFor, due: idleFor >= threshold });
            }
            const victims = candidates.filter((candidate) => candidate.due);
            const excess = live.length - victims.length - maxLive;
            if (excess > 0) {
                victims.push(...candidates.filter((candidate) => !candidate.due).sort((a, b) => b.idleFor - a.idleFor).slice(0, excess));
            }
            for (const victim of victims) {
                if (!stillSameSweep())
                    break;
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
                    if (ok)
                        ended.push(victim.ref);
                }
                catch (error) {
                    if (!(error instanceof OpFailure && error.code === "busy"))
                        this.log("warn", `hibernating ${victim.ref} failed: ${String(error)}`);
                }
            }
        }
        finally {
            this.sweepingIdle = false;
        }
        return ended;
    }
    /** Ends one idle terminal's CLI and its children; the transcript stays for `continue`. */
    hibernate(ref, address, ctx) {
        return this.exclusive(ref, async () => {
            // Re-verify exact sweep scope, epoch, HC instance/gen, launchId, idle threshold & exemptions inside exclusive lock (R5.02).
            if (this.detached ||
                this.scopeEpoch !== ctx.scopeEpoch ||
                this.getScopeKey() !== ctx.scopeKey ||
                this.hc !== ctx.hc ||
                this.hcGeneration !== ctx.hcGeneration) {
                return false;
            }
            const info = this.terminals.get(address);
            if (!info ||
                !info.provenOwned ||
                info.launchId !== ctx.launchId ||
                info.hcGeneration !== ctx.hcGeneration ||
                !info.nativeId) {
                return false;
            }
            let currentRef;
            try {
                currentRef = cliRef(info.engine, info.nativeId);
            }
            catch {
                return false;
            }
            if (currentRef !== ref)
                return false;
            const row = this.discovery.get(ref);
            if (!row ||
                row.state !== "idle" ||
                this.activeLeadRefs.has(ref) ||
                this.streams.addresses().includes(address)) {
                return false;
            }
            if (info.teamRun && (!this.activeTeamRuns || this.activeTeamRuns.has(info.teamRun)))
                return false;
            const idleFor = ctx.now - Math.max(info.usedAt ?? info.registeredAt, row.lastActivityAt || 0);
            if (idleFor < ctx.minIdleMs)
                return false;
            const ended = await this.endOwnedTerminal(ctx.hc, address, "hibernate", ctx.launchId, ctx.scopeKey, ctx.scopeEpoch);
            if (ended.outcome === "skipped")
                return false;
            if (ended.outcome === "failed" || ended.outcome === "unverified") {
                this.log("warn", `idle session ${ref} did not exit (${ended.outcome})`);
                return false;
            }
            if (ended.outcome === "stopped")
                this.log("info", `hibernated idle session ${ref}`);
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
    modelPathStale(info) {
        if (!info.nativeId || info.relay === "off")
            return false;
        // An older executor's Claude terminals carry no label: all of them were launched through its relay.
        if (info.relay === undefined)
            return info.engine === "claude" && this.streamObserver.enabled;
        const port = Number(info.relay);
        if (!Number.isInteger(port) || port <= 0)
            return false;
        let ref;
        try {
            ref = cliRef(info.engine, info.nativeId);
        }
        catch {
            return false;
        }
        return this.streamObserver.routeState(ref, port) === "stale";
    }
    /** Runs the stale-relay sweep soon, and every STALE_SWEEP_MS while a stale terminal is left. */
    scheduleStaleSweep() {
        if (this.detached)
            return;
        const stale = [...this.terminals.values()].some((info) => info.seen && this.modelPathStale(info));
        if (!stale) {
            if (this.staleTimer)
                clearInterval(this.staleTimer);
            this.staleTimer = null;
            return;
        }
        if (!this.staleTimer) {
            this.staleTimer = setInterval(() => this.track(this.sweepStaleSessions()), STALE_SWEEP_MS);
            this.staleTimer.unref?.();
        }
        if (this.staleSoon)
            return;
        this.staleSoon = setTimeout(() => {
            this.staleSoon = null;
            this.track(this.sweepStaleSessions());
        }, 1000);
        this.staleSoon.unref?.();
    }
    /** Ends the idle sessions whose model relay address is stale, so the next message resumes them. A running
     * turn is left to finish (its tools' work is kept; its model calls fail and end it), and so are the lead
     * and workers of an open collaboration, which their next message restarts instead. */
    async sweepStaleSessions() {
        if (this.detached || this.sweepingStale)
            return [];
        const hc = this.getHc();
        if (!hc || hc.state().status !== "ready")
            return [];
        const sweepScopeKey = this.getScopeKey();
        const sweepScopeEpoch = this.scopeEpoch;
        const sweepHc = hc;
        const sweepHcGen = this.hcGeneration;
        const stillSameSweep = () => !this.detached &&
            this.scopeEpoch === sweepScopeEpoch &&
            this.getScopeKey() === sweepScopeKey &&
            this.hc === sweepHc &&
            this.hcGeneration === sweepHcGen;
        this.sweepingStale = true;
        const ended = [];
        try {
            // Snapshot candidates at sweep entry so a mid-sweep setScope() cannot feed new-scope entries into the loop (R5.02).
            const snapshot = [...this.terminals.values()];
            for (const info of snapshot) {
                if (!stillSameSweep())
                    break;
                if (!info.seen || !info.nativeId || !info.launchId || info.teamRun || !this.modelPathStale(info))
                    continue;
                let ref;
                try {
                    ref = cliRef(info.engine, info.nativeId);
                }
                catch {
                    continue;
                }
                if (this.activeLeadRefs.has(ref) || this.discovery.get(ref)?.state !== "idle")
                    continue;
                const ctx = {
                    launchId: info.launchId,
                    scopeKey: sweepScopeKey,
                    scopeEpoch: sweepScopeEpoch,
                    hc: sweepHc,
                    hcGeneration: sweepHcGen,
                };
                try {
                    if (await this.exclusive(ref, () => this.retireStale(ref, info.address, ctx), false, sweepScopeEpoch))
                        ended.push(ref);
                }
                catch (error) {
                    if (!(error instanceof OpFailure && error.code === "busy"))
                        this.log("warn", `restarting ${ref} on the model relay failed: ${String(error)}`);
                }
            }
        }
        finally {
            this.sweepingStale = false;
        }
        this.scheduleStaleSweep();
        return ended;
    }
    /** Ends an idle terminal whose model relay address is stale; the transcript stays for `continue`.
     * The caller holds the session (`exclusive`). */
    async retireStale(ref, address, ctx) {
        if (ctx &&
            (this.detached ||
                this.scopeEpoch !== ctx.scopeEpoch ||
                this.getScopeKey() !== ctx.scopeKey ||
                this.hc !== ctx.hc ||
                this.hcGeneration !== ctx.hcGeneration)) {
            return false;
        }
        const info = this.terminals.get(address);
        if (!info ||
            !info.provenOwned ||
            (ctx && (info.launchId !== ctx.launchId || info.hcGeneration !== ctx.hcGeneration)) ||
            !this.modelPathStale(info) ||
            this.discovery.get(ref)?.state !== "idle") {
            return false;
        }
        const targetHc = ctx?.hc ?? this.getHc();
        if (!targetHc)
            return false;
        const targetScopeKey = ctx?.scopeKey ?? this.getScopeKey();
        const targetScopeEpoch = ctx?.scopeEpoch ?? this.scopeEpoch;
        const targetHcGen = ctx?.hcGeneration ?? this.hcGeneration;
        const ended = await this.endOwnedTerminal(targetHc, address, "retire_stale", info.launchId, targetScopeKey, targetScopeEpoch);
        if (ended.outcome === "skipped")
            return false;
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
    async retireStaleNow(ref, address) {
        if (!(await this.retireStale(ref, address)))
            return false;
        const hc = this.getHc();
        for (let end = Date.now() + 3000; hc && Date.now() < end;) {
            const term = await hc.get(address).catch(() => null);
            if (term?.state !== "live")
                break;
            await sleep(100);
        }
        return true;
    }
    /** A message for a session stuck on a stale model relay address: resumes it on the relay served now
     * (keeping the model and permission mode it ran with) before the message goes out. The caller holds the session. */
    async healStale(ref, budget) {
        const address = this.addressFor(ref);
        if (!address)
            return;
        const accountId = this.accountIdForTerminal(address, ref) ?? undefined;
        const permissions = this.terminals.get(address)?.permissions;
        if (!(await this.retireStaleNow(ref, address)))
            return;
        await this.opContinue({ ref, ...(accountId ? { accountId } : {}), ...(permissions ? { permissions } : {}) }, Math.max(5000, budget));
    }
    hasActiveLaunches(scopeKey) {
        if (scopeKey)
            return (this.activeLaunchesByScope.get(scopeKey)?.size ?? 0) > 0;
        for (const set of this.activeLaunchesByScope.values())
            if (set.size > 0)
                return true;
        return false;
    }
    /** Stops only previously registered idle herdr-core servers of THIS EXACT scopeKey under exclusive + cross-process lock (P1.04). */
    sweepOtherHerdrCores() {
        const scopeKey = this.getScopeKey();
        if (this.herdrCoresSwept || this.detached || !this.hcScope || this.stoppingScopes.has(scopeKey) || this.hasActiveLaunches(scopeKey))
            return;
        if (this.options.sweepHerdrCores === false || (this.options.sweepHerdrCores === undefined && this.options.hc))
            return;
        this.herdrCoresSwept = true;
        this.track(this.withEndpointExclusive(async () => {
            if (this.detached || this.stoppingScopes.has(scopeKey) || this.hasActiveLaunches(scopeKey) || !this.hcScope || this.store.isClosed)
                return 0;
            if (this.getScopeKey() !== scopeKey)
                return 0;
            const own = this.hcScope.socket;
            const snapshotRows = this.store.registeredHcEndpoints(scopeKey).filter((row) => row.socket.toLowerCase() !== own.toLowerCase());
            if (snapshotRows.length === 0)
                return 0;
            let stoppedCount = 0;
            for (const candidate of snapshotRows) {
                if (this.detached || this.stoppingScopes.has(scopeKey) || this.hasActiveLaunches(scopeKey) || this.store.isClosed)
                    break;
                if (this.getScopeKey() !== scopeKey || this.hcScope?.socket.toLowerCase() === candidate.socket.toLowerCase())
                    continue;
                const releaseCrossLock = this.tryAcquireCrossProcessEndpointLock(candidate.socket);
                if (!releaseCrossLock)
                    continue;
                try {
                    // Re-verify endpoint registration & generation right before issuing server.stop inside both locks (P1.04).
                    const fresh = this.store.registeredHcEndpoints(scopeKey).find((r) => r.socket === candidate.socket);
                    if (!fresh || fresh.generation !== candidate.generation)
                        continue;
                    const stopFn = this.options.stopIdleHc ?? ((sock, sig) => stopHerdrCoreIfIdle(sock, { signal: sig }));
                    const outcome = await stopFn(candidate.socket, this.detachAbort.signal).catch(() => "unknown");
                    if ((outcome === "stopped" || outcome === "unreachable") && !this.store.isClosed) {
                        this.store.retireHcEndpoint(candidate.socket, candidate.generation);
                    }
                    if (outcome === "stopped") {
                        stoppedCount += 1;
                        this.log("info", `stopped an idle herdr-core server (${candidate.socket})`);
                    }
                }
                finally {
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
    async endOwnedTerminal(hc, address, reason, expectedLaunchId, explicitScopeKey, expectedScopeEpoch) {
        const scopeKey = explicitScopeKey ?? this.getScopeKey();
        const effectiveScopeEpoch = expectedScopeEpoch ?? this.scopeEpoch;
        const sameEpoch = this.scopeEpoch === effectiveScopeEpoch && this.getScopeKey() === scopeKey;
        const trackedLaunchId = expectedLaunchId ?? (sameEpoch ? this.terminals.get(address)?.launchId ?? null : null);
        // Only bind provenance to an explicit launchId; a scanned row without launchId must NEVER resolve or close
        // another launch's provenance by address (P1.01).
        const provenance = this.store.isClosed || !trackedLaunchId ? null : this.store.provenanceByLaunchId(trackedLaunchId);
        const handleNotLive = async () => {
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
        let term;
        try {
            term = await hc.get(address);
        }
        catch (error) {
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
        if (this.options.endProcess) {
            const ok = await this.options.endProcess(verification.pid);
            if (!ok)
                return { outcome: "failed", detail: "无法结束旧终端进程" };
            return { outcome: "stopped" };
        }
        const treeOutcome = await endVerifiedProcessTreeWithOutcome(verification.pid, {
            platform: this.platform,
            expectedCreateTime: verification.provenance.processCreateTime,
            readProcessCreateTime: this.options.readProcessCreateTime,
            // Re-verify scope epoch right before taskkill, initial SIGTERM, and escalated SIGKILL (P1.03).
            shouldAbort: () => this.detached || this.scopeEpoch !== effectiveScopeEpoch || this.getScopeKey() !== scopeKey,
        });
        if (treeOutcome === "aborted") {
            return { outcome: "unverified", detail: "scope switched before signalling process tree" };
        }
        if (treeOutcome !== "stopped")
            return { outcome: "failed", detail: "无法结束旧终端进程" };
        return { outcome: "stopped" };
    }
    async readTerminalCreateTime(pid) {
        if (!pid || !Number.isInteger(pid) || pid <= 1)
            return null;
        if (this.options.readProcessCreateTime) {
            return this.options.readProcessCreateTime(pid).catch(() => null);
        }
        if (this.options.endProcess)
            return null;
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
    async stopAllOwned() {
        const result = {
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
        // Pin target scope's HC & terminals snapshot BEFORE any await so a mid-cleanup setScope(B) can NEVER redirect cleanup to B (P1.03 / S2.03).
        const hcAcquire = this.acquireHcForCleanup();
        const targetHc = hcAcquire.hc;
        const hadHcConfigured = targetHc !== null || this.hcScope !== null || hcAcquire.reason === "lock_busy";
        const initialTerminals = new Map();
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
        const candidates = new Map();
        const terminalSource = stillSameScope() ? this.terminals : initialTerminals;
        for (const [address, info] of terminalSource.entries()) {
            if (info.scopeKey && info.scopeKey !== targetScopeKey)
                continue;
            const ref = info.nativeId ? cliRef(info.engine, info.nativeId) : (info.provisionalRef ?? undefined);
            candidates.set(address, { launchId: info.launchId ?? null, ref });
        }
        const allOpenProvenances = this.store.isClosed ? [] : this.store.openProvenanceForScope(targetScopeKey);
        const runtimeProvenances = allOpenProvenances.filter((prov) => Boolean(prov.address?.startsWith("runtime:")));
        const openProvenances = allOpenProvenances.filter((prov) => !prov.address?.startsWith("runtime:"));
        const pendingWithoutAddress = new Map();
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
                if (stillSameScope())
                    await targetHc.ensureStarted();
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
                }
                else {
                    const listed = await targetHc.list({ labels: { ...HC_LABELS } });
                    hcListOk = true;
                    result.hcListStatus = "verified";
                    for (const term of listed.terminals) {
                        if (term.state !== "live")
                            continue;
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
                            }
                            else if (tLaunchId && existing.launchId !== tLaunchId) {
                                // Live HC reports a newer launch at this address: target the live launch for termination;
                                // any superseded open provenance row will be verified independently below (P1.01).
                                candidates.set(term.address, { launchId: tLaunchId });
                            }
                        }
                    }
                }
            }
            catch (error) {
                result.hcListStatus = "unavailable";
                const message = error instanceof Error ? error.message : String(error);
                for (const pending of pendingWithoutAddress.values()) {
                    result.unverified.push({ launchId: pending.launchId, address: null, detail: `herdr-core list failed: ${message}` });
                }
                pendingWithoutAddress.clear();
                result.unverified.push({ launchId: "scope-hc", address: null, detail: `herdr-core list failed during cleanup: ${message}` });
            }
        }
        else if (pendingWithoutAddress.size > 0 || candidates.size > 0 || openProvenances.length > 0 || hadHcConfigured || !stillSameScope()) {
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
        }
        else {
            // Binary unavailable without explicit `binary: null` is still `"unavailable"` (NEVER `"verified"`),
            // so prior `herdr_scope` / `herdr_address` failures cannot be falsely cleared (S2.03).
            result.hcListStatus = hcAcquire.reason === "disabled" ? "not_probed" : "unavailable";
        }
        // Enumerate EVERY open launched provenance row by launchId so an earlier open launch L1 at a reused address
        // is NEVER shadowed by a newer launch L2 (or scanned terminal) at the same address (P1.01).
        const supersededOpenProvenances = [];
        for (const prov of openProvenances) {
            if (!prov.address)
                continue;
            const ref = prov.nativeId && prov.nativeId !== PENDING_NATIVE_ID
                ? cliRef(prov.engine, prov.nativeId)
                : (prov.provisionalRef ?? undefined);
            const currentAtAddr = candidates.get(prov.address);
            if (!currentAtAddr) {
                candidates.set(prov.address, { launchId: prov.launchId, ref });
            }
            else if (currentAtAddr.launchId === prov.launchId) {
                if (!currentAtAddr.ref && ref)
                    currentAtAddr.ref = ref;
            }
            else {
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
        for (const [address, meta] of candidates.entries()) {
            if (!targetHc || !hcUsable || !stillSameScope()) {
                result.unverified.push({
                    launchId: meta.launchId ?? address,
                    address,
                    detail: stillSameScope() ? "herdr-core unavailable" : "scope switched during cleanup",
                });
                continue;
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
                const ended = await this.endOwnedTerminal(targetHc, address, "stop_all_owned", meta.launchId, targetScopeKey, targetScopeEpoch);
                if (ended.outcome === "stopped") {
                    let confirmed = false;
                    const deadline = Date.now() + 2500;
                    while (Date.now() < deadline) {
                        try {
                            const after = await targetHc.get(address);
                            if (after.state !== "live") {
                                confirmed = true;
                                break;
                            }
                        }
                        catch (error) {
                            const code = hcErrorCode(error);
                            if (code === "stopped" || code === "not_found") {
                                confirmed = true;
                                break;
                            }
                        }
                        await sleep(80);
                    }
                    if (confirmed) {
                        this.terminalEnded(address, undefined, meta.launchId, targetScopeKey, targetScopeEpoch);
                        result.stopped.push(address);
                    }
                    else {
                        result.failed.push({ address, detail: "terminal still live after signal", ...(meta.launchId ? { launchId: meta.launchId } : {}) });
                    }
                }
                else if (ended.outcome === "already_exited") {
                    result.alreadyExited.push(address);
                }
                else if (ended.outcome === "unverified") {
                    result.unverified.push({
                        launchId: meta.launchId ?? address,
                        address,
                        detail: ended.detail ?? "process tree exit unverified",
                    });
                }
                else if (ended.outcome === "skipped") {
                    result.skipped.push({
                        address,
                        reason: ended.rejectReason ?? "unproven_origin",
                        detail: ended.detail ?? "unproven terminal",
                    });
                }
                else {
                    result.failed.push({ address, detail: ended.detail ?? "stop failed", ...(meta.launchId ? { launchId: meta.launchId } : {}) });
                }
            };
            if (meta.ref && stillSameScope()) {
                // Wait boundedly for an active exclusive session op on THIS scope epoch instead of bypassing mutual exclusion (P1.03).
                const busyKey = this.scopeRefKey(meta.ref, targetScopeEpoch);
                if (this.busyRefs.has(busyKey)) {
                    const busyWait = this.busyPromises.get(busyKey);
                    if (busyWait)
                        await Promise.race([busyWait, sleep(2500)]);
                }
                // Re-verify scope epoch immediately after waiting on busyWait (P1.03 / S2.03).
                // NEVER fabricate a `launchId` from `meta.ref` for scanned terminals lacking `launchId`!
                if (!stillSameScope()) {
                    result.unverified.push({
                        launchId: meta.launchId ?? "",
                        address,
                        detail: `scope switched while waiting for busy session (${meta.ref}) during cleanup`,
                    });
                    continue;
                }
                if (this.busyRefs.has(busyKey)) {
                    result.unverified.push({
                        launchId: meta.launchId ?? "",
                        address,
                        detail: `session (${meta.ref}) remained busy during cleanup; refused to bypass exclusive lock`,
                    });
                    continue;
                }
                try {
                    await this.exclusive(meta.ref, stopOne, true, targetScopeEpoch);
                }
                catch (error) {
                    if (error instanceof OpFailure && error.code === "busy") {
                        result.unverified.push({
                            launchId: meta.launchId ?? "",
                            address,
                            detail: `session (${meta.ref}) became busy during cleanup`,
                        });
                    }
                    else {
                        throw error;
                    }
                }
            }
            else if (!stillSameScope()) {
                result.unverified.push({
                    launchId: meta.launchId ?? "",
                    address,
                    detail: "scope switched during cleanup",
                });
            }
            else {
                await stopOne();
            }
        }
        // Independently verify (read-only, never signalling live address) every superseded open launch at a reused address (P1.01).
        for (const oldProv of supersededOpenProvenances) {
            if (oldProv.originSource !== "launched")
                continue;
            if (!stillSameScope()) {
                result.unverified.push({
                    launchId: oldProv.launchId,
                    address: oldProv.address,
                    detail: "scope switched during cleanup before superseded launch tree could be verified",
                });
                continue;
            }
            const treeState = await this.confirmVanishedTreeExited(oldProv.pid, oldProv.processCreateTime);
            if (treeState === "exited") {
                if (!this.store.isClosed && oldProv.address) {
                    this.store.endTerminal(oldProv.address, undefined, { launchId: oldProv.launchId, scopeKey: targetScopeKey });
                }
                if (oldProv.address)
                    result.alreadyExited.push(oldProv.address);
            }
            else {
                result.unverified.push({
                    launchId: oldProv.launchId,
                    address: oldProv.address,
                    detail: "earlier launch at reused address still has unverified descendants or process group",
                });
            }
        }
        // Only close shared AGY/ZCode runtimes if scope did NOT switch to another account during cleanup (P1.03 / S2.03).
        let runtimesUnverified = false;
        if (stillSameScope()) {
            const runtimeClosures = await Promise.allSettled([this.agy.close(), this.zcode.close()]);
            if (runtimeClosures[0].status === "rejected") {
                runtimesUnverified = true;
                result.failed.push({ address: "runtime:agy", detail: String(runtimeClosures[0].reason) });
            }
            if (runtimeClosures[1].status === "rejected") {
                runtimesUnverified = true;
                result.failed.push({ address: "runtime:zcode", detail: String(runtimeClosures[1].reason) });
            }
        }
        else {
            runtimesUnverified = true;
            result.unverified.push({
                launchId: "scope-runtimes",
                address: null,
                detail: "scope switched during cleanup; skipped closing active AGY/ZCode runtimes",
            });
        }
        // Verify & stop any crash-persisted AGY/ZCode child processes recorded in `cli-agents.db` (S2.07).
        // NEVER signal a bare PID without verified `processCreateTime`; unverified descendants stay `unverified`.
        for (const rtProv of runtimeProvenances) {
            if (rtProv.originSource !== "launched")
                continue;
            if (!stillSameScope()) {
                runtimesUnverified = true;
                result.unverified.push({
                    launchId: rtProv.launchId,
                    address: rtProv.address,
                    detail: "scope switched during cleanup before runtime process verification",
                });
                continue;
            }
            if (!rtProv.pid || !rtProv.processCreateTime) {
                runtimesUnverified = true;
                result.unverified.push({
                    launchId: rtProv.launchId,
                    address: rtProv.address,
                    detail: "persisted runtime process lacks verified PID/createTime; refused bare-PID kill",
                });
                continue;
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
                if (rtProv.address)
                    result.stopped.push(rtProv.address);
            }
            else {
                runtimesUnverified = true;
                result.unverified.push({
                    launchId: rtProv.launchId,
                    address: rtProv.address,
                    detail: outcome === "aborted" ? "runtime process stop aborted on scope switch" : "persisted runtime process tree could not be verified exited",
                });
            }
        }
        result.runtimesStatus = runtimesUnverified ? "unverified" : "verified";
        return result;
    }
    async opArchive({ ref, archived }) {
        const row = this.session(ref);
        const driver = this.driver(row.engine);
        if (!driver?.archive)
            throw new OpFailure("invalid", "此工具不支持归档会话");
        await this.prepareSessionMutation(ref, row, archived ? "archive" : "restore");
        await driver.archive(ref, row, archived);
        await this.discovery.refresh({ flush: true });
        return {};
    }
    async opDelete({ ref }) {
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
        if (!driver?.deleteSession)
            throw new OpFailure("invalid", "此工具不支持删除会话");
        await this.prepareSessionMutation(ref, row, "delete");
        await driver.deleteSession(ref, row);
        await this.discovery.refresh({ flush: true });
        return {};
    }
    async opHistoryImage({ ref, itemId, locator }) {
        const row = this.session(ref);
        const file = this.discovery.transcriptFor(ref);
        const live = this.watches.get(ref)?.reader;
        const reader = file ? live ?? new TranscriptReader({ path: file, engine: row.engine, watch: false }) : undefined;
        const chat = !reader ? this.watchSourceFor(ref, row) : null;
        try {
            const source = reader ? await reader.imageSource(itemId, locator)
                : await chat?.db.imageSource?.(chat.chat.threadId, itemId, locator);
            if (!source)
                throw new OpFailure("not_found");
            let bytes;
            let isVideo = false;
            if (source.kind === "inline") {
                if (source.value.length > Math.ceil(maxImageSourceBytes / 3) * 4)
                    throw new OpFailure("too_large");
                bytes = Buffer.from(source.value, "base64");
            }
            else {
                // Reject UNC/device names before any OS call (including Windows network authentication).
                const name = source.value;
                isVideo = isVideoFileName(name);
                if (/^[\\/]{2}/.test(name) || Array.from(name).some(char => char.charCodeAt(0) < 32) || !/\.(?:png|jpe?g|webp|mp4|m4v|webm|mov)$/i.test(name) || /^[a-z]+:(?![\\/])/i.test(name))
                    throw new OpFailure("invalid");
                const target = path.resolve(row.cwd, name);
                if (/^[\\/]{2}/.test(target))
                    throw new OpFailure("invalid");
                if (source.kind === "marker" || source.kind === "markdown") {
                    // Text links may resolve only within this workspace or this session's image directory.
                    const roots = source.kind === "marker" ? [path.resolve(row.configDir, "image-cache", row.nativeId)]
                        : [row.cwd, path.resolve(row.configDir, "generated_images", row.nativeId)].filter(Boolean);
                    const inside = (candidate) => roots.some(root => {
                        const rel = path.relative(root, candidate);
                        return !!rel && !rel.startsWith("..") && !path.isAbsolute(rel);
                    });
                    if (!inside(target) || !inside(await realpath(target)))
                        throw new OpFailure("invalid");
                }
                const handle = await open(target, "r");
                try {
                    const info = await handle.stat();
                    if (!info.isFile() || !info.size)
                        throw new OpFailure("not_found");
                    const sizeLimit = isVideo ? CLI_VIDEO_MAX_BYTES : maxImageSourceBytes;
                    if (info.size > sizeLimit)
                        throw new OpFailure("too_large");
                    bytes = Buffer.alloc(info.size);
                    let pos = 0;
                    while (pos < bytes.length) {
                        const { bytesRead } = await handle.read(bytes, pos, bytes.length - pos, pos);
                        if (!bytesRead)
                            throw new OpFailure("not_found");
                        pos += bytesRead;
                    }
                }
                finally {
                    await handle.close();
                }
            }
            if (isVideo) {
                if (!cliVideoMime(bytes))
                    throw new OpFailure("invalid", "视频格式不受支持");
                return { data: bytes.toString("base64") };
            }
            const preview = await compressImagePreview(bytes).catch(() => { throw new OpFailure("invalid", "图片压缩失败"); });
            return { data: preview.toString("base64") };
        }
        catch (error) {
            if (error instanceof OpFailure)
                throw error;
            throw new OpFailure("not_found");
        }
        finally {
            if (reader && reader !== live)
                reader.close();
        }
    }
    watchEpoch(ref, floor = 1) {
        const watch = this.watches.get(ref);
        return watch?.reader?.epoch ?? watch?.app?.diff.currentEpoch ?? watch?.initialEpoch ?? Math.max(floor, this.transcriptEpochs.get(ref)?.epoch ?? 1);
    }
    /** Reads without a compact subscription borrow the existing source, or open a
     * short-lived one. Never install a watch just to serve a GET. */
    async readConversation(args, row, watch, epoch) {
        const options = { ...args, view: args.view };
        const compact = watch?.compact;
        if (compact?.epoch === epoch) {
            await compact.ready;
            if (watch?.compact !== compact)
                throw new OpFailure("unknown");
            const page = await compact.index.read(options);
            if (watch.compact !== compact)
                throw new OpFailure("unknown");
            return page;
        }
        let source;
        let close;
        if (watch?.reader)
            source = { reader: watch.reader };
        else if (watch?.app)
            source = conversationSource(row.engine, watch.app.page);
        else {
            const file = this.discovery.transcriptFor(args.ref);
            const driver = this.driver(row.engine);
            const chat = !file || driver?.read ? this.watchSourceFor(args.ref, row) : null;
            if (chat) {
                const history = chatPages(chat);
                source = conversationSource(row.engine, history.page);
                close = history.close;
            }
            else if (file) {
                const reader = new TranscriptReader({ path: file, engine: row.engine, watch: false, initialEpoch: epoch });
                source = { reader };
                close = () => reader.close();
            }
            else if (driver?.read) {
                source = conversationSource(row.engine, async ({ before, limit }) => await driver.read(args.ref, row, before, limit) ?? { items: [], more: false });
            }
            else
                return { items: [], more: false };
        }
        const index = new ConversationIndex(source, isActive(row), { streamThinking: row.engine !== "claude" && row.engine !== "codex" });
        try {
            return await index.read(options);
        }
        finally {
            index.close();
            close?.();
        }
    }
    async opRead(args) {
        const row = this.session(args.ref);
        const limit = args.activity ? MAX_ITEMS_PER_MESSAGE : args.limit ?? PAGE_SIZE;
        const watch = this.watches.get(args.ref);
        const link = this.link_;
        // The initial read and the watch arrive together. Wait for format detection before mapping any records.
        if (watch?.starting)
            await watch.starting;
        if (watch?.reader && (!args.before || args.view))
            await watch.reader.poll();
        if (watch?.app && args.view)
            await watch.app.poll();
        const epoch = this.watchEpoch(args.ref, args.epochFloor);
        const current = () => this.link_ === link && this.watches.get(args.ref) === watch && this.watchEpoch(args.ref, args.epochFloor) === epoch;
        if (!current())
            throw new OpFailure("unknown");
        if (args.view) {
            const page = await this.readConversation(args, row, watch, epoch);
            if (!current())
                throw new OpFailure("unknown");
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
                }
                finally {
                    if (reader !== watch?.reader)
                        reader.close();
                }
            }
            else {
                const source = this.watchSourceFor(args.ref, row);
                page = source ? await source.db.page(source.chat.threadId, { before: args.before, limit }) : { items: [], more: false };
            }
        }
        if (!current())
            throw new OpFailure("unknown");
        // The inspector needs open tasks, not a raw transcript alongside compact pushes.
        if (args.activity) {
            const activity = boundedSessionActivity(page.items.slice(-MAX_ITEMS_PER_MESSAGE), this.discovery.get(args.ref)?.state ?? row.state);
            return { items: [], more: false, epoch, activity };
        }
        return { ...page, epoch };
    }
    async opWatch(args) {
        const row = this.session(args.ref);
        const existing = this.watches.get(args.ref);
        const epoch = this.watchEpoch(args.ref);
        if (existing && epoch < (args.epochFloor ?? 1)) {
            this.closeWatch(existing);
        }
        else if (existing?.reader || existing?.app) {
            // A view change is a subscription change, not a source rewind. Change
            // routing synchronously, before an older reset or a slow DB poll returns.
            const subscription = ++existing.subscription;
            existing.view = args.view;
            if (!args.view) {
                existing.compact?.index.close();
                existing.compact = undefined;
            }
            if (existing.starting)
                await existing.starting;
            if (existing.subscription !== subscription)
                return {};
            if (existing.reader)
                await existing.reader.poll();
            else
                await existing.app?.poll();
            if (existing.subscription !== subscription)
                return {};
            const generation = this.watchEpoch(args.ref);
            const page = existing.reader && args.view !== "conversation" ? await existing.reader.page() : existing.app?.latest;
            await this.resetWatch(existing, page ?? { items: [], more: false }, generation, subscription);
            return {};
        }
        const watch = { ref: args.ref, engine: row.engine, reader: null, initialEpoch: Math.max(epoch, args.epochFloor ?? 1), view: args.view, subscription: 1 };
        this.watches.set(args.ref, watch);
        await this.startWatch(watch);
        if (args.view && this.watches.get(args.ref) === watch && !watch.reader && !watch.app) {
            this.sendItems(watch.ref, [], { view: "conversation", epoch: watch.initialEpoch, reset: true });
        }
        return {};
    }
    opUnwatch(args) {
        const watch = this.watches.get(args.ref);
        if (watch)
            this.closeWatch(watch);
        this.watches.delete(args.ref);
        return {};
    }
    /** The installed CLI, or null. No retry and no cache reset: callers that can live without it use this. */
    async findCli(engine) {
        const find = this.options.resolveCli ?? ((name) => resolveCli(name, { platform: this.platform, ...(this.options.env ? { env: this.options.env } : {}) }));
        try {
            return await find(engine);
        }
        catch {
            return null;
        }
    }
    async cliPath(engine) {
        const find = this.options.resolveCli ?? ((name) => resolveCli(name, { platform: this.platform, ...(this.options.env ? { env: this.options.env } : {}) }));
        let file = await find(engine);
        if (!file && !this.options.resolveCli) {
            clearCliCache();
            file = await find(engine);
        }
        if (!file)
            throw new OpFailure("cli_missing");
        return file;
    }
    /** Claude Code applies user settings over process env, so pass launch overrides in --settings too. */
    async applyLaunchOverrides(plan) {
        const { networkProxy } = this.teamConfig;
        const proxy = networkProxy === "off" ? {} : await (this.options.systemProxy ?? systemProxyEnvironment)(this.platform, this.options.env ?? process.env).catch(() => ({}));
        plan.env = { ...plan.env, ...proxy };
        return proxy;
    }
    async writeClaudeLaunchSettings(engine, plan, overrides) {
        const settings = engine === "claude" ? claudeNetworkSettings(overrides) : null;
        if (!settings)
            return;
        // Concurrent launches can have different overrides before either terminal has read its file.
        const key = createHash("sha256").update(settings).digest("hex").slice(0, 16);
        const file = path.join(this.options.dir, `claude-launch-${key}.json`);
        await mkdir(this.options.dir, { recursive: true });
        writeFileAtomicIfChanged(file, settings, { mode: 0o600, durable: false });
        plan.argv.push("--settings", file);
    }
    /** Attaches NexBot collaboration system instructions and stdio MCP config to a managed
     * Claude Code session. Both live in private 0600 files so neither Windows argv limits
     * nor `ps` exposure are triggered. */
    async writeClaudeTeamArgs(plan, ref, teamEnv, isWorker) {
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
            });
            const key = createHash("sha256").update(ref).digest("hex").slice(0, 16);
            const file = path.join(this.options.dir, `claude-mcp-${key}.json`);
            await mkdir(this.options.dir, { recursive: true });
            writeFileAtomicIfChanged(file, config, { mode: 0o600, durable: false });
            plan.argv.push("--mcp-config", file);
        }
    }
    launchEnvironment(engine, configDir) {
        const homedir = this.options.homedir ?? os.homedir();
        const env = launchEnv(engine, { platform: this.platform, homedir, ...(this.options.env ? { env: this.options.env } : {}) });
        return { ...env, ...harnessConfigEnv(engine, configDir, homedir, this.platform) };
    }
    resolvedCodexHome(planEnv, fallbackConfigDir) {
        return (planEnv.CODEX_HOME ||
            fallbackConfigDir ||
            this.launchEnvironment("codex", undefined).CODEX_HOME ||
            path.join(this.options.homedir ?? os.homedir(), ".codex"));
    }
    /** Reads `[mcp_servers.<name>]` names already declared in the target Codex home's `config.toml`
     * so single-launch `-c mcp_servers.<name>.*` overrides never collide with user-configured servers. */
    codexTakenMcpNames(planEnv, fallbackConfigDir) {
        const baseEnv = this.options.env ?? process.env;
        const codexHome = this.resolvedCodexHome(planEnv, fallbackConfigDir);
        return codexConfigMcpServerNames({ ...baseEnv, ...planEnv, CODEX_HOME: codexHome });
    }
    /** Disables NexBot's global native MCP block on managed Codex launches ONLY when `config.toml`
     * under the active `CODEX_HOME` is confirmed to contain our own managed block (never a user table). */
    codexDisableNativeMcpArgs(planEnv, fallbackConfigDir) {
        const codexHome = this.resolvedCodexHome(planEnv, fallbackConfigDir);
        return hasManagedNativeMcp(codexHome)
            ? ["-c", `mcp_servers.${NATIVE_MCP_SERVER}.enabled=false`]
            : [];
    }
    async launchOptions(engine, args, configDir, sessionModel, fallback) {
        let effort = args.effort;
        if (harnessFor(engine)?.features.modelPicker) {
            const env = { ...(this.options.env ?? process.env), ...this.launchEnvironment(engine, configDir) };
            const catalog = await cliModels(engine, { platform: this.platform, env, homedir: this.options.homedir });
            const model = args.model ?? sessionModel ?? catalog.current ?? "";
            effort = resolveCliEffort(engine, cliModelEfforts(engine, catalog.models, model), effort ?? catalog.currentEffort);
        }
        return { ...launchOptionsOf(args, fallback), ...(effort === undefined ? {} : { effort }) };
    }
    /** Runs the planned terminal; a taken name gets one retry with a fresh one. Returns exact HC + generation used (P1.02 / P1.04 / R4.01). */
    async runTerminal(hc, engine, plan, size, hcContext) {
        const assertStillBound = (expectedHc, expectedGen) => {
            if (this.detached ||
                this.scopeEpoch !== hcContext.scopeEpoch ||
                this.getScopeKey() !== hcContext.scopeKey ||
                this.stoppingScopes.has(hcContext.scopeKey) ||
                this.hc !== expectedHc ||
                this.hcGeneration !== expectedGen) {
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
        const params = { argv: plan.argv, cwd: plan.cwd, env, name: plan.name, labels, size, keep: false };
        try {
            const terminal = await hc.run(params);
            return { terminal, hc, hcGeneration: hcContext.hcGeneration };
        }
        catch (error) {
            const kind = error.kind;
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
                    const replaced = await this.replaceStaleCore(hc, hcContext.socket, hcContext.scopeKey, hcContext.scopeEpoch, hcContext.registeredGen, Boolean(hcContext.holdsCrossLock));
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
                }
                finally {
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
    async replaceStaleCore(staleHc, staleSocket, staleScopeKey, staleScopeEpoch, expectedRegisteredGen, holdsCrossLock = false) {
        if (!staleSocket || expectedRegisteredGen === null || (this.options.hc && !this.options.stopIdleHc) || this.stoppingScopes.has(staleScopeKey))
            return null;
        if ((this.activeLaunchesByScope.get(staleScopeKey)?.size ?? 0) > 1)
            return null;
        if (this.endpointExclusive || this.endpointUsers > 1)
            return null;
        const stillSameOriginal = () => !this.detached &&
            !this.stoppingScopes.has(staleScopeKey) &&
            this.scopeEpoch === staleScopeEpoch &&
            this.getScopeKey() === staleScopeKey &&
            this.hc === staleHc &&
            this.hcScope?.socket === staleSocket;
        if (!stillSameOriginal())
            return null;
        this.endpointExclusive = true;
        try {
            if (!stillSameOriginal() || this.store.isClosed)
                return null;
            const releaseCrossLock = holdsCrossLock ? null : this.tryAcquireCrossProcessEndpointLock(staleSocket);
            if (!holdsCrossLock && !releaseCrossLock)
                return null;
            try {
                // Strictly require an active DB registration matching the exact generation this HC instance owned (P1.04).
                const reg = this.store.registeredHcEndpoints(staleScopeKey).find((r) => r.socket === staleSocket);
                if (!reg || reg.generation !== expectedRegisteredGen) {
                    this.log("warn", "skipped replacing stale herdr-core: endpoint registration generation changed or missing");
                    return null;
                }
                const stopFn = this.options.stopIdleHc ?? ((sock, sig) => stopHerdrCoreIfIdle(sock, { signal: sig }));
                const outcome = await stopFn(staleSocket, this.detachAbort.signal).catch(() => "unknown");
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
                if (this.detached ||
                    this.stoppingScopes.has(staleScopeKey) ||
                    this.scopeEpoch !== staleScopeEpoch ||
                    this.getScopeKey() !== staleScopeKey ||
                    this.hc !== freshHc) {
                    return null;
                }
                return { hc: freshHc, hcGeneration: this.hcGeneration };
            }
            finally {
                releaseCrossLock?.();
            }
        }
        finally {
            this.endpointExclusive = false;
            this.wakeEndpointWaiters();
        }
    }
    /** Tracks an in-flight launch scoped by `scopeKey` without creating a second unhandled rejection chain (R2.01 / P1.03). */
    trackLaunch(scopeKey, work) {
        let release;
        const settled = new Promise((resolve) => { release = resolve; });
        let bucket = this.activeLaunchesByScope.get(scopeKey);
        if (!bucket) {
            bucket = new Set();
            this.activeLaunchesByScope.set(scopeKey, bucket);
        }
        bucket.add(settled);
        if (!this.detached)
            this.options.onActivityChange?.();
        return work().finally(() => {
            bucket.delete(settled);
            if (bucket.size === 0)
                this.activeLaunchesByScope.delete(scopeKey);
            if (!this.detached)
                this.options.onActivityChange?.();
            release();
        });
    }
    isConfirmedNoSpawnError(error) {
        if (error instanceof LaunchError)
            return true;
        if (error instanceof OpFailure && (error.code === "hc_unavailable" || error.code === "paused"))
            return true;
        const kind = error?.kind;
        return kind === "spawn_failed" || kind === "name_taken" || kind === "unavailable";
    }
    register(terminal, engine, nativeId, cwd, accountId, launchOptions, ownership) {
        const { permissions, effort } = launchOptions ?? {};
        for (const [address, lost] of this.lostTerminals) {
            if (address === terminal.address || (lost.owner.engine === engine && lost.owner.nativeId === nativeId))
                this.lostTerminals.delete(address);
        }
        const now = Date.now();
        const syntheticPidMode = Boolean(this.options.endProcess && !this.options.readProcessCreateTime);
        // Only mark provenOwned when complete launch receipt (address, valid pid, and OS createTime in non-synthetic mode) is present (P1.06).
        const hasCompleteReceipt = Boolean(ownership &&
            ownership.launchId &&
            ownership.scopeKey &&
            terminal.address &&
            Number.isInteger(terminal.pid) &&
            terminal.pid > 1 &&
            (Boolean(ownership.processCreateTime) || syntheticPidMode));
        const info = {
            address: terminal.address,
            instance: terminalInstance(terminal),
            engine,
            nativeId,
            cwd,
            registeredAt: now,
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
                    originSource: "launched",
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
    resolveContinueAccount(engine, ref, configDir, explicitAccountId) {
        if (explicitAccountId) {
            const chosen = this.accounts.resolveById(explicitAccountId, engine);
            if (!chosen)
                throw new OpFailure("not_found", "账号不存在");
            if (configDir && !this.accountMatchesConfigDir(chosen, configDir)) {
                throw new OpFailure("conflict", "目标账号与原会话不共享历史目录，无法直接恢复");
            }
            return chosen;
        }
        const persistedAccId = this.store.getSessionAccount(ref);
        if (persistedAccId) {
            const persisted = this.accounts.resolveById(persistedAccId, engine);
            if (!persisted)
                throw new OpFailure("not_found", "该会话绑定的账号已被移除");
            if (!configDir || this.accountMatchesConfigDir(persisted, configDir))
                return persisted;
            // Persisted binding no longer matches the session's directory: re-resolve strictly from directory.
            const strict = this.accounts.matchByConfigDirStrict(engine, configDir);
            if (strict.kind === "unique") {
                this.store.setSessionAccount(ref, strict.account.row.id);
                return strict.account;
            }
            throw new OpFailure("conflict", strict.kind === "ambiguous"
                ? "该目录对应多个共享账号且原绑定已失效，请显式选择账号"
                : "会话历史目录与已绑定账号不一致，无法确认账号隔离环境");
        }
        const strict = this.accounts.matchByConfigDirStrict(engine, configDir);
        if (strict.kind === "unique")
            return strict.account;
        if (strict.kind === "ambiguous") {
            throw new OpFailure("conflict", "该目录对应多个共享账号且无绑定记录，请显式选择账号");
        }
        return null;
    }
    assertAccountIdle(targetId, message, opts) {
        for (const [address] of this.terminals) {
            const acc = this.accountIdForTerminal(address);
            if (acc === targetId)
                throw new OpFailure("conflict", message);
        }
        if (opts?.includeActiveAuth && this.accountAuth.hasActiveForAccount(targetId)) {
            throw new OpFailure("conflict", message);
        }
        const resolvedAgy = this.accounts.resolveById(targetId, "agy");
        if (resolvedAgy
            && (this.agy.hasActiveSessionForDir(resolvedAgy.effectiveDir)
                || (opts?.includeActiveAuth
                    ? this.accountAuth.hasActiveForDir(resolvedAgy.effectiveDir, this.platform)
                    : this.accountAuth.hasTerminatingForDir(resolvedAgy.effectiveDir, this.platform)))) {
            throw new OpFailure("conflict", message);
        }
    }
    accountMatchesConfigDir(resolved, configDir) {
        if (!configDir)
            return false;
        const target = normalizeFsKey(configDir, this.platform);
        if (normalizeFsKey(resolved.effectiveDir, this.platform) === target)
            return true;
        if (resolved.codexLayout && normalizeFsKey(resolved.codexLayout.sharedHomePath, this.platform) === target)
            return true;
        return false;
    }
    /** Returns true if a terminal's bound CODEX_HOME equals `rowConfigDir` directly or is a configured shadow home sharing it. */
    codexHomeMatches(boundHome, rowConfigDir) {
        if (normalizeDir(boundHome, this.platform) === normalizeDir(rowConfigDir, this.platform))
            return true;
        const boundKey = normalizeFsKey(boundHome, this.platform);
        const rowKey = normalizeFsKey(rowConfigDir, this.platform);
        return this.accounts.allResolved("codex").some((acc) => (acc.codexLayout?.mode === "authOverlay"
            && normalizeFsKey(acc.codexLayout.effectiveHomePath, this.platform) === boundKey
            && normalizeFsKey(acc.codexLayout.sharedHomePath, this.platform) === rowKey));
    }
    applyAccountEnv(plan, engine, resolved) {
        const base = this.options.env ?? process.env;
        // Unconditionally clear host session/auth vars because a long-lived herdr-core daemon may hold
        // stale env vars that are absent from the current Node process.env.
        if (engine === "claude") {
            stripEnvVars(plan.env, CLAUDE_STRIP_ENV_VARS, this.platform);
            for (const k of CLAUDE_STRIP_ENV_VARS)
                plan.env[k] = "";
        }
        if (!resolved.row.builtIn) {
            stripEnvVars(plan.env, HOST_AUTH_STRIP_ENV_VARS, this.platform);
            for (const k of HOST_AUTH_STRIP_ENV_VARS)
                plan.env[k] = "";
        }
        assignEnvVars(plan.env, this.accounts.processEnv(resolved, base), this.platform);
        if (engine === "codex") {
            plan.argv.push(...this.accounts.extraLaunchArgs(resolved));
        }
    }
    /** Waits (bounded) until the new session appears in the list, so Core knows it before the reply.
     * When a managed terminal exits during startup, fail immediately instead of returning a dead ref. */
    async awaitRow(ref, budget, terminalAddress, ownership) {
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
                }
                catch (error) {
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
                        if (last)
                            detail = `：${clipUnits(last, 160)}`;
                    }
                    catch {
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
            if (this.discovery.get(ref))
                break;
            await sleep(Math.min(500, Math.max(0, end - Date.now())));
        }
        if (!this.discovery.get(ref) && terminalAddress && this.terminals.has(terminalAddress) && !this.detached) {
            this.track(this.screens.scan());
        }
    }
    /** The session a `start` forks, checked before anything is launched. A fork runs where the parent
     * does (the CLI finds a transcript by its project directory) and, unlike `continue`, may run while
     * the parent is open elsewhere: it only reads the parent's history. */
    forkSource(args) {
        if (!args.forkFrom)
            return null;
        const parent = parseCliRef(args.forkFrom);
        if (!parent || parent.engine !== args.engine)
            throw new OpFailure("invalid");
        // ZCode and non-forking harnesses have no fork flag; a blank session in its place would look like a fork that lost its context
        if (!harnessFor(args.engine)?.features.fork)
            throw new OpFailure("invalid", "此入口不支持分叉");
        if (args.worktree)
            throw new OpFailure("invalid", "分叉不能同时新建工作树");
        const row = this.session(args.forkFrom);
        const transcript = this.discovery.transcriptFor(args.forkFrom);
        if (!transcript)
            throw new OpFailure("invalid", "此会话没有本地记录，无法分叉");
        return { nativeId: parent.nativeId, row, transcript, ...(args.forkAt ? { at: args.forkAt } : {}) };
    }
    async opStart(args, budget) {
        const requestId = args.worktree?.requestId;
        if (!requestId)
            return this.runStart(args, budget);
        const inflight = this.activeStarts.get(requestId);
        if (inflight)
            return inflight;
        const storedKey = `start-req:${requestId}`;
        const cached = this.store.opEntry(storedKey);
        if (cached?.state === "done" && cached.reply.ok && cached.reply.result) {
            const parsed = parseCliOpResult("start", cached.reply.result);
            if (parsed &&
                (!parsed.ref.startsWith("agy:") || this.agy.rows().some((row) => cliRef("agy", row.nativeId) === parsed.ref)) &&
                (!parsed.ref.startsWith("zcode:") || this.zcode.rows().some((row) => cliRef("zcode", row.nativeId) === parsed.ref)) &&
                (parsed.ref.startsWith("agy:") || parsed.ref.startsWith("zcode:") || !!this.discovery.get(parsed.ref) || !!this.addressFor(parsed.ref))) {
                return parsed;
            }
        }
        const task = this.runStart(args, budget).then((result) => {
            this.store.beginOp(storedKey, "start");
            this.store.finishOp(storedKey, { ok: true, result: result });
            return result;
        }).finally(() => {
            if (this.activeStarts.get(requestId) === task)
                this.activeStarts.delete(requestId);
        });
        this.activeStarts.set(requestId, task);
        return task;
    }
    async runStart(args, budget) {
        const startScopeKey = this.getScopeKey();
        const startScopeEpoch = this.scopeEpoch;
        if (this.stoppingScopes.has(startScopeKey))
            throw new OpFailure("paused", "正在停止本机后台任务");
        refuseUnsupportedLaunchOptions(args.engine, args);
        const fork = this.forkSource(args);
        if (args.branch && (fork || args.worktree || args.createDir)) {
            throw new OpFailure("invalid", "切换分支不能与分叉、新建目录或新建工作树同时使用");
        }
        if (args.createDir) {
            // a folder typed in the picker that did not exist yet; a worktree needs an existing repository
            if (fork || args.worktree)
                throw new OpFailure("invalid", "新建目录不能同时分叉或新建工作树");
            try {
                await ensureDir(args.cwd);
            }
            catch (error) {
                throw new OpFailure("invalid", "无法创建目录：" + String(error.code ?? "error"));
            }
        }
        const customStart = this.driver(args.engine)?.start;
        if (customStart) {
            return this.trackLaunch(startScopeKey, async () => {
                if (this.stoppingScopes.has(startScopeKey) || this.scopeEpoch !== startScopeEpoch)
                    throw new OpFailure("paused", "正在停止本机后台任务");
                if (args.engine === "agy") {
                    const resolvedAgy = this.accounts.resolveById(args.accountId, "agy");
                    if (args.accountId && !resolvedAgy)
                        throw new OpFailure("not_found", "账号不存在");
                    if (resolvedAgy && !resolvedAgy.row.builtIn) {
                        await this.accounts.prepareForUse(resolvedAgy).catch((error) => {
                            throw new OpFailure("conflict", error instanceof Error ? error.message : "账号目录不可用");
                        });
                    }
                }
                let cwd = args.cwd;
                if (args.worktree) {
                    const built = await this.git.worktree(cwd, args.worktree.branch, args.worktree.requestId, {
                        platform: this.platform,
                        ...(args.worktree.baseBranch ? { baseBranch: args.worktree.baseBranch } : {}),
                    });
                    if (built.source === "failed" || !built.worktree)
                        throw new OpFailure("invalid", built.error ?? "无法创建工作树");
                    cwd = built.worktree;
                }
                cwd = await validateCwd(cwd, { platform: this.platform, env: this.options.env });
                if (args.branch) {
                    const switched = await this.git.switchBranch(cwd, args.branch, args.branchDirty, args.branchCreate === true);
                    if (!switched.ok)
                        throw new OpFailure("invalid", switched.error);
                }
                if (this.stoppingScopes.has(startScopeKey) || this.scopeEpoch !== startScopeEpoch)
                    throw new OpFailure("paused", "正在停止本机后台任务");
                if (args.accountId || !this.options.claudeDirs || args.engine === "agy") {
                    const resolved = this.accounts.resolveById(args.accountId, args.engine);
                    if (args.accountId && !resolved)
                        throw new OpFailure("not_found", "账号不存在");
                    const version = resolved ? this.accounts.accountVersion(resolved.row.id) : undefined;
                    const pinnedDirKey = resolved ? normalizeFsKey(resolved.effectiveDir, this.platform) : undefined;
                    if (resolved && !resolved.row.builtIn) {
                        await this.accounts.prepareForUse(resolved).catch((error) => {
                            throw new OpFailure("conflict", error instanceof Error ? error.message : "账号目录不可用");
                        });
                    }
                    if (this.stoppingScopes.has(startScopeKey) || this.scopeEpoch !== startScopeEpoch)
                        throw new OpFailure("paused", "正在停止本机后台任务");
                    let target;
                    if (resolved) {
                        const current = this.accounts.resolveById(resolved.row.id, args.engine);
                        if (!current)
                            throw new OpFailure("not_found", "账号不存在");
                        if (this.accounts.accountVersion(resolved.row.id) !== version
                            || normalizeFsKey(current.effectiveDir, this.platform) !== pinnedDirKey) {
                            throw new OpFailure("conflict", "账号配置已变更，请重试");
                        }
                        target = { dir: current.effectiveDir, builtIn: current.row.builtIn, accountId: current.row.id };
                    }
                    const started = await customStart(args, cwd, budget, target);
                    if (resolved && !this.store.isClosed && this.accounts.resolveById(resolved.row.id, args.engine)) {
                        this.store.setSessionAccount(started.ref, resolved.row.id);
                    }
                    if (args.team?.runId)
                        this.workerTeamRunByRef.set(started.ref, args.team.runId);
                    return started;
                }
                const started = await customStart(args, cwd, budget);
                if (args.team?.runId)
                    this.workerTeamRunByRef.set(started.ref, args.team.runId);
                return started;
            });
        }
        if (args.branch) {
            const checkedCwd = await validateCwd(args.cwd, { platform: this.platform, env: this.options.env });
            const switched = await this.git.switchBranch(checkedCwd, args.branch, args.branchDirty, args.branchCreate === true);
            if (!switched.ok)
                throw new OpFailure("invalid", switched.error);
        }
        const size = clampTermSize(args.cols, args.rows);
        const features = harnessFor(args.engine)?.features;
        const preassigned = features?.hooks === true;
        const claudeFork = !!fork && args.engine === "claude";
        // a Claude branch is a copied transcript under an id chosen here (see copyClaudeTranscript)
        let nativeId = preassigned || claudeFork ? randomUUID() : undefined;
        const newCodex = args.engine === "codex" && !fork;
        const known = new Set();
        // A worktree start builds the tree here first; the requestId dedups so a
        // retried request reuses the tree it already created. Checking out a large
        // repository takes seconds, so the terminal, the CLI and the hooks get ready meanwhile.
        const tree = args.worktree
            ? this.git.worktree(args.cwd, args.worktree.branch, args.worktree.requestId, {
                platform: this.platform,
                ...(args.worktree.baseBranch ? { baseBranch: args.worktree.baseBranch } : {}),
            })
            : null;
        let resolvedAccount = null;
        if (fork) {
            const parentRef = cliRef(fork.row.engine, fork.row.nativeId);
            resolvedAccount = this.resolveContinueAccount(fork.row.engine, parentRef, fork.row.configDir, args.accountId);
        }
        else if (args.accountId || !this.options.claudeDirs) {
            resolvedAccount = this.accounts.resolveById(args.accountId, args.engine);
            if (args.accountId && !resolvedAccount)
                throw new OpFailure("not_found", "账号不存在");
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
                for (const row of this.discovery.snapshot())
                    if (row.engine === args.engine)
                        known.add(cliRef(args.engine, row.nativeId));
            }),
        ]);
        let cwd = fork ? fork.row.cwd : args.cwd;
        if (tree) {
            const built = await tree;
            if (built.source === "failed" || !built.worktree)
                throw new OpFailure("invalid", built.error ?? "无法创建工作树");
            cwd = built.worktree;
        }
        const isolatedBaseEnv = resolvedAccount
            ? this.accounts.buildIsolatedEnv(resolvedAccount, this.options.env ?? process.env)
            : this.options.env;
        const launchContext = { platform: this.platform, env: isolatedBaseEnv, homedir: this.options.homedir };
        let noDaemon = false;
        let codexHome;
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
        }
        else if (fork && args.engine === "codex") {
            cwd = await validateCwd(cwd, launchContext);
            const home = this.launchEnvironment("codex", fork.row.configDir).CODEX_HOME ?? fork.row.configDir;
            // a reply's turn as items carry it: the turn's first item, `<native turn id>:started`
            const lastTurnId = fork.at ? /^(.+):started$/.exec(fork.at.turnId ?? "")?.[1] : undefined;
            if (fork.at && !lastTurnId)
                throw new OpFailure("not_found", "找不到这条回复所在的轮次");
            const forked = await (this.options.forkCodexThread ?? forkCodexThread)({ executable, home, cwd, parentId: fork.nativeId, ...(lastTurnId ? { lastTurnId } : {}) }, launchContext)
                .catch((error) => {
                // `codex fork` only copies the whole thread: a branch from one reply cannot fall back to it
                if (lastTurnId)
                    throw new OpFailure("invalid", error instanceof DaemonError ? error.message : "这台电脑的 Codex 不支持从指定回复分支");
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
        const launchId = randomUUID();
        const scopeKey = this.getScopeKey();
        const plan = await planLaunch({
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
        }, { platform: this.platform, ...(this.options.env ? { env: this.options.env } : {}), ...(this.options.homedir ? { homedir: this.options.homedir } : {}) });
        if (args.engine === "codex")
            plan.labels[FIRST_CODEX_INPUT] = "1";
        // a worker's terminal is retired once Core reports its collaboration closed
        if (args.team)
            plan.labels[TEAM_RUN_LABEL] = args.team.runId;
        if (noDaemon)
            plan.argv.push("--no-daemon");
        if (codexHome)
            plan.env.CODEX_HOME = codexHome;
        if (resolvedAccount) {
            this.applyAccountEnv(plan, args.engine, resolvedAccount);
        }
        const overrides = await this.applyLaunchOverrides(plan);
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
                    if (prompt)
                        plan.argv.push("-c", `developer_instructions=${JSON.stringify(prompt)}`);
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
        if (fork && !resolvedAccount)
            plan.env = { ...plan.env, ...this.launchEnvironment(args.engine, fork.row.configDir) };
        if (args.engine === "codex" && !(this.platform === "win32" && isCmdScript(executable))) {
            plan.argv.push(...this.codexDisableNativeMcpArgs(plan.env, codexHome ?? (fork && !resolvedAccount ? fork.row.configDir : undefined)));
        }
        let claudeSettingsWritten = false;
        let relayPort;
        if (nativeId) {
            const observerBase = resolvedAccount
                ? this.accounts.buildIsolatedEnv(resolvedAccount, this.options.env ?? process.env)
                : (this.options.env ?? process.env);
            const observer = await this.streamObserver.sessionLaunchFor(args.engine, nativeId, { ...observerBase, ...plan.env }, { claudeConfigDir: (args.engine === "claude" ? resolvedAccount?.effectiveDir : undefined) ?? fork?.row.configDir, cwd: plan.cwd, extraSettingsEnv: overrides });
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
        const launchConfigDir = targetConfigDir ?? codexHome ?? "";
        if (this.stoppingScopes.has(scopeKey) || this.scopeEpoch !== startScopeEpoch)
            throw new OpFailure("paused", "正在停止本机后台任务");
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
                let runResult;
                this.pendingLaunchSettlements += 1;
                try {
                    try {
                        if (this.detached || this.store.isClosed || this.stoppingScopes.has(scopeKey) || this.scopeEpoch !== startScopeEpoch || this.hc !== hc || (hcSocket && this.hcScope?.socket !== hcSocket)) {
                            throw new OpFailure("paused", "正在停止本机后台任务");
                        }
                        if (hcSocket && !this.store.isClosed && this.hcRegisteredGen !== null) {
                            const activeReg = this.store.registeredHcEndpoints(scopeKey).find((r) => r.socket === hcSocket);
                            if (!activeReg) {
                                if (this.hc === hc)
                                    this.dropHc();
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
                        }
                        catch (error) {
                            if (this.isConfirmedNoSpawnError(error) && !this.store.isClosed) {
                                this.store.markLaunchEnded(launchId);
                            }
                            throw error;
                        }
                    }
                    finally {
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
                        this.register(spawned, args.engine, nativeId ?? null, plan.cwd, resolvedAccount?.row.id ?? null, launchOptions, {
                            launchId,
                            scopeKey,
                            processCreateTime,
                            configDir: launchConfigDir,
                            hcGeneration: runResult.hcGeneration,
                        });
                    }
                    return spawned;
                }
                finally {
                    this.pendingLaunchSettlements -= 1;
                    this.maybeCloseDeferredStore();
                }
            }
            finally {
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
        const claim = { address: terminal.address, launchId, scopeKey, hcGeneration: spawnedHcGen, cwd: plan.cwd, launchedAt, known };
        this.pending.push(claim);
        this.armExpiry();
        const ref = await this.waitClaim(claim, Math.min(20_000, Math.max(0, budget - 3000)));
        if (ref) {
            if (resolvedAccount && !this.store.isClosed)
                this.store.setSessionAccount(ref, resolvedAccount.row.id);
            return { ref, terminal: terminal.address, cwd: plan.cwd };
        }
        // No session file yet: persist provisionalRef -> launchId mapping so stop_session can stop it before claim (P1.05).
        const provisionalRef = cliRef("codex", `pending-${randomBytes(4).toString("hex")}`);
        claim.provisionalRef = provisionalRef;
        const termInfo = this.scopeEpoch === startScopeEpoch ? this.terminals.get(terminal.address) : undefined;
        if (termInfo && termInfo.launchId === launchId)
            termInfo.provisionalRef = provisionalRef;
        if (!this.store.isClosed)
            this.store.setProvisionalRef(launchId, provisionalRef);
        return { ref: provisionalRef, terminal: terminal.address, cwd: plan.cwd };
    }
    armExpiry() {
        if (this.expiryTimer || this.detached)
            return;
        this.expiryTimer = setTimeout(() => {
            this.expiryTimer = null;
            this.tryClaims();
            if (this.pending.length > 0)
                this.armExpiry();
        }, 15_000);
        this.expiryTimer.unref?.();
    }
    async opContinue(args, budget, beforeRecoveryLaunch) {
        const continueScopeKey = this.getScopeKey();
        const continueScopeEpoch = this.scopeEpoch;
        if (this.stoppingScopes.has(continueScopeKey))
            throw new OpFailure("paused", "正在停止本机后台任务");
        const parsed = parseCliRef(args.ref);
        if (!parsed)
            throw new OpFailure("invalid");
        refuseUnsupportedLaunchOptions(parsed.engine, args);
        const existing = this.session(args.ref);
        const customContinueDriver = this.driver(parsed.engine)?.continueSession;
        if (customContinueDriver) {
            const customResult = await this.trackLaunch(continueScopeKey, async () => {
                if (this.stoppingScopes.has(continueScopeKey) || this.scopeEpoch !== continueScopeEpoch)
                    throw new OpFailure("paused", "正在停止本机后台任务");
                if (parsed.engine === "agy") {
                    const chosen = this.resolveContinueAccount("agy", args.ref, existing.configDir, args.accountId);
                    if (chosen && !chosen.row.builtIn) {
                        await this.accounts.prepareForUse(chosen).catch((error) => {
                            throw new OpFailure("conflict", error instanceof Error ? error.message : "账号目录不可用");
                        });
                    }
                }
                return customContinueDriver(args, existing, budget);
            });
            if (customResult)
                return customResult;
        }
        const hc = await this.requireHc();
        await this.refreshTerminals();
        const mapped = this.addressFor(args.ref);
        if (mapped && beforeRecoveryLaunch)
            throw new OpFailure("open_elsewhere");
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
        await this.discovery.refresh({ flush: true });
        const row = this.session(args.ref);
        const writer = this.otherWriter(row);
        if (writer === "yes")
            throw new OpFailure("open_elsewhere");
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
            this.launchOptions(parsed.engine, args, effectiveConfigDir, row.model, previousPermissions),
            this.driver(parsed.engine)?.extraEnv?.() ?? Promise.resolve({}),
        ]);
        const launchId = randomUUID();
        const scopeKey = this.getScopeKey();
        const plan = await planLaunch({ engine: parsed.engine, mode: "resume", nativeId: parsed.nativeId, key: parsed.nativeId, cwd: row.cwd, executable, ...(hooks ? { hooks } : {}), scopeKey, launchId, ...launchOptions }, { platform: this.platform, ...(this.options.env ? { env: this.options.env } : {}), ...(this.options.homedir ? { homedir: this.options.homedir } : {}) });
        const isWorker = this.isWorkerSession(args.ref);
        const teamEnv = await this.teamSessionEnv(args.ref, isWorker);
        plan.env = { ...plan.env, ...this.launchEnvironment(parsed.engine, effectiveConfigDir), ...extraEnv, ...teamEnv };
        if (resolvedContinueAccount) {
            this.applyAccountEnv(plan, parsed.engine, resolvedContinueAccount);
        }
        const overrides = await this.applyLaunchOverrides(plan);
        const observerBase = resolvedContinueAccount
            ? this.accounts.buildIsolatedEnv(resolvedContinueAccount, this.options.env ?? process.env)
            : (this.options.env ?? process.env);
        const observer = await this.streamObserver.sessionLaunchFor(parsed.engine, parsed.nativeId, { ...observerBase, ...plan.env }, { claudeConfigDir: effectiveConfigDir, cwd: plan.cwd, extraSettingsEnv: overrides });
        plan.env = { ...plan.env, ...observer.env };
        plan.labels[RELAY_LABEL] = observer.port ? String(observer.port) : "off";
        if (observer.argv.length) {
            plan.argv.push(...observer.argv);
        }
        else {
            await this.writeClaudeLaunchSettings(parsed.engine, plan, overrides);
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
                    allowInAsk: this.teamConfig.allowNexInAsk,
                    takenServerNames: this.codexTakenMcpNames(plan.env, effectiveConfigDir),
                }));
            }
        }
        const launchConfigDir = effectiveConfigDir ?? "";
        if (this.stoppingScopes.has(scopeKey) || this.scopeEpoch !== continueScopeEpoch)
            throw new OpFailure("paused", "正在停止本机后台任务");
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
                let runResult;
                this.pendingLaunchSettlements += 1;
                try {
                    try {
                        if (this.detached || this.store.isClosed || this.stoppingScopes.has(scopeKey) || this.scopeEpoch !== continueScopeEpoch || this.hc !== hc || (hcSocket && this.hcScope?.socket !== hcSocket)) {
                            throw new OpFailure("paused", "正在停止本机后台任务");
                        }
                        if (hcSocket && !this.store.isClosed && this.hcRegisteredGen !== null) {
                            const activeReg = this.store.registeredHcEndpoints(scopeKey).find((r) => r.socket === hcSocket);
                            if (!activeReg) {
                                if (this.hc === hc)
                                    this.dropHc();
                                throw new OpFailure("hc_unavailable", "终端管理器端点已被回收，请重试");
                            }
                        }
                        beforeRecoveryLaunch?.();
                        const hcContext = {
                            launchId,
                            scopeKey,
                            scopeEpoch: continueScopeEpoch,
                            socket: hcSocket,
                            hcGeneration: this.hcGeneration,
                            registeredGen: this.hcRegisteredGen,
                            holdsCrossLock: Boolean(releaseCross),
                        };
                        this.store.recordLaunchIntent({
                            launchId,
                            scopeKey,
                            engine: parsed.engine,
                            nativeId: parsed.nativeId,
                            accountId: resolvedContinueAccount?.row.id ?? null,
                            cwd: plan.cwd,
                            configDir: launchConfigDir,
                        });
                        try {
                            runResult = await this.runTerminal(hc, parsed.engine, plan, clampTermSize(args.cols ?? size.cols, args.rows ?? size.rows), hcContext);
                        }
                        catch (error) {
                            if (this.isConfirmedNoSpawnError(error) && !this.store.isClosed) {
                                this.store.markLaunchEnded(launchId);
                            }
                            throw error;
                        }
                    }
                    finally {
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
                        });
                    }
                    return spawned;
                }
                finally {
                    this.pendingLaunchSettlements -= 1;
                    this.maybeCloseDeferredStore();
                }
            }
            finally {
                releaseEndpoint();
            }
        });
        if (this.detached || this.scopeEpoch !== continueScopeEpoch || this.getScopeKey() !== scopeKey) {
            throw new OpFailure("paused", "作用域已切换");
        }
        const ownership = { launchId, scopeKey, scopeEpoch: continueScopeEpoch, hcGeneration: spawnedHcGen };
        if (features?.unknownWriterCheck && writer === "unknown")
            await this.checkEarlyExit(spawnedHc, terminal.address, ownership);
        await this.awaitRow(args.ref, budget - 1000, terminal.address, ownership);
        this.discovery.reapply({ flush: true });
        return { ref: args.ref, terminal: terminal.address };
    }
    /** Whether another process writes this session. The scan just ran: a running or idle row has a live
     * process or writer lock; a stopped row whose harness lacks locks may still have another writer. */
    otherWriter(row) {
        if (row.state !== "stopped")
            return "yes";
        return harnessFor(row.engine)?.features.unknownWriterCheck && row.writerUnknown === true ? "unknown" : "no";
    }
    /** Codex gives no lock file to check: a terminal that dies at once with a "writer" complaint means someone else has the session. */
    async checkEarlyExit(hc, address, ownership) {
        const end = Date.now() + (this.options.settleMs ?? 5000);
        while (Date.now() < end) {
            if (ownership && (this.scopeEpoch !== ownership.scopeEpoch || this.getScopeKey() !== ownership.scopeKey || this.hcGeneration !== ownership.hcGeneration)) {
                return;
            }
            let finished = false;
            try {
                finished = (await hc.get(address)).state !== "live";
            }
            catch (error) {
                finished = hcErrorCode(error) === "stopped";
            }
            if (ownership && (this.scopeEpoch !== ownership.scopeEpoch || this.getScopeKey() !== ownership.scopeKey || this.hcGeneration !== ownership.hcGeneration)) {
                return;
            }
            if (finished) {
                let screen = "";
                try {
                    screen = (await hc.read(address, { lines: 40 })).text;
                }
                catch {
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
                if (/writer|already (in use|open|running)|another (process|instance)|locked|占用|正在使用/i.test(screen))
                    throw new OpFailure("open_elsewhere");
                throw new OpFailure("unknown", "the session ended right after it started");
            }
            await sleep(250);
        }
    }
    terminalOf(ref) {
        const address = this.addressFor(ref);
        if (address)
            return address;
        const row = this.discovery.get(ref);
        if (!row)
            throw new OpFailure("not_found");
        throw new OpFailure(row.state === "stopped" ? "stopped" : "not_in_terminal");
    }
    /** A session outside nex_bot's terminals that its harness driver can still write to. */
    async sendOutside(args, row, steer = false) {
        const sent = await this.driver(row.engine)?.sendOutside?.(args, row, steer);
        if (sent)
            return sent;
        throw new OpFailure("not_in_terminal");
    }
    cancelTerminalGuards() {
        this.lostTerminals.clear();
        for (const op of this.compactions.values())
            op.abort();
        for (const op of this.settingChanges.values())
            op.abort();
        this.codexRecovery.abort();
        this.codexRecovery = new AbortController();
    }
    async opCompact(args, deadline) {
        const key = this.scopeRefKey(args.ref);
        if (this.busyRefs.has(key) || this.compactions.has(key))
            throw new OpFailure("busy");
        const op = new AbortController();
        this.compactions.set(key, op);
        const stopped = new Promise((_, reject) => {
            op.signal.addEventListener("abort", () => reject(new OpFailure("unknown", "无法确认压缩结果，请先检查会话记录")), { once: true });
        });
        try {
            // The bridge's outer deadline only stops waiting. Also invalidate a late
            // beforeSend callback and cancel polling on timeout, Stop or disconnect.
            const result = await withDeadline(Promise.race([this.sendCompact(args, deadline, op.signal), stopped]), Math.max(1, deadline - Date.now()));
            this.scheduleRefresh();
            this.track(this.refreshSessions());
            return result;
        }
        finally {
            op.abort();
            if (this.compactions.get(key) === op)
                this.compactions.delete(key);
        }
    }
    /** A native command, never a prompt. In particular, no opSend routing, queue,
     * automatic resume or fallback, and never use an ordinary user-message ACK. */
    async sendCompact({ ref, requestedAt, instructions }, deadline, signal) {
        const link = this.link_, hc = this.hc;
        if (!link || this.detached)
            throw new OpFailure("device_offline");
        const { engine, nativeId, configDir } = this.session(ref);
        if (engine !== "claude" && engine !== "codex")
            throw new OpFailure("invalid");
        const address = this.terminalOf(ref);
        if (!hc || hc.state().status !== "ready")
            throw new OpFailure("hc_unavailable");
        const gate = this.terminals.get(address)?.firstCodexInput;
        const file = this.discovery.transcriptFor(ref);
        if (!file)
            throw new OpFailure("read_only", "无法读取会话记录，请稍后重试");
        const check = (idle) => {
            signal.throwIfAborted();
            if (Date.now() >= deadline)
                throw new DeadlineError();
            if (this.detached || this.link_ !== link || this.hc !== hc || hc.state().status !== "ready")
                throw new OpFailure("device_offline");
            const row = this.discovery.get(ref), owner = this.terminals.get(address);
            if (!row || row.liveIn !== "nexbot" || row.terminal !== address || row.sendVia !== "terminal" || row.configDir !== configDir ||
                row.archived || this.addressFor(ref) !== address || this.discovery.transcriptFor(ref) !== file || owner?.nativeId !== nativeId ||
                owner.firstCodexInput !== gate || this.modelPathStale(owner))
                throw new OpFailure("stopped");
            if (idle && (row.waitingFor || this.hooks?.pendingFor(ref) || this.screens.hasPendingFor(ref) || this.codexQuestions.hasPendingFor(ref) ||
                (engine === "codex" && this.codexDaemons.hasPendingFor(nativeId))))
                throw new OpFailure("busy", CLI_COMPACT_BUSY_HINTS.blocked);
            if (idle && row.state !== "idle")
                throw new OpFailure("busy", CLI_COMPACT_BUSY_HINTS.changed);
        };
        let instance;
        const inspect = async (idle) => {
            check(idle);
            const [term, screen] = await Promise.all([hc.get(address), hc.read(address, { lines: 0 })]);
            check(idle);
            const label = term.labels["nexbot.native"], home = term.labels["nexbot.codex-home"];
            if (term.state !== "live" || term.address !== address || (instance !== undefined && instance !== terminalInstance(term)) || term.labels.nexbot !== "1" ||
                (term.labels["nexbot.scope"] && term.labels["nexbot.scope"] !== this.getScopeKey()) ||
                term.labels["nexbot.engine"] !== engine || (label !== nativeId && !(engine === "codex" && label === PENDING_NATIVE_ID)) ||
                (home && !this.codexHomeMatches(home, configDir)))
                throw new OpFailure("stopped");
            instance = terminalInstance(term);
            const failed = compactScreenFailure(screen.text);
            if (!idle)
                return { failed, frame: "", term, state: undefined, screen };
            const state = terminalStatus(term);
            if (state === "blocked" || parsePromptScreen(screen.text))
                throw new OpFailure("busy", CLI_COMPACT_BUSY_HINTS.blocked);
            if (state !== "idle" && state !== "done")
                throw new OpFailure("busy", CLI_COMPACT_BUSY_HINTS.changed);
            if (engine === "codex") {
                if (!screen.complete)
                    throw new CodexInputBlocked("unstable");
                const composer = inspectCodexComposer(screen.text, term.cols, "idle", { cwd: term.cwd, nativeId });
                if (composer.frame === null)
                    throw new OpFailure("read_only", CODEX_INPUT_HINTS[composer.reason]);
                return { failed, frame: composer.frame, term, state, screen };
            }
            if (!emptyClaudePrompt(screen.text))
                throw new OpFailure("read_only", "请确认 Claude 输入框为空");
            return { failed, frame: "", term, state, screen };
        };
        const first = await inspect(true);
        const poll = await compactReceipt(file, engine, nativeId, requestedAt, signal).catch(() => {
            throw new OpFailure("read_only", "无法核对压缩记录，请稍后重试");
        });
        check(true);
        if (!poll)
            return { skipped: true };
        const text = engine === "claude" && instructions?.trim() ? `/compact ${instructions.trim()}` : "/compact";
        const giveUpMs = Math.max(1, Math.min(DRAFT_GIVE_UP_MS, Math.floor((deadline - Date.now()) / 2)));
        const skipped = new Error("already compacted");
        const unknown = new OpFailure("unknown", "无法确认压缩结果，请先检查会话记录，不要重复操作");
        const failed = new OpFailure("invalid", "压缩失败，请检查终端后重试");
        let previousFailure = first.failed;
        const daemonOwner = (term) => engine === "codex" && term.pid != null &&
            term.labels["nexbot.native"] === nativeId && !!term.labels["nexbot.codex-home"] &&
            this.codexHomeMatches(term.labels["nexbot.codex-home"], configDir) && !term.argv.includes("--no-daemon") &&
            !this.terminals.get(address)?.teamRun &&
            ![...this.terminals.values()].some(t => t.address !== address && t.engine === engine && t.nativeId === nativeId);
        const verify = async () => {
            const latest = await inspect(true);
            previousFailure = latest.failed;
            const prior = await poll(true).catch(() => "unknown");
            check(true);
            if (prior === "complete")
                throw skipped;
            if (prior || latest.frame !== first.frame || latest.term.turn !== first.term.turn)
                throw new OpFailure("busy", CLI_COMPACT_BUSY_HINTS.changed);
            return latest;
        };
        let native = false;
        if (daemonOwner(first.term) && this.codexDaemons.threads(configDir)?.has(nativeId)) {
            try {
                native = await this.codexDaemons.compactLoaded(configDir, nativeId, async () => {
                    const latest = await verify();
                    if (!daemonOwner(latest.term) || this.streams.hasWriter(address))
                        throw new OpFailure("busy", CLI_COMPACT_BUSY_HINTS.changed);
                });
            }
            catch (error) {
                if (error === skipped)
                    return { skipped: true };
                if (error instanceof DaemonError && error.code === "busy")
                    throw new OpFailure("busy", CLI_COMPACT_BUSY_HINTS.changed);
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
                const params = { terminal: address, text, if: "idle" };
                await hc.sendGuarded(params, { signal, giveUpMs, beforeSend: async () => {
                        await delay(settleMs[attempt], undefined, { signal });
                        const latest = await verify();
                        checkedDone = latest.state === "done";
                        if (acceptDone && checkedDone && !this.streams.hasWriter(address))
                            delete params.if;
                        if (Date.now() + giveUpMs >= deadline)
                            throw new OpFailure("busy", CLI_COMPACT_BUSY_HINTS.settling);
                        attempted = true;
                    } });
                break;
            }
            catch (error) {
                if (error === skipped)
                    return { skipped: true };
                if (!attempted)
                    throw error;
                // hc_draft also covers a timeout racing a successful paste.
                if (!(error instanceof HcError))
                    throw unknown;
                if (error.kind === "blocked")
                    throw new OpFailure("busy", CLI_COMPACT_BUSY_HINTS.blocked);
                const mismatch = error.kind === "status_mismatch";
                rejectedDone = mismatch && checkedDone;
                if (!refusedBeforeTyping(error))
                    throw unknown;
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
                if (result === "complete")
                    return { skipped: false };
                if (result === "failed")
                    throw failed;
                if (result === "unknown")
                    throw unknown;
                if (Date.now() >= nextScreen) {
                    const current = await inspect(false);
                    if (current.failed && !previousFailure)
                        throw failed;
                    previousFailure = current.failed;
                    if (mayFinishPaste && hc.enterGuarded) {
                        mayFinishPaste = false;
                        const allow = (term, screen) => {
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
                        }
                        catch {
                            // Keep polling for the original receipt. Never resend or retry the key.
                        }
                    }
                    nextScreen = Date.now() + 1500;
                }
                await delay(300, undefined, { signal });
            }
        }
        catch (error) {
            throw error === failed ? failed : unknown;
        }
    }
    codexDialogPending(ref) {
        return this.screens.hasPendingFor(ref) || this.codexDaemons.hasPendingFor(ref.slice(ref.indexOf(":") + 1));
    }
    /** Paste once after an owner/state check. Complete a verified stuck paste
     * with a guarded Enter, never by erasing a draft or pasting a second time. */
    async sendToEmptyCodex(args, address, gate, deadline, { steer = false, validateTerminal, checkQuestion } = {}) {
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
        let reason = "unavailable";
        const notReady = (block = reason) => new CodexInputBlocked(block);
        const slash = !steer && /^\/[\w-]+(?:\s|$)/.test(args.text.trimStart());
        const recover = args.recoverTerminal === address && !steer && !slash && !checkQuestion && !args.regenerateFrom;
        if (!plainCodexInput(slash ? args.text.trimStart().slice(1) : args.text))
            throw notReady("unsafe");
        let receipt = null;
        const instance = this.terminals.get(address)?.instance;
        let activeHc = null;
        let pastedIn;
        /** The terminal as it was when herdr-core refused a write before typing. */
        let refusedIn;
        let attempted = false;
        let expired = false;
        const ownsTerminal = (hc) => {
            const known = this.terminals.get(address);
            return !expired && !!link && !this.detached && this.link_ === link && this.hc === hc && !!nativeId &&
                !operationSignal?.aborted &&
                known?.nativeId === nativeId && known.instance === instance && known.firstCodexInput === gate && this.addressFor(args.ref) === address;
        };
        const inspectTerminal = (terminal) => {
            const label = terminal.labels["nexbot.native"];
            const row = this.discovery.get(args.ref);
            const home = terminal.labels["nexbot.codex-home"];
            if (terminal.address !== address || terminalInstance(terminal) !== instance || terminal.state !== "live" || terminal.labels.nexbot !== "1" ||
                terminal.labels["nexbot.engine"] !== "codex" || (label !== nativeId && label !== PENDING_NATIVE_ID) ||
                (home && row && !this.codexHomeMatches(home, row.configDir)))
                throw new OpFailure("stopped");
            validateTerminal?.(terminal);
            const state = terminalStatus(terminal);
            return { state, blocked: state === "blocked" || (row?.state === "waiting" && !checkQuestion) || this.codexDialogPending(args.ref) ||
                    (recover && (row?.state !== "idle" || !!row.waitingFor || !!this.hooks?.pendingFor(args.ref) || this.codexQuestions.hasPendingFor(args.ref))) };
        };
        const submit = async (afterMismatch) => {
            const hc = await this.requireHc();
            activeHc = hc;
            const prior = pastedIn;
            const params = { terminal: address, text: args.text, if: steer ? "working" : "idle" };
            const priorFile = prior && this.discovery.transcriptFor(args.ref);
            const refused = prior ?? refusedIn;
            const refusedFile = priorFile || (refused && this.discovery.transcriptFor(args.ref));
            const acceptDone = afterMismatch && refused && terminalStatus(refused) === "done" && refused.pid != null &&
                Number.isSafeInteger(refused.turn) && refusedFile && await codexTurnClosed(refusedFile).catch(() => false);
            const check = () => {
                if (expired || Date.now() >= readyBy)
                    throw notReady();
                this.throwIfSessionAborted(args.ref);
                if (!ownsTerminal(hc))
                    throw new OpFailure("stopped");
                checkQuestion?.();
            };
            const rollout = this.discovery.transcriptFor(args.ref);
            const expectedTurn = steer && rollout ? await activeCodexTurn(rollout).catch(() => { throw notReady("receipt"); }) : undefined;
            if (expectedTurn === null)
                throw new OpFailure("turn_changed");
            return hc.sendGuarded(params, { giveUpMs, signal: sendSignal, beforeSend: async () => {
                    let previousFrame = null;
                    let turn;
                    for (;;) {
                        check();
                        const [terminal, screen] = await Promise.all([hc.get(address), hc.read(address, { lines: 0 })]);
                        check();
                        const { state, blocked } = inspectTerminal(terminal);
                        if (prior && (prior.turn !== terminal.turn || blocked || this.streams.hasWriter(address) ||
                            !receipt?.unchangedSinceSubmit() || parsePromptScreen(screen.text)))
                            throw notReady("unstable");
                        if (steer && (state === "idle" || state === "done" || (turn !== undefined && turn !== terminal.turn)))
                            throw new OpFailure("turn_changed");
                        turn = terminal.turn;
                        const target = nativeId ? { cwd: terminal.cwd, nativeId } : undefined;
                        const composer = inspectCodexComposer(screen.text, terminal.cols, steer ? "working" : "idle", target);
                        const ready = steer ? state === "working" : state === "idle" || state === "done";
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
                            if (!file || (prior && file !== priorFile) || (steer && file !== rollout))
                                throw notReady("receipt");
                            receipt ??= await codexReceipt(file, nativeId, expectedTurn);
                            if (!receipt)
                                throw notReady("receipt");
                            if (steer && await activeCodexTurn(file).catch(() => { throw notReady("receipt"); }) !== expectedTurn)
                                throw new OpFailure("turn_changed");
                            if (checkQuestion && !(await this.codexQuestions.check(args.ref, file)))
                                throw notReady("receipt");
                            if ((steer || checkQuestion) && !receipt.unchangedSinceSubmit())
                                throw notReady("unstable");
                            if (acceptDone && state === "done" && terminal.turn === refused.turn)
                                delete params.if;
                            pastedIn = terminal;
                            break;
                        }
                        previousFrame = frame;
                        await delay(Math.min(frame ? 60 : 200, Math.max(1, readyBy - Date.now())), undefined, { signal: sendSignal });
                    }
                    // Recheck at the mutation boundary, even if a read / connection finished after the op expired.
                    check();
                    if (this.codexDialogPending(args.ref))
                        throw notReady("dialog");
                    attempted = true;
                } });
        };
        const receiptForSend = async () => {
            const handle = receipt, hc = activeHc, original = pastedIn;
            if (!handle)
                return "unconfirmed";
            const activeThread = steer ? nativeId : undefined;
            const confirmUntil = Math.min(deadline - 150, Date.now() + confirmMs);
            // Codex takes an Enter that closely follows typed-looking text for part of a paste, so any message, not only a
            // multi-line one, can stay in the input box and block every later send. Press it again, twice at most, and only
            // while the box still holds exactly this text. Keep looking until the receipt is due: a busy TUI can paint the
            // paste seconds later, and a running turn keeps writing records between a look and the key.
            let presses = 0;
            while (presses < 2 && (steer || Number.isSafeInteger(original?.turn)) && original?.pid != null && hc?.enterGuarded) {
                const firstUntil = Math.min(confirmUntil, Date.now() + Math.min(700, Math.max(1, Math.floor(confirmMs / 2))));
                const first = await handle.poll(args.text, firstUntil, activeThread).catch(() => "unavailable");
                if (first === "confirmed")
                    return "confirmed";
                if (first !== "timeout" || Date.now() >= confirmUntil || !ownsTerminal(hc))
                    return "unconfirmed";
                // A second live frame must still match after the first read, with no intervening rollout data.
                let pressed = false;
                const owner = this.terminals.get(address);
                const allow = (terminal, screen) => {
                    if (!ownsTerminal(hc) || this.terminals.get(address) !== owner || Date.now() >= confirmUntil || terminal.cols !== original.cols ||
                        terminal.labels["nexbot.native"] !== original.labels["nexbot.native"] ||
                        terminal.labels["nexbot.codex-home"] !== original.labels["nexbot.codex-home"])
                        return pressed = false;
                    const { state, blocked } = inspectTerminal(terminal);
                    checkQuestion?.();
                    const ready = steer ? state === "working" : (state === "idle" || state === "done") &&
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
                }
                catch {
                    // A failed guard or ambiguous key write can only be resolved by a receipt.
                }
                if (pressed)
                    presses++;
            }
            return await handle.confirmed(args.text, confirmUntil, activeThread).catch(() => false) ? "confirmed" : "unconfirmed";
        };
        const coldStart = startup > 0;
        // Right after Stop the TUI is still leaving the turn: herdr-core can refuse the first try before typing anything.
        const settling = !!validateTerminal;
        const sending = (async () => {
            let retryDone = false;
            for (let attempt = 0;; attempt++) {
                try {
                    return await submit(attempt > 0 && retryDone);
                }
                catch (error) {
                    const maxAttempts = checkQuestion ? 0 : recover ? 2 : coldStart || settling ? 5 : 0;
                    if (expired || !maxAttempts || !attempted || !refusedBeforeTyping(error) || attempt >= maxAttempts || Date.now() + 450 >= readyBy)
                        throw error;
                    retryDone = (recover || settling) && error.kind === "status_mismatch";
                    attempted = false;
                    if (!recover) {
                        refusedIn = pastedIn;
                        pastedIn = undefined;
                        const staleReceipt = receipt;
                        receipt = null;
                        await staleReceipt?.close().catch(() => { });
                    }
                    if (expired)
                        throw error;
                    await delay(recover ? 200 : Math.min(500, Math.max(1, readyBy - Date.now())), undefined, { signal: recoverySignal });
                }
            }
        })();
        try {
            // Also bound an unresponsive terminal.read or side connection. If no write began,
            // prevent its pending callback from submitting after the failure reply.
            const result = await withDeadline(sending, Math.max(1, readyBy + giveUpMs + 200 - Date.now()));
            const delivery = await receiptForSend();
            if (steer && delivery !== "confirmed")
                throw new OpFailure("unknown", "引导已提交，但未收到当前轮次的收件记录，请勿重复发送。");
            const owner = this.terminals.get(address);
            if (gate && delivery === "confirmed" && owner?.firstCodexInput === gate && owner.nativeId === nativeId)
                gate.confirmed = true;
            return { turn: Number.isSafeInteger(result.turn) && result.turn >= 0 ? result.turn : 0, started: !steer && delivery === "confirmed", delivery };
        }
        catch (error) {
            // An interrupt can race a successful paste. Never let Core retry it as busy.
            if (operationSignal?.aborted)
                throw new OpFailure(attempted ? "unknown" : "busy");
            if (error instanceof OpFailure)
                throw error;
            if (error instanceof HcError) {
                if (error.kind === "status_mismatch")
                    throw steer ? new OpFailure("turn_changed") : notReady("unstable");
                if (error.kind === "blocked")
                    throw notReady("dialog");
                if (error.kind === "unavailable" && /nothing was typed/i.test(`${error.message} ${error.hint}`)) {
                    throw steer && !checkQuestion ? new OpFailure("busy", "Codex 终端尚未就绪，引导未发送。") : notReady("unavailable");
                }
            }
            if (!attempted)
                throw hcErrorCode(error) === "stopped" ? new OpFailure("stopped") : notReady();
            // Once the RPC may have pasted, even a timeout that looks like a draft must not enter
            // the workbench's automatic busy retry path.
            throw new OpFailure("unknown", "无法确认 Codex 是否收到消息。请先检查终端和会话记录，不要重复发送。");
        }
        finally {
            expired = true;
            // If the RPC timed out during preflight, allow outstanding read-only work to clean up.
            void sending.catch(() => { }).finally(() => receipt?.close().catch(() => { }));
        }
    }
    async sendManagedCodex(args, address, deadline, checkQuestion) {
        this.throwIfSessionAborted(args.ref);
        const link = this.link_;
        const row = this.discovery.get(args.ref);
        if (!row || row.engine !== "codex")
            return null;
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
        if (boundHome && !this.codexHomeMatches(boundHome, row.configDir))
            throw new OpFailure("stopped", "Codex 会话目录已变化");
        const validate = (current) => {
            const known = this.terminals.get(address);
            const native = current.labels["nexbot.native"];
            if (!link || this.link_ !== link || this.detached || this.hc !== hc || current.state !== "live" || current.pid !== terminal.pid ||
                current.labels.nexbot !== "1" || current.labels["nexbot.engine"] !== "codex" || known?.nativeId !== row.nativeId ||
                current.address !== address || terminalInstance(current) !== known.instance ||
                (native !== row.nativeId && native !== PENDING_NATIVE_ID) || current.argv[0] !== file || current.labels["nexbot.codex-home"] !== boundHome ||
                this.addressFor(args.ref) !== address || this.discovery.get(args.ref)?.configDir !== row.configDir)
                throw new OpFailure("stopped");
            checkQuestion?.();
            if (Date.now() >= deadline - 200)
                throw new CodexInputBlocked("unavailable");
        };
        validate(terminal);
        // An interrupted TUI can acknowledge external queue writes indefinitely without starting a turn.
        // Choose a single delivery route *before* writing. Never use a paste to replay an accepted entry.
        const stoppedAt = this.terminals.get(address)?.codexStoppedAt ?? 0;
        const interrupted = !!args.regenerateFrom || Date.now() - stoppedAt < 5000 || await lastCodexTurnAborted(this.discovery.transcriptFor(args.ref));
        if (checkQuestion && interrupted)
            throw new OpFailure("turn_changed");
        const onFallback = (reason) => this.log("debug", `Codex queue unavailable: ${reason}`);
        if (!file || !paths.isAbsolute(file) || !/^codex(?:\.exe)?$/i.test(paths.basename(file))) {
            onFallback("executable");
            if (interrupted)
                throw new OpFailure("read_only", CODEX_INPUT_HINTS.queueUnknown);
            return null;
        }
        const effectiveHome = boundHome || row.configDir;
        const termAccId = this.accountIdForTerminal(address, args.ref);
        const resolvedCodex = termAccId ? this.accounts.resolveById(termAccId, "codex") : null;
        const queueEnv = resolvedCodex ? this.accounts.buildIsolatedEnv(resolvedCodex, this.options.env ?? process.env) : this.options.env;
        if (interrupted) {
            // An interrupted TUI may still own a native follow-up. Acknowledging
            // the interrupt says nothing about the queue; never paste over a backlog.
            const empty = await (this.options.codexQueueEmpty ?? codexQueueEmpty)({ codexPath: async () => file, platform: this.platform, env: queueEnv }, effectiveHome, terminal.cwd, row.nativeId).catch(() => null);
            if (empty !== true)
                throw new CodexInputBlocked(empty === false ? "queuePending" : "queueUnknown");
            validate(await hc.get(address));
            const text = args.text.startsWith("<!-- nexagent-team:") ? TEAM_TERMINAL_INBOX_LINE : args.text;
            // A native queue payload is data. Never reinterpret it as a shell shortcut or terminal control sequence.
            if (!plainCodexInput(text))
                throw new OpFailure("read_only", CODEX_INPUT_HINTS.unsafe);
            const result = await this.sendToEmptyCodex({ ...args, text }, address, this.terminals.get(address)?.firstCodexInput, deadline, { validateTerminal: validate });
            const known = this.terminals.get(address);
            if (result.delivery === "confirmed" && known?.nativeId === row.nativeId)
                delete known.codexStoppedAt;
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
                if (!screen.complete)
                    throw new CodexInputBlocked("unstable");
                if (parsePromptScreen(screen.text))
                    throw new CodexInputBlocked("dialog");
                const composer = inspectCodexComposer(screen.text, current.cols, "idle", { cwd: current.cwd, nativeId: row.nativeId });
                if (composer.frame === null)
                    throw new CodexInputBlocked(composer.reason);
                if (current.turn !== terminal.turn)
                    throw new OpFailure("turn_changed");
                const state = terminalStatus(current);
                if (state === "blocked")
                    throw new CodexInputBlocked("dialog");
                if (state !== "idle" && state !== "done")
                    throw new OpFailure("turn_changed");
                // A terminal answer or cancellation may have landed during the screen read.
                const rollout = this.discovery.transcriptFor(args.ref);
                if (!rollout || !(await this.codexQuestions.check(args.ref, rollout)))
                    throw new CodexInputBlocked("receipt");
                checkQuestion();
                if (await lastCodexTurnAborted(rollout))
                    throw new OpFailure("turn_changed");
            }
            this.throwIfSessionAborted(args.ref);
            validate(current);
            const status = current.status;
            const state = status && typeof status === "object" && "state" in status ? status.state : status;
            if (checkQuestion && state === "blocked")
                throw new CodexInputBlocked("dialog");
            const known = this.terminals.get(address);
            const rollout = this.discovery.transcriptFor(args.ref);
            if (known)
                known.codexQueued = { at: Date.now(), offset: rollout ? (await stat(rollout).catch(() => null))?.size ?? 0 : 0 };
            return Math.max(1, Math.min(8_000, deadline - 150 - Date.now()));
        });
        if (queued)
            return { turn: 0, started: false, delivery: "unconfirmed", nativeQueued: true };
        validate(await hc.get(address));
        return null;
    }
    /** Downloads signed Core media links (from our bound Core origin only) into `<attachDir>/<engine>-<nativeId>`
     * so terminal CLIs (Claude Code, Codex) receive readable local paths instead of remote `?ticket=` URLs. */
    async localizeCliMedia(ref, text) {
        if (!text.includes(CLI_IMAGE_PREFIX) || !text.includes("ticket="))
            return text;
        const parsed = parseCliRef(ref);
        if (!parsed)
            return text;
        const boundOrigin = URL.canParse(this.scope.origin) ? new URL(this.scope.origin).origin : "";
        if (!boundOrigin)
            return text;
        const media = new Map();
        mapCliImageLinks(text, (id, original) => {
            const url = URL.canParse(original) ? new URL(original) : null;
            if (url?.origin === boundOrigin && !url.username && !url.password && url.searchParams.has("ticket")) {
                media.set(id, url);
            }
            return original;
        });
        if (media.size === 0)
            return text;
        if (media.size > 5)
            throw new OpFailure("too_large", "最多添加 5 个图片或视频");
        const fetchImpl = this.options.fetch ?? fetch;
        const dir = path.join(this.options.attachDir ?? path.join(os.tmpdir(), "nexbot-attachments"), `${parsed.engine}-${parsed.nativeId}`);
        const downloaded = new Map();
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
    async opRegenerate({ ref, text }, expected, deadline) {
        const link = this.link_;
        if (!text.trim() || /^\s*(?:\/[\w-]+(?:\s|$)|<!--\s*nexagent-team:)/.test(text))
            throw new OpFailure("invalid");
        if (utf8ByteLength(text) > MAX_SEND_TEXT)
            throw new OpFailure("too_large");
        // A slow or failed media download must never interrupt the current reply.
        // Read the live turn only after the downloads have finished.
        if (ref.startsWith("claude:") || ref.startsWith("codex:"))
            text = await this.localizeCliMedia(ref, text);
        if (utf8ByteLength(text) > MAX_SEND_TEXT)
            throw new OpFailure("too_large");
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
                live.configDir !== configDir || live.nativeId !== nativeId || live.sendVia !== row.sendVia || this.addressFor(ref) !== address)
                return false;
            if (!address)
                return true;
            const owner = this.terminals.get(address);
            return !!hc && this.hc === hc && live.terminal === address && live.liveIn === "nexbot" && owner?.nativeId === nativeId &&
                owner.firstCodexInput === gate && !this.modelPathStale(owner);
        };
        const guidance = replacementGuidance(text);
        if (utf8ByteLength(guidance) > MAX_SEND_TEXT)
            throw new OpFailure("too_large");
        if (!current() || page.items.some(item => item.kind === "user" && item.queued))
            throw new OpFailure("turn_changed");
        let pid;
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
            if (!current() || this.watchEpoch(ref) !== page.epoch)
                throw new OpFailure("turn_changed");
            const stopped = new Promise(resolve => this.regenerationStops.set(ref, resolve));
            try {
                await this.opInterrupt({ ref });
                if (await withDeadline(stopped, Math.max(1, Math.min(10000, deadline - Date.now() - 5000))) !== "interrupted")
                    throw new OpFailure("turn_changed");
            }
            finally {
                this.regenerationStops.delete(ref);
            }
        };
        const handled = await this.driver(engine)?.regenerate?.({ ref, row, address, prompt, guidance, current, interrupt, verifyOwner });
        if (handled)
            return handled;
        if (!address)
            throw new OpFailure("read_only");
        if (!current() || this.watchEpoch(ref) !== page.epoch)
            throw new OpFailure("turn_changed");
        if (engine === "codex") {
            if (!plainCodexInput(guidance))
                throw new OpFailure("invalid");
            // The TUI may consume a pending native queue entry as soon as it stops.
            // Check before interrupting and again in sendManagedCodex before pasting.
            const term = await hc.get(address);
            const file = term.argv[0];
            const paths = this.platform === "win32" ? path.win32 : path.posix;
            if (!file || !paths.isAbsolute(file) || !/^codex(?:\.exe)?$/i.test(paths.basename(file)) ||
                !canConsumeCodexQueue(term.labels["nexbot.codex-version"] ?? row.cliVersion))
                throw new OpFailure("read_only");
            const empty = await (this.options.codexQueueEmpty ?? codexQueueEmpty)({ codexPath: async () => file, platform: this.platform, env: this.options.env }, configDir, term.cwd, nativeId).catch(() => null);
            if (empty !== true)
                throw new OpFailure(empty === false ? "busy" : "read_only");
            const latest = await this.opRead({ ref, view: "conversation", limit: 1 });
            const target = cliRegenerationTarget(latest.items, isActive(this.session(ref)));
            if (!current() || latest.epoch !== page.epoch || target?.id !== expected || target.turnId !== prompt.turnId ||
                target.text !== prompt.text || this.codexDaemons.threads(configDir)?.has(nativeId))
                throw new OpFailure("turn_changed");
        }
        const { outcome } = await this.opInterrupt({ ref });
        if (outcome !== "interrupted" || !current())
            throw new OpFailure("turn_changed");
        return this.opSend({ ref, text: guidance, regenerateFrom: expected }, deadline);
    }
    /** Resume only the recently crashed owner of an unsent human message. No
     * interrupt, no new thread, no replay after a write or a native queue ACK. */
    async resumeLostTerminal(ref, address, deadline) {
        const lost = this.lostTerminals.get(address);
        const link = this.link_, hc = this.hc;
        const row = this.session(ref);
        const transcript = this.discovery.transcriptFor(ref);
        if (!lost || !link || !hc || !transcript)
            throw new OpFailure("stopped");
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
                (current.engine === "codex" && this.codexDaemons.threads(current.configDir)?.has(current.nativeId)))
                throw new OpFailure("stopped");
        };
        check();
        const old = await hc.get(address).catch(() => null);
        const accountId = owner.accountId ?? undefined;
        if (!old || old.address !== address || terminalInstance(old) !== owner.instance ||
            old.labels.nexbot !== "1" || old.labels["nexbot.engine"] !== owner.engine ||
            (old.labels["nexbot.native"] !== owner.nativeId && old.labels["nexbot.native"] !== PENDING_NATIVE_ID) ||
            old.state !== "finished" || !old.exit_code || [130, 143, -1073741510, 3221225786].includes(old.exit_code) ||
            (this.store.getSessionAccount(ref) ?? undefined) !== accountId)
            throw new OpFailure("stopped");
        check();
        let resumed;
        try {
            resumed = await this.opContinue({ ref, accountId, permissions: owner.permissions }, deadline - Date.now() - 3000, () => {
                check();
                this.lostTerminals.delete(address);
            });
        }
        catch (error) {
            if (error instanceof OpFailure && error.code === "open_elsewhere")
                throw error;
            throw new OpFailure("stopped");
        }
        const current = this.discovery.get(ref);
        if (this.link_ !== link || this.detached || hc !== this.hc || resumed.ref !== ref || !resumed.terminal ||
            this.addressFor(ref) !== resumed.terminal || current?.configDir !== row.configDir || current.state !== "idle" ||
            current.waitingFor || current.archived || this.hooks?.pendingFor(ref) || this.screens.hasPendingFor(ref) ||
            this.codexQuestions.hasPendingFor(ref) || this.discovery.transcriptFor(ref) !== transcript ||
            Date.now() >= deadline)
            throw new OpFailure("stopped");
        return resumed.terminal;
    }
    async opSend(args, deadline, steer = false, checkQuestion, resumedAddress) {
        const link = this.link_;
        const alreadyLocalized = !!resumedAddress;
        if (args.text.length === 0)
            throw new OpFailure("invalid");
        if (utf8ByteLength(args.text) > MAX_SEND_TEXT)
            throw new OpFailure("too_large");
        // A replacement belongs to the already validated live session. Never restart it.
        if (!steer && !checkQuestion && !args.regenerateFrom && !resumedAddress)
            await this.healStale(args.ref, deadline - Date.now() - 5000);
        if (args.recoverTerminal && !steer && !args.regenerateFrom && !checkQuestion && !this.addressFor(args.ref)) {
            resumedAddress = await this.resumeLostTerminal(args.ref, args.recoverTerminal, deadline);
            args = { ref: args.ref, text: args.text, claudeSettings: args.claudeSettings };
        }
        const managedAddress = this.addressFor(args.ref);
        if (resumedAddress && managedAddress !== resumedAddress)
            throw new OpFailure("stopped");
        const outsideRow = managedAddress ? null : this.discovery.get(args.ref);
        if (!checkQuestion && !args.regenerateFrom && !alreadyLocalized && (args.ref.startsWith("claude:") || args.ref.startsWith("codex:")) && (managedAddress || (outsideRow && outsideRow.state !== "stopped"))) {
            const localized = await this.localizeCliMedia(args.ref, args.text);
            if (localized !== args.text)
                args = { ...args, text: localized };
        }
        checkQuestion?.();
        if (args.claudeSettings && !managedAddress)
            throw new OpFailure("not_in_terminal");
        if (!managedAddress && outsideRow) {
            const sent = await this.driver(outsideRow.engine)?.sendOutside?.(args, outsideRow, false, checkQuestion);
            if (sent)
                return sent;
            if (checkQuestion)
                throw new OpFailure("not_in_terminal");
            if (outsideRow.sendVia === "inbox" || outsideRow.sendVia === "daemon" || outsideRow.sendVia === "host")
                return this.sendOutside(args, outsideRow);
        }
        const address = this.terminalOf(args.ref);
        if (resumedAddress && (address !== resumedAddress || this.link_ !== link))
            throw new OpFailure("stopped");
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
                }
                catch (error) {
                    // Fall back to terminal only when no connection was established.
                    if (!(error instanceof InboxError) || (error.code !== "not_in_terminal" && error.code !== "stopped"))
                        throw error;
                }
            }
        }
        // Slash commands belong to the TUI; queueing one would send the literal command to the model.
        if (!steer && args.ref.startsWith("codex:") && !/^\/[\w-]+(?:\s|$)/.test(args.text.trimStart())) {
            if (this.link_ !== link)
                throw new OpFailure("stopped");
            const result = await this.sendManagedCodex(args, address, deadline, checkQuestion);
            if (result)
                return result;
        }
        // Never paste free-form multiline team envelopes into a PTY when native inbox/queue delivery is unavailable;
        // wake the session with the fixed 1-line `nex inbox` pointer so it reads the exact body from the team ledger.
        const terminalText = !steer && args.text.startsWith("<!-- nexagent-team:")
            ? TEAM_TERMINAL_INBOX_LINE
            : args.text;
        // A previous receipt says nothing about today's draft or approval dialog.
        // Restored terminals without a first-input label need the same guard too.
        if (args.ref.startsWith("codex:")) {
            if (this.link_ !== link)
                throw new OpFailure("stopped");
            const terminalArgs = terminalText === args.text ? args : { ...args, text: terminalText };
            return this.sendToEmptyCodex(terminalArgs, address, this.terminals.get(address)?.firstCodexInput, deadline, { steer, checkQuestion });
        }
        const hc = await this.requireHc();
        const legacy = !steer && !args.regenerateFrom && args.ref.startsWith("claude:") ? legacyClaudeSettings(terminalText) : null;
        const settings = args.claudeSettings ?? legacy;
        if (settings) {
            if (link !== this.link_ || address !== managedAddress)
                throw new OpFailure("stopped");
            if (legacy && args.claudeSettings)
                throw new OpFailure("invalid");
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
                                !session || session.state !== "idle" || term.labels["nexbot.native"] !== session.nativeId)
                                throw new OpFailure("stopped");
                            if (Date.now() >= readyBy || this.streams.hasWriter(address) || this.hooks?.pendingFor(args.ref) ||
                                this.screens.hasPendingFor(args.ref) || parsePromptScreen(frame.text) || terminalStatus(term) === "blocked")
                                throw new OpFailure("read_only");
                            const empty = frame.complete && terminalStatus(term) === "idle" && emptyClaudePrompt(frame.text);
                            if (empty && ready)
                                break;
                            ready = empty;
                            await delay(150);
                        }
                        writingResumed = true;
                    } })
                : await hc.sendGuarded({ terminal: address, text: terminalText });
            // Local `/model` and `/effort` switches echo in the PTY without opening an LLM turn.
            const started = !isHiddenQueueCommand(terminalText) && result.started === true;
            return { turn: Number.isSafeInteger(result.turn) && result.turn >= 0 ? result.turn : 0, started };
        }
        catch (error) {
            if (writingResumed) {
                if (refusedBeforeTyping(error) || (error instanceof HcError && error.kind === "blocked"))
                    throw new OpFailure("read_only");
                throw new OpFailure("unknown");
            }
            if (error.kind === "hc_draft")
                throw new OpFailure("busy", "电脑上有人正在输入");
            if (hcErrorCode(error) === "stopped")
                this.scheduleRefresh();
            throw error;
        }
    }
    /** Ends the hold once Claude reports the turn sent at `sentAt`, or without one, that its dialog is closed. */
    async releaseSettingHold(ref, nativeId, op, sentAt) {
        // An older Claude Code writes no status to wait for.
        const end = this.discovery.claudeLive(nativeId) ? Date.now() + 3000 : 0;
        while (!this.detached && this.settingHolds.get(ref) === op && Date.now() < end) {
            const live = await this.discovery.readClaudeLive(nativeId).catch(() => undefined);
            // Claude can note the closed dialog a moment after the message was typed. That is not yet the new turn's end.
            if (live && (sentAt === undefined ? live.state !== "waiting" : live.state === "running" || live.updatedAt >= sentAt + 200))
                break;
            await delay(150);
        }
        // A newer change took over.
        if (this.settingHolds.get(ref) !== op)
            return;
        this.settingHolds.delete(ref);
        this.discovery.reapply({ flush: true });
        const state = this.discovery.get(ref)?.state;
        if (!state)
            return;
        this.states.set(ref, state);
        // The turn was over before Claude's status could be read.
        if (sentAt !== undefined && state === "idle")
            this.armFallback(ref);
    }
    async sendWithClaudeSettings(hc, ref, address, settings, text, deadline) {
        const link = this.link_, owner = this.terminals.get(address), since = hc.state().since;
        const nativeId = parseCliRef(ref)?.nativeId;
        if (!link || !nativeId || owner?.engine !== "claude" || owner.nativeId !== nativeId || !hc.keysGuarded)
            throw new OpFailure("stopped");
        const op = new AbortController();
        const failed = () => new OpFailure("read_only", CLAUDE_SETTING_HINT);
        const check = (term) => {
            if (this.detached || this.link_ !== link || this.hc !== hc || hc.state().status !== "ready" || hc.state().since !== since ||
                op.signal.aborted || Date.now() >= deadline || this.addressFor(ref) !== address || this.terminals.get(address)?.instance !== owner.instance ||
                (term && (term.state !== "live" || term.address !== address || terminalInstance(term) !== owner.instance ||
                    term.labels.nexbot !== "1" || term.labels["nexbot.engine"] !== "claude" || term.labels["nexbot.native"] !== nativeId)))
                throw new OpFailure("stopped");
            if (this.streams.hasWriter(address) || this.hooks?.pendingFor(ref) || this.screens.hasPendingFor(ref))
                throw failed();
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
        const write = async (input, signal = op.signal, typing) => {
            const params = { terminal: address, text: input, if: "idle" };
            let at = 0;
            // A local command never starts a turn, so herdr-core sits out its full wait (over 5 s, longer in a new terminal).
            const giveUpMs = Math.max(1, Math.min(12_000, deadline - Date.now()));
            const result = await hc.sendGuarded(params, { giveUpMs, signal, beforeSend: async () => {
                    // A terminal that was just started or resumed needs a moment, and Claude still redraws its footer hints after a turn.
                    const settleBy = Date.now() + 2000;
                    for (let previous;;) {
                        const frame = await inspect();
                        const ready = readyForClaudeInput(frame);
                        if (frame.idle && claudeComposer(frame.text) === "draft")
                            throw new OpFailure("read_only", CLAUDE_SETTING_DRAFT_HINT);
                        // herdr has no "if done". Require an unchanged empty composer instead.
                        if (ready && (!frame.ended || (previous?.text === frame.text && previous.turn === frame.turn))) {
                            if (frame.ended)
                                delete params.if;
                            typing?.(frame.text);
                            at = Date.now();
                            return;
                        }
                        if (Date.now() >= settleBy || parsePromptScreen(frame.text))
                            throw failed();
                        previous = ready ? frame : undefined;
                        await delay(120);
                    }
                } });
            return { at, result };
        };
        const submit = (command) => new Promise((resolve, reject) => {
            const waiting = new AbortController();
            const reply = write(command, AbortSignal.any([op.signal, waiting.signal]), before => resolve({ before, reply, release: () => waiting.abort() }));
            // Refused before it was typed. Afterwards the caller has `reply` itself.
            reply.catch(reject);
        });
        const press = async (keys, expected) => {
            let matched = false;
            await hc.keysGuarded(address, keys, Math.min(deadline, Date.now() + 2000), (term, screen) => {
                check(term);
                matched = screen === expected;
                return matched;
            }, op.signal);
            return matched;
        };
        const control = { inspect, submit, press, nativeId, transcript: this.discovery.transcriptFor(ref) ?? undefined, deadline };
        const recordEffort = (effort) => {
            const current = this.terminals.get(address);
            if (this.detached || current?.instance !== owner.instance || current.nativeId !== nativeId || current.effort === effort)
                return;
            this.store.setTerminalEffort(address, current.instance, effort);
            current.effort = effort;
            this.discovery.reapply({ flush: true });
        };
        const timer = setTimeout(() => op.abort(), Math.max(1, deadline - Date.now()));
        this.settingChanges.set(ref, op);
        this.settingHolds.set(ref, op);
        this.discovery.reapply({ flush: true });
        let sentAt;
        try {
            if (settings.model) {
                if (!await applyClaudeSetting(control, { model: settings.model }))
                    throw failed();
                // A model switch can reset the effort even if the subsequent /effort fails.
                recordEffort(undefined);
            }
            if (settings.effort) {
                if (!await applyClaudeSetting(control, { effort: settings.effort }))
                    throw failed();
                recordEffort(settings.effort);
            }
            if (!text)
                return { started: false, turn: 0 };
            const { at, result } = await write(text);
            if (result.started === true)
                sentAt = at;
            return { started: result.started === true, turn: Number.isSafeInteger(result.turn) && result.turn >= 0 ? result.turn : 0 };
        }
        catch (error) {
            if (refusedBeforeTyping(error) || (error instanceof HcError && error.kind === "blocked"))
                throw failed();
            if (error instanceof HcError && error.kind === "hc_draft")
                throw new OpFailure("unknown");
            throw error;
        }
        finally {
            clearTimeout(timer);
            op.abort();
            this.settingChanges.delete(ref);
            this.track(this.releaseSettingHold(ref, nativeId, op, sentAt));
        }
    }
    /** Guidance into a turn that is already running: delegates engine-specific
     * channels (ACP, daemon, inbox, host) to the harness driver, else types into
     * the live managed terminal. */
    async opSteer(args, deadline, checkQuestion) {
        if (args.text.length === 0)
            throw new OpFailure("invalid");
        if (utf8ByteLength(args.text) > MAX_SEND_TEXT)
            throw new OpFailure("too_large");
        const row = this.discovery.get(args.ref);
        const managedAddress = this.addressFor(args.ref);
        if (!checkQuestion && (args.ref.startsWith("claude:") || args.ref.startsWith("codex:")) && (managedAddress || (row && row.state === "running"))) {
            const localized = await this.localizeCliMedia(args.ref, args.text);
            if (localized !== args.text)
                args = { ...args, text: localized };
        }
        this.throwIfSessionAborted(args.ref);
        if (Date.now() >= deadline)
            throw new OpFailure("unknown");
        checkQuestion?.();
        if (row) {
            const steered = await this.driver(row.engine)?.steer?.(args, row, managedAddress, deadline, checkQuestion);
            if (steered)
                return steered;
        }
        if (managedAddress) {
            const result = await this.opSend(args, deadline, true, checkQuestion);
            return { accepted: true, started: result.started, ...(result.delivery ? { delivery: result.delivery } : {}) };
        }
        throw new OpFailure(row?.state === "running" || row?.state === "waiting" ? "invalid" : "turn_changed");
    }
    /** Stop that arrives after the turn ended has nothing to stop. Esc on Codex's idle input box starts
     * editing the previous message instead, and the next Enter there would rewind the conversation. */
    async codexTurnOver(hc, address, ref) {
        if (this.codexDialogPending(ref))
            return false;
        const file = this.discovery.transcriptFor(ref);
        const terminal = file ? await hc.get(address).catch(() => null) : null;
        const state = terminal && terminalStatus(terminal);
        return (state === "idle" || state === "done") && await codexTurnClosed(file).catch(() => false);
    }
    /** Codex can take several seconds to pick a message up from its own queue. Until then there is no turn to stop, and
     * the message would run after a Stop that claimed success. */
    async codexAwaitsPickup(known, ref) {
        if (!known.codexQueued || Date.now() - known.codexQueued.at > 30_000)
            return false;
        const file = this.discovery.transcriptFor(ref);
        return !file || !(await codexTurnStartedSince(file, known.codexQueued.offset).catch(() => true));
    }
    async opInterrupt(args, settleDeadline = Date.now() + 1500, cutsIn = false) {
        const address = this.addressFor(args.ref);
        if (!address) {
            const row = this.discovery.get(args.ref);
            if (row) {
                const outcome = await this.driver(row.engine)?.interruptOutside?.(args, row);
                if (outcome)
                    return outcome;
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
                if (Date.now() >= pickupBy)
                    throw new OpFailure("busy", "Codex 还没开始处理这条消息，请稍后再停止");
            }
        }
        if (known?.engine === "codex" && !cutsIn && await this.codexTurnOver(hc, address, args.ref)) {
            this.scheduleRefresh();
            return { outcome: "stopped" };
        }
        const result = await hc.interrupt(address, { timeout: 5 });
        if (known?.engine === "codex" && (result.outcome === "stopped" || result.outcome === "interrupted"))
            known.codexStoppedAt = Date.now();
        if (known?.engine === "codex" && (result.outcome === "stopped" || result.outcome === "interrupted")) {
            // herdr-core's interrupt reply acknowledges the control request. Give
            // Codex a short settle window before the next message starts, so the
            // following send observes the post-interrupt terminal state instead of
            // racing the stale working frame.
            for (;;) {
                const current = await hc.get(address).catch(() => null);
                const state = current ? terminalStatus(current) : undefined;
                if (!current || state === "idle" || state === "done" || Date.now() >= settleDeadline)
                    break;
                await sleep(Math.min(50, Math.max(1, settleDeadline - Date.now())));
            }
            // Until the list says idle, a message sent right after Stop is parked in the queue instead of going out.
            this.scheduleRefresh();
            this.track(this.refreshSessions());
        }
        return { outcome: String(result.outcome ?? "unknown").slice(0, 100) };
    }
    /** The Git snapshot of the session's repository, gathered here. */
    async opGit(args) {
        const row = this.session(args.ref);
        if (args.action === "worktree")
            return this.git.worktree(row.cwd, args.branch, args.requestId, { platform: this.platform });
        return this.git.info(row.cwd, args.base);
    }
    /** Every listed session, newest first, hidden and archived ones included: the
     * transcript file where there is one, else the Codex App or ZCode database. */
    async opSearch(args, budget) {
        const sources = [];
        for (const row of this.discovery.snapshot().sort((a, b) => b.lastActivityAt - a.lastActivityAt)) {
            let ref;
            try {
                ref = cliRef(row.engine, row.nativeId);
            }
            catch {
                continue;
            }
            const file = this.discovery.transcriptFor(ref);
            if (file) {
                sources.push({ ref, engine: row.engine, file });
                continue;
            }
            const chat = this.watchSourceFor(ref, row);
            if (chat)
                sources.push({ ref, engine: row.engine, items: () => allItems(chat.db, chat.chat.threadId) });
        }
        const hits = await searchSessions(sources, args.query, {
            ...(args.limit === undefined ? {} : { limit: args.limit }),
            budgetMs: Math.max(500, Math.min(this.options.searchBudgetMs ?? 8000, budget - 500)),
        });
        return { hits };
    }
    /** Writes one file the user attached to a session where the CLI can read it:
     * `<tmp>/nexbot-attachments/<engine>-<nativeId>/<8 hex>-<safe name>`. */
    async opAttach(args, budget) {
        const parsed = parseCliRef(args.ref);
        if (!parsed)
            throw new OpFailure("invalid");
        this.session(args.ref);
        const link = this.link_;
        const bytes = args.download
            ? await downloadCliFile(args.download, CLI_ATTACH_MAX_BYTES, AbortSignal.timeout(Math.max(1, budget - 1000)), this.options.fetch).catch(() => {
                throw new OpFailure("invalid", "无法下载或校验附件，请重新上传");
            })
            : Buffer.from(args.data, "base64");
        if (bytes.length > CLI_ATTACH_MAX_BYTES)
            throw new OpFailure("too_large", "附件不能超过 8 MB");
        if (args.download) {
            if (link !== this.link_ || this.detached)
                throw new OpFailure("paused");
            this.session(args.ref);
        }
        const dir = path.join(this.options.attachDir ?? path.join(os.tmpdir(), "nexbot-attachments"), `${parsed.engine}-${parsed.nativeId}`);
        await mkdir(dir, { recursive: true });
        const file = path.join(dir, `${randomBytes(4).toString("hex")}-${safeFileName(args.name)}`);
        await writeFile(file, bytes, { flag: "wx", mode: 0o600 });
        return { path: path.resolve(file) };
    }
    /** Core relays the answer to a pending request; delegates to the owning harness driver, screen prompt, or hook server. */
    async opAnswer(args, budget) {
        const codexRef = this.codexDaemons.refOf(args.id);
        for (const driver of this.drivers.values()) {
            if (driver.hasRequest?.(args.id) && driver.answerRequest) {
                const result = await driver.answerRequest(args);
                if (codexRef)
                    this.screens.noteAnswered(codexRef);
                return result;
            }
        }
        if (args.id.startsWith("codex-ask:") || this.codexQuestions.owns(args.id))
            return this.answerCodexQuestion(args, Date.now() + budget);
        if (this.screens.owns(args.id)) {
            try {
                const outcome = await this.screens.answer(args, Date.now() + budget);
                // A terminal permission can have the same tool name as a Claude hook. Only the bridge knows
                // that this dialog accepted keys alone, so Core must deliver any card guidance separately.
                return { outcome: args.decision === "deny" && args.message ? "denied_without_reason" : outcome };
            }
            catch (error) {
                if (error instanceof ScreenPromptError)
                    throw new OpFailure(error.code, error.code === "not_found" ? "request is closed" : undefined);
                throw error;
            }
        }
        const server = this.hooks ?? (await this.ensureHooks());
        if (!server)
            throw new OpFailure("not_found");
        const hookRef = server.refOf(args.id);
        try {
            const outcome = server.answer(args);
            if (hookRef)
                this.screens.noteAnswered(hookRef);
            return { outcome };
        }
        catch (error) {
            if (error instanceof HookError)
                throw new OpFailure(error.code, error.code === "not_found" ? "request is closed" : undefined);
            throw error;
        }
    }
    /** Sends the answer to a Codex question the way the Codex app does: as the person's next message, into the running
     * turn when there is one. Dismissing the card sends nothing. */
    async answerCodexQuestion(args, deadline) {
        let reply;
        try {
            reply = this.codexQuestions.reply(args.id, args.decision, args.answers);
        }
        catch (error) {
            if (error instanceof CodexQuestionError)
                throw new OpFailure(error.code, error.code === "not_found" ? "request is closed" : undefined);
            throw error;
        }
        if (!reply)
            return { outcome: "ok" };
        const { ref, text } = reply;
        const link = this.link_, address = this.addressFor(ref);
        const instance = address ? this.terminals.get(address)?.instance : undefined;
        const file = this.discovery.transcriptFor(ref);
        const checkQuestion = () => {
            this.throwIfSessionAborted(ref);
            if (this.codexQuestions.refOf(args.id) !== ref || !this.codexQuestions.owns(args.id))
                throw new OpFailure("not_found", "request is closed");
            if (!link || this.link_ !== link || this.detached || this.addressFor(ref) !== address || this.discovery.transcriptFor(ref) !== file ||
                (address && this.terminals.get(address)?.instance !== instance))
                throw new OpFailure("stopped");
            // A waiting session can be waiting for this very answer. A real blocking
            // dialog still takes priority, independently of the session summary.
            if (this.codexDialogPending(ref) || this.hooks?.pendingFor(ref))
                throw new CodexInputBlocked("dialog");
            if (Date.now() >= deadline)
                throw new CodexInputBlocked("unavailable");
        };
        return this.exclusive(ref, async () => {
            if (!file)
                throw new CodexInputBlocked("receipt");
            const turn = await activeCodexTurn(file).catch(() => { throw new CodexInputBlocked("receipt"); });
            if (!await this.codexQuestions.check(ref, file))
                throw new CodexInputBlocked("receipt");
            checkQuestion();
            const row = this.discovery.get(ref);
            if (!row || row.state === "stopped")
                throw new OpFailure("stopped");
            // Waiting can describe the card itself, including after task_complete.
            // Never steer an unidentified or replacement turn after a daemon join.
            const idle = row.state === "idle" || (row.state === "waiting" && turn === null);
            // Legacy idle daemon rollouts can omit turn markers. The daemon must
            // independently reject an active turn before accepting the new input.
            if (turn === undefined && !(idle && !address && row.sendVia === "daemon"))
                throw new CodexInputBlocked("receipt");
            // A lagging session summary can briefly disagree with the same live card.
            if (turn !== undefined && idle !== (turn === null))
                throw new CodexInputBlocked("unstable");
            const checkSteer = (running) => {
                checkQuestion();
                if (running !== undefined && running !== turn)
                    throw new OpFailure("turn_changed");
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
            }
            catch (error) {
                // Settle inside the session lane, before a reconnect or queued duplicate can claim the card.
                const code = this.failure(error).code;
                if (code === "unknown" || code === "turn_changed")
                    this.codexQuestions.settle(args.id);
                throw error;
            }
        });
    }
    // -- internals: streams ---------------------------------------------------------------------
    async openStream(message) {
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
        if (!message.observe)
            this.touch(message.ref);
        await this.streams.open({ sid: message.sid, ref: message.ref, address, cols: message.cols, rows: message.rows, observe: message.observe });
    }
}
/** Harnesses without modelPicker refuse model or effort flags instead of silently dropping them. */
function refuseUnsupportedLaunchOptions(engine, args) {
    const adapter = harnessFor(engine);
    if (adapter && !adapter.features.modelPicker && (args.model !== undefined || args.effort !== undefined)) {
        throw new OpFailure("invalid", `${adapter.label} 不支持选择模型和推理强度`);
    }
}
/** The launch options of an op. A new session (`start`) runs with full access unless the user chose
 * "ask"; a continued one keeps the CLI's own settings unless the user chose otherwise. */
function launchOptionsOf(args, fallback) {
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
async function allItems(db, threadId) {
    const pages = [];
    let before;
    let count = 0;
    for (let round = 0; round < 200 && count < SEARCH_DB_ITEMS; round += 1) {
        const page = await db.page(threadId, { ...(before ? { before } : {}), limit: SEARCH_DB_ITEMS - count });
        count += page.items.length;
        pages.unshift(page.items);
        if (!page.more || page.items.length === 0 || page.items[0].id === before)
            break;
        before = page.items[0].id;
    }
    return pages.flat();
}
/** Resolves the Antigravity account for resuming/sending to a session.
 * Only `explicitAccountId` and persisted `store` bindings are authoritative; an inferred
 * `rowAccountId` from discovery never bypasses `matchByConfigDirStrict` ambiguity checks. */
export function resolveAgyResumeAccount(accounts, store, platform, ref, configDir, explicitAccountId, rowAccountId) {
    const matchesDir = (resolved) => !configDir || normalizeFsKey(resolved.effectiveDir, platform) === normalizeFsKey(configDir, platform);
    if (explicitAccountId) {
        const chosen = accounts.resolveById(explicitAccountId, "agy");
        if (!chosen)
            throw new OpFailure("not_found", "账号不存在");
        if (!matchesDir(chosen)) {
            throw new OpFailure("conflict", "目标账号与原会话不共享历史目录，无法直接恢复");
        }
        return chosen;
    }
    const persistedAccId = store.getSessionAccount(ref) ?? undefined;
    if (persistedAccId) {
        const persisted = accounts.resolveById(persistedAccId, "agy");
        if (!persisted)
            throw new OpFailure("not_found", "该会话绑定的账号已被移除");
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
export async function prepareAgyResume(accounts, store, platform, ref, configDir, explicitAccountId, rowAccountId, launch) {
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
    let target;
    if (chosen) {
        if (!explicitAccountId && (store.getSessionAccount(ref) ?? undefined) !== persistedAtStart) {
            throw new OpFailure("conflict", "账号配置已变更，请重试");
        }
        const current = accounts.resolveById(chosen.row.id, "agy");
        if (!current)
            throw new OpFailure("not_found", "账号不存在");
        if (accounts.accountVersion(chosen.row.id) !== version
            || normalizeFsKey(current.effectiveDir, platform) !== pinnedDirKey
            || (configDir && normalizeFsKey(current.effectiveDir, platform) !== normalizeFsKey(configDir, platform))) {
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
export function safeFileName(name) {
    const base = name.split(/[\\/]/).pop() ?? "";
    let safe = base.normalize("NFC").replace(/[^\p{L}\p{N}._-]+/gu, "_").replace(/_+/g, "_").replace(/^[._]+/, "").replace(/[._]+$/, "");
    if (safe.length > 100) {
        const dot = safe.lastIndexOf(".");
        const ext = dot > 0 && safe.length - dot <= 16 ? safe.slice(dot) : "";
        safe = safe.slice(0, 100 - ext.length) + ext;
    }
    return safe || "file";
}
class DeadlineError extends Error {
}
function withDeadline(work, ms) {
    let timer;
    const limit = new Promise((_, reject) => {
        timer = setTimeout(() => reject(new DeadlineError("operation deadline passed")), ms);
        timer.unref?.();
    });
    return Promise.race([work, limit]).finally(() => clearTimeout(timer));
}
function sleep(ms) {
    return new Promise((resolve) => {
        const timer = setTimeout(resolve, ms);
        timer.unref?.();
    });
}
// oxlint-disable-next-line eslint/no-control-regex
const HARNESS_ANSI_RE = /\u001b\[[0-9;]*[A-Za-z]/g;
function normalizeHarnessVersion(raw) {
    const trimmed = raw.trim();
    const match = /\d+\.\d+\.\d+[\w.-]*/.exec(trimmed);
    return (match ? match[0] : trimmed).slice(0, 128);
}
function runCliUpdate(file, env, timeoutMs) {
    return new Promise((resolve) => {
        let child;
        try {
            child = spawnCli(file, ["update"], { env, stdio: ["ignore", "pipe", "pipe"] });
        }
        catch (error) {
            resolve({ ok: false, error: error instanceof Error ? error.message.slice(0, 400) : "无法启动升级进程" });
            return;
        }
        let settled = false;
        let timedOut = false;
        let chunks = "";
        const append = (buf) => {
            const text = typeof buf === "string" ? buf : buf.toString("utf8");
            chunks = (chunks + text).slice(-16_000);
        };
        child.stdout?.on("data", append);
        child.stderr?.on("data", append);
        const finish = (result) => {
            if (settled)
                return;
            settled = true;
            clearTimeout(timer);
            const cleaned = chunks.replace(HARNESS_ANSI_RE, "").replace(/\r\n/g, "\n").trim();
            const output = cleaned.length > 4000 ? cleaned.slice(-4000) : cleaned;
            resolve({ ...result, ...(output ? { output } : {}) });
        };
        const timer = setTimeout(() => {
            timedOut = true;
            void killCliTree(child).catch(() => { });
            finish({ ok: false, error: "升级超时" });
        }, timeoutMs);
        timer.unref?.();
        child.on("error", (error) => {
            finish({ ok: false, error: error.message.slice(0, 400) || "升级进程启动失败" });
        });
        child.on("close", (code, signal) => {
            if (timedOut)
                return;
            if (code === 0) {
                finish({ ok: true });
            }
            else {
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
