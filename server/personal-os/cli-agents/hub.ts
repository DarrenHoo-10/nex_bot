/* oxlint-disable unicorn/no-useless-spread -- the copies are deliberate: listeners and entries remove themselves while a loop runs over the collection */
import { groupSession, publicGroupSession } from "../group-dispatch.ts";
import { mobileDeviceSubtitle, mobileSessionTitle, requestPreview, type NotificationTextOptions } from "../notification-preview.ts";
import { markMobileRoots } from "./mobile-notify.ts";
import { CARD_GUIDANCE } from "../../../shared/task-asks.ts";
import { isDeepStrictEqual } from "node:util";
import { CODEX_INPUT_HINTS } from "../codex-delivery.ts";
import { DAY_MS } from "../../../shared/cli-timeline.ts";
import { isHumanSendActor } from "./attention.ts";
import { SessionSummaries } from "./session-summary.ts";
import { saveTurns } from "./timeline.ts";
import type { CliOssDownload } from "../../../shared/cli-oss.ts";
import { CLI_IMAGE_PREFIX, privateCliImageLinks } from "../../../shared/cli-images.ts";
// Agent mode hub: what Core knows about terminal coding-agent sessions on the
// user's devices. Devices push session rows and transcript items over the DCP
// link (`cli.*`); browsers read them through the stream (stream.ts) and the
// HTTP routes (routes.ts). Core is a cache and a router: the device is the
// authority, so a failed device answer is never papered over with cached data
// except for read-only history pages.
//
// Plan: docs/plans/2026-11-15-agent-mode-implementation.md sections 2, 4, 5.
import {
  CLI_ATTACH_MAX_BYTES,
  CLI_ERROR_CODES,
  CLI_ERROR_TEXT,
  CLI_LIMITS,
  HISTORY_IMAGE_LOCATOR,
  CLI_OUTDATED_TEXT,
  CLI_OP_MUTATING,
  CLI_OP_TIMEOUT_MS,
  canCompactSession,
  CORE_ITEM_CACHE,
  CONVERSATION_TURNS,
  DETAIL_PAGE_SIZE,
  translatableCliReplies,
  CORE_STREAM_BUFFER_MAX,
  FRAME_PAYLOAD_MAX,
  MAX_SEND_TEXT,
  PAGE_SIZE,
  cliKey,
  cliRef,
  hasCliFeature,
  isCliEffort,
  isCliEngine,
  normalizeCliTaskItem,
  parseCliKey,
  parseCliRef,
  isGitObjectId,
  parseCliOpArgs,
  parseCliAccountApi,
  parseCliAccountWeeklyWindow,
  CLI_BASIC_PERMISSION_MODES,
  CLI_PERMISSION_MODES,
  parseCliOpResult,
  parseCoreCliMessage,
  parseDeviceCliMessage,
  type CliAgentsCapability,
  type CliAnswerDecision,
  type CliAccountApi,
  type CliAgyPool,
  type CliAccountEngine,
  type CliAccountUpsertInput,
  type CliAccountView,
  type CliAccountWeeklyWindow,
  type CliAuthFlowView,
  type CliAuthStartInput,
  type CliAuthSubmitInput,
  type CliDeviceView,
  type CliEngine,
  type CliErrorCode,
  type CliGitBranches,
  type CliGitInfo,
  type CliFileRead,
  type CliItem,
  type CliPasteRange,
  type CliLaunchOptions,
  type CliModelCatalog,
  type CliContextUsage,
  type CliDirListing,
  type CliFeature,
  type CliOp,
  type CliOpArgs,
  type CliOpResult,
  type CliPermissionMode,
  type CliReconcileUnknown,
  type CliRequestQuestion,
  type CliRequestResolvedBy,
  type CliRequestView,
  type CliQueueView,
  type CliSendVia,
  type CliSessionKey,
  type CliForkPoint,
  type CliSessionRef,
  type CliSessionTelemetry,
  type CliWorkbenchSessionView,
  type CliSessionView,
  type CliSessionWire,
  type CliSuggestionSource,
  type CliTeamDeviceConfig,
  type CliTeamRunView,
  type CliTeamStartMeta,
  type CliTurnReason,
  type DeviceCliMessage,
  type CoreCliMessage,
  type ServerMessage,
} from "../../../shared/cli-agents.ts";
import { TERM_INPUT, TERM_OUTPUT, decodeTermFrame, encodeTermFrame } from "../../../shared/cli-agent-frames.ts";
import { id, now, type CoreStore, type Row } from "../store.ts";
import { editedPastes, recordPastes, withRecordedPastes } from "./pastes.ts";
import { ConversationCache } from "./conversation-cache.ts";

/** What the hub needs from the device gateway. Both throw a CliOpError-like
 * error with `code = "device_offline"` when the device has no usable link. */
export interface CliLink {
  sendCli(deviceId: string, message: CoreCliMessage): void;
  sendCliBinary(deviceId: string, frame: Uint8Array): void;
  /** Called after a device's full session list: retires stale records of the same computer. */
  retireSupersededBy?(deviceId: string): unknown;
}

export interface CliHubTuning {
  /** Overrides every per-op timeout (tests). */
  opTimeoutMs?: number;
  /** Extra time Core waits past the deadline it gave the device. */
  graceMs: number;
  /** Bytes of terminal output queued for one browser before the stream is dropped. */
  streamBufferMax: number;
  /** How long a terminal open may wait for the device. */
  streamOpenMs: number;
  /** How often pending requests past their expiry are closed. */
  requestSweepMs: number;
  /** How long a `nex secret` call waits for the device's first full session list after a (re)connect. */
  secretSyncMs?: number;
  /** How long an active collaboration worker's pending device requests survive an implicit omission during syncProtocol=2 handshake. */
  syncAbsenceGraceMs?: number;
}

/** A turn that ended on a device, as the supervisor and other listeners see it. */
export interface CliTurnEvent {
  key: CliSessionKey;
  deviceId: string;
  turn: number;
  endedAt: number;
  reason: CliTurnReason;
  error?: string;
}

/** A previously unknown mutating op whose late `cli.reply` just arrived from the device. */
export interface CliOpSettledEvent {
  opId: string;
  deviceId: string;
  op: CliOp;
  ok: boolean;
  result?: CliOpResult[CliOp];
  sessionKey?: CliSessionKey | null;
  errorCode?: CliErrorCode;
}

export function isDirectoryTrust(request: CliRequestView) {
  return request.kind === "question" && request.tool === "TerminalPrompt" &&
    request.questions?.length === 1 && request.questions[0].header === "目录信任";
}

/** Keep a clean tree distinct from missing diff data. Never expose the filenames. */
export function gitChanges(info?: CliGitInfo) {
  if (info?.source !== "worktree" || !info.files || info.added === undefined || info.removed === undefined) return undefined;
  // Older executors include untracked team scratch files in the filename preview.
  const scratch = info.files.filter(name => /(?:^|[\\/])\.nex-team[\\/]/.test(name)).length;
  return {
    files: Math.max(0, (info.fileCount ?? info.files.length) - scratch), added: info.added, removed: info.removed,
    ...(info.untracked !== undefined && { untracked: Math.max(0, info.untracked - scratch) }),
    ...(info.committed && { committed: info.committed }),
    ...((info.incomplete || info.fileCount === undefined || !info.committed) && { incomplete: true }),
  };
}

/** What the Git card says when the computer runs an executor without the `git` op. */
export const GIT_UNSUPPORTED = "电脑端版本过旧，升级后可查看更改";
export const FORK_UNSUPPORTED = "电脑端版本过旧，升级后可分叉会话";

export class CliOpError extends Error {
  constructor(
    readonly code: CliErrorCode,
    message?: string,
  ) {
    super(message ?? code);
  }
}

/** A `cli.op` that reached the device and then failed: the operation id rides
 * along, so the outbox can reconcile the entry against the op row. */
export class TrackedOpError extends Error {
  constructor(
    readonly opId: string,
    readonly error: CliOpError,
  ) {
    super(error.message);
  }
}

/** A session delta can include a replacement for the entire device list. */
export type ListDelta = { summarySettingsChanged?: boolean; upserts: CliSessionView[]; removes: CliSessionKey[]; devices?: CliDeviceView[] };

/** One browser socket as the hub sees it. `data` gets a complete binary frame
 * addressed with the browser sid and calls `done` once it has left the socket. */
export interface StreamSink {
  readonly sessionId: string;
  opened(req: string, sid: number, cols: number, rows: number, observe: boolean): void;
  size(sid: number, cols: number, rows: number): void;
  closed(sid: number, reason: string): void;
  error(code: CliErrorCode, req?: string, message?: string): void;
  data(frame: Uint8Array, done: () => void): void;
}

interface Pending {
  opId: string;
  deviceId: string;
  op: CliOp;
  sessionKey: string | null;
  lock?: Set<string>;
  /** Terminal menu replies may have to wait for the input they just unblocked. */
  afterRelease?: Array<() => void>;
  argsJson?: string;
  permissions?: CliPermissionMode;
  effort?: string;
  resolve(value: unknown): void;
  reject(error: CliOpError): void;
  timer: NodeJS.Timeout;
}

interface StreamEntry {
  browserSid: number;
  deviceSid: number;
  deviceId: string;
  key: string;
  req: string;
  sink: StreamSink;
  observe: boolean;
  opened: boolean;
  /** payload bytes received from the device */
  forwarded: number;
  /** payload bytes the browser has credited back */
  credited: number;
  /** frame bytes handed to the browser socket and not yet flushed */
  queued: number;
  openTimer: NodeJS.Timeout | null;
}

export const MAX_STREAMS_PER_SINK = 8;
const OPS_RETENTION_MS = 7 * 86_400_000;
const START_DEDUP_MS = 10 * 60_000;
const SECRET_SYNC_MS = 15_000;
const SECRET_HELD_MAX = 32;
/** A request never stays pending longer than this, whatever the device claims. */
const MAX_REQUEST_MS = 2 * 3_600_000;
const SESSION_COLUMNS = [
  "device_id", "engine", "native_id", "config_dir", "cwd", "title", "git_branch", "state", "waiting_for",
  "live_in", "terminal", "model", "cli_version", "last_activity_at", "account_id", "repo_root",
] as const;

const asKey = (value: string) => value as CliSessionKey;

/** Requests Core itself raises for a session (the supervisor's decision cards) carry a tool name with this prefix.
 * They never reach the device: an answer goes to the handler set with onCoreAnswer, not to the hook. */
export const CORE_REQUEST_PREFIX = "nexbot:";
export type CoreAnswerHandler = (request: CliRequestView, decision: "allow" | "deny", answers: Record<string, string> | undefined, actor: string) => Promise<{ outcome: string }>;
export type TeamCallHandler = (
  deviceId: string,
  ref: CliSessionRef | null,
  command: string,
  args: Record<string, unknown>,
  requestId?: string,
  native?: boolean,
) => Promise<{
  ok: boolean;
  text?: string;
  data?: Record<string, unknown>;
  error?: string;
  status?: "unknown";
  uncertain?: boolean;
  requestId?: string;
}>;
/** Answers `nex secret`; `undelivered` runs when the answer could not go back on the link the call came from. */
export type SecretCallHandler = (
  deviceId: string,
  ref: CliSessionRef,
  command: string,
  args: Record<string, unknown>,
) => Promise<Awaited<ReturnType<TeamCallHandler>> & { undelivered?: () => void }>;
/** Answers `nex todo` RPCs from live NexBot-launched CLI/MCP sessions. */
export type TodoCallHandler = (
  deviceId: string,
  ref: CliSessionRef,
  command: string,
  args: Record<string, unknown>,
) => Promise<{ ok: boolean; text?: string; data?: Record<string, unknown>; error?: string }>;
/** Answers `nex memory` RPCs from live NexBot-launched CLI/MCP sessions. */
export type MemoryCallHandler = (
  deviceId: string,
  ref: CliSessionRef,
  command: string,
  args: Record<string, unknown>,
) => Promise<{ ok: boolean; text?: string; data?: Record<string, unknown>; error?: string }>;
/** Answers `nex kb` RPCs from live NexBot-launched CLI/MCP sessions. */
export type KbCallHandler = (
  deviceId: string,
  ref: CliSessionRef,
  command: string,
  args: Record<string, unknown>,
) => Promise<{ ok: boolean; text?: string; data?: Record<string, unknown>; error?: string }>;
type SecretCallMessage = Extract<DeviceCliMessage, { type: "cli.secret.call" }>;
type TodoCallMessage = Extract<DeviceCliMessage, { type: "cli.todo.call" }>;
type MemoryCallMessage = Extract<DeviceCliMessage, { type: "cli.memory.call" }>;
type KbCallMessage = Extract<DeviceCliMessage, { type: "cli.kb.call" }>;

/** The workbench module answers this for the hub: which outbox belongs to a
 * native session key, so a browser that just subscribed gets the queue too. */
export interface WorkbenchSink {
  queueBotDispatch?(actor: string, key: string, text: string, dispatchId: string, requestId: string): void;
  withdrawEntry?(input: { entryId: string; expectedVersion: number }): void;
  queueForSessionKey(key: string): CliQueueView | null;
  autoSendingKeys(keys: readonly string[]): Set<string>;
  list?(): CliWorkbenchSessionView[];
  foldedSessionKeys?(): Set<string>;
  deletedKeys?(): CliSessionKey[];
  hasOlderSegments?(key: string): boolean;
  initialNextBefore?(key: string, page: { items: readonly CliItem[]; more?: boolean; view?: "conversation" | "detail" }): string | undefined;
  decorateInitialPage?(key: string, page: { items: CliItem[]; more?: boolean; view?: "conversation" | "detail" }): { items: CliItem[]; more: boolean; nextBefore?: string } | null;
}

function isConversationBody(items: readonly CliItem[]): boolean {
  return items.every(item => item.turnId && item.kind !== "tool" && item.kind !== "thinking" &&
    !(item.kind === "assistant" && item.replyPhase === "commentary"));
}

function privateImageItem(item: CliItem): CliItem {
  if (item.turnInfo?.preview) item = { ...item, turnInfo: { ...item.turnInfo, preview: privateCliImageLinks(item.turnInfo.preview) } };
  if ("text" in item) {
    const text = privateCliImageLinks(item.text);
    return text === item.text ? item : { ...item, text };
  }
  if (item.kind === "tool") return {
    ...item, input: privateCliImageLinks(item.input),
    ...(item.output === undefined ? {} : { output: privateCliImageLinks(item.output) }),
  };
  return item;
}

/** Scope row in `cli_agent_supervision` holding the workspace-wide automation pause toggle (no schema migration). */
export const AUTOMATION_PAUSE_SCOPE = "__pause__";
export const AUTOMATION_PAUSED_ERROR = "用户已暂停所有自动派活，请等用户恢复";
export const DISPATCH_PERMISSIONS = "full";

/** Reports back to a lead are not assignments and remain deliverable during a pause. */
export function isTeamAssignment(actor: string): boolean {
  return /^team:.*:worker$/.test(actor);
}

/** Ops allowed while a syncProtocol=2 connection is still finishing its initial reconcile/session sync (read/watch/cancel only; excludes `answer`, S1.05). */
const CLI_SYNC_ALLOWED_OPS = new Set<CliOp>(["watch", "unwatch", "interrupt", "stop_session"]);
/** Only explicit folder browsing and writes can wake a cloud computer. */
const CLI_WAKE_OPS = new Set<CliOp>([...CLI_OP_MUTATING, "dirs", "attach"]);
const CLI_RESYNC_PAGE_SIZE = 50;

interface DeviceCliSyncState {
  syncRoundId: string;
  cursor: { createdAt: number; id: string } | null;
  batchId: string | null;
  batchOpIds: Set<string>;
  batchRepliedIds: Set<string>;
  batchInvalidIds: Set<string>;
  batchRetryCount: number;
  /** Pre-sync `lastTurns` snapshots per session key so mid-sync disconnects roll back turn dedup state (S1.04). */
  syncTurnSnapshots: Map<string, CliTurnEvent | undefined>;
  hasMore: boolean;
  reconcileDone: boolean;
  cliDone: boolean;
  synced: boolean;
  sentTurnLedger: boolean;
  onCliDone?: () => void;
}

export interface DeviceOnlineSyncOptions {
  syncRoundId: string;
  onCliDone?: () => void;
}

export function redactAccountUpsertArgs(args: CliOpArgs["account_upsert"]): Record<string, unknown> {
  const { agyPool, ...rest } = args;
  const redacted: Record<string, unknown> = { ...rest };
  if (args.api?.key) redacted.api = { ...args.api, key: "redacted" };
  if (agyPool) redacted.agyPool = agyPool.accessCode ? { accessCode: "redacted" } : {};
  return redacted;
}

export class CliAgentHub {
  readonly tuning: CliHubTuning;
  private readonly caps = new Map<string, CliAgentsCapability>();
  /** the last capability an offline device reported, for the device list */
  private readonly lastCaps = new Map<string, CliAgentsCapability>();
  private readonly seqs = new Map<string, number>();
  /** Codex `writerUnknown` has no column: it lives and dies with the connection. */
  private readonly writerUnknown = new Set<string>();
  /** `sendVia` has no column either: the device reports it again on every connection. */
  private readonly sendVia = new Map<string, CliSendVia>();
  /** Device-reported effort for sessions without a Core-recorded choice; volatile with the connection. */
  private readonly reportedEfforts = new Map<string, string>();
  /** What the device reported last: same lifetime as `sendVia`. The matter pages read `repoRoot` from its column. */
  private readonly placement = new Map<string, { repoRoot?: string; forkOf?: string; sideOf?: string }>();
  /** what each session's last request carried; it changes every turn, so it is kept here and not in the table */
  private readonly contexts = new Map<string, CliContextUsage>();
  /** live streaming TPS/TTFT captured by the device's stream observer; volatile, never written to SQLite */
  private readonly telemetries = new Map<string, CliSessionTelemetry>();
  /** sessions reported as natively archived by their harness; kept across brief disconnects and cleared on revoke/remove */
  private readonly archivedKeys = new Set<string>();
  /** Last permission mode Core applied, hydrated from `cli_agent_ops` and kept across discovery gaps. */
  private readonly sessionPermissions = new Map<string, CliPermissionMode>();
  /** Last effort Core applied via `start`/`continue`/`send`, hydrated from `cli_agent_ops` and kept across discovery gaps. */
  private readonly sessionEfforts = new Map<string, string>();
  /** NexBot-launched sessions reported live on their device's connection, with that connection's generation; cleared on disconnect/stop/remove. */
  private readonly liveNexbotSessions = new Map<string, number>();
  /** Monotonic per-session managed-live generation so stopping and restarting a session under the same ref invalidates prior delete cards. */
  private readonly sessionLiveGens = new Map<string, number>();
  /** Sessions reported active (`state !== "stopped"` and not archived) on their device's current connection, keyed by connection generation. */
  private readonly activeSessions = new Map<string, number>();
  /** Monotonic per-session active generation across both managed and native sessions. */
  private readonly activeSessionGens = new Map<string, number>();
  private nextSessionLiveGen = 1;
  /** Bumped on every device (re)connect, so a `nex secret` answer never crosses to a newer connection. */
  private readonly linkGens = new Map<string, number>();
  private nextLinkGen = 1;
  /** Sessions reported by their device in `cli.sessions` on the current connection, keyed by connection generation. */
  private readonly sessionSyncedGen = new Map<string, number>();
  /** Devices whose first full session list on the current connection has arrived. */
  private readonly sessionsSynced = new Set<string>();
  /** Bounded set of recently resolved unknown request IDs (`deviceId\0requestId`) so out-of-order stale `cli.request` frames cannot resurrect them. */
  private readonly recentlyResolvedRequests = new Map<string, number>();
  /** Active collaboration worker sessions whose pending device requests are briefly deferred after an implicit omission during syncProtocol=2 handshake. */
  private readonly deferredSyncAbsentRequests = new Map<string, { deviceId: string; linkGen: number; requestIds: Set<string>; timer: NodeJS.Timeout | null }>();
  private syncAbsenceRequestGuard: ((key: string) => boolean) | null = null;
  /** `cli.secret.call`s that came before that list: replayed once it lands, answered "not ready" on timeout. */
  private readonly heldSecretCalls = new Map<string, Array<{ message: SecretCallMessage; timer: NodeJS.Timeout }>>();
  /** `cli.todo.call`s that came before that list: replayed once it lands, answered "not ready" on timeout. */
  private readonly heldTodoCalls = new Map<string, Array<{ message: TodoCallMessage; timer: NodeJS.Timeout }>>();
  private readonly heldMemoryCalls = new Map<string, Array<{ message: MemoryCallMessage; timer: NodeJS.Timeout }>>();
  private readonly heldKbCalls = new Map<string, Array<{ message: KbCallMessage; timer: NodeJS.Timeout }>>();
  private readonly pending = new Map<string, Pending>();
  private readonly busyKeys = new Set<string>();
  /** A guarded Codex send can be waiting for the user to answer a startup menu. */
  private readonly codexInputKeys = new Set<string>();
  private readonly compactingKeys = new Set<string>();
  private readonly startRequests = new Map<string, {
    fingerprint: string;
    promise?: Promise<{ key: CliSessionKey; terminal?: string; cwd?: string }>;
    result?: { key: CliSessionKey; terminal?: string; cwd?: string };
    expiresAt: number;
  }>();
  private readonly watchers = new Map<string, Map<(message: ServerMessage) => void, "conversation" | "raw">>();
  private readonly conversation: ConversationCache;
  private readonly listListeners = new Set<(delta: ListDelta) => void>();
  private readonly summaryListeners = new Set<(summary: { waiting: number; running: number; paused: boolean }) => void>();
  private readonly automationPauseListeners = new Set<(paused: boolean) => void>();
  private paused = false;
  private lastSummary = { waiting: 0, running: 0, paused: false };
  private readonly requestListeners = new Set<(message: ServerMessage) => void>();
  private readonly turnListeners = new Set<(event: CliTurnEvent) => void>();
  private readonly transcriptListeners = new Set<(key: string) => void>();
  private readonly transcriptItemsListeners = new Set<(key: string, items: readonly CliItem[]) => void>();
  private readonly deviceOnlineListeners = new Set<(deviceId: string) => void>();
  private readonly sessionsSyncedListeners = new Set<(deviceId: string) => void>();
  private readonly deviceOfflineListeners = new Set<(deviceId: string) => void>();
  // A terminal cancellation can arrive while the claim temporarily hides the card.
  private readonly answeringTrust = new Set<string>();
  private readonly answeringCodex = new Map<string, CliRequestResolvedBy | undefined>();
  private readonly requestClosedListeners = new Set<(requestId: string, key: string, by: CliRequestResolvedBy) => void>();
  private autoContextProvider: ((cwd: string, prompt: string, signal: AbortSignal) => Promise<string>) | null = null;
  /** Newly started sessions eligible for first-turn auto-context, mapped to their start cwd as a fallback before `cli.sessions` lands. */
  private readonly freshAutoContextKeys = new Map<string, string>();
  /** Where each session started here runs. A CLI that first asks about the folder is not in the device's list yet. */
  private readonly startedCwds = new Map<string, string>();
  /** Per-session lock held while awaiting first-turn automatic memory recall, preventing concurrent sends from overtaking or double-injecting. */
  private readonly firstTurnInFlight = new Set<string>();
  /** Active syncProtocol=2 reconciliation state per device until Core marks the connection `synced`. */
  private readonly syncStates = new Map<string, DeviceCliSyncState>();
  /** Unknown op IDs explicitly reconciled by the device during the current connection (still fenced as `unknown`). */
  private readonly reconciledUnknownOps = new Map<string, Set<string>>();
  /** Set by the workbench module; queue snapshots ride on session subscribes. */
  workbench: WorkbenchSink | null = null;
  /** Set by the team scheduler; collaboration runs ride on list subscribes. */
  teamSnapshot: (() => CliTeamRunView[]) | null = null;
  /** Predicates returning true when a pending request is held for lead/Bot review rather than shown to the user. */
  private readonly requestHiders = new Set<(request: CliRequestView) => boolean>();
  /** Listeners called synchronously after a new device request is persisted, before pushing to clients. */
  private readonly requestCreatedListeners = new Set<(request: CliRequestView) => void>();
  /** A claimed request must never also wake a dispatching Bot or a team lead. */
  reviewPermission?: (request: CliRequestView) => boolean;
  /** Set by CliSecretService; pending secret cards ride alongside CLI requests. */
  notificationText?: (value: string, question?: boolean, options?: NotificationTextOptions) => string;
  secretRequestsProvider: ((key?: string) => CliRequestView[]) | null = null;
  /** Set by CliInputGuard; observes every send/steer op reaching the hub with its actor and session key. */
  onSendObserver: ((actor: string, key: CliSessionKey) => void) | null = null;
  /** Set by CliNextStepService; returns the cached next-step suggestion to replay on session subscribe. */
  suggestionProvider: ((key: CliSessionKey) => { text: string; id?: string; turnId?: string; source?: CliSuggestionSource } | null) | null = null;
  private readonly sendListeners = new Set<(actor: string, key: CliSessionKey) => void>();
  private readonly watchListeners = new Set<(key: CliSessionKey, watched: boolean) => void>();
  private readonly deviceSuggestionListeners = new Set<(key: CliSessionKey, text: string, turnId?: string) => void>();
  private readonly coreAnswerHandlers = new Map<string, CoreAnswerHandler>();
  private teamCallHandler: TeamCallHandler | null = null;
  private secretCallHandler: SecretCallHandler | null = null;
  private todoCallHandler: TodoCallHandler | null = null;
  private memoryCallHandler: MemoryCallHandler | null = null;
  private kbCallHandler: KbCallHandler | null = null;
  private readonly queueListeners = new Set<(message: ServerMessage) => void>();
  private readonly workbenchListeners = new Set<(message: ServerMessage) => void>();
  private readonly teamListeners = new Set<(message: ServerMessage) => void>();
  private readonly accountListeners = new Set<(message: ServerMessage) => void>();
  /** AGY pool endpoint metadata is device-owned and only valid while the device has reported it. */
  private readonly accountPools = new Map<string, Map<string, CliAgyPool>>();
  private readonly authListeners = new Set<(message: ServerMessage) => void>();
  private readonly activeAuthFlows = new Map<string, CliAuthFlowView>();
  private readonly heldStarts = new Map<string, { deviceId: string; engine: CliEngine; cwd: string; existingKeys: Set<string>; buffered: Map<string, CliSessionView> }>();
  private readonly opSettledListeners = new Set<(event: CliOpSettledEvent) => void>();
  private readonly itemEpochs = new Map<string, number>();
  private readonly lastTurns = new Map<string, CliTurnEvent>();
  private readonly tailRefreshAt = new Map<string, number>();
  private readonly sweepTimer: NodeJS.Timeout;
  private readonly byBrowser = new Map<number, StreamEntry>();
  private readonly byDevice = new Map<string, Map<number, StreamEntry>>();
  private nextBrowserSid = 1;
  private nextDeviceSid = 1;
  readonly summaries: SessionSummaries;
  private readonly pruneTimer: NodeJS.Timeout;
  private closed = false;
  /** Invalid `cli.*` payloads from capable devices; they are dropped, not fatal. */
  invalidMessages = 0;
  /** Exceptions while handling a valid message (a Core bug, not the device's fault): swallowed so the device's other calls keep working. */
  internalErrors = 0;

  constructor(
    readonly store: CoreStore,
    readonly link: CliLink,
    readonly changed: () => void,
    tuning: Partial<CliHubTuning> = {},
  ) {
    this.conversation = new ConversationCache(store);
    this.summaries = new SessionSummaries(store, settingsChanged => this.emitList({ upserts: [], removes: [], summarySettingsChanged: settingsChanged === true }));
    this.tuning = { graceMs: 1000, streamBufferMax: CORE_STREAM_BUFFER_MAX, streamOpenMs: 15_000, requestSweepMs: 30_000, ...tuning };
    // A restart loses every in-flight answer; the device may or may not have acted.
    store.run("UPDATE cli_agent_ops SET status='unknown',finished_at=? WHERE status='sent'", now());
    store.run(`UPDATE cli_agent_spans SET ended_at=max(started_at,min(?,(SELECT last_activity_at
      FROM cli_agent_sessions WHERE key=session_key))) WHERE ended_at IS NULL`, now());
    this.expireRequests();
    this.prune();
    this.hydrateSessionSettings();
    this.paused = this.loadAutomationPaused();
    this.lastSummary = { waiting: 0, running: 0, paused: this.paused };
    this.pruneTimer = setInterval(() => this.prune(), 3_600_000);
    this.pruneTimer.unref();
    this.sweepTimer = setInterval(() => this.expireRequests(), this.tuning.requestSweepMs);
    this.sweepTimer.unref();
  }

  private prune() {
    const cutoff = now() - 8 * DAY_MS;
    this.store.run("DELETE FROM cli_agent_spans WHERE ended_at<?", cutoff);
    this.store.run("DELETE FROM cli_agent_turns WHERE coalesce(ended_at,updated_at)<?", cutoff);
    // A start, continue, or Claude settings send stays while Core still lists its session so permissions/effort survive restarts and `nex secret` can verify provenance.
    this.store.run(
      "DELETE FROM cli_agent_ops WHERE created_at<? AND NOT ((op IN ('start','continue') OR (op='send' AND args_json LIKE '%\"claudeSettings\"%')) AND status='succeeded' AND session_key IN (SELECT key FROM cli_agent_sessions))",
      now() - OPS_RETENTION_MS,
    );
    this.store.run("DELETE FROM cli_agent_requests WHERE status!='pending' AND created_at<?", now() - OPS_RETENTION_MS);
  }

  close() {
    const closing = this.summaries.close();
    this.closed = true;
    clearInterval(this.pruneTimer);
    clearInterval(this.sweepTimer);
    for (const pending of [...this.pending.values()]) this.settleUnknown(pending, "unknown", "Core shutting down");
    for (const entry of [...this.byBrowser.values()]) {
      this.removeEntry(entry);
      entry.sink.closed(entry.browserSid, "closed");
    }
    this.watchers.clear();
    this.conversation.close();
    this.tailRefreshAt.clear();
    this.listListeners.clear();
    this.summaryListeners.clear();
    this.automationPauseListeners.clear();
    this.requestListeners.clear();
    this.turnListeners.clear();
    this.transcriptListeners.clear();
    this.teamListeners.clear();
    this.opSettledListeners.clear();
    this.startRequests.clear();
    this.liveNexbotSessions.clear();
    this.accountPools.clear();
    this.sessionSyncedGen.clear();
    this.sessionsSyncedListeners.clear();
    this.recentlyResolvedRequests.clear();
    for (const entry of this.deferredSyncAbsentRequests.values()) {
      if (entry.timer) clearTimeout(entry.timer);
    }
    this.deferredSyncAbsentRequests.clear();
    this.syncAbsenceRequestGuard = null;
    this.sessionPermissions.clear();
    this.sessionEfforts.clear();
    this.reportedEfforts.clear();
    this.syncStates.clear();
    this.reconciledUnknownOps.clear();
    for (const deviceId of [...this.heldSecretCalls.keys()]) this.releaseHeldSecretCalls(deviceId, false);
    for (const deviceId of [...this.heldTodoCalls.keys()]) this.releaseHeldTodoCalls(deviceId, false);
    for (const deviceId of [...this.heldMemoryCalls.keys()]) this.releaseHeldMemoryCalls(deviceId, false);
    for (const deviceId of [...this.heldKbCalls.keys()]) this.releaseHeldKbCalls(deviceId, false);
    this.coreAnswerHandlers.clear();
    this.teamCallHandler = null;
    this.secretCallHandler = null;
    this.todoCallHandler = null;
    this.memoryCallHandler = null;
    this.kbCallHandler = null;
    this.secretRequestsProvider = null;
    this.onSendObserver = null;
    this.suggestionProvider = null;
    this.sendListeners.clear();
    this.watchListeners.clear();
    this.deviceSuggestionListeners.clear();
    this.teamSnapshot = null;
    this.requestHiders.clear();
    this.requestCreatedListeners.clear();
    return closing;
  }

  // -------------------------------------------------------------------------
  // Device lifecycle (called by the gateway)

  /** True while a syncProtocol=2 device is bound but still completing paginated reconcile + initial session sync. */
  isDeviceSyncing(deviceId: string): boolean {
    const state = this.syncStates.get(deviceId);
    return Boolean(state && !state.synced);
  }

  /** True when the current connection has explicitly reconciled `opId` and confirmed it remains `unknown` on the device. */
  isOpReconciledUnknown(deviceId: string, opId: string): boolean {
    return this.reconciledUnknownOps.get(deviceId)?.has(opId) === true;
  }

  private sendNextResyncPage(deviceId: string, cap: CliAgentsCapability, state: DeviceCliSyncState) {
    const rows = state.cursor
      ? this.store.all(
          `SELECT id, created_at FROM cli_agent_ops
           WHERE device_id=? AND status='unknown'
             AND (created_at>? OR (created_at=? AND id>?))
           ORDER BY created_at ASC, id ASC
           LIMIT ?`,
          deviceId,
          state.cursor.createdAt,
          state.cursor.createdAt,
          state.cursor.id,
          CLI_RESYNC_PAGE_SIZE + 1,
        )
      : this.store.all(
          `SELECT id, created_at FROM cli_agent_ops
           WHERE device_id=? AND status='unknown'
           ORDER BY created_at ASC, id ASC
           LIMIT ?`,
          deviceId,
          CLI_RESYNC_PAGE_SIZE + 1,
        );
    const hasMore = rows.length > CLI_RESYNC_PAGE_SIZE;
    const page = rows.slice(0, CLI_RESYNC_PAGE_SIZE);
    const last = page.at(-1);
    if (last) {
      state.cursor = { createdAt: Number(last.created_at), id: String(last.id) };
    }
    const batchId = id();
    const reconcileOps = page.map((row) => String(row.id));
    state.batchId = batchId;
    state.batchOpIds = new Set(reconcileOps);
    state.batchRepliedIds = new Set();
    state.batchInvalidIds = new Set();
    state.batchRetryCount = 0;
    state.hasMore = hasMore;
    const includeTurnLedger = !state.sentTurnLedger && Boolean(cap.turnLedger);
    if (includeTurnLedger) state.sentTurnLedger = true;
    try {
      this.link.sendCli(deviceId, {
        type: "cli.resync",
        syncRoundId: state.syncRoundId,
        batchId,
        hasMore,
        ...(reconcileOps.length ? { reconcileOps } : {}),
        ...(includeTurnLedger ? { turnLedger: 1 } : {}),
      });
    } catch { /* the link dropped again; the offline path cleans up */ }
  }

  private recordReconciledUnknownOps(deviceId: string, missingOps?: readonly CliReconcileUnknown[]) {
    if (!missingOps?.length) return;
    let bucket = this.reconciledUnknownOps.get(deviceId);
    if (!bucket) {
      bucket = new Set();
      this.reconciledUnknownOps.set(deviceId, bucket);
    }
    this.store.transaction(() => {
      for (const entry of missingOps) {
        if (entry.reason === "in_flight") {
          // Clear any earlier stale reconciled-unknown mark so DB (`in_flight`) and `isOpReconciledUnknown` stay consistent (S1.08).
          bucket.delete(entry.opId);
        } else {
          bucket.add(entry.opId);
        }
        // Preserve `status='unknown'` (anti-replay write fence) while distinguishing
        // reconciled-still-unknown (`missing_local_record`/`interrupted_local_record`),
        // `in_flight`, and not-yet-reconciled rows via `error_code` (S1.08).
        this.store.run(
          "UPDATE cli_agent_ops SET error_code=? WHERE id=? AND device_id=? AND status='unknown'",
          entry.reason,
          entry.opId,
          deviceId,
        );
      }
    });
  }

  private rollbackUnsyncedTurns(deviceId: string) {
    const prev = this.syncStates.get(deviceId);
    if (!prev || prev.synced) return;
    for (const [key, snapshot] of prev.syncTurnSnapshots) {
      if (snapshot === undefined) this.lastTurns.delete(key);
      else this.lastTurns.set(key, snapshot);
    }
    prev.syncTurnSnapshots.clear();
  }

  private onReconcilePageDone(deviceId: string, message: Extract<DeviceCliMessage, { type: "cli.reconcile.page.done" }>) {
    const state = this.syncStates.get(deviceId);
    const cap = this.caps.get(deviceId);
    if (!state || !cap || state.synced || state.syncRoundId !== message.syncRoundId || state.batchId !== message.batchId) return;
    const missing = message.missingOps ?? [];
    // Strictly reject out-of-batch opIds (S1.08).
    const missingIds = new Set<string>();
    for (const entry of missing) {
      if (!state.batchOpIds.has(entry.opId)) return;
      missingIds.add(entry.opId);
    }
    const unaccounted: string[] = [];
    const invalidOnly: string[] = [];
    for (const expectedOpId of state.batchOpIds) {
      if (state.batchRepliedIds.has(expectedOpId) || missingIds.has(expectedOpId)) continue;
      if (state.batchInvalidIds.has(expectedOpId)) {
        invalidOnly.push(expectedOpId);
      } else {
        unaccounted.push(expectedOpId);
      }
    }
    // Strictly reject genuinely omitted opIds.
    if (unaccounted.length > 0) return;
    this.recordReconciledUnknownOps(deviceId, missing);
    if (invalidOnly.length > 0) {
      if (state.batchRetryCount < 1) {
        // Bounded automatic re-request (1 retry) for malformed receipts in this batch (S1.08).
        state.batchRetryCount += 1;
        const retryBatchId = id();
        state.batchId = retryBatchId;
        state.batchOpIds = new Set(invalidOnly);
        state.batchRepliedIds = new Set();
        state.batchInvalidIds = new Set();
        try {
          this.link.sendCli(deviceId, {
            type: "cli.resync",
            syncRoundId: state.syncRoundId,
            batchId: retryBatchId,
            hasMore: state.hasMore,
            reconcileOps: invalidOnly,
          });
        } catch { /* the link dropped again; the offline path cleans up */ }
        return;
      }
      // Retry exhausted and receipt is still malformed: keep `status='unknown'` + `error_code='invalid_result'`
      // (never settled to succeeded) and mark reconciled-unknown so one corrupt record cannot wedge sync (S1.08).
      let bucket = this.reconciledUnknownOps.get(deviceId);
      if (!bucket) {
        bucket = new Set();
        this.reconciledUnknownOps.set(deviceId, bucket);
      }
      for (const badId of invalidOnly) {
        bucket.add(badId);
      }
    }
    if (state.hasMore) {
      this.sendNextResyncPage(deviceId, cap, state);
    } else {
      state.batchId = null;
      state.batchOpIds.clear();
      state.batchRepliedIds.clear();
      state.batchInvalidIds.clear();
      state.batchRetryCount = 0;
      state.reconcileDone = true;
      // The initial directory can beat a start receipt replayed from disk.
      // Only a session now proven to belong to a live run gets relink grace.
      for (const [key, entry] of this.deferredSyncAbsentRequests) {
        if (entry.deviceId === deviceId && !this.syncAbsenceRequestGuard?.(key)) {
          this.flushSyncAbsenceGrace(key);
        }
      }
    }
  }

  private onCliSyncDone(deviceId: string, message: Extract<DeviceCliMessage, { type: "cli.sync.done" }>) {
    const state = this.syncStates.get(deviceId);
    if (!state || state.cliDone || state.synced || state.syncRoundId !== message.syncRoundId) return;
    if (!state.reconcileDone || !this.sessionsSynced.has(deviceId)) return;
    // All per-batch missingOps are validated and recorded in onReconcilePageDone; ignore unverified extras on cli.sync.done (S1.08).
    state.cliDone = true;
    if (state.onCliDone) {
      state.onCliDone();
    } else {
      this.notifyDeviceSynced(deviceId, message.syncRoundId);
    }
  }

  /** Called by `DeviceGateway` once BOTH DCP reconcile and CLI resync finish for `syncRoundId`. */
  notifyDeviceSynced(deviceId: string, syncRoundId: string) {
    if (this.closed) return;
    const state = this.syncStates.get(deviceId);
    if (!state || state.syncRoundId !== syncRoundId || !state.cliDone || state.synced) return;
    state.synced = true;
    state.syncTurnSnapshots.clear();
    this.expireRequests();
    this.rearmDeferredSyncAbsentRequests(deviceId);
    // Notify online listeners (e.g. workbench reconciliation & deferred turn-error replay) BEFORE
    // publishing any idle session list delta that can trigger queue pumping (S1.04).
    for (const listener of [...this.deviceOnlineListeners]) {
      try { listener(deviceId); } catch { /* a broken listener must not stop the others */ }
    }
    this.emitDeviceDelta(deviceId);
    this.refreshSummary();
  }

  deviceOnline(deviceId: string, cap: CliAgentsCapability | null, syncOptions?: DeviceOnlineSyncOptions) {
    if (this.closed) return;
    this.rollbackUnsyncedTurns(deviceId);
    this.syncStates.delete(deviceId);
    this.reconciledUnknownOps.delete(deviceId);
    this.clearDeferredSyncAbsentRequestsForDevice(deviceId);
    this.accountPools.delete(deviceId);
    if (!cap) { this.deviceOffline(deviceId); return; }
    for (const key of [...this.liveNexbotSessions.keys()]) if (key.startsWith(deviceId + ":")) {
      this.liveNexbotSessions.delete(key);
      this.sessionLiveGens.delete(key);
    }
    for (const key of [...this.activeSessions.keys()]) if (key.startsWith(deviceId + ":")) {
      this.activeSessions.delete(key);
      this.activeSessionGens.delete(key);
    }
    for (const key of [...this.sessionSyncedGen.keys()]) if (key.startsWith(deviceId + ":")) {
      this.sessionSyncedGen.delete(key);
    }
    this.linkGens.set(deviceId, this.nextLinkGen++);
    this.sessionsSynced.delete(deviceId);
    this.caps.set(deviceId, cap);
    this.lastCaps.set(deviceId, cap);
    this.seqs.delete(deviceId);
    this.expireRequests();
    if (syncOptions) {
      const state: DeviceCliSyncState = {
        syncRoundId: syncOptions.syncRoundId,
        cursor: null,
        batchId: null,
        batchOpIds: new Set(),
        batchRepliedIds: new Set(),
        batchInvalidIds: new Set(),
        batchRetryCount: 0,
        syncTurnSnapshots: new Map(),
        hasMore: false,
        reconcileDone: false,
        cliDone: false,
        synced: false,
        sentTurnLedger: false,
        onCliDone: syncOptions.onCliDone,
      };
      this.syncStates.set(deviceId, state);
      this.sendNextResyncPage(deviceId, cap, state);
      for (const key of this.watchers.keys()) {
        const parsed = parseCliKey(key);
        if (parsed?.deviceId === deviceId) this.watchOp("watch", key);
      }
      this.emitDeviceDelta(deviceId);
      this.refreshSummary();
      return;
    }
    const reconcileOps = this.store
      .all("SELECT id FROM cli_agent_ops WHERE device_id=? AND status='unknown' ORDER BY created_at DESC LIMIT 50", deviceId)
      .map((row) => String(row.id));
    try {
      this.link.sendCli(deviceId, { type: "cli.resync", ...(reconcileOps.length ? { reconcileOps } : {}), ...(cap.turnLedger ? { turnLedger: 1 } : {}) });
    } catch { /* the link dropped again; the offline path cleans up */ }
    for (const key of this.watchers.keys()) {
      const parsed = parseCliKey(key);
      if (parsed?.deviceId === deviceId) this.watchOp("watch", key);
    }
    this.emitDeviceDelta(deviceId);
    this.refreshSummary();
    for (const listener of [...this.deviceOnlineListeners]) {
      try { listener(deviceId); } catch { /* a broken listener must not stop the others */ }
    }
  }

  deviceOffline(deviceId: string) {
    if (this.closed) return;
    this.rollbackUnsyncedTurns(deviceId);
    this.syncStates.delete(deviceId);
    this.reconciledUnknownOps.delete(deviceId);
    this.clearDeferredSyncAbsentRequestsForDevice(deviceId);
    this.accountPools.delete(deviceId);
    this.store.run(`UPDATE cli_agent_spans SET ended_at=max(started_at,?) WHERE ended_at IS NULL AND
      session_key IN (SELECT key FROM cli_agent_sessions WHERE device_id=?)`, now(), deviceId);
    const wasOnline = this.caps.delete(deviceId);
    for (const key of this.watchers.keys()) if (key.startsWith(deviceId + ":")) this.conversation.stop(key);
    this.seqs.delete(deviceId);
    for (const key of [...this.liveNexbotSessions.keys()]) if (key.startsWith(deviceId + ":")) {
      this.liveNexbotSessions.delete(key);
      this.sessionLiveGens.delete(key);
    }
    for (const key of [...this.activeSessions.keys()]) if (key.startsWith(deviceId + ":")) {
      this.activeSessions.delete(key);
      this.activeSessionGens.delete(key);
    }
    for (const key of [...this.sessionSyncedGen.keys()]) if (key.startsWith(deviceId + ":")) {
      this.sessionSyncedGen.delete(key);
    }
    this.linkGens.delete(deviceId);
    this.sessionsSynced.delete(deviceId);
    // The device already failed these calls when its link dropped.
    this.releaseHeldSecretCalls(deviceId, false);
    this.releaseHeldTodoCalls(deviceId, false);
    this.releaseHeldMemoryCalls(deviceId, false);
    this.releaseHeldKbCalls(deviceId, false);
    for (const key of [...this.freshAutoContextKeys.keys()]) if (key.startsWith(deviceId + ":")) this.freshAutoContextKeys.delete(key);
    for (const key of [...this.startedCwds.keys()]) if (key.startsWith(deviceId + ":") && this.session(key)) this.startedCwds.delete(key);
    for (const row of this.store.all(
      "SELECT id, session_key FROM cli_agent_requests WHERE substr(session_key,1,?)=? AND status='pending' AND (tool LIKE 'nexbot:memory:%' OR tool LIKE 'nexbot:kb:%' OR tool LIKE 'nexbot:todo:%')",
      deviceId.length + 1,
      deviceId + ":",
    )) {
      this.closeRequest(String(row.id), String(row.session_key), "resolved", "gone");
    }
    for (const listener of [...this.deviceOfflineListeners]) {
      try { listener(deviceId); } catch { /* ignore */ }
    }
    for (const key of [...this.writerUnknown]) if (key.startsWith(deviceId + ":")) this.writerUnknown.delete(key);
    for (const key of [...this.sendVia.keys()]) if (key.startsWith(deviceId + ":")) this.sendVia.delete(key);
    for (const key of [...this.reportedEfforts.keys()]) if (key.startsWith(deviceId + ":")) this.reportedEfforts.delete(key);
    for (const key of [...this.placement.keys()]) if (key.startsWith(deviceId + ":")) this.placement.delete(key);
    for (const key of [...this.contexts.keys()]) if (key.startsWith(deviceId + ":")) this.contexts.delete(key);
    for (const key of [...this.telemetries.keys()]) if (key.startsWith(deviceId + ":")) this.telemetries.delete(key);
    for (const pending of [...this.pending.values()]) {
      if (pending.deviceId !== deviceId) continue;
      // A write may have reached the device: its outcome is unknown, never "failed".
      if (CLI_OP_MUTATING.has(pending.op)) this.settleUnknown(pending, "unknown", "device link dropped");
      else this.settleUnknown(pending, "device_offline");
    }
    for (const entry of [...(this.byDevice.get(deviceId)?.values() ?? [])]) {
      this.removeEntry(entry);
      entry.sink.closed(entry.browserSid, "device_offline");
    }
    this.failDeviceAuthFlows(deviceId, "电脑已离线");
    if (wasOnline) {
      this.emitDeviceDelta(deviceId);
      this.refreshSummary();
    }
  }

  /** Closes pending approval cards belonging to a superseded device credential without erasing sessions or future cards (S2.35). */
  deviceCredentialSuperseded(deviceId: string): number {
    if (this.closed) return 0;
    this.clearDeferredSyncAbsentRequestsForDevice(deviceId);
    let closed = 0;
    for (const row of this.store.all(
      "SELECT id,session_key FROM cli_agent_requests WHERE substr(session_key,1,?)=? AND status='pending'",
      deviceId.length + 1,
      deviceId + ":",
    )) {
      if (this.closeRequest(String(row.id), String(row.session_key), "resolved", "gone")) closed += 1;
    }
    return closed;
  }

  deviceRevoked(deviceId: string) {
    if (this.closed) return;
    this.deviceOffline(deviceId);
    this.lastCaps.delete(deviceId);
    for (const key of [...this.recentlyResolvedRequests.keys()]) {
      if (key.startsWith(deviceId + "\0")) this.recentlyResolvedRequests.delete(key);
    }
    for (const key of [...this.archivedKeys]) if (key.startsWith(deviceId + ":")) this.archivedKeys.delete(key);
    for (const key of [...this.sessionPermissions.keys()]) if (key.startsWith(deviceId + ":")) this.sessionPermissions.delete(key);
    for (const key of [...this.sessionEfforts.keys()]) if (key.startsWith(deviceId + ":")) this.sessionEfforts.delete(key);
    const removes = this.store.all("SELECT key FROM cli_agent_sessions WHERE device_id=?", deviceId).map((row) => asKey(String(row.key)));
    for (const key of removes) {
      this.conversation.forget(key);
      this.itemEpochs.delete(key);
      this.tailRefreshAt.delete(key);
    }
    for (const key of [...this.lastTurns.keys()]) if (key.startsWith(deviceId + ":")) this.lastTurns.delete(key);
    for (const row of this.store.all("SELECT DISTINCT session_key FROM cli_agent_requests WHERE substr(session_key,1,?)=? AND status='pending'", deviceId.length + 1, deviceId + ":")) {
      this.resolveRequests(asKey(String(row.session_key)), "gone");
    }
    this.store.transaction(() => {
      this.store.run("DELETE FROM cli_agent_sessions WHERE device_id=?", deviceId);
      this.store.run("DELETE FROM cli_agent_ops WHERE device_id=?", deviceId);
      this.store.run("DELETE FROM cli_agent_pastes WHERE substr(session_key,1,?)=?", deviceId.length + 1, deviceId + ":");
      this.store.run("DELETE FROM cli_agent_accounts WHERE device_id=?", deviceId);
      this.store.run("DELETE FROM cli_agent_requests WHERE substr(session_key,1,?)=?", deviceId.length + 1, deviceId + ":");
    });
    if (removes.length) this.emitList({ upserts: [], removes, devices: this.listDevices() });
    this.refreshSummary();
  }

  // -------------------------------------------------------------------------
  // Device -> Core

  fromDevice(deviceId: string, raw: unknown) {
    if (this.closed || !this.caps.has(deviceId)) return;
    const message = parseDeviceCliMessage(raw);
    if (!message) { this.invalidMessages++; return; }
    try { this.dispatch(deviceId, message); } catch { this.internalErrors++; }
  }

  private dispatch(deviceId: string, message: DeviceCliMessage) {
    switch (message.type) {
      case "cli.sessions": this.onSessions(deviceId, message); break;
      case "cli.turns":
        if (this.caps.get(deviceId)?.turnLedger) {
          const key = cliKey(deviceId, message.ref);
          if (saveTurns(this.store, key, message.turns, message.deviceNow, now(), () => {
            this.summaries.enqueue(key);
            const endedAt = message.turns.reduce((end, turn) => Math.max(end, turn.endedAt ?? 0), 0);
            this.refreshTurnTail(key, endedAt);
          })) {
            this.emitTranscriptChange(key);
            const view = this.viewOf(key);
            if (view) this.emitList({ upserts: [view], removes: [] });
          }
        }
        break;
      case "cli.items": this.onItems(deviceId, message); break;
      case "cli.reply": this.onReply(deviceId, message); break;
      case "cli.turn": this.onTurn(deviceId, message); break;
      case "cli.suggestion": {
        const key = asKey(cliKey(deviceId, message.ref));
        for (const listener of [...this.deviceSuggestionListeners]) {
          try { listener(key, message.text, message.turnId); } catch { /* ignore */ }
        }
        break;
      }
      case "cli.request": this.onRequest(deviceId, message); break;
      case "cli.request.resolved": this.onRequestResolved(deviceId, message); break;
      case "cli.term.opened": {
        const entry = this.byDevice.get(deviceId)?.get(message.sid);
        if (!entry || entry.opened) break;
        entry.opened = true;
        if (entry.openTimer) { clearTimeout(entry.openTimer); entry.openTimer = null; }
        entry.observe = message.observe;
        entry.sink.opened(entry.req, entry.browserSid, message.cols, message.rows, message.observe);
        break;
      }
      case "cli.term.size": {
        const entry = this.byDevice.get(deviceId)?.get(message.sid);
        if (entry) entry.sink.size(entry.browserSid, message.cols, message.rows);
        break;
      }
      case "cli.term.closed": {
        const entry = this.byDevice.get(deviceId)?.get(message.sid);
        if (!entry) break;
        this.removeEntry(entry);
        entry.sink.closed(entry.browserSid, message.reason);
        break;
      }
      case "cli.term.error": {
        const entry = this.byDevice.get(deviceId)?.get(message.sid);
        if (!entry) break;
        if (!entry.opened) {
          this.removeEntry(entry);
          entry.sink.error(message.code, entry.req);
        } else entry.sink.error(message.code, undefined, `sid ${entry.browserSid}`);
        break;
      }
      case "cli.team.call":
        this.onTeamCallMessage(deviceId, message);
        break;
      case "cli.secret.call":
        this.onSecretCallMessage(deviceId, message);
        break;
      case "cli.todo.call":
        this.onTodoCallMessage(deviceId, message);
        break;
      case "cli.memory.call":
        this.onMemoryCallMessage(deviceId, message);
        break;
      case "cli.kb.call":
        this.onKbCallMessage(deviceId, message);
        break;
      case "cli.accounts":
        this.onAccountsMessage(deviceId, message.accounts);
        break;
      case "cli.auth":
        this.onAuthMessage(deviceId, message.flow);
        break;
      case "cli.reconcile.page.done":
        this.onReconcilePageDone(deviceId, message);
        break;
      case "cli.sync.done":
        this.onCliSyncDone(deviceId, message);
        break;
    }
  }

  private managedRoute(engine: unknown, liveIn: unknown, sendVia: unknown): boolean {
    return liveIn === "nexbot" || (liveIn === "background" &&
      ((engine === "pi" && sendVia === "rpc") || (engine === "agy" && sendVia === "acp")));
  }

  private isNexbotManagedWire(wire: CliSessionWire): boolean {
    return wire.state !== "stopped" && this.managedRoute(wire.engine, wire.liveIn, wire.sendVia);
  }

  /** Whether `ref` may use `nex secret`: Core itself started or continued it on `deviceId` (an op record
   * the device cannot write), and the device's current connection reports it live in a NexBot terminal or
   * a managed ACP/RPC process. A session the device only reports, without such a record, is refused. */
  isLiveNexbotSession(deviceId: string, ref: CliSessionRef): boolean {
    if (this.closed || !this.caps.has(deviceId)) return false;
    const key = cliKey(deviceId, ref);
    const gen = this.linkGens.get(deviceId);
    if (gen === undefined || this.liveNexbotSessions.get(key) !== gen) return false;
    const row = this.sessionRow(key);
    if (!row || String(row.device_id) !== deviceId || String(row.state) === "stopped") return false;
    if (!this.managedRoute(row.engine, row.live_in, this.sendVia.get(key))) return false;
    return Boolean(this.store.get(
      "SELECT 1 FROM cli_agent_ops WHERE device_id=? AND session_key=? AND op IN ('start','continue') AND status='succeeded' LIMIT 1",
      deviceId, key,
    ));
  }

  private sendSecretResult(deviceId: string, reply: Extract<CoreCliMessage, { type: "cli.secret.result" }>): boolean {
    try {
      this.link.sendCli(deviceId, reply);
      return true;
    } catch {
      return false; // device link dropped
    }
  }

  private onSecretCallMessage(deviceId: string, message: SecretCallMessage) {
    const handler = this.secretCallHandler;
    if (!handler) {
      this.sendSecretResult(deviceId, { type: "cli.secret.result", callId: message.callId, ok: false, error: "密钥服务未就绪" });
      return;
    }
    // Right after a (re)connect the device has not listed its sessions yet: wait for that list instead of refusing a live session.
    if (!this.sessionsSynced.has(deviceId)) {
      this.holdSecretCall(deviceId, message);
      return;
    }
    if (!this.isLiveNexbotSession(deviceId, message.ref)) {
      this.sendSecretResult(deviceId, { type: "cli.secret.result", callId: message.callId, ok: false, error: "只能在 NexBot 启动的活跃会话里使用密钥命令" });
      return;
    }
    const gen = this.linkGens.get(deviceId);
    void handler(deviceId, message.ref, message.command, message.args)
      .catch((): Awaited<ReturnType<SecretCallHandler>> => ({
        ok: false,
        error: "密钥命令处理失败",
      }))
      .then((result) => {
        // The call came on a connection that is gone: the device already failed it, so nothing reaches the CLI.
        if (this.closed || !this.caps.has(deviceId) || this.linkGens.get(deviceId) !== gen) {
          result.undelivered?.();
          return;
        }
        if (!this.isLiveNexbotSession(deviceId, message.ref)) {
          result.undelivered?.();
          this.sendSecretResult(deviceId, { type: "cli.secret.result", callId: message.callId, ok: false, error: "会话已结束，拒绝返回密钥结果" });
          return;
        }
        const sent = this.sendSecretResult(deviceId, {
          type: "cli.secret.result",
          callId: message.callId,
          ok: result.ok,
          ...(result.text !== undefined ? { text: result.text } : {}),
          ...(result.data !== undefined ? { data: result.data } : {}),
          ...(!result.ok ? { error: (result.error || "密钥命令失败").slice(0, CLI_LIMITS.message) } : {}),
        });
        if (!sent) result.undelivered?.();
      });
  }

  private holdSecretCall(deviceId: string, message: SecretCallMessage) {
    const held = this.heldSecretCalls.get(deviceId) ?? [];
    if (held.length >= SECRET_HELD_MAX) {
      this.replySecretNotReady(deviceId, message.callId);
      return;
    }
    const timer = setTimeout(() => {
      const list = this.heldSecretCalls.get(deviceId);
      const index = list ? list.findIndex((entry) => entry.message === message) : -1;
      if (!list || index < 0) return;
      list.splice(index, 1);
      if (!list.length) this.heldSecretCalls.delete(deviceId);
      this.replySecretNotReady(deviceId, message.callId);
    }, this.tuning.secretSyncMs ?? SECRET_SYNC_MS);
    timer.unref?.();
    held.push({ message, timer });
    this.heldSecretCalls.set(deviceId, held);
  }

  /** Nothing ran for this call, so `nex` may send it again. */
  private replySecretNotReady(deviceId: string, callId: string) {
    this.sendSecretResult(deviceId, {
      type: "cli.secret.result", callId, ok: false,
      error: "电脑刚连上 NexBot，会话列表还没同步，请稍后重试",
      data: { retryable: true },
    });
  }

  /** Replays the calls held for `deviceId` (its session list arrived) or drops them (its link is gone). */
  private releaseHeldSecretCalls(deviceId: string, replay: boolean) {
    const held = this.heldSecretCalls.get(deviceId);
    if (!held) return;
    this.heldSecretCalls.delete(deviceId);
    for (const { message, timer } of held) {
      clearTimeout(timer);
      if (replay) this.onSecretCallMessage(deviceId, message);
    }
  }

  private sendTodoResult(deviceId: string, reply: Extract<CoreCliMessage, { type: "cli.todo.result" }>): boolean {
    const validated = parseCoreCliMessage(reply);
    const payload: Extract<CoreCliMessage, { type: "cli.todo.result" }> =
      validated && validated.type === "cli.todo.result"
        ? validated
        : { type: "cli.todo.result", callId: reply.callId, ok: false, error: "待办返回数据超出协议限制，请缩小查询范围或分页查看" };
    try {
      this.link.sendCli(deviceId, payload);
      return true;
    } catch {
      return false; // device link dropped
    }
  }

  private onTodoCallMessage(deviceId: string, message: TodoCallMessage) {
    const handler = this.todoCallHandler;
    if (!handler) {
      this.sendTodoResult(deviceId, { type: "cli.todo.result", callId: message.callId, ok: false, error: "待办服务未就绪" });
      return;
    }
    if (!this.sessionsSynced.has(deviceId)) {
      this.holdTodoCall(deviceId, message);
      return;
    }
    if (!this.isLiveNexbotSession(deviceId, message.ref)) {
      this.sendTodoResult(deviceId, { type: "cli.todo.result", callId: message.callId, ok: false, error: "只能在 NexBot 启动的活跃会话里使用待办命令" });
      return;
    }
    const gen = this.linkGens.get(deviceId);
    const sessionGen = this.sessionLiveGen(deviceId, message.ref);
    if (gen === undefined || sessionGen === undefined) {
      this.sendTodoResult(deviceId, { type: "cli.todo.result", callId: message.callId, ok: false, error: "只能在 NexBot 启动的活跃会话里使用待办命令" });
      return;
    }
    void handler(deviceId, message.ref, message.command, message.args)
      .catch((): Awaited<ReturnType<TodoCallHandler>> => ({
        ok: false,
        error: "待办命令处理失败",
      }))
      .then((result) => {
        if (this.closed || !this.caps.has(deviceId) || this.linkGens.get(deviceId) !== gen) return;
        if (!this.isCallContextLive(deviceId, message.ref, gen, sessionGen)) {
          this.sendTodoResult(deviceId, { type: "cli.todo.result", callId: message.callId, ok: false, error: "会话已结束，拒绝返回待办结果" });
          return;
        }
        this.sendTodoResult(deviceId, {
          type: "cli.todo.result",
          callId: message.callId,
          ok: result.ok,
          ...(result.text !== undefined ? { text: result.text } : {}),
          ...(result.data !== undefined ? { data: result.data } : {}),
          ...(!result.ok ? { error: (result.error || "待办命令失败").slice(0, CLI_LIMITS.message) } : {}),
        });
      });
  }

  private holdTodoCall(deviceId: string, message: TodoCallMessage) {
    const held = this.heldTodoCalls.get(deviceId) ?? [];
    if (held.length >= SECRET_HELD_MAX) {
      this.replyTodoNotReady(deviceId, message.callId);
      return;
    }
    const timer = setTimeout(() => {
      const list = this.heldTodoCalls.get(deviceId);
      const index = list ? list.findIndex((entry) => entry.message === message) : -1;
      if (!list || index < 0) return;
      list.splice(index, 1);
      if (!list.length) this.heldTodoCalls.delete(deviceId);
      this.replyTodoNotReady(deviceId, message.callId);
    }, this.tuning.secretSyncMs ?? SECRET_SYNC_MS);
    timer.unref?.();
    held.push({ message, timer });
    this.heldTodoCalls.set(deviceId, held);
  }

  private replyTodoNotReady(deviceId: string, callId: string) {
    this.sendTodoResult(deviceId, {
      type: "cli.todo.result",
      callId,
      ok: false,
      error: "电脑刚连上 NexBot，会话列表还没同步，请稍后重试",
      data: { retryable: true },
    });
  }

  private releaseHeldTodoCalls(deviceId: string, replay: boolean) {
    const held = this.heldTodoCalls.get(deviceId);
    if (!held) return;
    this.heldTodoCalls.delete(deviceId);
    for (const { message, timer } of held) {
      clearTimeout(timer);
      if (replay) this.onTodoCallMessage(deviceId, message);
    }
  }

  private sendMemoryResult(deviceId: string, reply: Extract<CoreCliMessage, { type: "cli.memory.result" }>): boolean {
    const validated = parseCoreCliMessage(reply);
    const payload: Extract<CoreCliMessage, { type: "cli.memory.result" }> =
      validated && validated.type === "cli.memory.result"
        ? validated
        : { type: "cli.memory.result", callId: reply.callId, ok: false, error: "记忆返回数据超出协议限制，请缩小查询范围或分页查看" };
    try {
      this.link.sendCli(deviceId, payload);
      return true;
    } catch {
      return false;
    }
  }

  private onMemoryCallMessage(deviceId: string, message: MemoryCallMessage) {
    const handler = this.memoryCallHandler;
    if (!handler) {
      this.sendMemoryResult(deviceId, { type: "cli.memory.result", callId: message.callId, ok: false, error: "记忆服务未就绪" });
      return;
    }
    if (!this.sessionsSynced.has(deviceId)) {
      this.holdMemoryCall(deviceId, message);
      return;
    }
    if (!this.isLiveNexbotSession(deviceId, message.ref)) {
      this.sendMemoryResult(deviceId, { type: "cli.memory.result", callId: message.callId, ok: false, error: "只能在 NexBot 启动的活跃会话里使用记忆命令" });
      return;
    }
    const gen = this.linkGens.get(deviceId);
    const sessionGen = this.sessionLiveGen(deviceId, message.ref);
    if (gen === undefined || sessionGen === undefined) {
      this.sendMemoryResult(deviceId, { type: "cli.memory.result", callId: message.callId, ok: false, error: "只能在 NexBot 启动的活跃会话里使用记忆命令" });
      return;
    }
    void handler(deviceId, message.ref, message.command, message.args)
      .catch((): Awaited<ReturnType<MemoryCallHandler>> => ({ ok: false, error: "记忆命令处理失败" }))
      .then((result) => {
        if (this.closed || !this.caps.has(deviceId) || this.linkGens.get(deviceId) !== gen) return;
        if (!this.isCallContextLive(deviceId, message.ref, gen, sessionGen)) {
          this.sendMemoryResult(deviceId, { type: "cli.memory.result", callId: message.callId, ok: false, error: "会话已结束，拒绝返回记忆结果" });
          return;
        }
        this.sendMemoryResult(deviceId, {
          type: "cli.memory.result",
          callId: message.callId,
          ok: result.ok,
          ...(result.text !== undefined ? { text: result.text } : {}),
          ...(result.data !== undefined ? { data: result.data } : {}),
          ...(!result.ok ? { error: (result.error || "记忆命令失败").slice(0, CLI_LIMITS.message) } : {}),
        });
      });
  }

  private holdMemoryCall(deviceId: string, message: MemoryCallMessage) {
    const held = this.heldMemoryCalls.get(deviceId) ?? [];
    if (held.length >= SECRET_HELD_MAX) {
      this.sendMemoryResult(deviceId, { type: "cli.memory.result", callId: message.callId, ok: false, error: "电脑刚连上 NexBot，会话列表还没同步，请稍后重试", data: { retryable: true } });
      return;
    }
    const timer = setTimeout(() => {
      const list = this.heldMemoryCalls.get(deviceId);
      const index = list ? list.findIndex((entry) => entry.message === message) : -1;
      if (!list || index < 0) return;
      list.splice(index, 1);
      if (!list.length) this.heldMemoryCalls.delete(deviceId);
      this.sendMemoryResult(deviceId, { type: "cli.memory.result", callId: message.callId, ok: false, error: "电脑刚连上 NexBot，会话列表还没同步，请稍后重试", data: { retryable: true } });
    }, this.tuning.secretSyncMs ?? SECRET_SYNC_MS);
    timer.unref?.();
    held.push({ message, timer });
    this.heldMemoryCalls.set(deviceId, held);
  }

  private releaseHeldMemoryCalls(deviceId: string, replay: boolean) {
    const held = this.heldMemoryCalls.get(deviceId);
    if (!held) return;
    this.heldMemoryCalls.delete(deviceId);
    for (const { message, timer } of held) {
      clearTimeout(timer);
      if (replay) this.onMemoryCallMessage(deviceId, message);
    }
  }

  private sendKbResult(deviceId: string, reply: Extract<CoreCliMessage, { type: "cli.kb.result" }>): boolean {
    const validated = parseCoreCliMessage(reply);
    const payload: Extract<CoreCliMessage, { type: "cli.kb.result" }> =
      validated && validated.type === "cli.kb.result"
        ? validated
        : { type: "cli.kb.result", callId: reply.callId, ok: false, error: "知识库返回数据超出协议限制，请缩小查询范围或分页查看" };
    try {
      this.link.sendCli(deviceId, payload);
      return true;
    } catch {
      return false;
    }
  }

  private onKbCallMessage(deviceId: string, message: KbCallMessage) {
    const handler = this.kbCallHandler;
    if (!handler) {
      this.sendKbResult(deviceId, { type: "cli.kb.result", callId: message.callId, ok: false, error: "知识库服务未就绪" });
      return;
    }
    if (!this.sessionsSynced.has(deviceId)) {
      this.holdKbCall(deviceId, message);
      return;
    }
    if (!this.isLiveNexbotSession(deviceId, message.ref)) {
      this.sendKbResult(deviceId, { type: "cli.kb.result", callId: message.callId, ok: false, error: "只能在 NexBot 启动的活跃会话里使用知识库命令" });
      return;
    }
    const gen = this.linkGens.get(deviceId);
    const sessionGen = this.sessionLiveGen(deviceId, message.ref);
    if (gen === undefined || sessionGen === undefined) {
      this.sendKbResult(deviceId, { type: "cli.kb.result", callId: message.callId, ok: false, error: "只能在 NexBot 启动的活跃会话里使用知识库命令" });
      return;
    }
    void handler(deviceId, message.ref, message.command, message.args)
      .catch((): Awaited<ReturnType<KbCallHandler>> => ({ ok: false, error: "知识库命令处理失败" }))
      .then((result) => {
        if (this.closed || !this.caps.has(deviceId) || this.linkGens.get(deviceId) !== gen) return;
        if (!this.isCallContextLive(deviceId, message.ref, gen, sessionGen)) {
          this.sendKbResult(deviceId, { type: "cli.kb.result", callId: message.callId, ok: false, error: "会话已结束，拒绝返回知识库结果" });
          return;
        }
        this.sendKbResult(deviceId, {
          type: "cli.kb.result",
          callId: message.callId,
          ok: result.ok,
          ...(result.text !== undefined ? { text: result.text } : {}),
          ...(result.data !== undefined ? { data: result.data } : {}),
          ...(!result.ok ? { error: (result.error || "知识库命令失败").slice(0, CLI_LIMITS.message) } : {}),
        });
      });
  }

  private holdKbCall(deviceId: string, message: KbCallMessage) {
    const held = this.heldKbCalls.get(deviceId) ?? [];
    if (held.length >= SECRET_HELD_MAX) {
      this.sendKbResult(deviceId, { type: "cli.kb.result", callId: message.callId, ok: false, error: "电脑刚连上 NexBot，会话列表还没同步，请稍后重试", data: { retryable: true } });
      return;
    }
    const timer = setTimeout(() => {
      const list = this.heldKbCalls.get(deviceId);
      const index = list ? list.findIndex((entry) => entry.message === message) : -1;
      if (!list || index < 0) return;
      list.splice(index, 1);
      if (!list.length) this.heldKbCalls.delete(deviceId);
      this.sendKbResult(deviceId, { type: "cli.kb.result", callId: message.callId, ok: false, error: "电脑刚连上 NexBot，会话列表还没同步，请稍后重试", data: { retryable: true } });
    }, this.tuning.secretSyncMs ?? SECRET_SYNC_MS);
    timer.unref?.();
    held.push({ message, timer });
    this.heldKbCalls.set(deviceId, held);
  }

  private releaseHeldKbCalls(deviceId: string, replay: boolean) {
    const held = this.heldKbCalls.get(deviceId);
    if (!held) return;
    this.heldKbCalls.delete(deviceId);
    for (const { message, timer } of held) {
      clearTimeout(timer);
      if (replay) this.onKbCallMessage(deviceId, message);
    }
  }

  private onTeamCallMessage(deviceId: string, message: Extract<DeviceCliMessage, { type: "cli.team.call" }>) {
    const gen = this.linkGens.get(deviceId);
    const requestId =
      typeof message.requestId === "string" && message.requestId.trim()
        ? message.requestId.trim().slice(0, 128)
        : undefined;
    const handler = this.teamCallHandler;
    if (!handler) {
      try {
        this.link.sendCli(deviceId, {
          type: "cli.team.result",
          callId: message.callId,
          ok: false,
          error: "协作调度器未就绪",
          data: { retryable: true },
          ...(requestId ? { requestId } : {}),
        });
      } catch { /* device link dropped */ }
      return;
    }
    const native = message.ref !== null && message.native === true;
    void handler(deviceId, message.ref, message.command, message.args, requestId, native)
      .catch((error): Awaited<ReturnType<TeamCallHandler>> => ({
        ok: false,
        error: error instanceof Error ? error.message.slice(0, CLI_LIMITS.message) : "协作命令处理失败",
      }))
      .then((result) => {
        if (this.closed || !this.caps.has(deviceId) || this.linkGens.get(deviceId) !== gen) return;
        const reply: Extract<CoreCliMessage, { type: "cli.team.result" }> = {
          type: "cli.team.result",
          callId: message.callId,
          ok: result.ok,
          ...(result.text !== undefined ? { text: result.text } : {}),
          ...(result.data !== undefined ? { data: result.data } : {}),
          ...(result.status !== undefined ? { status: result.status } : {}),
          ...(result.uncertain !== undefined ? { uncertain: result.uncertain } : {}),
          ...(result.requestId ?? requestId ? { requestId: result.requestId ?? requestId } : {}),
          ...(!result.ok ? { error: (result.error || "协作命令失败").slice(0, CLI_LIMITS.message) } : {}),
        };
        try {
          this.link.sendCli(deviceId, reply);
        } catch { /* device link dropped */ }
      });
  }

  fromDeviceBinary(deviceId: string, bytes: Uint8Array) {
    if (this.closed || !this.caps.has(deviceId)) return;
    const frame = decodeTermFrame(bytes);
    if (!frame || frame.type !== TERM_OUTPUT) { this.invalidMessages++; return; }
    const entry = this.byDevice.get(deviceId)?.get(frame.sid);
    if (!entry) return;
    const out = encodeTermFrame(TERM_OUTPUT, entry.browserSid, frame.payload);
    entry.forwarded += frame.payload.length;
    entry.queued += out.length;
    if (entry.queued > this.tuning.streamBufferMax) { this.overflow(entry); return; }
    entry.sink.data(out, () => { entry.queued = Math.max(0, entry.queued - out.length); });
    // sink.data may have been synchronous and the sink may have just failed; re-check the bound
    if (entry.queued > this.tuning.streamBufferMax) this.overflow(entry);
  }

  private overflow(entry: StreamEntry) {
    if (!this.byBrowser.has(entry.browserSid)) return;
    this.removeEntry(entry);
    this.tryCloseOnDevice(entry);
    entry.sink.closed(entry.browserSid, "overflow");
  }

  private sessionRow(key: string): Row | undefined {
    return this.store.get("SELECT * FROM cli_agent_sessions WHERE key=?", key);
  }

  private onSessions(deviceId: string, message: Extract<DeviceCliMessage, { type: "cli.sessions" }>) {
    const last = this.seqs.get(deviceId);
    if (!message.full && last !== undefined && message.seq <= last) return;
    this.seqs.set(deviceId, message.seq);
    const upserts: CliSessionKey[] = [], removes = new Set<CliSessionKey>();
    const telemetryUpdates: Array<{ key: CliSessionKey; telemetry?: CliSessionTelemetry }> = [];
    const droppedManagedKeys = new Set<string>();
    const seen = new Set<string>();
    const explicitRemoves = new Set<string>(message.removes.map((ref) => cliKey(deviceId, ref)));
    const syncingImplicitFull = message.full && this.isDeviceSyncing(deviceId);
    const reappearedWithRequests: string[] = [];
    this.store.transaction(() => {
      const existing = new Map<string, Row>();
      for (const row of this.store.all("SELECT * FROM cli_agent_sessions WHERE device_id=?", deviceId)) existing.set(String(row.key), row);
      let deleted: Set<CliSessionKey> | undefined;
      for (const wire of message.upserts) {
        const key = cliKey(deviceId, cliRef(wire.engine, wire.nativeId));
        // A scan that began before deletion can finish after the device reply.
        // Only consult tombstones when a previously absent key is announced.
        if (!existing.has(key)) {
          deleted ??= new Set(this.workbench?.deletedKeys?.());
          if (deleted.has(key)) continue;
        }
        seen.add(key);
        const unknown = wire.writerUnknown === true;
        const unknownChanged = unknown !== this.writerUnknown.has(key);
        if (unknown) this.writerUnknown.add(key); else this.writerUnknown.delete(key);
        const via = this.sendVia.get(key);
        const viaChanged = via !== wire.sendVia;
        if (wire.sendVia) this.sendVia.set(key, wire.sendVia); else this.sendVia.delete(key);
        const prevEffort = this.effectiveEffort(key);
        if (wire.effort) this.reportedEfforts.set(key, wire.effort); else this.reportedEfforts.delete(key);
        const effortChanged = prevEffort !== this.effectiveEffort(key);
        const place = this.placement.get(key);
        const placeChanged = place?.repoRoot !== wire.repoRoot || place?.forkOf !== wire.forkOf || place?.sideOf !== wire.sideOf;
        if (wire.repoRoot || wire.forkOf || wire.sideOf) this.placement.set(key, { ...(wire.repoRoot ? { repoRoot: wire.repoRoot } : {}), ...(wire.forkOf ? { forkOf: wire.forkOf } : {}), ...(wire.sideOf ? { sideOf: wire.sideOf } : {}) });
        else this.placement.delete(key);
        const context = this.contexts.get(key);
        const contextChanged = context?.used !== wire.context?.used || context?.window !== wire.context?.window ||
          context?.totalTokens !== wire.context?.totalTokens || context?.cacheHitRate !== wire.context?.cacheHitRate;
        if (wire.context) this.contexts.set(key, wire.context); else this.contexts.delete(key);
        const prevTelemetry = this.telemetries.get(key);
        const nextTelemetry = wire.telemetry;
        const telemetryChanged =
          prevTelemetry?.liveTps !== nextTelemetry?.liveTps ||
          prevTelemetry?.medianTps !== nextTelemetry?.medianTps ||
          prevTelemetry?.meanTps !== nextTelemetry?.meanTps ||
          prevTelemetry?.p99Tps !== nextTelemetry?.p99Tps ||
          prevTelemetry?.ttftMs !== nextTelemetry?.ttftMs ||
          prevTelemetry?.streaming !== nextTelemetry?.streaming ||
          prevTelemetry?.sampleCount !== nextTelemetry?.sampleCount;
        if (nextTelemetry) this.telemetries.set(key, nextTelemetry); else this.telemetries.delete(key);
        const archived = wire.archived === true;
        const archivedChanged = archived !== this.archivedKeys.has(key);
        if (archived) this.archivedKeys.add(key); else this.archivedKeys.delete(key);
        const currentLinkGen = this.linkGens.get(deviceId) ?? 0;
        this.sessionSyncedGen.set(key, currentLinkGen);
        if (wire.state !== "stopped" && !archived) {
          if (!this.activeSessions.has(key)) this.activeSessionGens.set(key, this.nextSessionLiveGen++);
          this.activeSessions.set(key, currentLinkGen);
        } else {
          this.activeSessions.delete(key);
          this.activeSessionGens.delete(key);
        }
        if (this.isNexbotManagedWire(wire)) {
          if (!this.liveNexbotSessions.has(key)) this.sessionLiveGens.set(key, this.nextSessionLiveGen++);
          this.liveNexbotSessions.set(key, currentLinkGen);
        } else if (this.liveNexbotSessions.delete(key)) {
          this.sessionLiveGens.delete(key);
          droppedManagedKeys.add(key);
        }
        const previous = existing.get(key);
        // The device looks the repository up in the background, so an announcement without it takes nothing back.
        const values = { ...this.columnsOf(deviceId, wire), repo_root: wire.repoRoot ?? (previous?.cwd === wire.cwd ? previous.repo_root : null) ?? null };
        const reportedCreated = wire.createdAt !== undefined && wire.createdAt > 0 ? wire.createdAt : null;
        const previousCreated = previous?.created_at == null ? null : Number(previous.created_at);
        const nextCreated = reportedCreated ?? previousCreated;
        const createdChanged = previous !== undefined && nextCreated !== previousCreated;
        if (!previous) {
          this.store.insert("cli_agent_sessions", { key, ...values, created_at: nextCreated, hidden: 0, first_seen_at: now(), updated_at: now() });
          upserts.push(key);
        } else if (SESSION_COLUMNS.some((column) => (previous[column] ?? null) !== values[column]) || createdChanged || unknownChanged || viaChanged || effortChanged || placeChanged || contextChanged || archivedChanged) {
          this.store.run(
            `UPDATE cli_agent_sessions SET ${SESSION_COLUMNS.map((column) => `${column}=?`).join(",")},created_at=?,updated_at=? WHERE key=?`,
            ...SESSION_COLUMNS.map((column) => values[column]), nextCreated, now(), key,
          );
          upserts.push(key);
        } else if (telemetryChanged) {
          // Live streaming throughput/TTFT changes every ~400ms: notify only active subscribers
          // of this session instead of broadcasting a global list.delta to every workspace view.
          telemetryUpdates.push({ key: asKey(key), ...(nextTelemetry ? { telemetry: nextTelemetry } : {}) });
        }
        const at = now();
        if (previous && previous.state !== values.state) this.store.run(
          "UPDATE cli_agent_spans SET ended_at=max(started_at,?) WHERE session_key=? AND ended_at IS NULL", at, key);
        if (values.state === "running" || values.state === "waiting") this.store.run(
          "INSERT OR IGNORE INTO cli_agent_spans(session_key,state,started_at) VALUES(?,?,?)", key, values.state, at);
      }
      if (message.full) {
        for (const key of [...this.liveNexbotSessions.keys()]) if (key.startsWith(deviceId + ":") && !seen.has(key)) {
          this.liveNexbotSessions.delete(key);
          this.sessionLiveGens.delete(key);
          droppedManagedKeys.add(key);
        }
        for (const key of [...this.activeSessions.keys()]) if (key.startsWith(deviceId + ":") && !seen.has(key)) {
          this.activeSessions.delete(key);
          this.activeSessionGens.delete(key);
        }
        for (const key of [...this.sessionSyncedGen.keys()]) if (key.startsWith(deviceId + ":") && !seen.has(key)) {
          this.sessionSyncedGen.delete(key);
        }
        for (const key of existing.keys()) if (!seen.has(key)) removes.add(asKey(key));
      }
      for (const ref of message.removes) {
        const key = cliKey(deviceId, ref);
        this.activeSessions.delete(key);
        this.activeSessionGens.delete(key);
        this.sessionSyncedGen.delete(key);
        if (this.liveNexbotSessions.delete(key)) {
          this.sessionLiveGens.delete(key);
          droppedManagedKeys.add(key);
        }
        if (existing.has(key)) removes.add(asKey(key));
      }
      for (const key of removes) { this.store.run("DELETE FROM cli_agent_sessions WHERE key=?", key); this.writerUnknown.delete(key); this.sendVia.delete(key); this.reportedEfforts.delete(key); this.placement.delete(key); this.contexts.delete(key); this.telemetries.delete(key); this.archivedKeys.delete(key); this.liveNexbotSessions.delete(key); this.sessionLiveGens.delete(key); this.activeSessions.delete(key); this.activeSessionGens.delete(key); this.sessionSyncedGen.delete(key); this.freshAutoContextKeys.delete(key); }
    });
    for (const key of seen) {
      if (this.clearDeferredSyncAbsentRequests(key)) reappearedWithRequests.push(key);
    }
    for (const key of droppedManagedKeys) {
      this.freshAutoContextKeys.delete(key);
      this.closeCoreRequests(key, "gone", "nexbot:memory:");
      this.closeCoreRequests(key, "gone", "nexbot:kb:");
      this.closeCoreRequests(key, "gone", "nexbot:todo:");
    }
    for (const key of removes) {
      this.lastTurns.delete(key);
      this.conversation.forget(key);
      this.itemEpochs.delete(key);
      this.tailRefreshAt.delete(key);
      this.handleAbsentSessionRequests(deviceId, key, syncingImplicitFull && !explicitRemoves.has(key));
    }
    // A previous full sync may already have removed the session row while its
    // approval is still waiting for the worker. An explicit delta ends that wait.
    for (const key of explicitRemoves) {
      if (!removes.has(asKey(key))) this.handleAbsentSessionRequests(deviceId, key, false);
    }
    if (message.full) {
      // Close any orphaned pending requests for sessions omitted from a complete snapshot,
      // even when no cached `cli_agent_sessions` row existed before this snapshot.
      for (const row of this.store.all(
        "SELECT DISTINCT session_key FROM cli_agent_requests WHERE substr(session_key,1,?)=? AND status='pending'",
        deviceId.length + 1,
        deviceId + ":",
      )) {
        const orphanKey = String(row.session_key);
        if (!seen.has(orphanKey) && !removes.has(asKey(orphanKey))) {
          this.handleAbsentSessionRequests(deviceId, orphanKey, syncingImplicitFull && !explicitRemoves.has(orphanKey));
        }
      }
      this.sessionsSynced.add(deviceId);
    }
    const folded = this.foldedKeys();
    const views = upserts
      .filter((key) => !folded.has(key))
      .map((key) => this.viewOf(key))
      .filter((view): view is CliSessionView => view !== null);
    if (views.length || removes.size) this.emitList({ upserts: views, removes: [...removes] });
    for (const key of reappearedWithRequests) this.emitRequests(key);
    for (const update of telemetryUpdates) {
      this.notify(update.key, { type: "telemetry", key: update.key, ...(update.telemetry ? { telemetry: update.telemetry } : {}) });
    }
    this.refreshSummary();
    if (message.full) {
      this.releaseHeldSecretCalls(deviceId, true);
      this.releaseHeldTodoCalls(deviceId, true);
      this.releaseHeldMemoryCalls(deviceId, true);
      this.releaseHeldKbCalls(deviceId, true);
      this.link.retireSupersededBy?.(deviceId);
      if (!this.isDeviceSyncing(deviceId)) {
        for (const listener of [...this.sessionsSyncedListeners]) {
          try { listener(deviceId); } catch { /* a broken listener must not stop the others */ }
        }
      }
    }
  }

  private columnsOf(deviceId: string, wire: CliSessionWire) {
    return {
      device_id: deviceId,
      engine: wire.engine,
      native_id: wire.nativeId,
      config_dir: wire.configDir,
      cwd: wire.cwd,
      title: wire.title,
      git_branch: wire.gitBranch ?? null,
      state: wire.state,
      waiting_for: wire.waitingFor ?? null,
      live_in: wire.liveIn ?? null,
      terminal: wire.terminal ?? null,
      model: wire.model ?? null,
      cli_version: wire.cliVersion ?? null,
      last_activity_at: wire.lastActivityAt,
      account_id: wire.accountId ?? null,
    };
  }

  private itemEpoch(key: string): number {
    const cached = this.itemEpochs.get(key);
    if (cached !== undefined) return cached;
    const row = this.store.get(`SELECT max(epoch) AS m FROM (
      SELECT max(epoch) AS epoch FROM cli_agent_items WHERE session_key=? UNION ALL
      SELECT max(epoch) AS epoch FROM cli_agent_conversation WHERE session_key=?)`, key, key);
    const val = Number(row?.m ?? 0);
    const epoch = Number.isSafeInteger(val) && val >= 1 ? val : 0;
    if (epoch > 0) this.itemEpochs.set(key, epoch);
    return epoch;
  }

  private clearTranscriptViews(key: string) {
    this.store.run("DELETE FROM cli_agent_items WHERE session_key=?", key);
    this.conversation.reset(key);
    this.tailRefreshAt.delete(key);
  }

  private onItems(deviceId: string, message: Extract<DeviceCliMessage, { type: "cli.items" }>) {
    const key = cliKey(deviceId, message.ref);
    if (!this.sessionRow(key)) return;
    const incomingEpoch = message.epoch;
    const prevEpoch = this.itemEpoch(key);
    if (incomingEpoch !== undefined && prevEpoch > 0 && incomingEpoch < prevEpoch) return;
    const compact = message.view === "conversation";
    if (compact && (!this.hasFeature(deviceId, "conversation") || !isConversationBody(message.items))) {
      this.invalidMessages++;
      return;
    }
    const epoch = incomingEpoch ?? (prevEpoch || 1);
    const items = message.items.map(item => this.transcriptItem(key, item));
    const removeIds = message.removeIds?.length ? message.removeIds : undefined;
    this.store.transaction(() => {
      if (epoch > prevEpoch && prevEpoch) this.clearTranscriptViews(key);
      if (compact) {
        this.conversation.push(key, items, epoch, message);
      } else {
        const wipeCache = message.reset === true && (incomingEpoch === undefined || prevEpoch === 0 || incomingEpoch > prevEpoch);
        this.cacheItems(key, items, { reset: wipeCache, spanReset: message.reset === true && !wipeCache, removeIds, epoch });
      }
      for (const id of removeIds ?? []) {
        this.store.run("DELETE FROM cli_agent_translation_verdicts WHERE session_key=? AND item_id=?", key, id);
      }
    });
    if (epoch > prevEpoch) this.itemEpochs.set(key, epoch);
    if (items.length > 0) this.emitTranscriptItems(key, items);
    if (!message.continues) this.emitTranscriptChange(key);
    this.notify(key, {
      type: "items",
      key: asKey(key),
      items,
      ...(compact ? { view: "conversation" as const } : {}),
      ...(incomingEpoch !== undefined ? { epoch: incomingEpoch } : {}),
      ...(removeIds ? { removeIds } : {}),
      ...(message.reset ? { reset: true } : {}),
      ...(message.continues ? { continues: true } : {}),
      ...(message.more ? { more: true } : {}),
    });
  }

  private transcriptItem(key: string, raw: CliItem): CliItem {
    const item = privateImageItem(raw);
    if (item.kind !== "user" && item.kind !== "assistant") return item;
    const resolve = (locator: string) => {
      if (!HISTORY_IMAGE_LOCATOR.test(locator)) return locator;
      const row = this.store.get("SELECT id FROM cli_history_images WHERE session_key=? AND item_id=? AND locator=?", key, item.id, locator);
      if (row) return CLI_IMAGE_PREFIX + row.id;
      const imageId = id();
      this.store.insert("cli_history_images", { id: imageId, session_key: key, item_id: item.id, locator });
      return CLI_IMAGE_PREFIX + imageId;
    };
    const text = item.text.replace(/(!\[[^\]\n]*\]\()\b(history:\d{1,16}:[a-f0-9]{64})\)/g, (_, prefix: string, locator: string) => prefix + resolve(locator) + ")");
    if (item.kind === "user") {
      const resolved = item.images?.length ? { ...item, text, images: item.images.map(resolve) } : { ...item, text };
      return withRecordedPastes(this.store, key, resolved);
    }
    return text === item.text ? item : { ...item, text };
  }

  /** Items are encrypted at rest; the cache keeps the newest CORE_ITEM_CACHE per session ordered by (seq, ts, rowid). */
  private cacheItems(
    key: string,
    items: CliItem[],
    options: { reset?: boolean; spanReset?: boolean; removeIds?: readonly string[]; epoch?: number } = {},
  ) {
    const epoch = options.epoch ?? (this.itemEpoch(key) || 1);
    this.store.transaction(() => {
      if (options.reset) {
        this.store.run("DELETE FROM cli_agent_items WHERE session_key=?", key);
      } else if (options.spanReset && items.length > 0) {
        let minSeq = Number.POSITIVE_INFINITY;
        let maxSeq = 0;
        for (const item of items) {
          if (item.seq !== undefined && item.seq > 0) {
            if (item.seq < minSeq) minSeq = item.seq;
            if (item.seq > maxSeq) maxSeq = item.seq;
          }
        }
        if (minSeq < Number.POSITIVE_INFINITY && maxSeq > 0) {
          const bounds = this.store.get(
            "SELECT MIN(seq) AS min_seq, MAX(seq) AS max_seq FROM cli_agent_items WHERE session_key=? AND seq>0",
            key,
          );
          const minExisting = Number(bounds?.min_seq ?? 0);
          const maxExisting = Number(bounds?.max_seq ?? 0);
          if (maxExisting > 0 && maxSeq < minExisting) {
            // Stale snapshot strictly older than everything cached; keep current cache intact.
            return;
          }
          if (maxExisting > 0 && maxExisting < minSeq) {
            // Disjoint newer window (reconnect after a long gap): replace cache to avoid a silent middle hole.
            this.store.run("DELETE FROM cli_agent_items WHERE session_key=?", key);
          } else {
            // Contiguous overlap: clear legacy unsequenced rows and replace only [minSeq, maxSeq],
            // preserving both older cached items (< minSeq) and any newer live items (> maxSeq).
            this.store.run(
              "DELETE FROM cli_agent_items WHERE session_key=? AND (seq=0 OR (seq>=? AND seq<=?))",
              key, minSeq, maxSeq,
            );
          }
        }
      }
      if (options.removeIds?.length) {
        for (const itemId of options.removeIds) {
          this.store.run("DELETE FROM cli_agent_items WHERE session_key=? AND item_id=?", key, itemId);
        }
      }
      for (const item of items) {
        const seq = item.seq ?? 0;
        this.store.run(
          "INSERT INTO cli_agent_items(session_key,item_id,ts,seq,epoch,body) VALUES(?,?,?,?,?,?) ON CONFLICT(session_key,item_id) DO UPDATE SET ts=excluded.ts,seq=CASE WHEN excluded.seq>0 THEN excluded.seq ELSE cli_agent_items.seq END,epoch=MAX(cli_agent_items.epoch,excluded.epoch),body=excluded.body",
          key, item.id, item.ts, seq, epoch, this.store.encrypt(JSON.stringify(item)),
        );
      }
      this.store.run(
        "DELETE FROM cli_agent_items WHERE session_key=? AND rowid NOT IN (SELECT rowid FROM cli_agent_items WHERE session_key=? ORDER BY seq DESC,ts DESC,rowid DESC LIMIT ?)",
        key, key, CORE_ITEM_CACHE,
      );
    });
  }

  private decodeCachedItem(body: unknown): CliItem {
    return normalizeCliTaskItem(JSON.parse(this.store.decrypt(String(body))) as CliItem);
  }

  /** Newest cached page (oldest first), for offline fallback and legacy stream downgrade. */
  cachedPage(key: string, before?: string): { items: CliItem[]; more: boolean; epoch?: number } {
    let boundary: { seq: number; ts: number; rowid: number } | null = null;
    if (before !== undefined) {
      const row = this.store.get("SELECT seq,ts,rowid FROM cli_agent_items WHERE session_key=? AND item_id=?", key, before);
      if (!row) return { items: [], more: false };
      boundary = { seq: Number(row.seq ?? 0), ts: Number(row.ts), rowid: Number(row.rowid) };
    }
    const where = boundary
      ? "AND (seq<? OR (seq=? AND (ts<? OR (ts=? AND rowid<?))))"
      : "";
    const args = boundary ? [boundary.seq, boundary.seq, boundary.ts, boundary.ts, boundary.rowid] : [];
    const rows = this.store.all(
      `SELECT body FROM cli_agent_items WHERE session_key=? ${where} ORDER BY seq DESC,ts DESC,rowid DESC LIMIT ?`,
      key, ...args, PAGE_SIZE + 1,
    );
    const more = rows.length > PAGE_SIZE;
    const items = rows.slice(0, PAGE_SIZE).reverse().map((row) => this.decodeCachedItem(row.body));
    const epoch = this.itemEpoch(key);
    return { items, more, ...(epoch > 0 ? { epoch } : {}) };
  }

  // -------------------------------------------------------------------------
  // Turn ends and pending requests

  /** Turn end events and transcript pushes travel independently. Refresh at most
   * once for a missing tail, without emitting a synthetic chat message. */
  private refreshTurnTail(key: string, endedAt: number) {
    if (!this.watchers.has(key) || endedAt <= (this.tailRefreshAt.get(key) ?? 0)) return;
    const session = parseCliKey(key);
    if (!session) return;
    const view = this.watchView(session.deviceId, key);
    if (!view && session.engine !== "codex") return;
    this.tailRefreshAt.set(key, endedAt);
    if (view && !this.conversation.hasEnd(key, endedAt)) {
      this.watchOp("watch", key);
    } else if (view !== "conversation") {
      const last = this.store.get("SELECT ts FROM cli_agent_items WHERE session_key=? ORDER BY seq DESC,ts DESC,rowid DESC LIMIT 1", key);
      if (Number(last?.ts ?? 0) < endedAt) this.watchOp("watch", key);
    }
  }

  private onTurn(deviceId: string, message: Extract<DeviceCliMessage, { type: "cli.turn" }>) {
    const key = asKey(cliKey(deviceId, message.ref));
    const event: CliTurnEvent = {
      key, deviceId, turn: message.turn, endedAt: message.endedAt, reason: message.reason,
      ...(message.error !== undefined ? { error: message.error } : {}),
    };
    const last = this.lastTurns.get(key);
    // The device may repeat a turn after a resync; listeners see it once.
    if (last && last.turn === event.turn && last.endedAt === event.endedAt) return;
    // Record pre-sync dedup snapshot so a mid-sync disconnect rolls back unconsumed turn events (S1.04).
    const syncState = this.syncStates.get(deviceId);
    if (syncState && !syncState.synced && !syncState.syncTurnSnapshots.has(key)) {
      syncState.syncTurnSnapshots.set(key, last);
    }
    this.lastTurns.set(key, event);
    for (const listener of [...this.turnListeners]) {
      try { listener(event); } catch { /* a broken listener must not stop the others */ }
    }
    this.refreshTurnTail(key, event.endedAt);
  }

  private onRequest(deviceId: string, message: Extract<DeviceCliMessage, { type: "cli.request" }>) {
    const key = cliKey(deviceId, message.ref);
    const at = now();
    const expiresAt = Math.min(message.expiresAt, at + MAX_REQUEST_MS);
    if (expiresAt <= at) return;
    const existing = this.store.get("SELECT session_key, status FROM cli_agent_requests WHERE id=?", message.id);
    // A repeat is harmless; an id that belongs to another session is not ours to take over.
    // Already answered/resolved/expired ids must never reappear on reconnect.
    if (existing) {
      if (existing.session_key !== key) {
        this.invalidMessages++;
      } else if (existing.status === "pending" && this.syncStates.get(deviceId)?.reconcileDone !== false
        && this.confirmDeferredSyncAbsentRequest(key, message.id)) {
        this.emitRequests(key);
        this.refreshSummary();
      }
      return;
    }
    if (this.recentlyResolvedRequests.has(`${deviceId}\0${message.id}`)) return;
    const pending = Number(this.store.get("SELECT COUNT(*) n FROM cli_agent_requests WHERE session_key=? AND status='pending'", key)?.n ?? 0);
    if (pending >= CLI_LIMITS.requestsPerSession) return;
    const extra = message.options !== undefined || message.questions !== undefined || message.detail !== undefined || message.always === true
      ? this.store.encrypt(JSON.stringify({
        ...(message.options !== undefined ? { options: message.options } : {}),
        ...(message.questions !== undefined ? { questions: message.questions } : {}),
        ...(message.detail !== undefined ? { detail: message.detail } : {}),
        ...(message.always === true && message.kind === "permission" ? { always: true } : {}),
      }))
      : null;
    this.store.insert("cli_agent_requests", {
      id: message.id, session_key: key, kind: message.kind, tool: message.tool,
      summary_json: this.store.encrypt(JSON.stringify({ summary: message.summary })), options_json: extra,
      status: "pending", decided_by: null, decision_json: null, created_at: at, expires_at: expiresAt,
    });
    if (this.reviewPermission || this.requestCreatedListeners.size > 0) {
      const created: CliRequestView = {
        id: message.id, key: asKey(key), kind: message.kind, tool: message.tool, summary: message.summary,
        ...(message.detail !== undefined ? { detail: message.detail } : {}),
        ...(message.options !== undefined ? { options: message.options } : {}),
        ...(message.questions !== undefined ? { questions: message.questions } : {}),
        ...(message.always === true && message.kind === "permission" ? { always: true } : {}),
        createdAt: at, expiresAt,
      };
      // Group permissions always stay with the owner, including team workers.
      let claimed = !!groupSession(this.store, created.key);
      if (!claimed && created.kind === "permission" && this.reviewPermission) {
        try { claimed = message.secret !== undefined || this.reviewPermission(created); }
        catch { claimed = true; /* leave the card to the owner, never a second reviewer */ }
      }
      if (!claimed) for (const listener of [...this.requestCreatedListeners]) {
        try { listener(created); } catch { /* ignore a broken hook */ }
      }
    }
    this.emitRequests(key);
    this.refreshSummary();
  }

  private onRequestResolved(deviceId: string, message: Extract<DeviceCliMessage, { type: "cli.request.resolved" }>) {
    const row = this.store.get("SELECT session_key,status,tool,decision_json FROM cli_agent_requests WHERE id=?", message.id);
    if (!row) {
      const resolvedKey = `${deviceId}\0${message.id}`;
      this.recentlyResolvedRequests.delete(resolvedKey);
      this.recentlyResolvedRequests.set(resolvedKey, now());
      if (this.recentlyResolvedRequests.size > 512) {
        const oldest = this.recentlyResolvedRequests.keys().next().value;
        if (oldest !== undefined) this.recentlyResolvedRequests.delete(oldest);
      }
      return;
    }
    if (parseCliKey(String(row.session_key))?.deviceId !== deviceId) return;
    if (row.status === "answered" && this.answeringCodex.has(message.id)) this.answeringCodex.set(message.id, message.by);
    if (row.status === "answered" && row.tool === "request_user_input_async" && row.decision_json) {
      // Cancellation may precede a delayed failure receipt, even after Core restarted.
      const choice = JSON.parse(this.store.decrypt(String(row.decision_json)));
      if (choice.decision === "allow" && !choice.outcome) {
        this.store.run("UPDATE cli_agent_requests SET decided_by=? WHERE id=? AND status='answered'", message.by, message.id);
      }
    }
    if (row.status !== "pending") return;
    this.closeRequest(message.id, String(row.session_key), "resolved", message.by);
  }

  /** Closes one pending request and tells the browsers; the first closer wins. */
  private closeRequest(requestId: string, key: string, status: "resolved" | "expired", by: CliRequestResolvedBy): boolean {
    const changes = Number(this.store.run("UPDATE cli_agent_requests SET status=?,decided_by=? WHERE id=? AND status='pending'", status, by, requestId).changes);
    if (!changes) return false;
    this.confirmDeferredSyncAbsentRequest(key, requestId);
    this.emitRequestResolved(asKey(key), requestId, by);
    this.refreshSummary();
    for (const listener of [...this.requestClosedListeners]) {
      try { listener(requestId, key, by); } catch { /* ignore */ }
    }
    return true;
  }

  private clearDeferredSyncAbsentRequests(key: string): boolean {
    const entry = this.deferredSyncAbsentRequests.get(key);
    if (!entry) return false;
    if (entry.timer) clearTimeout(entry.timer);
    this.deferredSyncAbsentRequests.delete(key);
    return true;
  }

  private clearDeferredSyncAbsentRequestsForDevice(deviceId: string): void {
    for (const [key, entry] of [...this.deferredSyncAbsentRequests.entries()]) {
      if (entry.deviceId !== deviceId) continue;
      if (entry.timer) clearTimeout(entry.timer);
      this.deferredSyncAbsentRequests.delete(key);
    }
  }

  private confirmDeferredSyncAbsentRequest(key: string, requestId: string): boolean {
    const entry = this.deferredSyncAbsentRequests.get(key);
    if (!entry || !entry.requestIds.delete(requestId)) return false;
    if (entry.requestIds.size === 0) this.clearDeferredSyncAbsentRequests(key);
    return true;
  }

  private armDeferredSyncAbsentTimer(
    key: string,
    entry: { deviceId: string; linkGen: number; requestIds: Set<string>; timer: NodeJS.Timeout | null },
    postSync = false,
  ): void {
    if (entry.timer) clearTimeout(entry.timer);
    const graceMs = this.tuning.syncAbsenceGraceMs ?? 15_000;
    const delayMs = postSync ? graceMs : Math.max(graceMs, 30_000);
    entry.timer = setTimeout(() => {
      if (this.deferredSyncAbsentRequests.get(key) !== entry) return;
      this.deferredSyncAbsentRequests.delete(key);
      if (this.closed || this.linkGens.get(entry.deviceId) !== entry.linkGen || this.sessionRow(key)) return;
      for (const reqId of entry.requestIds) {
        this.closeRequest(reqId, key, "resolved", "gone");
      }
    }, delayMs);
    entry.timer.unref?.();
  }

  private deferSyncAbsentRequests(deviceId: string, key: string, requestIds: readonly string[]): void {
    const linkGen = this.linkGens.get(deviceId);
    if (linkGen === undefined || !requestIds.length) {
      for (const reqId of requestIds) this.closeRequest(reqId, key, "resolved", "gone");
      return;
    }
    const existing = this.deferredSyncAbsentRequests.get(key);
    if (existing && existing.deviceId === deviceId && existing.linkGen === linkGen) {
      for (const reqId of requestIds) existing.requestIds.add(reqId);
      this.armDeferredSyncAbsentTimer(key, existing, false);
      return;
    }
    if (existing?.timer) clearTimeout(existing.timer);
    const entry = { deviceId, linkGen, requestIds: new Set(requestIds), timer: null as NodeJS.Timeout | null };
    this.deferredSyncAbsentRequests.set(key, entry);
    this.armDeferredSyncAbsentTimer(key, entry, false);
  }

  private rearmDeferredSyncAbsentRequests(deviceId: string): void {
    const linkGen = this.linkGens.get(deviceId);
    for (const [key, entry] of [...this.deferredSyncAbsentRequests.entries()]) {
      if (entry.deviceId !== deviceId) continue;
      if (linkGen === undefined || entry.linkGen !== linkGen || this.sessionRow(key)) {
        this.clearDeferredSyncAbsentRequests(key);
      } else {
        this.armDeferredSyncAbsentTimer(key, entry, true);
      }
    }
  }

  private handleAbsentSessionRequests(deviceId: string, key: string, canDefer: boolean): void {
    if (!canDefer) {
      this.clearDeferredSyncAbsentRequests(key);
      this.resolveRequests(key, "gone");
      return;
    }
    // Always close Core internal sensitive cards (`nexbot:*`) immediately even during syncProtocol=2 handshake.
    this.closeCoreRequests(key, "gone");
    const at = now();
    const rows = this.store.all(
      "SELECT id, expires_at FROM cli_agent_requests WHERE session_key=? AND status='pending'",
      key,
    );
    const liveDeviceIds: string[] = [];
    for (const row of rows) {
      const reqId = String(row.id);
      if (Number(row.expires_at) <= at) {
        this.closeRequest(reqId, key, "expired", "timeout");
      } else {
        liveDeviceIds.push(reqId);
      }
    }
    if (!liveDeviceIds.length) {
      this.clearDeferredSyncAbsentRequests(key);
      return;
    }
    // Until the last reconciliation page, an unresolved start can still bind
    // one of these cards. Delay only the decision to close, never grant access.
    const round = this.syncStates.get(deviceId);
    const awaitingStarts = round && !round.reconcileDone && round.batchOpIds.size > 0 &&
      this.store.get("SELECT 1 FROM cli_agent_ops WHERE device_id=? AND op='start' AND status='unknown' LIMIT 1", deviceId);
    if (!awaitingStarts && !this.syncAbsenceRequestGuard?.(key)) {
      this.clearDeferredSyncAbsentRequests(key);
      for (const reqId of liveDeviceIds) this.closeRequest(reqId, key, "resolved", "gone");
      return;
    }
    this.deferSyncAbsentRequests(deviceId, key, liveDeviceIds);
  }

  /** Registers the narrow predicate for active collaboration worker sessions whose pending device requests
   * should not be immediately closed as `gone` upon implicit omission during syncProtocol=2 handshake. */
  setSyncAbsenceRequestGuard(guard: (key: string) => boolean): () => void {
    this.syncAbsenceRequestGuard = guard;
    return () => { if (this.syncAbsenceRequestGuard === guard) this.syncAbsenceRequestGuard = null; };
  }

  /** Immediately converges any deferred sync-absence pending requests for a session once its worker terminates or completes. */
  flushSyncAbsenceGrace(key: string): void {
    const entry = this.deferredSyncAbsentRequests.get(key);
    if (!entry) return;
    this.clearDeferredSyncAbsentRequests(key);
    if (this.closed || this.sessionRow(key)) return;
    for (const reqId of entry.requestIds) {
      this.closeRequest(reqId, key, "resolved", "gone");
    }
  }

  private resolveRequests(key: string, by: CliRequestResolvedBy) {
    for (const row of this.store.all("SELECT id FROM cli_agent_requests WHERE session_key=? AND status='pending'", key)) {
      this.closeRequest(String(row.id), key, "resolved", by);
    }
  }

  /** Closes every pending request past its expiry as `timeout`; the CLI gets the prompt back in its terminal. */
  expireRequests(at = now()): number {
    let count = 0;
    for (const row of this.store.all("SELECT id,session_key FROM cli_agent_requests WHERE status='pending' AND expires_at<=?", at)) {
      if (this.closeRequest(String(row.id), String(row.session_key), "expired", "timeout")) count++;
    }
    return count;
  }

  private requestView(row: Row): CliRequestView {
    const summary = (JSON.parse(this.store.decrypt(String(row.summary_json))) as { summary: string }).summary;
    const extra = row.options_json === null ? {} : (JSON.parse(this.store.decrypt(String(row.options_json))) as { options?: string[]; questions?: CliRequestQuestion[]; detail?: string; always?: boolean });
    const engine = row.kind === "permission" && parseCliKey(String(row.session_key))?.engine;
    const reviewReason = engine && this.store.approvalHint(engine, String(row.id));
    return {
      id: String(row.id), key: asKey(String(row.session_key)), kind: row.kind as CliRequestView["kind"], tool: String(row.tool), summary,
      ...(reviewReason ? { reviewReason } : {}),
      ...(typeof extra.detail === "string" ? { detail: extra.detail } : {}),
      ...(extra.options ? { options: extra.options } : {}), ...(extra.questions ? { questions: extra.questions } : {}),
      ...(extra.always === true ? { always: true } : {}),
      createdAt: Number(row.created_at), expiresAt: Number(row.expires_at),
    };
  }

  private isRequestHidden(view: CliRequestView): boolean {
    for (const hide of [...this.requestHiders]) {
      try { if (hide(view)) return true; } catch { /* ignore a broken hider */ }
    }
    return false;
  }

  /** Resolves sanitized mobile lock-screen titles, preferring active workbench titles over raw session titles. */
  mobileTitles(keys: readonly string[], fallbackTitles?: ReadonlyMap<string, string>): Map<string, string> {
    const clean = this.notificationText;
    const out = new Map<string, string>();
    if (!keys.length || !clean) return out;
    const unique = [...new Set(keys)];
    const payload = JSON.stringify(unique);
    const workbench = new Map<string, string>();
    for (const row of this.store.all(
      `SELECT session_key, title FROM cli_agent_workbench
       WHERE session_key IN (SELECT value FROM json_each(?))
         AND deleted_at IS NULL AND trim(title) <> ''
       ORDER BY updated_at DESC, rowid DESC`,
      payload,
    )) {
      const key = String(row.session_key);
      if (!workbench.has(key)) workbench.set(key, String(row.title));
    }
    const sessionTitles = fallbackTitles ?? new Map(this.store.all(
      "SELECT key, title FROM cli_agent_sessions WHERE key IN (SELECT value FROM json_each(?))",
      payload,
    ).map(row => [String(row.key), String(row.title ?? "")]));
    for (const key of unique) {
      out.set(key, mobileSessionTitle(workbench.get(key) ?? sessionTitles.get(key) ?? "", clean));
    }
    return out;
  }

  /** Resolves sanitized device display names as lock-screen subtitles; omits unknown or unsafe names. */
  mobileSubtitles(keys: readonly string[], deviceIds?: ReadonlyMap<string, string>): Map<string, string> {
    const clean = this.notificationText;
    const out = new Map<string, string>();
    if (!keys.length || !clean) return out;
    const unique = [...new Set(keys)];
    const keyDevice = new Map<string, string>();
    for (const key of unique) {
      const devId = deviceIds?.get(key) ?? parseCliKey(key)?.deviceId;
      if (devId) keyDevice.set(key, devId);
    }
    const uniqueDevices = [...new Set(keyDevice.values())];
    if (!uniqueDevices.length) return out;
    const names = new Map<string, string>();
    for (const row of this.store.all(
      `SELECT id, name FROM devices
       WHERE workspace_id=? AND owner_user_id=? AND status!='revoked'
         AND id IN (SELECT value FROM json_each(?))`,
      this.store.workspace,
      this.store.owner,
      JSON.stringify(uniqueDevices),
    )) {
      const devId = String(row.id);
      const safe = mobileDeviceSubtitle(row.name, clean, devId);
      if (safe) names.set(devId, safe);
    }
    for (const [key, devId] of keyDevice) {
      const subtitle = names.get(devId);
      if (subtitle) out.set(key, subtitle);
    }
    return out;
  }

  /** Pending requests, oldest first; one session's when `key` is given.
   * Requests held for lead-session or Bot review are hidden unless `includeHidden` is set. */
  requests(key?: string, options?: { includeHidden?: boolean }): CliRequestView[] {
    const at = now();
    const rows = key
      ? this.store.all("SELECT * FROM cli_agent_requests WHERE status='pending' AND expires_at>? AND session_key=? ORDER BY created_at,id", at, key)
      : this.store.all("SELECT * FROM cli_agent_requests WHERE status='pending' AND expires_at>? ORDER BY created_at,id", at);
    const checkHidden = options?.includeHidden !== true && this.requestHiders.size > 0;
    const dbViews = checkHidden
      ? rows.map((row) => this.requestView(row)).filter((view) => !this.isRequestHidden(view))
      : rows.map((row) => this.requestView(row));
    const secretViews = this.secretRequestsProvider ? this.secretRequestsProvider(key) : [];
    const cards = !secretViews.length ? dbViews : [...dbViews, ...secretViews].sort((a, b) => a.createdAt - b.createdAt || a.id.localeCompare(b.id));
    const clean = this.notificationText;
    if (cards.length && clean && !options?.includeHidden) {
      const titles = this.mobileTitles(cards.map(card => card.key));
      const subtitles = this.mobileSubtitles(cards.map(card => card.key));
      for (const card of cards) {
        card.mobileTitle = titles.get(card.key) ?? "Agent 会话";
        const subtitle = subtitles.get(card.key);
        if (subtitle) card.mobileSubtitle = subtitle;
        card.mobilePreview = requestPreview(card, clean);
      }
    }
    return cards;
  }

  /** A session waiting only on its lead or Bot has no user action yet. A simultaneous visible card still wins. */
  pendingRequestKeys() {
    const visible = new Set<string>(), held = new Set<string>();
    for (const card of this.requests(undefined, { includeHidden: true })) {
      const keys = card.kind === "permission" && this.isRequestHidden(card) ? held : visible;
      keys.add(card.key);
    }
    return { visible, held };
  }

  /** Pending requests grouped by session, for a browser that just subscribed to the list. */
  requestsByKey(requests = this.requests()): Map<CliSessionKey, CliRequestView[]> {
    const groups = new Map<CliSessionKey, CliRequestView[]>();
    for (const view of requests) {
      const list = groups.get(view.key) ?? [];
      list.push(view);
      groups.set(view.key, list);
    }
    return groups;
  }

  directoryTrustStatus(key: string, requestId: string): "allowed" | "pending" | "denied" | "closed" {
    const row = this.store.get("SELECT status,decision_json FROM cli_agent_requests WHERE id=? AND session_key=?", requestId, key);
    if (row?.status === "pending") return "pending";
    if (row?.status !== "answered" || !row.decision_json) return "closed";
    const { trusted } = JSON.parse(this.store.decrypt(String(row.decision_json)));
    if (trusted === true) return "allowed";
    if (trusted === false) return "denied";
    return this.answeringTrust.has(requestId) ? "pending" : "closed";
  }

  /** Answers a pending request on the device. The request is claimed first, so
   * two answers cannot both reach the device; a definite failure gives it back,
   * an unknown outcome keeps it closed (the device may have acted). */
  async answer(actor: string, requestId: string, decision: CliAnswerDecision, answers?: Record<string, string>, message?: string, always?: boolean, onOpId?: (opId: string) => void): Promise<{ outcome: string }> {
    const row = this.store.get("SELECT * FROM cli_agent_requests WHERE id=?", requestId);
    if (!row) throw new CliOpError("not_found");
    const key = String(row.session_key);
    const parsed = this.requireKey(key);
    const asyncAnswer = parsed.engine === "codex" && row.tool === "request_user_input_async" && row.kind === "question" && decision === "allow";
    // A retry after a lost HTTP response reads the encrypted receipt. A claim
    // alone (including after a restart) is never proof of delivery.
    if (asyncAnswer && row.status === "answered" && row.decision_json) {
      const previous = JSON.parse(this.store.decrypt(String(row.decision_json)));
      if (previous.decision !== decision || (!previous.outcome && row.decided_by !== "nexbot")) throw new CliOpError("not_found", "request is closed");
      if (!isDeepStrictEqual(previous.answers, answers ?? {}) || previous.message !== (message || undefined)) throw new CliOpError("conflict");
      if (previous.outcome === "ok" || previous.outcome === "queued") return { outcome: previous.outcome };
      if (this.answeringCodex.has(requestId)) throw new CliOpError("busy");
      throw new CliOpError("unknown", "回答送达待确认，请勿重复发送。");
    }
    if (row.status !== "pending") throw new CliOpError("not_found", "request is closed");
    if (Number(row.expires_at) <= now()) { this.expireRequests(); throw new CliOpError("not_found", "request expired"); }
    const view = this.requestView(row);
    const guidance = decision === "discuss" || decision === "skip" ? CARD_GUIDANCE[decision] : undefined;
    if (guidance) {
      const validCard = view.kind === "question" || (decision === "discuss" && view.kind === "permission");
      if (!validCard || !isHumanSendActor(actor) || always || answers !== undefined || message !== undefined) throw new CliOpError("invalid");
    }
    const nativeDecision = decision === "allow" ? "allow" : "deny";
    const core = view.tool.startsWith(CORE_REQUEST_PREFIX);
    const coreHandler = core ? this.resolveCoreAnswerHandler(view.tool) : undefined;
    if (core && !coreHandler) throw new CliOpError("not_found", "nothing handles this request");
    // "always" only means something for a permission the device offered it for
    const forSession = always === true && decision === "allow" && view.kind === "permission" && view.always === true;
    let chosen: Record<string, string> | undefined;
    if (view.kind === "question" && decision === "allow") {
      chosen = answers;
      const questions = view.questions ?? [];
      const allOptional = questions.length > 0 && questions.every((question) => question.optional === true);
      if (!allOptional && (!chosen || !Object.keys(chosen).length)) throw new CliOpError("invalid");
      for (const question of questions) {
        if (question.optional) continue;
        if (!chosen || typeof chosen[question.question] !== "string") throw new CliOpError("invalid");
      }
      if (!chosen && allOptional) chosen = {};
    }
    if (!core && !this.caps.has(parsed.deviceId)) await this.ensureAwake(parsed.deviceId, "answer");
    const choice = { decision, ...(forSession ? { always: true } : {}), ...(chosen ? { answers: chosen } : {}), ...(message ? { message } : {}) };
    const claimed = Number(this.store.run(
      "UPDATE cli_agent_requests SET status='answered',decided_by='nexbot',decision_json=? WHERE id=? AND status='pending'",
      this.store.encrypt(JSON.stringify(choice)), requestId,
    ).changes);
    if (!claimed) throw new CliOpError("not_found", "request is closed");
    let result: { outcome: string };
    if (asyncAnswer) this.answeringCodex.set(requestId, undefined);
    const directoryTrust = isDirectoryTrust(view);
    if (directoryTrust) this.answeringTrust.add(requestId);
    try {
      if (guidance) this.store.audit("cli.answer", "cli_request", requestId, { sessionId: actor, decision });
      const reason = guidance ?? message;
      result = core
        ? await coreHandler!(view, nativeDecision, chosen, actor)
        : await this.beginOp(actor, parsed.deviceId, key, "answer", {
          id: requestId, decision: nativeDecision, ...(forSession ? { always: true } : {}), ...(chosen ? { answers: chosen } : {}), ...(reason ? { message: reason } : {}),
        }, onOpId, view).promise;
      if (directoryTrust) {
        // The screen prompt uses "allow" for *both* options. A claim alone is not a receipt.
        const question = view.questions![0];
        const label = chosen?.[question.question] ?? "";
        const trusted = decision === "allow" && result.outcome === "ok" && question.options.some(option => option.label === label) &&
          /^(?:yes\b|trust\b|continue\b|是|信任|继续|确认)/iu.test(label) && !/without trusting|不信任/iu.test(label);
        this.store.run("UPDATE cli_agent_requests SET decision_json=? WHERE id=? AND session_key=? AND status='answered'",
          this.store.encrypt(JSON.stringify({ ...choice, trusted })), requestId, key);
      }
      if (asyncAnswer) {
        if (result.outcome !== "ok" && result.outcome !== "queued") throw new CliOpError("unknown");
        this.store.run("UPDATE cli_agent_requests SET decision_json=? WHERE id=? AND session_key=? AND status='answered'",
          this.store.encrypt(JSON.stringify({ ...choice, outcome: result.outcome })), requestId, key);
      }
    } catch (error) {
      if (error instanceof CliOpError && error.code !== "unknown") {
        this.store.run("UPDATE cli_agent_requests SET status='pending',decided_by=NULL,decision_json=NULL WHERE id=? AND status='answered'", requestId);
        // A screen change can resolve the card while it is claimed above. Its
        // old id cannot answer the replacement dialog, even after a retry.
        const closedBy = this.answeringCodex.get(requestId);
        if (closedBy || (asyncAnswer && error.code === "turn_changed") || ((view.tool === "TerminalPrompt" || (parsed.engine === "codex" && !core)) && error.code === "not_found")) {
          this.closeRequest(requestId, key, "resolved", closedBy ?? "terminal");
        } else if (asyncAnswer) {
          // A reconnect may have seen the temporarily claimed card disappear.
          if (Number(row.expires_at) <= now()) this.expireRequests();
          else {
            this.emitRequests(asKey(key));
            // Only a pre-write draft refusal on a still-open card is safe to retry.
            if (error.code === "read_only" && error.message === CODEX_INPUT_HINTS.draft) {
              throw new CliOpError("read_only", "回答未发送。请先保存草稿，确认 Codex 输入框为空后重试。");
            }
          }
        }
      } else {
        if (directoryTrust) this.answeringTrust.delete(requestId);
        this.confirmDeferredSyncAbsentRequest(key, requestId);
        this.emitRequestResolved(asKey(key), requestId, "nexbot");
        this.refreshSummary();
        if (asyncAnswer) throw new CliOpError("unknown", "回答送达待确认，请勿重复发送。");
      }
      throw error;
    } finally {
      if (directoryTrust) this.answeringTrust.delete(requestId);
      if (asyncAnswer) this.answeringCodex.delete(requestId);
    }
    // Once declined, even a failed follow-up must never make this grant available again.
    this.confirmDeferredSyncAbsentRequest(key, requestId);
    this.emitRequestResolved(asKey(key), requestId, "nexbot");
    this.refreshSummary();
    const needsMessage = core || parsed.engine === "codex" || parsed.engine === "agy" || view.tool === "TerminalPrompt" || result.outcome === "denied_without_reason";
    if (guidance && needsMessage) {
      try {
        // A Codex startup menu can be answered in the middle of a guarded send. The
        // follow-up must wait for that operation to release the terminal like any other input.
        if (view.tool === "TerminalPrompt" && this.codexInputKeys.has(key)) {
          const input = [...this.pending.values()].find(op => op.sessionKey === key && op.lock === this.codexInputKeys);
          if (input) await new Promise<void>(resolve => { (input.afterRelease ??= []).push(resolve); });
        }
        return await this.sendCardGuidance(actor, key, guidance, view.tool === "request_user_input_async");
      } catch (error) {
        this.store.audit("cli.answer.guidance_failed", "cli_request", requestId, {
          sessionId: actor, decision, code: error instanceof CliOpError ? error.code : "unknown",
        });
        throw new CliOpError("unknown", "请求已拒绝，说明消息未确认送达");
      }
    }
    return result.outcome === "denied_without_reason" ? { outcome: "ok" } : result;
  }

  private async sendCardGuidance(actor: string, key: string, text: string, asyncQuestion: boolean) {
    const { deviceId, ref, engine } = this.requireKey(key);
    const state = this.session(key)?.state;
    if (engine === "agy" || engine === "pi" || state === "waiting" || state === "running") {
      try {
        const result = await this.op(actor, deviceId, key, "steer", { ref, text });
        if (result.delivery === "unconfirmed") throw new CliOpError("unknown");
        if (!result.accepted) throw new CliOpError("unknown");
        return { outcome: "ok" };
      } catch (error) {
        // Only a definite refusal to steer is safe to retry as a new turn.
        if (!(error instanceof CliOpError)) throw error;
        if ((asyncQuestion && engine === "codex") || !["turn_changed", "invalid", "not_in_terminal"].includes(error.code)) throw error;
      }
    }
    const sent = await this.send(actor, key, text);
    if (engine === "codex" && sent.nativeQueued) return { outcome: "queued" };
    if (sent.delivery === "unconfirmed" || sent.held) throw new CliOpError("unknown");
    return { outcome: "ok" };
  }

  /** Raises a request of Core's own for a known session; null when the session is unknown or has too many pending. */
  addCoreRequest(key: string, input: { kind?: "question" | "permission"; tool: string; summary: string; detail?: string; questions?: CliRequestQuestion[]; expiresAt: number }): string | null {
    if (!parseCliKey(key) || !this.sessionRow(key) || !input.tool.startsWith(CORE_REQUEST_PREFIX)) return null;
    const pending = Number(this.store.get("SELECT COUNT(*) n FROM cli_agent_requests WHERE session_key=? AND status='pending'", key)?.n ?? 0);
    if (pending >= CLI_LIMITS.requestsPerSession) return null;
    const requestId = id();
    const kind = input.kind ?? "question";
    const extra: Record<string, unknown> = {
      ...(input.questions ? { questions: input.questions } : {}),
      ...(input.detail ? { detail: input.detail } : {}),
    };
    this.store.insert("cli_agent_requests", {
      id: requestId, session_key: key, kind, tool: input.tool,
      summary_json: this.store.encrypt(JSON.stringify({ summary: input.summary })),
      options_json: Object.keys(extra).length ? this.store.encrypt(JSON.stringify(extra)) : null,
      status: "pending", decided_by: null, decision_json: null, created_at: now(), expires_at: input.expiresAt,
    });
    this.emitRequests(key);
    this.refreshSummary();
    return requestId;
  }

  /** Closes the pending requests of Core's own matching `toolPrefix` for a session (the question went stale). */
  closeCoreRequests(key: string, by: CliRequestResolvedBy, toolPrefix = CORE_REQUEST_PREFIX): number {
    let count = 0;
    for (const row of this.store.all("SELECT id FROM cli_agent_requests WHERE session_key=? AND status='pending' AND tool LIKE ?", key, toolPrefix + "%")) {
      if (this.closeRequest(String(row.id), key, "resolved", by)) count++;
    }
    return count;
  }

  /** Closes one pending Core request by id (e.g., when a team run or worker stops). */
  closeCoreRequest(requestId: string, by: CliRequestResolvedBy): boolean {
    const row = this.store.get("SELECT session_key, tool FROM cli_agent_requests WHERE id=? AND status='pending'", requestId);
    if (!row || !String(row.tool).startsWith(CORE_REQUEST_PREFIX)) return false;
    return this.closeRequest(requestId, String(row.session_key), "resolved", by);
  }

  private resolveCoreAnswerHandler(tool: string): CoreAnswerHandler | undefined {
    let bestPrefix = "";
    let best: CoreAnswerHandler | undefined;
    for (const [prefix, handler] of this.coreAnswerHandlers) {
      if (tool.startsWith(prefix) && prefix.length >= bestPrefix.length) {
        bestPrefix = prefix;
        best = handler;
      }
    }
    return best;
  }

  /** Registers an answer handler for Core's own requests matching `toolPrefix` (default `nexbot:`). */
  onCoreAnswer(handler: CoreAnswerHandler, toolPrefix = CORE_REQUEST_PREFIX): () => void {
    this.coreAnswerHandlers.set(toolPrefix, handler);
    return () => { if (this.coreAnswerHandlers.get(toolPrefix) === handler) this.coreAnswerHandlers.delete(toolPrefix); };
  }

  onDeviceOffline(listener: (deviceId: string) => void): () => void {
    this.deviceOfflineListeners.add(listener);
    return () => { this.deviceOfflineListeners.delete(listener); };
  }

  onRequestClosed(listener: (requestId: string, key: string, by: CliRequestResolvedBy) => void): () => void {
    this.requestClosedListeners.add(listener);
    return () => { this.requestClosedListeners.delete(listener); };
  }

  addRequestHider(predicate: (request: CliRequestView) => boolean): () => void {
    this.requestHiders.add(predicate);
    return () => { this.requestHiders.delete(predicate); };
  }

  onRequestCreated(listener: (request: CliRequestView) => void): () => void {
    this.requestCreatedListeners.add(listener);
    return () => { this.requestCreatedListeners.delete(listener); };
  }

  linkGen(deviceId: string): number | undefined {
    return this.linkGens.get(deviceId);
  }

  isSessionsSynced(deviceId: string): boolean {
    return !this.closed && this.caps.has(deviceId) && this.sessionsSynced.has(deviceId);
  }

  /** Whether `key` has been reported by its device on the current connection and syncProtocol=2 sync is not still in progress. */
  isSessionSyncedOnCurrentLink(key: string): boolean {
    if (this.closed) return false;
    const parsed = parseCliKey(key);
    if (!parsed || !this.caps.has(parsed.deviceId) || this.isDeviceSyncing(parsed.deviceId)) return false;
    const gen = this.linkGens.get(parsed.deviceId);
    return gen !== undefined && this.sessionSyncedGen.get(key) === gen;
  }

  deviceCapability(deviceId: string): CliAgentsCapability | undefined {
    return this.caps.get(deviceId);
  }

  sessionLiveGen(deviceId: string, ref: CliSessionRef): number | undefined {
    return this.sessionLiveGens.get(cliKey(deviceId, ref));
  }

  activeSessionGen(deviceId: string, ref: CliSessionRef): number | undefined {
    return this.activeSessionGens.get(cliKey(deviceId, ref));
  }

  /** Whether `ref` was reported active (`state !== "stopped"` and unarchived) on `deviceId`'s current synced connection. */
  isActiveSessionOnCurrentLink(deviceId: string, ref: CliSessionRef): boolean {
    if (this.closed || !this.caps.has(deviceId) || !this.sessionsSynced.has(deviceId)) return false;
    const key = cliKey(deviceId, ref);
    const gen = this.linkGens.get(deviceId);
    if (gen === undefined || this.activeSessions.get(key) !== gen) return false;
    if (this.archivedKeys.has(key)) return false;
    const row = this.sessionRow(key);
    if (!row || String(row.device_id) !== deviceId || row.hidden === 1 || String(row.state) === "stopped") return false;
    return true;
  }

  isCallContextLive(deviceId: string, ref: CliSessionRef, expectedGen?: number, expectedSessionGen?: number): boolean {
    if (this.closed || !this.caps.has(deviceId)) return false;
    if (expectedGen !== undefined && this.linkGens.get(deviceId) !== expectedGen) return false;
    if (expectedSessionGen !== undefined && this.sessionLiveGens.get(cliKey(deviceId, ref)) !== expectedSessionGen) return false;
    return this.isLiveNexbotSession(deviceId, ref);
  }

  setAutoContextProvider(provider: ((cwd: string, prompt: string, signal: AbortSignal) => Promise<string>) | null): void {
    this.autoContextProvider = provider;
  }

  onTeamCall(handler: TeamCallHandler): () => void {
    this.teamCallHandler = handler;
    return () => { if (this.teamCallHandler === handler) this.teamCallHandler = null; };
  }

  onSecretCall(handler: SecretCallHandler): () => void {
    this.secretCallHandler = handler;
    return () => { if (this.secretCallHandler === handler) this.secretCallHandler = null; };
  }

  onTodoCall(handler: TodoCallHandler): () => void {
    this.todoCallHandler = handler;
    return () => { if (this.todoCallHandler === handler) this.todoCallHandler = null; };
  }

  onMemoryCall(handler: MemoryCallHandler): () => void {
    this.memoryCallHandler = handler;
    return () => { if (this.memoryCallHandler === handler) this.memoryCallHandler = null; };
  }

  onKbCall(handler: KbCallHandler): () => void {
    this.kbCallHandler = handler;
    return () => { if (this.kbCallHandler === handler) this.kbCallHandler = null; };
  }

  notifyRequestsChanged(key: string): void {
    this.emitRequests(key);
    this.refreshSummary();
  }

  notifyRequestResolved(key: CliSessionKey, requestId: string, by: CliRequestResolvedBy): void {
    this.emitRequestResolved(key, requestId, by);
    this.refreshSummary();
  }

  sendTeamConfig(deviceId: string, config: CliTeamDeviceConfig): void {
    if (this.closed || !this.caps.has(deviceId)) return;
    try {
      this.link.sendCli(deviceId, { type: "cli.team.config", config });
    } catch { /* device link dropped */ }
  }

  notifyTeam(payload: { runs?: CliTeamRunView[]; run?: CliTeamRunView }): void {
    const message: ServerMessage = { type: "cli.team", ...payload };
    for (const listener of [...this.teamListeners]) {
      try { listener(message); } catch { /* ignore a broken listener */ }
    }
  }

  onTeam(listener: (message: ServerMessage) => void): () => void {
    this.teamListeners.add(listener);
    return () => { this.teamListeners.delete(listener); };
  }

  onAccounts(listener: (message: ServerMessage) => void): () => void {
    this.accountListeners.add(listener);
    return () => { this.accountListeners.delete(listener); };
  }

  onAuth(listener: (message: ServerMessage) => void): () => void {
    this.authListeners.add(listener);
    return () => { this.authListeners.delete(listener); };
  }

  onRequests(listener: (message: ServerMessage) => void): () => void {
    this.requestListeners.add(listener);
    return () => { this.requestListeners.delete(listener); };
  }

  onTurnEnd(listener: (event: CliTurnEvent) => void): () => void {
    this.turnListeners.add(listener);
    return () => { this.turnListeners.delete(listener); };
  }

  /** The queue consumer retries paused sends when a device comes back. */
  onDeviceOnline(listener: (deviceId: string) => void): () => void {
    this.deviceOnlineListeners.add(listener);
    return () => { this.deviceOnlineListeners.delete(listener); };
  }

  onSessionsSynced(listener: (deviceId: string) => void): () => void {
    this.sessionsSyncedListeners.add(listener);
    return () => { this.sessionsSyncedListeners.delete(listener); };
  }

  /** Fires whenever a late `cli.reply` settles a previously `unknown` mutating op. */
  onOpSettled(listener: (event: CliOpSettledEvent) => void): () => void {
    this.opSettledListeners.add(listener);
    return () => { this.opSettledListeners.delete(listener); };
  }

  private emitOpSettled(event: CliOpSettledEvent) {
    for (const listener of [...this.opSettledListeners]) {
      try { listener(event); } catch { /* a broken listener must not stop the others */ }
    }
  }

  /** Whether a mutating operation is in flight for the session; the queue
   * consumer waits for it instead of racing a dispatch the user just made. */
  busy(key: string): boolean {
    return this.busyKeys.has(key) || this.codexInputKeys.has(key) || this.compactingKeys.has(key);
  }

  /** The last idle/list event can precede the release of an answer, send or steer lock. */
  afterInput(key: string, resume: () => void): boolean {
    const input = [...this.pending.values()].find(op => op.sessionKey === key && op.lock);
    if (!input) return false;
    (input.afterRelease ??= []).push(resume);
    return true;
  }

  /** The workbench pushes one session's queue to its watchers and to listeners. */
  notifyQueue(queue: CliQueueView) {
    this.notify(queue.sessionKey, { type: "queue", queue });
    for (const listener of [...this.queueListeners]) {
      try { listener({ type: "queue", queue }); } catch { /* ignore a broken listener */ }
    }
  }

  /** The workbench pushes the whole tree after a rename, archive, fork or delete. */
  notifyWorkbench(sessions: CliWorkbenchSessionView[]) {
    const message: ServerMessage = { type: "workbench", sessions };
    for (const listener of [...this.workbenchListeners]) {
      try { listener(message); } catch { /* ignore a broken listener */ }
    }
  }

  onQueue(listener: (message: ServerMessage) => void): () => void {
    this.queueListeners.add(listener);
    return () => { this.queueListeners.delete(listener); };
  }

  /** The stream forwards tree snapshots to the browsers on the list channel. */
  onWorkbench(listener: (message: ServerMessage) => void): () => void {
    this.workbenchListeners.add(listener);
    return () => { this.workbenchListeners.delete(listener); };
  }

  /** The latest turn end Core saw for a session since it started. */
  lastTurn(key: string): CliTurnEvent | undefined {
    return this.lastTurns.get(key);
  }

  /** Cached bodies and the device ledger can both arrive after cli.turn. */
  onTranscriptChange(listener: (key: string) => void): () => void {
    this.transcriptListeners.add(listener);
    return () => { this.transcriptListeners.delete(listener); };
  }

  /** Fires when a batch of transcript items arrives for a session (after caching). */
  onTranscriptItems(listener: (key: string, items: readonly CliItem[]) => void): () => void {
    this.transcriptItemsListeners.add(listener);
    return () => { this.transcriptItemsListeners.delete(listener); };
  }

  private emitTranscriptChange(key: string) {
    for (const listener of [...this.transcriptListeners]) {
      try { listener(key); } catch { /* a broken listener must not stop the others */ }
    }
  }

  private emitTranscriptItems(key: string, items: readonly CliItem[]) {
    for (const listener of [...this.transcriptItemsListeners]) {
      try { listener(key, items); } catch { /* a broken listener must not stop the others */ }
    }
  }

  /** Newest first. Reads the encrypted cache only; the device is not asked. */
  recentItems(key: string, limit = PAGE_SIZE): CliItem[] {
    const rows = this.store.all(`SELECT body FROM (
      SELECT body,seq,ts,rowid AS slot FROM cli_agent_conversation WHERE session_key=?
      UNION ALL SELECT body,seq,ts,rowid AS slot FROM cli_agent_items AS raw WHERE session_key=? AND NOT EXISTS (
        SELECT 1 FROM cli_agent_conversation AS c WHERE c.session_key=raw.session_key AND c.item_id=raw.item_id)
    ) ORDER BY seq DESC,ts DESC,slot DESC LIMIT ?`, key, key, limit);
    return rows.map((row) => this.decodeCachedItem(row.body));
  }

  /** Read the same short tails for a whole collaboration list in one local query. */
  recentItemsByKey(keys: string[], limit: number) {
    const tails = new Map<string, CliItem[]>();
    if (!keys.length) return tails;
    for (const row of this.store.all(`SELECT selected.value AS session_key, (
      SELECT json_group_array(body) FROM (
        SELECT body,seq,ts,rowid AS slot FROM cli_agent_conversation WHERE session_key=selected.value
        UNION ALL SELECT body,seq,ts,rowid AS slot FROM cli_agent_items AS raw WHERE session_key=selected.value AND NOT EXISTS (
          SELECT 1 FROM cli_agent_conversation AS c WHERE c.session_key=raw.session_key AND c.item_id=raw.item_id)
        ORDER BY seq DESC,ts DESC,slot DESC LIMIT ?
      )) AS bodies FROM json_each(?) selected`, limit, JSON.stringify(keys))) {
      tails.set(String(row.session_key), (JSON.parse(String(row.bodies)) as string[]).map(body => this.decodeCachedItem(body)));
    }
    return tails;
  }

  /** Re-broadcasts visible pending requests for a session and refreshes summary counts. */
  publishRequests(key: string): void {
    if (this.closed) return;
    this.emitRequests(key);
    this.refreshSummary();
  }

  private emitRequests(key: string) {
    this.emitRequestMessage(key, { type: "requests", key: asKey(key), requests: this.requests(key) });
  }

  private emitRequestResolved(key: CliSessionKey, requestId: string, by: CliRequestResolvedBy) {
    this.emitRequestMessage(key, { type: "request.resolved", key, id: requestId, by });
  }

  private emitRequestMessage(key: string, message: ServerMessage) {
    this.notify(key, message);
    for (const listener of [...this.requestListeners]) {
      try { listener(message); } catch { /* ignore a broken listener */ }
    }
  }

  /** Only an explicit receipt can confirm a Codex async answer. Other answer
   * providers still accept the legacy empty success result. */
  private codexAnswerCard(op: CliOp, key: unknown, argsJson: unknown) {
    if (op !== "answer" || typeof key !== "string" || parseCliKey(key)?.engine !== "codex" || typeof argsJson !== "string") return;
    let args: { id?: unknown; decision?: unknown };
    try { args = JSON.parse(argsJson); } catch { return; }
    if (args?.decision !== "allow" || typeof args.id !== "string") return;
    return this.store.get(
      "SELECT id,decision_json,decided_by,expires_at FROM cli_agent_requests WHERE id=? AND session_key=? AND tool='request_user_input_async' AND status='answered'",
      args.id, key,
    );
  }

  private unconfirmedCodexInput(op: CliOp, key: unknown, result: CliOpResult[CliOp], argsJson?: unknown): boolean {
    if ((op !== "send" && op !== "steer") || typeof key !== "string" || parseCliKey(key)?.engine !== "codex") return false;
    if (op === "steer" && "accepted" in result && !result.accepted) return true;
    if (!("delivery" in result) || result.delivery !== "unconfirmed" || ("nativeQueued" in result && result.nativeQueued)) return false;
    // Check dispatch-time persisted route metadata ONLY when deciding if a non-terminal delivery may settle.
    // NEVER infer non-terminal settlement from the current live session's route (a legacy op row lacking
    // `args_json.sendVia` must stay `unknown` even if a shared daemon or desktop inbox later took over the thread, S1.08).
    let recordedSendVia: string | undefined;
    let recordedLiveIn: string | undefined;
    if (typeof argsJson === "string" && argsJson) {
      try {
        const parsed = JSON.parse(argsJson) as { sendVia?: unknown; liveIn?: unknown };
        if (typeof parsed.sendVia === "string" && parsed.sendVia) recordedSendVia = parsed.sendVia;
        if (typeof parsed.liveIn === "string" && parsed.liveIn) recordedLiveIn = parsed.liveIn;
      } catch { /* ignore malformed args_json */ }
    }
    if (recordedSendVia === "terminal" || recordedLiveIn === "nexbot") return true;
    if (recordedSendVia === "daemon" || recordedSendVia === "host" || recordedSendVia === "inbox") return false;
    return true;
  }

  private onReply(deviceId: string, message: Extract<DeviceCliMessage, { type: "cli.reply" }>) {
    const pending = this.pending.get(message.opId);
    if (pending && pending.deviceId === deviceId) {
      clearTimeout(pending.timer);
      this.release(pending);
      if (message.ok) {
        const result = parseCliOpResult(pending.op, message.result ?? {});
        const card = this.codexAnswerCard(pending.op, pending.sessionKey, pending.argsJson);
        if (!result || (card && message.result?.outcome !== "ok" && message.result?.outcome !== "queued")) {
          this.markOp(pending.opId, "unknown", "invalid_result");
          pending.reject(new CliOpError("unknown", "device answer was malformed"));
        } else if (this.unconfirmedCodexInput(pending.op, pending.sessionKey, result, pending.argsJson)) {
          this.markOp(pending.opId, "unknown", "unknown");
          pending.reject(new CliOpError("unknown"));
        } else {
          const sessionKey = (pending.op === "start" || pending.op === "continue") && "ref" in result && typeof result.ref === "string"
            ? cliKey(deviceId, result.ref)
            : null;
          this.markOp(pending.opId, "succeeded", undefined, sessionKey);
          if (sessionKey) {
            const mode = pending.permissions ?? (pending.op === "continue" && pending.sessionKey && pending.sessionKey !== sessionKey
              ? this.sessionPermissions.get(pending.sessionKey)
              : undefined);
            if (mode) this.recordSessionPermission(sessionKey, mode);
            const effort = pending.effort ?? (pending.op === "continue" && pending.sessionKey && pending.sessionKey !== sessionKey
              ? this.sessionEfforts.get(pending.sessionKey)
              : undefined);
            if (effort) this.recordSessionEffort(sessionKey, effort);
          } else if (pending.op === "send" && pending.sessionKey && pending.effort) {
            this.recordSessionEffort(asKey(pending.sessionKey), pending.effort);
          }
          pending.resolve(result);
        }
      } else {
        const code = message.error?.code ?? "unknown";
        // Preserve `unknown` for ALL mutating ops (including `continue`, `fork`, `archive`, etc., S1.08).
        const uncertain = code === "unknown" && CLI_OP_MUTATING.has(pending.op);
        this.markOp(pending.opId, uncertain ? "unknown" : "failed", code);
        pending.reject(new CliOpError(code, message.error?.message));
      }
      return;
    }
    // Only account for batch reconciliation replies AFTER validating the op result or explicit uncertain status (S1.08).
    const activeSync = this.syncStates.get(deviceId);
    const markBatchReplied = () => {
      if (activeSync?.batchOpIds.has(message.opId)) {
        activeSync.batchInvalidIds.delete(message.opId);
        activeSync.batchRepliedIds.add(message.opId);
      }
    };
    // A late answer to an op Core already gave up on settles the record and notifies reconciliation listeners.
    const row = this.store.get("SELECT op, status, session_key, args_json FROM cli_agent_ops WHERE id=? AND device_id=?", message.opId, deviceId);
    if (!row) return;
    if (row.status !== "unknown") {
      // Already legitimately settled (e.g. flushed before resync page); count as accounted for this batch.
      markBatchReplied();
      return;
    }
    const op = String(row.op) as CliOp;
    if (message.ok) {
      const parsed = parseCliOpResult(op, message.result ?? {}) ?? undefined;
      const card = this.codexAnswerCard(op, row.session_key, row.args_json);
      if (!parsed || (card && message.result?.outcome !== "ok" && message.result?.outcome !== "queued")) {
        // Malformed success payload: keep `unknown/invalid_result`, do NOT count as a valid reply,
        // and track in `batchInvalidIds` for bounded retry / degradation on `onReconcilePageDone` (S1.08).
        this.markOp(message.opId, "unknown", "invalid_result");
        if (activeSync?.batchOpIds.has(message.opId)) {
          activeSync.batchInvalidIds.add(message.opId);
        }
        return;
      }
      if (this.unconfirmedCodexInput(op, row.session_key, parsed, row.args_json)) {
        // Contract-valid unconfirmed Codex terminal input receipt: preserve `status='unknown'` write fence
        // and uncertain outbox (no replay, no opSettled), while recording as reconciled-unknown and accounting
        // for the batch so sync completes cleanly and a later confirmed reply can still settle it (S1.08).
        this.recordReconciledUnknownOps(deviceId, [{ opId: message.opId, status: "unknown", reason: "interrupted_local_record" }]);
        markBatchReplied();
        return;
      }
      const sessionKey = (op === "start" || op === "continue") && "ref" in parsed && typeof parsed.ref === "string"
        ? cliKey(deviceId, parsed.ref)
        : null;
      if (card?.decision_json && "outcome" in parsed) {
        const choice = JSON.parse(this.store.decrypt(String(card.decision_json)));
        this.store.run("UPDATE cli_agent_requests SET decision_json=? WHERE id=? AND session_key=?",
          this.store.encrypt(JSON.stringify({ ...choice, outcome: parsed.outcome })), card.id, row.session_key);
      }
      this.markOp(message.opId, "succeeded", undefined, sessionKey);
      markBatchReplied();
      if (sessionKey && (op === "start" || op === "continue")) {
        const previousKey = typeof row.session_key === "string" ? row.session_key : null;
        const mode = this.permissionFromArgs(row.args_json)
          ?? (op === "continue" && previousKey && previousKey !== sessionKey ? this.sessionPermissions.get(previousKey) : undefined);
        if (mode) this.recordSessionPermission(sessionKey, mode);
        const effort = this.effortFromArgs(op, row.args_json, parseCliKey(sessionKey)?.engine)
          ?? (op === "continue" && previousKey && previousKey !== sessionKey ? this.sessionEfforts.get(previousKey) : undefined);
        if (effort) this.recordSessionEffort(sessionKey, effort);
      } else if (op === "send" && typeof row.session_key === "string" && row.session_key) {
        const effort = this.effortFromArgs(op, row.args_json, parseCliKey(row.session_key)?.engine);
        if (effort) this.recordSessionEffort(asKey(row.session_key), effort);
      }
      this.emitOpSettled({ opId: message.opId, deviceId, op, ok: true, result: parsed, sessionKey });
    } else {
      const code = message.error?.code ?? "unknown";
      // Preserve `unknown` for ALL mutating ops (including interrupted `continue` after restart, S1.08).
      if (code === "unknown" && CLI_OP_MUTATING.has(op)) {
        this.recordReconciledUnknownOps(deviceId, [{ opId: message.opId, status: "unknown", reason: "interrupted_local_record" }]);
        markBatchReplied();
        return;
      }
      const card = this.codexAnswerCard(op, row.session_key, row.args_json);
      const choice = card?.decision_json && JSON.parse(this.store.decrypt(String(card.decision_json)));
      if (card && choice?.decision === "allow" && !choice.outcome) {
        const key = String(row.session_key);
        const at = now();
        const closedBy = card.decided_by !== "nexbot" ? card.decided_by as CliRequestResolvedBy :
          code === "not_found" || code === "turn_changed" ? "terminal" : Number(card.expires_at) <= at ? "timeout" : undefined;
        // Retire the failed op atomically so it cannot invalidate a later retry after restart.
        this.store.transaction(() => {
          this.markOp(message.opId, "failed", code);
          this.store.run("UPDATE cli_agent_requests SET status='pending',decided_by=NULL,decision_json=NULL WHERE id=? AND status='answered'", card.id);
          if (closedBy) this.closeRequest(String(card.id), key, closedBy === "timeout" ? "expired" : "resolved", closedBy);
          // A newer issuance distinguishes this card from a stale snapshot. Keep its ID and original expiry.
          else this.store.run("UPDATE cli_agent_requests SET created_at=MAX(created_at+1,?) WHERE id=?", at, card.id);
        });
        if (!closedBy) {
          this.emitRequests(key);
          this.refreshSummary();
        }
      } else this.markOp(message.opId, "failed", code);
      markBatchReplied();
      this.emitOpSettled({ opId: message.opId, deviceId, op, ok: false, errorCode: code });
    }
  }

  private markOp(opId: string, status: "succeeded" | "failed" | "unknown", errorCode?: string, sessionKey?: CliSessionKey | null) {
    if (status === "failed") this.store.run("DELETE FROM cli_agent_pastes WHERE op_id=? AND item_id IS NULL", opId);
    if (status !== "unknown") {
      for (const bucket of this.reconciledUnknownOps.values()) bucket.delete(opId);
    }
    if (sessionKey) {
      this.store.run("UPDATE cli_agent_ops SET status=?,error_code=?,session_key=COALESCE(?,session_key),finished_at=? WHERE id=?", status, errorCode ?? null, sessionKey, now(), opId);
    } else {
      this.store.run("UPDATE cli_agent_ops SET status=?,error_code=?,finished_at=? WHERE id=?", status, errorCode ?? null, now(), opId);
    }
  }

  private release(pending: Pending) {
    this.pending.delete(pending.opId);
    if (pending.sessionKey) pending.lock?.delete(pending.sessionKey);
    for (const resume of pending.afterRelease ?? []) resume();
  }

  private settleUnknown(pending: Pending, code: CliErrorCode, message?: string) {
    if (!this.pending.has(pending.opId)) return;
    clearTimeout(pending.timer);
    this.release(pending);
    if (CLI_OP_MUTATING.has(pending.op)) this.markOp(pending.opId, "unknown", code);
    pending.reject(new CliOpError(code, message));
  }

  // -------------------------------------------------------------------------
  // Operations (Core -> device)

  /** Clip a UTF-8 string to fit strictly within `maxBytes` without splitting surrogate pairs. */
  private clipUtf8(value: string, maxBytes: number): string {
    if (maxBytes <= 0) return "";
    if (Buffer.byteLength(value, "utf8") <= maxBytes) return value;
    let out = "";
    let used = 0;
    for (const ch of value) {
      const len = Buffer.byteLength(ch, "utf8");
      if (used + len > maxBytes) break;
      out += ch;
      used += len;
    }
    return out;
  }

  /** Desktop presence disappears when the App closes a conversation. Its profile still
   * identifies stopped desktop history; the CLI and additional accounts have their own roots. */
  private isAgyDesktopTakeover(actor: string, key: string, op: "continue" | "send"): boolean {
    if (!isHumanSendActor(actor) || this.sendVia.has(key)) return false;
    const row = this.sessionRow(key);
    if (row?.engine !== "agy") return false;
    if (row.live_in === "desktop") return true;
    // Without a live writer, AGY's sendOutside can resume only when presence is unknown.
    if (op === "send" && !this.writerUnknown.has(key)) return false;
    return row.state === "stopped" && /(?:^|[\\/])\.gemini[\\/]antigravity[\\/]?$/i.test(String(row.config_dir));
  }

  /** A stale Windows writer report can leave a formerly managed Codex thread
   * idle with no address. Reconcile before the first write, never on a lost ACK. */
  private async resumeDetachedWindowsCodex(actor: string, deviceId: string, key: string, args: Record<string, unknown>) {
    if (!isHumanSendActor(actor) || this.sendVia.has(key) || args.recoverTerminal !== undefined ||
        typeof args.text !== "string" || /^(?:[!/]|<!-- nexagent-team:)/.test(args.text.trimStart())) return;
    const row = this.sessionRow(key);
    if (!row || row.state !== "idle" || row.live_in || row.terminal || row.waiting_for ||
        this.requests(key, { includeHidden: true }).length ||
        this.store.get("SELECT platform FROM devices WHERE id=?", deviceId)?.platform !== "windows") return;
    const send = parseCliOpArgs("send", args);
    if (!send || cliKey(deviceId, send.ref) !== key) throw new CliOpError("invalid");
    if (!this.isActiveSessionOnCurrentLink(deviceId, send.ref)) return;
    const launch = this.store.get(
      `SELECT args_json FROM cli_agent_ops WHERE session_key=? AND device_id=?
       AND op IN ('start','continue') AND status='succeeded' ORDER BY created_at DESC LIMIT 1`, key, deviceId);
    if (!launch) return;
    const permissions = this.permissionFromArgs(launch.args_json) ?? this.sessionPermissions.get(key) ?? "ask";
    if (!this.supportsPermission(deviceId, permissions)) throw new CliOpError("invalid", CLI_OUTDATED_TEXT);
    const link = this.linkGens.get(deviceId);
    const account = typeof row.account_id === "string" ? row.account_id : undefined;
    const resumed = await this.continueSession(actor, key, { permissions }, account).catch((error: unknown) => {
      // The terminal may have started, but the message has not left Core.
      // Don't mark the outbox entry as an uncertain delivery.
      if (error instanceof CliOpError && error.code === "unknown") throw new CliOpError("hc_unavailable");
      throw error;
    });
    const current = this.sessionRow(key);
    if (!this.isCallContextLive(deviceId, send.ref, link) || resumed.key !== key || !resumed.terminal ||
        current?.terminal !== resumed.terminal || current.live_in !== "nexbot" || current.state !== "idle" ||
        current.config_dir !== row.config_dir || current.cwd !== row.cwd || current.account_id !== row.account_id ||
        this.sendVia.get(key) !== "terminal" || this.requests(key, { includeHidden: true }).length) {
      throw new CliOpError("stopped");
    }
  }

  /** Both direct sends and workbench dispatches pass here before committing the send. */
  private async prepareSendArgs<K extends CliOp>(
    actor: string,
    deviceId: string,
    sessionKey: string | null,
    op: K,
    args: unknown,
  ): Promise<{ args: unknown; consumedFreshKey?: string }> {
    if (op !== "send" || !sessionKey) return { args };
    if (!args || typeof args !== "object") return { args };
    const rec = args as Record<string, unknown>;
    if (rec.regenerateFrom !== undefined || typeof rec.text !== "string") return { args };
    if (typeof rec.ref === "string" && rec.ref.startsWith("codex:")) {
      await this.resumeDetachedWindowsCodex(actor, deviceId, sessionKey, rec);
    }
    // Sending directly to an idle App session normally resumes it on the device
    // with empty settings. Use the normal acknowledged continue so the very first
    // tool call and the permission picker both see the takeover policy.
    if (typeof rec.ref === "string" && rec.ref.startsWith("agy:") && this.isAgyDesktopTakeover(actor, sessionKey, "send")) {
      const send = parseCliOpArgs("send", args);
      if (!send || cliKey(deviceId, send.ref) !== sessionKey) throw new CliOpError("invalid");
      const link = this.linkGens.get(deviceId);
      const continued = await this.continueSession(actor, sessionKey);
      if (continued.key !== sessionKey || this.linkGens.get(deviceId) !== link) throw new CliOpError("stopped");
    }
    // Inject automatic memory context only on the first plain user send of a new session.
    const provider = this.autoContextProvider;
    if (!provider || !this.freshAutoContextKeys.has(sessionKey)) return { args };
    if (publicGroupSession(this.store, sessionKey)) return { args, consumedFreshKey: sessionKey };
    const origText = rec.text;
    const trimmedStart = origText.trimStart();
    // Skip device-routed control inputs (all `/...` slash commands including `/plugin:task`, `!` terminal shortcuts,
    // control characters, and NexAgent team envelopes/pointers) while preserving first-turn eligibility.
    if (
      !trimmedStart ||
      /^[!/]/.test(trimmedStart) ||
      /^<!--\s*nexagent-team:/.test(trimmedStart) ||
      /^\[NexAgent(?:\s+team)?\]/.test(trimmedStart) ||
      /\p{Cc}/u.test(origText.replace(/\r\n|[\n\t]/g, ""))
    ) {
      return { args };
    }
    if (this.closed || !this.caps.has(deviceId)) throw new CliOpError("device_offline");
    if (
      this.busyKeys.has(sessionKey) ||
      this.codexInputKeys.has(sessionKey) ||
      this.compactingKeys.has(sessionKey) ||
      this.firstTurnInFlight.has(sessionKey)
    ) {
      throw new CliOpError("busy");
    }
    const origBytes = Buffer.byteLength(origText, "utf8");
    const envelopeOverhead = Buffer.byteLength("<nexbot-memory-context>\n\n</nexbot-memory-context>\n\n", "utf8");
    const remainingBytes = MAX_SEND_TEXT - origBytes - envelopeOverhead;
    if (remainingBytes < 120) {
      console.warn(`[memory-auto-context] skipped reason=prompt_too_large session=${sessionKey}`);
      return { args, consumedFreshKey: sessionKey };
    }
    const row = this.sessionRow(sessionKey);
    const rowCwd = typeof row?.cwd === "string" ? row.cwd.trim() : "";
    const cwd = rowCwd || (this.freshAutoContextKeys.get(sessionKey) ?? "").trim();
    if (!cwd) {
      console.warn(`[memory-auto-context] skipped reason=missing_cwd session=${sessionKey}`);
      return { args, consumedFreshKey: sessionKey };
    }

    const startLinkGen = this.linkGens.get(deviceId);
    const startSessionGen = this.sessionLiveGens.get(sessionKey);
    this.firstTurnInFlight.add(sessionKey);
    const startedAt = Date.now();
    const cancelController = new AbortController();
    let timedOut = false;
    let providerError: unknown;
    let timer: NodeJS.Timeout | undefined;
    let ctx = "";
    try {
      const providerPromise = Promise.resolve()
        .then(() => provider(cwd, origText, cancelController.signal))
        .catch((error) => {
          providerError = error;
          return "";
        });
      const timeoutPromise = new Promise<string>((resolve) => {
        timer = setTimeout(() => {
          timedOut = true;
          cancelController.abort();
          resolve("");
        }, 1500);
        timer.unref?.();
      });
      const result = await Promise.race([providerPromise, timeoutPromise]);
      ctx = (typeof result === "string" ? result : "").trim();
      if (timedOut) {
        console.warn(`[memory-auto-context] timeout session=${sessionKey} elapsedMs=${Date.now() - startedAt}`);
      } else if (providerError !== undefined) {
        const msg = providerError instanceof Error ? providerError.message.replace(/\s+/g, " ").slice(0, 120) : "unknown";
        console.warn(`[memory-auto-context] error session=${sessionKey} elapsedMs=${Date.now() - startedAt} error=${msg}`);
      }
    } finally {
      clearTimeout(timer);
      this.firstTurnInFlight.delete(sessionKey);
    }

    if (this.closed || !this.caps.has(deviceId) || this.linkGens.get(deviceId) !== startLinkGen) {
      throw new CliOpError("device_offline");
    }
    if (
      !this.freshAutoContextKeys.has(sessionKey) ||
      (startSessionGen !== undefined && this.sessionLiveGens.get(sessionKey) !== startSessionGen)
    ) {
      throw new CliOpError("stopped");
    }

    if (!ctx || publicGroupSession(this.store, sessionKey)) return { args, consumedFreshKey: sessionKey };
    const safeCtx = ctx.replace(/<\/nexbot-memory-context\b/gi, "<\\/nexbot-memory-context");
    const clipped = this.clipUtf8(safeCtx, remainingBytes).trim();
    if (!clipped) {
      console.warn(`[memory-auto-context] skipped reason=oversize session=${sessionKey}`);
      return { args, consumedFreshKey: sessionKey };
    }
    const combined = `<nexbot-memory-context>\n${clipped}\n</nexbot-memory-context>\n\n${origText}`;
    if (Buffer.byteLength(combined, "utf8") > MAX_SEND_TEXT) {
      console.warn(`[memory-auto-context] skipped reason=oversize session=${sessionKey}`);
      return { args, consumedFreshKey: sessionKey };
    }
    return { args: { ...rec, text: combined }, consumedFreshKey: sessionKey };
  }

  /** Optional provider returning wakeable external-bot device IDs, wake status metadata, and auto-wake handler. */
  wakeableDevicesProvider?: () => ReadonlySet<string>;
  wakeInfoProvider?: (deviceId: string) => {
    wakeable: boolean;
    wakeState: "idle" | "waking" | "failed";
    wakeError?: string;
  } | undefined;
  onWakeDevice?: (deviceId: string, waitOnlineMs?: number) => Promise<{ ok: boolean; online: boolean; detail?: string }>;

  isWakeable(deviceId: string): boolean {
    const info = this.wakeInfoProvider?.(deviceId);
    if (info !== undefined) return info.wakeable;
    return this.wakeableDevicesProvider?.().has(deviceId) ?? false;
  }

  /** Wakes a sleeping external-bot cloud computer on demand and waits until its NexAgent bridge is online.
   * Idempotent when already online (does not fire the wake webhook). */
  async wakeDevice(deviceId: string, waitOnlineMs = 60_000): Promise<{ ok: boolean; online: boolean; detail?: string }> {
    if (this.closed) return { ok: false, online: false, detail: "服务正在关闭" };
    if (this.caps.has(deviceId)) return { ok: true, online: true, detail: "设备已在线" };
    const info = this.wakeInfoProvider?.(deviceId);
    if (!this.onWakeDevice || !this.isWakeable(deviceId)) {
      return { ok: false, online: false, detail: info?.wakeError || "该设备不支持远程唤醒" };
    }
    const result = await this.onWakeDevice(deviceId, waitOnlineMs).catch(() => ({ ok: false, online: false, detail: "唤醒暂时失败，请稍后重试" }));
    const cliReady = this.caps.has(deviceId);
    if (cliReady) return { ok: true, online: true, detail: result.detail || "已唤醒" };
    if (result.online) return { ok: false, online: false, detail: "设备已上线，但未开启 NexAgent 能力" };
    return { ok: false, online: false, detail: result.detail || "设备尚未上线，请稍后重试" };
  }

  /** Only state-changing operations and the new-session folder picker wake a sleeping
   * cloud computer; reads stay on the offline cache and never fire the wake webhook. */
  async ensureAwake(deviceId: string, op: CliOp): Promise<void> {
    if (!CLI_WAKE_OPS.has(op) || this.closed || this.caps.has(deviceId) || !this.onWakeDevice) return;
    if (!this.isWakeable(deviceId)) return;
    await this.onWakeDevice(deviceId, 60_000).catch(() => undefined);
  }

  /** Sends one operation to a device and waits for its answer. A mutating
   * operation is sent once: a timeout or a dropped link ends as `unknown` and
   * is never retried, so a retry can only be the user's decision. */
  async op<K extends CliOp>(actor: string, deviceId: string, sessionKey: string | null, op: K, args: unknown, onOpId?: (opId: string) => void): Promise<CliOpResult[K]> {
    if (!this.caps.has(deviceId) && CLI_WAKE_OPS.has(op)) await this.ensureAwake(deviceId, op);
    const prepared = await this.prepareSendArgs(actor, deviceId, sessionKey, op, args);
    const result = await this.beginOp(actor, deviceId, sessionKey, op, prepared.args, onOpId).promise;
    if (prepared.consumedFreshKey) this.freshAutoContextKeys.delete(prepared.consumedFreshKey);
    return result;
  }

  /** Like `op`, but the operation id comes back with the answer, so a caller
   * that records dispatches (the outbox) can reconcile an uncertain outcome
   * against the op row. */
  async opTracked<K extends CliOp>(actor: string, deviceId: string, sessionKey: string | null, op: K, args: unknown, onOpId?: (opId: string) => void): Promise<{ opId: string; result: CliOpResult[K] }> {
    if (!this.caps.has(deviceId) && CLI_WAKE_OPS.has(op)) await this.ensureAwake(deviceId, op);
    const prepared = await this.prepareSendArgs(actor, deviceId, sessionKey, op, args);
    const begun = this.beginOp(actor, deviceId, sessionKey, op, prepared.args, onOpId);
    try {
      const result = await begun.promise;
      if (prepared.consumedFreshKey) this.freshAutoContextKeys.delete(prepared.consumedFreshKey);
      return { opId: begun.opId, result };
    } catch (error) {
      if (begun.opId && error instanceof CliOpError) throw new TrackedOpError(begun.opId, error);
      throw error;
    }
  }

  private beginOp<K extends CliOp>(
    actor: string,
    deviceId: string,
    sessionKey: string | null,
    op: K,
    args: unknown,
    onOpId?: (opId: string) => void,
    answering?: CliRequestView,
  ): { opId: string; promise: Promise<CliOpResult[K]> } {
    // Recheck after any asynchronous context lookup. Reports to the lead and
    // human sends remain available while automated assignments are paused.
    if (this.paused && (op === "send" || op === "steer") &&
        (actor.startsWith("bot:") || actor === "bot-links" || actor === "supervisor" || isTeamAssignment(actor))) {
      return { opId: "", promise: Promise.reject(new CliOpError("paused", AUTOMATION_PAUSED_ERROR)) };
    }
    const mutating = CLI_OP_MUTATING.has(op);
    if (this.closed || !this.caps.has(deviceId)) return { opId: "", promise: Promise.reject(new CliOpError("device_offline")) };
    // While syncProtocol=2 is reconciling unknown ops and initial sessions, block new dispatches
    // while keeping cancel, approval, and watch channels open (R07 / F04).
    if (this.isDeviceSyncing(deviceId) && !CLI_SYNC_ALLOWED_OPS.has(op)) {
      return { opId: "", promise: Promise.reject(new CliOpError("busy", "设备正在同步状态，请稍后重试")) };
    }
    const parsed = parseCliOpArgs(op, args) as CliOpArgs[K] | null;
    if (!parsed) return { opId: "", promise: Promise.reject(new CliOpError("invalid")) };
    // An executor can reconnect during context preparation. Older ones silently drop unknown send fields.
    if (op === "send" && (parsed as CliOpArgs["send"]).claudeSettings && !this.hasFeature(deviceId, "claudeSettings")) {
      return { opId: "", promise: Promise.reject(new CliOpError("invalid", CLI_OUTDATED_TEXT)) };
    }
    let lock: Set<string> | undefined;
    if (mutating && sessionKey) {
      // Only a claimed terminal choice may unblock a guarded Codex input. Keep
      // both locks until their own replies, regardless of which finishes first.
      const terminalChoice = op === "answer" && answering?.kind === "question" && answering.tool === "TerminalPrompt";
      if (this.busyKeys.has(sessionKey) || this.firstTurnInFlight.has(sessionKey) || (!terminalChoice && this.codexInputKeys.has(sessionKey)) ||
          (op !== "interrupt" && this.compactingKeys.has(sessionKey))) {
        return { opId: "", promise: Promise.reject(new CliOpError("busy")) };
      }
      const send = op === "send" ? parsed as CliOpArgs["send"] : undefined;
      lock = op === "compact" ? this.compactingKeys
        : send?.ref.startsWith("codex:") && !send.regenerateFrom ? this.codexInputKeys : this.busyKeys;
    }
    const opId = id();
    const configuredTimeout = this.tuning.opTimeoutMs ?? CLI_OP_TIMEOUT_MS[op];
    // The first executors with harness management reject upgrades over 120 s before dispatch.
    const timeout = op === "harness_upgrade" && !this.hasFeature(deviceId, "harnessUpgrade5m")
      ? Math.min(configuredTimeout, CLI_LIMITS.deadlineMs)
      : configuredTimeout;
    let opArgsJson: string | undefined;
    if (mutating) {
      // Message text stays out of the record: the transcript is the place for it.
      // Persist non-sensitive dispatch-time delivery route for `send`/`steer` so late reconciliation
      // still recognizes unconfirmed managed Codex terminal inputs even after terminal exit/removal (S1.08).
      const dispatchSendVia = sessionKey ? this.sendVia.get(sessionKey) : undefined;
      const dispatchLiveIn = sessionKey ? this.sessionRow(sessionKey)?.live_in : undefined;
      const sendArgs = op === "send" ? parsed as CliOpArgs["send"] : undefined;
      const recorded = op === "compact" ? { ref: (parsed as CliOpArgs["compact"]).ref }
        : op === "send" || op === "steer"
        ? {
            ref: (parsed as CliOpArgs["send"]).ref,
            length: (parsed as CliOpArgs["send"]).text.length,
            ...(sendArgs?.claudeSettings ? { claudeSettings: sendArgs.claudeSettings } : {}),
            ...(dispatchSendVia ? { sendVia: dispatchSendVia } : {}),
            ...(typeof dispatchLiveIn === "string" && dispatchLiveIn ? { liveIn: dispatchLiveIn } : {}),
          }
        : op === "answer"
          ? { id: (parsed as CliOpArgs["answer"]).id, decision: (parsed as CliOpArgs["answer"]).decision, ...((parsed as CliOpArgs["answer"]).always ? { always: true } : {}) }
          : op === "auth_submit"
            ? { flowId: (parsed as CliOpArgs["auth_submit"]).flowId, redacted: true }
            : op === "account_upsert"
              ? redactAccountUpsertArgs(parsed as CliOpArgs["account_upsert"])
            : op === "start" && (parsed as CliOpArgs["start"]).handoffContext !== undefined
              ? { ...(parsed as CliOpArgs["start"]), handoffContext: `<${(parsed as CliOpArgs["start"]).handoffContext!.length} chars>` }
              : parsed;
      opArgsJson = JSON.stringify(recorded);
      this.store.insert("cli_agent_ops", {
        id: opId, device_id: deviceId, session_key: sessionKey, op, args_json: opArgsJson,
        status: "sent", error_code: null, created_by: actor, created_at: now(), finished_at: null,
      });
    }
    if (onOpId) {
      try {
        onOpId(opId);
      } catch (err) {
        if (mutating) this.markOp(opId, "failed", "conflict");
        return { opId: "", promise: Promise.reject(err instanceof CliOpError ? err : new CliOpError("conflict", "无法登记操作标识")) };
      }
    }
    const opPermissions = op === "start" || op === "continue" ? this.permissionFromArgs(parsed) : undefined;
    const opEffort = op === "start" || op === "continue" || op === "send" ? this.effortFromArgs(op, parsed) : undefined;
    const promise = new Promise<CliOpResult[K]>((resolve, reject) => {
      const pending: Pending = {
        opId, deviceId, op, sessionKey, lock, ...(opArgsJson ? { argsJson: opArgsJson } : {}), ...(opPermissions ? { permissions: opPermissions } : {}), ...(opEffort ? { effort: opEffort } : {}), resolve: resolve as (value: unknown) => void, reject,
        timer: setTimeout(() => this.settleUnknown(pending, "unknown", "device did not answer"), timeout + this.tuning.graceMs),
      };
      pending.timer.unref?.();
      this.pending.set(opId, pending);
      if (sessionKey) lock?.add(sessionKey);
      try {
        this.link.sendCli(deviceId, { type: "cli.op", opId, op, args: parsed, deadlineMs: timeout } as CoreCliMessage);
      } catch {
        // Nothing left the socket, so this is a plain failure and not an unknown outcome.
        clearTimeout(pending.timer);
        this.release(pending);
        if (mutating) this.markOp(opId, "failed", "device_offline");
        reject(new CliOpError("device_offline"));
        return;
      }
      if ((op === "send" || op === "steer") && sessionKey) {
        const typedKey = asKey(sessionKey);
        try { this.onSendObserver?.(actor, typedKey); } catch { /* observer must not break op */ }
        for (const listener of [...this.sendListeners]) {
          try { listener(actor, typedKey); } catch { /* listener must not break op */ }
        }
      }
    });
    return { opId, promise };
  }

  /** `forkFrom` starts the session from that session's context. An executor that does not list the
   * engine in `forkEngines` would ignore the field and open a blank session, so it is refused here. */
  async start(actor: string, deviceId: string, engine: CliEngine, cwd: string, forkFrom?: CliSessionRef, launch: CliLaunchOptions = {}, createDir = false, branch?: string, team?: CliTeamStartMeta, onOpId?: (opId: string) => void, branchDirty?: "discard" | "keep", branchCreate = false, accountId?: string, handoffContext?: string, forkAt?: CliForkPoint): Promise<{ key: CliSessionKey; terminal?: string; cwd?: string }> {
    await this.ensureAwake(deviceId, "start");
    if (forkFrom) {
      if (launch.permissions === "full" && !isHumanSendActor(actor)) {
        throw new CliOpError("invalid", "只有用户本人可以把会话权限改成完全访问");
      }
      const caps = this.caps.get(deviceId);
      if (caps && !caps.forkEngines?.includes(engine)) throw new CliOpError("invalid", FORK_UNSUPPORTED);
    }
    // an older executor would ignore the reply and branch the whole session
    if (forkAt) this.requireFeature(deviceId, "forkAt");
    if (createDir) this.requireFeature(deviceId, "dirs");
    if (branch) this.requireFeature(deviceId, "gitBranch");
    if (team) this.requireFeature(deviceId, "team");
    if (accountId !== undefined || handoffContext !== undefined) this.requireFeature(deviceId, "accounts");
    const forkKey = forkFrom ? cliKey(deviceId, forkFrom) : undefined;
    const inheritedPermissions = forkKey ? this.sessionPermissions.get(forkKey) : undefined;
    const caps = this.caps.get(deviceId);
    const inheritedEffort = forkKey && (!caps || hasCliFeature(caps, "launchOptions"))
      ? this.sessionEfforts.get(forkKey)
      : undefined;
    const effectiveLaunch: CliLaunchOptions = {
      ...launch,
      ...(launch.permissions === undefined && inheritedPermissions !== undefined ? { permissions: inheritedPermissions } : {}),
      ...(launch.effort === undefined && inheritedEffort !== undefined ? { effort: inheritedEffort } : {}),
    };
    const options = this.launchOptions(deviceId, effectiveLaunch);
    const result = await this.beginOp(actor, deviceId, null, "start", { engine, cwd, ...(forkFrom ? { forkFrom } : {}), ...(forkFrom && forkAt ? { forkAt } : {}), ...(createDir ? { createDir: true } : {}), ...(branch ? { branch } : {}), ...(branch && branchDirty ? { branchDirty } : {}), ...(branch && branchCreate ? { branchCreate: true } : {}), ...(team ? { team } : {}), ...(accountId ? { accountId } : {}), ...(handoffContext ? { handoffContext } : {}), ...options }, onOpId).promise;
    const startedKey = cliKey(deviceId, result.ref);
    this.startedCwds.set(startedKey, result.cwd || cwd);
    if (!forkFrom && !team) this.freshAutoContextKeys.set(startedKey, result.cwd || cwd);
    return { key: startedKey, terminal: result.terminal, ...(result.cwd ? { cwd: result.cwd } : {}) };
  }

  /** Starts a session inside a fresh worktree of the repository at `cwd`; Core
   * and the device both dedup by requestId, so a retry after a slow checkout or
   * lost HTTP response returns the same session instead of launching a second one. */
  async startWorktree(actor: string, deviceId: string, engine: CliEngine, cwd: string, branch: string, requestId: string, launch: CliLaunchOptions = {}, baseBranch?: string, team?: CliTeamStartMeta, onOpId?: (opId: string) => void, accountId?: string): Promise<{ key: CliSessionKey; terminal?: string; cwd?: string }> {
    await this.ensureAwake(deviceId, "start");
    if (baseBranch) this.requireFeature(deviceId, "gitBranch");
    if (team) this.requireFeature(deviceId, "team");
    if (accountId !== undefined) this.requireFeature(deviceId, "accounts");
    const options = this.launchOptions(deviceId, launch);
    const dedupKey = `${deviceId}\0${requestId}`;
    const fingerprint = JSON.stringify({ engine, cwd, branch, ...(baseBranch ? { baseBranch } : {}), ...(team ? { team } : {}), ...(accountId ? { accountId } : {}), options });
    const ts = now();
    for (const [key, entry] of this.startRequests) {
      if (!entry.promise && entry.expiresAt <= ts) this.startRequests.delete(key);
    }
    const existing = this.startRequests.get(dedupKey);
    if (existing) {
      if (existing.fingerprint !== fingerprint) throw new CliOpError("conflict");
      if (existing.promise) return existing.promise;
      if (existing.result && existing.expiresAt > ts) return existing.result;
    }
    const promise = this.beginOp(actor, deviceId, null, "start", {
      engine, cwd,
      worktree: { branch, requestId, ...(baseBranch ? { baseBranch } : {}) },
      ...(team ? { team } : {}),
      ...(accountId ? { accountId } : {}),
      ...options,
    }, onOpId).promise
      .then((result) => {
        const started = { key: cliKey(deviceId, result.ref), terminal: result.terminal, ...(result.cwd ? { cwd: result.cwd } : {}) };
        this.startedCwds.set(started.key, started.cwd || cwd);
        if (!team) this.freshAutoContextKeys.set(started.key, started.cwd || cwd);
        this.startRequests.set(dedupKey, { fingerprint, result: started, expiresAt: now() + START_DEDUP_MS });
        return started;
      })
      .catch((error) => {
        if (this.startRequests.get(dedupKey)?.promise === promise) this.startRequests.delete(dedupKey);
        throw error;
      });
    this.startRequests.set(dedupKey, { fingerprint, promise, expiresAt: ts + START_DEDUP_MS });
    return promise;
  }

  /** Model and effort only go to an executor that lists `launchOptions`: an older
   * one would drop them from the args and start with its defaults unasked. The
   * permission mode only goes to one that lists `permissions` (and, beyond "full" and "ask", `permissionModes`);
   * an older one keeps the CLI's own settings, so the choice is dropped rather than refused. */
  supportsPermission(deviceId: string, mode: CliPermissionMode): boolean {
    const caps = this.caps.get(deviceId);
    if (!caps) return true;
    const basic = CLI_BASIC_PERMISSION_MODES.includes(mode);
    return hasCliFeature(caps, "permissions") && (basic || hasCliFeature(caps, "permissionModes"));
  }

  private launchOptions(deviceId: string, launch: CliLaunchOptions): CliLaunchOptions {
    const caps = this.caps.get(deviceId);
    const options: CliLaunchOptions = {
      ...(launch.model !== undefined ? { model: launch.model } : {}),
      ...(launch.effort !== undefined ? { effort: launch.effort } : {}),
    };
    if (Object.keys(options).length && caps && !hasCliFeature(caps, "launchOptions")) throw new CliOpError("invalid", CLI_OUTDATED_TEXT);
    if (launch.permissions === "auto") launch = { ...launch, permissions: "ask" };
    const basic = launch.permissions !== undefined && CLI_BASIC_PERMISSION_MODES.includes(launch.permissions);
    if (launch.permissions !== undefined) {
      if (!caps || (hasCliFeature(caps, "permissions") && (basic || hasCliFeature(caps, "permissionModes")))) {
        options.permissions = launch.permissions;
      } else if (launch.permissions === "ask" || hasCliFeature(caps, "accounts")) {
        // Dropping `ask`, including migrated Claude `auto`, can launch with the executor's default `full`.
        throw new CliOpError("invalid", "目标设备不支持所选权限模式");
      }
    }
    return options;
  }

  /** Content search across the online computers that can search, in parallel. A
   * computer that fails or runs out of time adds nothing; hits for sessions Core
   * does not list are dropped. Newest activity first. */
  async search(actor: string, query: string, limit?: number): Promise<Array<{ key: CliSessionKey; snippet: string }>> {
    const devices = [...this.caps.entries()].filter(([, caps]) => hasCliFeature(caps, "search")).map(([deviceId]) => deviceId);
    const answers = await Promise.allSettled(devices.map(async (deviceId) => {
      const result = await this.op(actor, deviceId, null, "search", { query, ...(limit ? { limit } : {}) });
      return result.hits.map((hit) => ({ key: asKey(cliKey(deviceId, hit.ref)), snippet: privateCliImageLinks(hit.snippet) }));
    }));
    const hits: Array<{ key: CliSessionKey; snippet: string; at: number }> = [];
    const seen = new Set<string>();
    for (const answer of answers) {
      if (answer.status !== "fulfilled") continue;
      for (const hit of answer.value) {
        const row = seen.has(hit.key) ? undefined : this.sessionRow(hit.key);
        if (!row) continue;
        seen.add(hit.key);
        hits.push({ ...hit, at: Number(row.last_activity_at) });
      }
    }
    return hits.sort((a, b) => b.at - a.at).map(({ key, snippet }) => ({ key, snippet }));
  }

  /** The sub-folders of a folder on a computer ("" for its drives and home folder). */
  async dirs(actor: string, deviceId: string, path: string): Promise<CliDirListing> {
    await this.ensureAwake(deviceId, "dirs");
    this.requireFeature(deviceId, "dirs");
    return this.op(actor, deviceId, null, "dirs", { path });
  }

  /** Has a computer look for its CLIs again: one installed or updated since it connected becomes startable without a
   * reconnect. Every page gets the computer's new row; the caller gets it back as well (null once it went offline). */
  async probe(actor: string, deviceId: string): Promise<CliDeviceView | null> {
    if (!this.caps.has(deviceId)) throw new CliOpError("device_offline");
    this.requireFeature(deviceId, "probe");
    const { capability } = await this.op(actor, deviceId, null, "probe", {});
    this.updateCapability(deviceId, capability);
    return this.caps.has(deviceId) ? this.listDevices().find((device) => device.id === deviceId) ?? null : null;
  }

  private updateCapability(deviceId: string, capability: CliAgentsCapability): void {
    if (!this.caps.has(deviceId)) return;
    this.caps.set(deviceId, capability);
    this.lastCaps.set(deviceId, capability);
    this.emitDeviceDelta(deviceId);
    this.refreshSummary();
  }

  async branches(actor: string, deviceId: string, cwd: string): Promise<CliGitBranches> {
    this.requireFeature(deviceId, "gitBranch");
    return this.op(actor, deviceId, null, "branches", { cwd });
  }

  /** An executor that does not list `feature` would ignore or refuse it: say it needs an update instead. */
  requireFeature(deviceId: string, feature: CliFeature): void {
    const caps = this.caps.get(deviceId);
    if (caps && !hasCliFeature(caps, feature)) throw new CliOpError("invalid", CLI_OUTDATED_TEXT);
  }

  canCompact(session: CliSessionView): boolean {
    return canCompactSession(session, this.caps.get(session.deviceId)?.features);
  }

  hasFeature(deviceId: string, feature: CliFeature): boolean {
    return hasCliFeature(this.caps.get(deviceId), feature);
  }

  /** Natively archives or restores (unarchives) a session on its computer. */
  async archive(actor: string, key: string, archived: boolean): Promise<void> {
    const parsed = this.requireKey(key);
    await this.ensureAwake(parsed.deviceId, "archive");
    this.requireFeature(parsed.deviceId, "sessionManage");
    await this.op(actor, parsed.deviceId, key, "archive", { ref: parsed.ref, archived });
    if (archived) this.archivedKeys.add(key);
    else {
      this.archivedKeys.delete(key);
      this.store.run("UPDATE cli_agent_sessions SET hidden=0 WHERE key=?", key);
    }
    const view = this.viewOf(key);
    if (view) this.emitList({ upserts: [view], removes: [] });
    this.refreshSummary();
  }

  /** Permanently deletes a native session on its computer and drops it from Core's list. */
  async deleteSession(actor: string, key: string): Promise<void> {
    const parsed = this.requireKey(key);
    await this.ensureAwake(parsed.deviceId, "delete");
    this.requireFeature(parsed.deviceId, "sessionManage");
    await this.op(actor, parsed.deviceId, key, "delete", { ref: parsed.ref });
    this.purgeSessionCache(key);
  }

  /** Idempotently removes a native session row and its runtime caches from Core. */
  purgeSessionCache(key: string): void {
    const existed = !!this.sessionRow(key);
    this.store.run("DELETE FROM cli_agent_sessions WHERE key=?", key);
    this.writerUnknown.delete(key);
    this.sendVia.delete(key);
    this.sessionEfforts.delete(key);
    this.reportedEfforts.delete(key);
    this.placement.delete(key);
    this.contexts.delete(key);
    this.telemetries.delete(key);
    this.archivedKeys.delete(key);
    this.sessionPermissions.delete(key);
    this.liveNexbotSessions.delete(key);
    this.itemEpochs.delete(key);
    this.conversation.forget(key);
    this.tailRefreshAt.delete(key);
    this.lastTurns.delete(key);
    this.clearDeferredSyncAbsentRequests(key);
    this.resolveRequests(key, "gone");
    if (existed) this.emitList({ upserts: [], removes: [asKey(key)] });
    this.refreshSummary();
  }

  async skills(actor: string, deviceId: string, args: CliOpArgs["skills"]) {
    this.requireFeature(deviceId, "skills");
    return this.op(actor, deviceId, args.ref ? cliKey(deviceId, args.ref) : null, "skills", args);
  }

  /** The model picker rows of one CLI on a computer; an executor without `models` is refused (the page keeps its own list). */
  async models(actor: string, deviceId: string, engine: CliEngine, accountId?: string): Promise<CliModelCatalog> {
    const caps = this.caps.get(deviceId);
    if (caps && !hasCliFeature(caps, "models")) throw new CliOpError("invalid", CLI_OUTDATED_TEXT);
    const passAccount = accountId && (!caps || hasCliFeature(caps, "accounts")) ? { accountId } : {};
    return this.op(actor, deviceId, null, "models", { engine, ...passAccount });
  }

  /** Cached CLI accounts known for one device (updated on connect and mutation). */
  accounts(deviceId: string): CliAccountView[] {
    return this.loadAccounts(deviceId);
  }

  isDeviceOnline(deviceId: string): boolean {
    return this.caps.has(deviceId);
  }

  async upsertAccount(actor: string, deviceId: string, input: CliAccountUpsertInput): Promise<CliOpResult["account_upsert"]> {
    this.requireFeature(deviceId, input.agyPool ? "agyPool" : input.api || input.team !== undefined ? "accountApi" : "accounts");
    return this.op(actor, deviceId, null, "account_upsert", input);
  }

  async scanAgyPool(actor: string, deviceId: string): Promise<CliOpResult["account_pool_scan"]> {
    this.requireFeature(deviceId, "agyPool");
    return this.op(actor, deviceId, null, "account_pool_scan", {});
  }

  async scanShellAccounts(actor: string, deviceId: string): Promise<CliOpResult["account_shell_scan"]> {
    this.requireFeature(deviceId, "accountShell");
    return this.op(actor, deviceId, null, "account_shell_scan", {});
  }

  async importShellAccounts(actor: string, deviceId: string, ids: string[]): Promise<CliOpResult["account_shell_import"]> {
    this.requireFeature(deviceId, "accountShell");
    const result = await this.op(actor, deviceId, null, "account_shell_import", { ids });
    this.onAccountsMessage(deviceId, result.accounts);
    return result;
  }

  async removeAccount(actor: string, deviceId: string, accountId: string): Promise<CliOpResult["account_remove"]> {
    this.requireFeature(deviceId, "accounts");
    return this.op(actor, deviceId, null, "account_remove", { id: accountId });
  }

  async setDefaultAccount(actor: string, deviceId: string, accountId: string): Promise<CliOpResult["account_set_default"]> {
    this.requireFeature(deviceId, "accounts");
    return this.op(actor, deviceId, null, "account_set_default", { id: accountId });
  }

  async probeAccounts(actor: string, deviceId: string, accountId?: string, includeQuota?: boolean): Promise<CliOpResult["account_probe"]> {
    this.requireFeature(deviceId, "accounts");
    const result = await this.op(actor, deviceId, null, "account_probe", {
      ...(accountId ? { id: accountId } : {}),
      ...(includeQuota !== undefined ? { includeQuota } : {}),
    });
    this.onAccountsMessage(deviceId, result.accounts);
    return result;
  }

  async harnessStatus(actor: string, deviceId: string, refresh?: boolean): Promise<CliOpResult["harness_status"]> {
    this.requireFeature(deviceId, "harnesses");
    const { harnesses, capability } = await this.op(actor, deviceId, null, "harness_status", refresh ? { refresh: true } : {});
    if (refresh && capability) this.updateCapability(deviceId, capability);
    return { harnesses };
  }

  async installHarness(actor: string, deviceId: string, engine: CliEngine) {
    this.requireFeature(deviceId, "harnessInstall");
    const { harness, capability } = await this.op(actor, deviceId, null, "harness_install", { engine });
    if (harness.engine !== engine || !harness.installed || !capability.engines.includes(engine)) {
      throw new CliOpError("cli_missing", "未检测到所选工具，请刷新后重试");
    }
    this.updateCapability(deviceId, capability);
    return harness;
  }

  async upgradeHarness(actor: string, deviceId: string, engine: CliEngine): Promise<CliOpResult["harness_upgrade"]> {
    this.requireFeature(deviceId, "harnesses");
    return this.op(actor, deviceId, null, "harness_upgrade", { engine });
  }

  async authStart(actor: string, deviceId: string, input: CliAuthStartInput): Promise<CliOpResult["auth_start"]> {
    this.requireFeature(deviceId, "accounts");
    const result = await this.op(actor, deviceId, null, "auth_start", input);
    this.onAuthMessage(deviceId, result.flow);
    return result;
  }

  async authSubmit(actor: string, deviceId: string, input: CliAuthSubmitInput): Promise<CliOpResult["auth_submit"]> {
    this.requireFeature(deviceId, "accounts");
    const result = await this.op(actor, deviceId, null, "auth_submit", input);
    this.onAuthMessage(deviceId, result.flow);
    return result;
  }

  getAuthFlow(deviceId: string, flowId: string): CliAuthFlowView | null {
    return this.activeAuthFlows.get(`${deviceId}\0${flowId}`) ?? null;
  }

  async authCancel(actor: string, deviceId: string, flowId: string): Promise<CliOpResult["auth_cancel"]> {
    this.requireFeature(deviceId, "accounts");
    return this.op(actor, deviceId, null, "auth_cancel", { flowId });
  }

  async stopSession(actor: string, key: string, force = false): Promise<CliOpResult["stop_session"]> {
    const parsed = this.requireKey(key);
    this.requireFeature(parsed.deviceId, "accounts");
    return this.op(actor, parsed.deviceId, key, "stop_session", { ref: parsed.ref, ...(force ? { force: true } : {}) });
  }

  /** Puts a file on the session's computer for the CLI to read; the answer is its absolute path there. */
  async attach(actor: string, key: string, name: string, bytes: Uint8Array | CliOssDownload): Promise<{ path: string }> {
    const parsed = this.requireKey(key);
    if ((bytes instanceof Uint8Array ? bytes.length : bytes.size) > CLI_ATTACH_MAX_BYTES) throw new CliOpError("too_large", "附件不能超过 8 MB");
    const caps = this.caps.get(parsed.deviceId);
    if (caps && !hasCliFeature(caps, "attach")) throw new CliOpError("invalid", CLI_OUTDATED_TEXT);
    if (!(bytes instanceof Uint8Array)) {
      this.requireFeature(parsed.deviceId, "ossAttach");
      return this.op(actor, parsed.deviceId, key, "attach", { ref: parsed.ref, name, download: bytes });
    }
    return this.op(actor, parsed.deviceId, key, "attach", { ref: parsed.ref, name, data: Buffer.from(bytes).toString("base64") });
  }

  /** A file on the computer that runs the session, read-only: `filePath` is absolute,
   * `~/…` or relative to the session's folder; with `root` it must lie inside that folder. */
  async file(actor: string, key: string, filePath: string, options: { root?: string; maxBytes: number }): Promise<CliFileRead> {
    const parsed = this.requireKey(key);
    this.requireFeature(parsed.deviceId, "files");
    return this.op(actor, parsed.deviceId, key, "file", { ref: parsed.ref, path: filePath, ...(options.root ? { root: options.root } : {}), maxBytes: options.maxBytes });
  }

  /** The Git snapshot of a session's repository, gathered on the device that
   * owns it. An offline device answers "failed" instead of failing the page. */
  async git(actor: string, key: string, base?: unknown, fingerprint = false): Promise<CliGitInfo> {
    const parsed = this.requireKey(key);
    try {
      return await this.op(actor, parsed.deviceId, key, "git", {
        ref: parsed.ref, action: "info", ...(isGitObjectId(base) && { base }), ...(fingerprint && { fingerprint }),
      });
    } catch (error) {
      if (error instanceof CliOpError && (error.code === "device_offline" || error.code === "unknown")) {
        return { source: "failed", error: CLI_ERROR_TEXT[error.code] };
      }
      // Core builds these arguments itself, so `invalid` means the executor
      // predates the `git` op: an answer to show, not a request error.
      if (error instanceof CliOpError && error.code === "invalid") {
        return { source: "failed", error: GIT_UNSUPPORTED };
      }
      throw error;
    }
  }

  /** A session opened outside NexBot has no recorded mode. The user resuming it gets full access, like every session
   * opened here (user decision, 2026-12-23); automation, and a session that is already running, keep the CLI's own settings. */
  private unrecordedPermission(actor: string, deviceId: string, key: string): CliPermissionMode | undefined {
    const row = this.sessionRow(key);
    if (!isHumanSendActor(actor) || row?.live_in === "nexbot" || row?.state === "running" || row?.state === "waiting") return undefined;
    return this.supportsPermission(deviceId, "full") ? "full" : undefined;
  }

  async continueSession(actor: string, key: string, launch: CliLaunchOptions = {}, accountId?: string): Promise<{ key: CliSessionKey; terminal?: string }> {
    if (launch.permissions === "full" && !isHumanSendActor(actor)) {
      throw new CliOpError("invalid", "只有用户本人可以把会话权限改成完全访问");
    }
    const parsed = this.requireKey(key);
    await this.ensureAwake(parsed.deviceId, "continue");
    if (accountId !== undefined) this.requireFeature(parsed.deviceId, "accounts");
    const takeover = parsed.engine === "agy" && this.isAgyDesktopTakeover(actor, key, "continue");
    if (takeover && !this.supportsPermission(parsed.deviceId, "full")) throw new CliOpError("invalid", CLI_OUTDATED_TEXT);
    const permissions = takeover ? "full"
      : launch.permissions ?? this.sessionPermissions.get(key) ?? this.unrecordedPermission(actor, parsed.deviceId, key);
    const caps = this.caps.get(parsed.deviceId);
    const effort = launch.effort ?? (!caps || hasCliFeature(caps, "launchOptions") ? this.sessionEfforts.get(key) : undefined);
    const effectiveLaunch: CliLaunchOptions = {
      ...launch,
      ...(permissions !== undefined ? { permissions } : {}),
      ...(effort !== undefined ? { effort } : {}),
    };
    const options = this.launchOptions(parsed.deviceId, effectiveLaunch);
    const result = await this.op(actor, parsed.deviceId, key, "continue", { ref: parsed.ref, ...(accountId ? { accountId } : {}), ...options });
    return { key: cliKey(parsed.deviceId, result.ref), terminal: result.terminal };
  }

  dispatchChecks(actor: string, key: string, items: string[]) {
    const { deviceId, ref } = this.requireKey(key);
    this.requireFeature(deviceId, "dispatchChecks");
    return this.op(actor, deviceId, key, "dispatch_checks", { ref, items });
  }

  send(actor: string, key: string, text: string, paste?: { text: string; pasteRanges: CliPasteRange[] }) {
    const parsed = this.requireKey(key);
    return this.op(actor, parsed.deviceId, key, "send", { ref: parsed.ref, text },
      paste ? opId => recordPastes(this.store, key, opId, paste.text, paste.pasteRanges) : undefined);
  }

  interrupt(actor: string, key: string) {
    const parsed = this.requireKey(key);
    return this.op(actor, parsed.deviceId, key, "interrupt", { ref: parsed.ref });
  }

  private requireKey(key: string) {
    const parsed = parseCliKey(key);
    if (!parsed) throw new CliOpError("invalid");
    if (!this.store.get("SELECT id FROM devices WHERE id=? AND status!='revoked'", parsed.deviceId)) throw new CliOpError("not_found");
    return parsed;
  }

  async sessionActivity(actor: string, key: string) {
    const { deviceId, ref } = this.requireKey(key);
    this.requireFeature(deviceId, "conversation");
    if (!this.sessionRow(key)) throw new CliOpError("not_found");
    const result = await this.op(actor, deviceId, key, "read", { ref, activity: true, epochFloor: this.itemEpoch(key) || undefined });
    if (!result.activity || !this.sessionRow(key) || (result.epoch ?? 0) < this.itemEpoch(key)) throw new CliOpError("unknown");
    return result.activity;
  }

  /** A legacy executor ignores view arguments. It may serve the old chat feed,
   * never a detail request (which would expose events from other turns). */
  async items(actor: string, key: string, before?: string, options: {
    view?: "conversation" | "detail"; turnId?: string; epoch?: number; requireLive?: boolean;
  } = {}): Promise<CliOpResult["read"]> {
    const { deviceId, ref } = this.requireKey(key);
    const { turnId } = options;
    if (options.view === "detail") {
      if (!turnId || !this.sessionRow(key)) throw new CliOpError("not_found");
      this.requireFeature(deviceId, "conversation");
    }
    const view = !this.caps.has(deviceId) || this.hasFeature(deviceId, "conversation") ? options.view : undefined;
    const size = view === "conversation" ? CONVERSATION_TURNS : view === "detail" ? DETAIL_PAGE_SIZE : PAGE_SIZE;
    for (let limit: number = size; ; limit = Math.floor(limit / 2)) {
      const epochFloor = this.itemEpoch(key);
      if (options.epoch && epochFloor && options.epoch !== epochFloor) throw new CliOpError("not_found");
      const revision = this.conversation.revision(key);
      try {
        const result = await this.op(actor, deviceId, key, "read", { ref, before, limit, epochFloor: epochFloor || undefined, view, turnId });
        if (result.view !== view || (view === "conversation" && !isConversationBody(result.items))) throw new CliOpError("invalid");
        if (!this.sessionRow(key)) {
          if (view === "detail") throw new CliOpError("not_found");
          return { ...result, items: result.items.map(privateImageItem) };
        }
        const prevEpoch = this.itemEpoch(key);
        const epoch = result.epoch ?? (epochFloor || 1);
        if (options.epoch && epoch !== options.epoch) throw new CliOpError("not_found");
        if (epoch < prevEpoch) throw new CliOpError("unknown", "stale transcript page");
        const items = result.items.map(item => this.transcriptItem(key, item));
        const page = { ...result, items, ...(result.epoch !== undefined || prevEpoch ? { epoch } : {}) };
        if (view === "detail" && turnId) {
          if (prevEpoch && epoch !== prevEpoch) throw new CliOpError("not_found");
          this.conversation.rememberDetail(key, turnId, before, page);
          return page;
        }
        // A read can win the race with its matching reset. Conversely a late read
        // must not overwrite newer streamed text, even at the same epoch.
        const advanced = epoch > prevEpoch;
        this.store.transaction(() => {
          if (advanced && prevEpoch) this.clearTranscriptViews(key);
          if (view === "conversation") {
            if (before || advanced || revision === this.conversation.revision(key)) {
              this.conversation.write(key, items, epoch, true, !before && !result.more);
            }
          } else this.cacheItems(key, items, { epoch });
        });
        if (advanced) this.itemEpochs.set(key, epoch);
        if (!before) this.emitTranscriptChange(key);
        return page;
      } catch (error) {
        if (!(error instanceof CliOpError)) throw error;
        if (error.code === "too_large" && limit > 1) continue;
        if (options.requireLive || (error.code !== "device_offline" && error.code !== "unknown")) throw error;
        const epoch = this.itemEpoch(key);
        if (view === "detail" && turnId) {
          const log = this.conversation.detail(key, turnId, epoch, before);
          if (log && (!options.epoch || options.epoch === epoch)) return log;
          throw new CliOpError(error.code, "暂时无法读取执行详情");
        }
        const cached = (view === "conversation" && this.conversation.page(key, epoch, before)) || this.cachedPage(key, before);
        if (!before || cached.items.length) return cached;
        const message = error.code === "device_offline" ? "会话所在电脑离线" : "会话所在电脑未响应";
        throw new CliOpError(error.code, message + "，暂时无法加载更早的记录");
      }
    }
  }

  private cachedItem(key: string, itemId: string) {
    return this.store.get(`SELECT body,seq,ts,rowid,1 AS compact FROM cli_agent_conversation WHERE session_key=? AND item_id=?
      UNION ALL SELECT body,seq,ts,rowid,0 AS compact FROM cli_agent_items WHERE session_key=? AND item_id=? LIMIT 1`, key, itemId, key, itemId);
  }

  revisedPastes(key: string, itemId: string, text: string) {
    const row = this.cachedItem(key, itemId);
    if (!row) return;
    const item = this.decodeCachedItem(row.body);
    if (item.kind === "user") return editedPastes(item.text, item.pasteRanges, text);
  }

  cachedReply(key: string, itemId: string): Extract<CliItem, { kind: "assistant" }> | undefined {
    const row = this.cachedItem(key, itemId);
    if (!row) return undefined;
    const item = JSON.parse(this.store.decrypt(String(row.body))) as CliItem;
    return item.kind === "assistant" ? item : undefined;
  }

  /** The client names its message and version. Only this workspace's cached
   * assistant output can be sent to the configured translation provider. Auto
   * translation waits until the block has settled (or paused unchanged for the
   * client's debounce window); manual clicks may translate an in-flight block
   * immediately. */
  translationSource(key: string, itemId: string, source: string, options: { manual?: boolean; settled?: boolean } = {}): string | null {
    this.requireKey(key);
    const session = this.sessionRow(key);
    if (!session) return null;
    const row = this.cachedItem(key, itemId);
    if (!row) return null;
    const item = this.decodeCachedItem(row.body);
    if (item.kind !== "assistant" || item.text !== source) return null;
    if (options.manual || options.settled) return item.text;
    const seq = Number(row.seq ?? 0);
    const ts = Number(row.ts);
    const rowid = Number(row.rowid);
    const table = row.compact ? "cli_agent_conversation" : "cli_agent_items";
    const following = this.store.all(
      `SELECT body FROM ${table} WHERE session_key=? AND (seq>? OR (seq=? AND (ts>? OR (ts=? AND rowid>?)))) ORDER BY seq,ts,rowid`,
      key, seq, seq, ts, ts, rowid,
    ).map(entry => this.decodeCachedItem(entry.body));
    const running = session.state === "running";
    return translatableCliReplies([item, ...following], running).has(item.id) ? item.text : null;
  }

  /** Share one device watch. Only mixed-version viewers need both feeds. */
  subscribe(key: string, listener: (message: ServerMessage) => void, view?: "conversation"): () => void {
    const parsed = parseCliKey(key);
    if (!parsed) throw new CliOpError("invalid");
    let listeners = this.watchers.get(key);
    const becameWatched = !listeners;
    if (!listeners) { listeners = new Map(); this.watchers.set(key, listeners); }
    const previous = this.watchView(parsed.deviceId, key);
    listeners.set(listener, view ?? "raw");
    if (listeners.size === 1 || previous !== this.watchView(parsed.deviceId, key)) this.watchOp("watch", key);
    if (becameWatched) {
      const typedKey = asKey(key);
      for (const watchListener of [...this.watchListeners]) {
        try { watchListener(typedKey, true); } catch { /* ignore */ }
      }
    }
    const queue = this.workbench?.queueForSessionKey(key);
    if (queue) listener({ type: "queue", queue });
    const telemetry = this.telemetries.get(key);
    if (telemetry) listener({ type: "telemetry", key: asKey(key), telemetry });
    const suggestion = this.suggestionProvider?.(asKey(key));
    if (suggestion && suggestion.text) {
      listener({
        type: "suggestion",
        key: asKey(key),
        text: suggestion.text,
        ...(suggestion.id ? { id: suggestion.id } : {}),
        ...(suggestion.turnId ? { turnId: suggestion.turnId } : {}),
        ...(suggestion.source ? { source: suggestion.source } : {}),
      });
    }
    return () => {
      const current = this.watchers.get(key);
      const mode = this.watchView(parsed.deviceId, key);
      if (!current?.delete(listener)) return;
      if (current.size) {
        if (mode !== this.watchView(parsed.deviceId, key)) this.watchOp("watch", key);
        return;
      }
      this.watchers.delete(key);
      this.tailRefreshAt.delete(key);
      this.conversation.stop(key);
      this.watchOp("unwatch", key);
      const typedKey = asKey(key);
      for (const watchListener of [...this.watchListeners]) {
        try { watchListener(typedKey, false); } catch { /* ignore */ }
      }
    };
  }

  private watchView(deviceId: string, key: string): CliOpArgs["watch"]["view"] {
    if (!this.hasFeature(deviceId, "conversation")) return;
    const modes = new Set(this.watchers.get(key)?.values());
    if (modes.has("conversation")) return modes.has("raw") ? "both" : "conversation";
  }

  private watchOp(op: "watch" | "unwatch", key: string) {
    const parsed = parseCliKey(key);
    if (!parsed || !this.caps.has(parsed.deviceId)) return;
    const epochFloor = op === "watch" ? this.itemEpoch(key) : 0;
    const view = op === "watch" ? this.watchView(parsed.deviceId, key) : undefined;
    void this.op("system", parsed.deviceId, key, op, { ref: parsed.ref, epochFloor: epochFloor || undefined, view }).catch(() => undefined);
  }

  private notify(key: string, message: ServerMessage) {
    const split = message.type === "items" && this.hasFeature(parseCliKey(key)?.deviceId ?? "", "conversation");
    for (const [listener, mode] of [...(this.watchers.get(key) ?? [])]) {
      if (split && (message.view ?? "raw") !== mode) continue;
      try { listener(message); } catch { /* one broken listener must not starve the others */ }
    }
  }

  // -------------------------------------------------------------------------
  // Reading state

  private viewOf(key: string): CliSessionView | null {
    const row = this.sessionRow(key);
    return row ? this.view(row) : null;
  }

  private view(row: Row): CliSessionView {
    const key = asKey(String(row.key)), deviceId = String(row.device_id);
    const view: CliSessionView = {
      key, deviceId,
      engine: row.engine as CliSessionView["engine"],
      nativeId: String(row.native_id),
      configDir: String(row.config_dir),
      cwd: String(row.cwd),
      title: String(row.title),
      state: row.state as CliSessionView["state"],
      lastActivityAt: Number(row.last_activity_at),
      hidden: row.hidden === 1,
      online: this.caps.has(deviceId),
    };
    const createdAt = row.created_at != null ? Number(row.created_at) : Number(row.first_seen_at);
    if (Number.isFinite(createdAt) && createdAt > 0) view.createdAt = createdAt;
    if (row.sort_order != null) {
      const sortOrder = Number(row.sort_order);
      if (Number.isFinite(sortOrder)) view.sortOrder = sortOrder;
    }
    if (row.git_branch !== null) view.gitBranch = String(row.git_branch);
    if (row.waiting_for !== null) view.waitingFor = String(row.waiting_for);
    if (row.live_in !== null) view.liveIn = row.live_in as CliSessionView["liveIn"];
    if (row.terminal !== null) view.terminal = String(row.terminal);
    if (row.model !== null) view.model = String(row.model);
    if (row.cli_version !== null) view.cliVersion = String(row.cli_version);
    if (row.account_id !== null && row.account_id !== undefined) view.accountId = String(row.account_id);
    const via = this.sendVia.get(key);
    if (via) view.sendVia = via;
    const effort = this.effectiveEffort(key);
    if (effort) view.effort = effort;
    const place = this.placement.get(key);
    if (place?.repoRoot) view.repoRoot = place.repoRoot;
    if (place?.forkOf) view.forkOf = place.forkOf;
    if (place?.sideOf) view.sideOf = place.sideOf;
    if (this.writerUnknown.has(key)) view.writerUnknown = true;
    if (this.archivedKeys.has(key)) view.archived = true;
    const context = this.contexts.get(key);
    if (context) view.context = { ...context };
    const telemetry = this.telemetries.get(key);
    if (telemetry) view.telemetry = { ...telemetry };
    const permissions = this.sessionPermissions.get(key);
    if (permissions) view.permissions = permissions;
    // Advertise only operations this live transport implements. Directory skills and
    // protocol-provided commands are fetched separately and may take several seconds.
    if (view.online && !view.hidden && !view.archived && view.state !== "stopped" && view.liveIn === "nexbot" && view.terminal) {
      const commands = [];
      if (this.canCompact(view)) commands.push({ name: "compact", description: "压缩上下文" });
      if (view.engine === "claude" && view.sendVia === "terminal" && this.hasFeature(deviceId, "models")) {
        commands.push({ name: "model", description: "切换模型" }, { name: "effort", description: "调整推理强度" });
      }
      if (commands.length) view.commands = commands;
    }
    return view;
  }

  private effectiveEffort(key: string): string | undefined {
    return this.sessionEfforts.get(key) ?? this.reportedEfforts.get(key);
  }

  private effortFromArgs(op: CliOp | string, raw: unknown, engine?: CliEngine): string | undefined {
    let args: unknown = raw;
    if (typeof raw === "string") {
      try { args = JSON.parse(raw); } catch { return undefined; }
    }
    if (!args || typeof args !== "object") return undefined;
    const record = args as { engine?: unknown; ref?: unknown; effort?: unknown; claudeSettings?: { effort?: unknown } };
    const resolvedEngine = engine
      ?? (isCliEngine(record.engine) ? record.engine : parseCliRef(record.ref)?.engine);
    const candidate = op === "send" ? record.claudeSettings?.effort : record.effort;
    if (typeof candidate !== "string" || !candidate) return undefined;
    return resolvedEngine && isCliEffort(resolvedEngine, candidate) ? candidate : undefined;
  }

  private permissionFromArgs(raw: unknown): CliPermissionMode | undefined {
    let args: unknown = raw;
    if (typeof raw === "string") {
      try { args = JSON.parse(raw); } catch { return undefined; }
    }
    if (!args || typeof args !== "object") return undefined;
    const mode = (args as { permissions?: unknown }).permissions;
    return mode === "auto" ? "ask" : CLI_PERMISSION_MODES.find((entry) => entry === mode);
  }

  private hydrateSessionSettings() {
    const rows = this.store.all(
      `SELECT op, session_key, args_json FROM cli_agent_ops
       WHERE (op IN ('start','continue') OR (op='send' AND args_json LIKE '%"claudeSettings"%'))
         AND status='succeeded' AND session_key IS NOT NULL
       ORDER BY coalesce(finished_at, created_at) ASC, rowid ASC`,
    );
    for (const row of rows) {
      const key = String(row.session_key);
      const op = String(row.op);
      if (op === "start" || op === "continue") {
        const mode = this.permissionFromArgs(row.args_json);
        if (mode) this.sessionPermissions.set(key, mode);
      }
      const effort = this.effortFromArgs(op, row.args_json, parseCliKey(key)?.engine);
      if (effort) this.sessionEfforts.set(key, effort);
    }
  }

  private recordSessionPermission(key: CliSessionKey, mode: CliPermissionMode) {
    const prev = this.sessionPermissions.get(key);
    this.sessionPermissions.set(key, mode);
    if (prev === mode) return;
    const view = this.viewOf(key);
    if (view) this.emitList({ upserts: [view], removes: [] });
  }

  private recordSessionEffort(key: CliSessionKey, effort: string) {
    const prev = this.effectiveEffort(key);
    this.sessionEfforts.set(key, effort);
    if (prev === effort) return;
    const view = this.viewOf(key);
    if (view) this.emitList({ upserts: [view], removes: [] });
  }

  /** Bound desktop devices belonging to the current workspace owner, with live capabilities when online
   * and wake metadata / cached capabilities when sleeping. */
  accountDesktopDevices() {
    const wakeableSet = this.wakeableDevicesProvider?.();
    return this.store.all(
      `SELECT id,name,platform FROM devices WHERE workspace_id=? AND owner_user_id=? AND status='bound'
       AND platform IN ('windows','macos','linux') ORDER BY created_at,id`,
      this.store.workspace, this.store.owner,
    ).map((row) => {
      const id = String(row.id);
      const capability = this.caps.get(id);
      const info = this.wakeInfoProvider?.(id);
      const wakeable = info ? info.wakeable : Boolean(wakeableSet?.has(id));
      const cachedCapability = !capability && wakeable ? this.lastCaps.get(id) : undefined;
      return {
        id,
        name: String(row.name),
        platform: String(row.platform),
        capability,
        ...(wakeable ? { wakeable: true } : {}),
        ...(info ? { wakeState: info.wakeState, ...(info.wakeError ? { wakeError: info.wakeError } : {}) } : {}),
        ...(cachedCapability ? { cachedCapability } : {}),
      };
    });
  }

  /** A cross-device launch must never rely on a previous connection's sessions or cached capabilities. */
  sessionOpenDevices(sourceId: string) {
    if (!this.sessionsSynced.has(sourceId)) throw new CliOpError("busy", "当前电脑的会话尚未同步，请稍后再试");
    return this.accountDesktopDevices();
  }

  private listDevices(sessionRows = this.store.all(
    "SELECT device_id FROM cli_agent_sessions ORDER BY last_activity_at DESC,key LIMIT ?", CLI_LIMITS.listSessions,
  )): CliDeviceView[] {
    const wakeable = this.wakeableDevicesProvider?.() ?? new Set<string>();
    const ids = new Set([...this.caps.keys(), ...wakeable, ...sessionRows.map((row) => String(row.device_id))]);
    return this.store.all("SELECT id,name FROM devices WHERE status!='revoked' AND platform!='android' ORDER BY created_at,id")
      .filter((row) => ids.has(String(row.id)))
      .map((row) => {
        const id = String(row.id), live = this.caps.get(id);
        const supportsAccounts = live ? hasCliFeature(live, "accounts") : false;
        const accounts = supportsAccounts ? this.loadAccounts(id) : [];
        return { id, name: String(row.name), online: !!live, ...(!live && wakeable.has(id) ? { wakeable: true } : {}), cliAgents: live ?? this.lastCaps.get(id) ?? null, ...(accounts.length ? { accounts } : {}) };
      });
  }

  private loadAccounts(deviceId: string): CliAccountView[] {
    const rows = this.store.all(
      "SELECT * FROM cli_agent_accounts WHERE device_id=? ORDER BY engine, is_default DESC, built_in DESC, lower(name)",
      deviceId,
    );
    return rows.map((row) => {
      let weekly: CliAccountWeeklyWindow[] | undefined;
      if (typeof row.quota_json === "string" && row.quota_json) {
        try {
          const parsed = JSON.parse(row.quota_json);
          if (Array.isArray(parsed)) {
            const valid = parsed.map(parseCliAccountWeeklyWindow).filter((w): w is CliAccountWeeklyWindow => w !== null);
            if (valid.length) weekly = valid;
          }
        } catch { /* ignore malformed cached quota */ }
      }
      let api: CliAccountApi | undefined;
      if (typeof row.api_json === "string" && row.api_json) {
        try {
          api = parseCliAccountApi(JSON.parse(row.api_json)) ?? undefined;
        } catch { /* ignore malformed cached api metadata */ }
      }
      const agyPool = this.accountPools.get(deviceId)?.get(String(row.account_id));
      return {
        id: String(row.account_id),
        deviceId,
        engine: row.engine as CliAccountEngine,
        name: String(row.name),
        builtIn: row.built_in === 1,
        isDefault: row.is_default === 1,
        sharedHome: row.shared_home === 1,
        continuationKey: String(row.continuation_key),
        dirLabel: String(row.dir_label ?? ""),
        status: row.status as CliAccountView["status"],
        ...(row.status_detail !== null && row.status_detail !== undefined ? { statusDetail: String(row.status_detail) } : {}),
        ...(weekly ? { weekly } : {}),
        ...(api ? { api } : {}),
        ...(agyPool ? { agyPool } : {}),
        ...(row.team === 1 ? { team: true } : {}),
      };
    });
  }

  private onAccountsMessage(deviceId: string, accounts: readonly CliAccountView[]) {
    const ts = now();
    const stamped = accounts.map((acc) => ({ ...acc, deviceId }));
    const pools = new Map<string, CliAgyPool>();
    for (const acc of stamped) if (acc.agyPool) pools.set(acc.id, acc.agyPool);
    this.accountPools.set(deviceId, pools);
    this.store.transaction(() => {
      this.store.run("DELETE FROM cli_agent_accounts WHERE device_id=?", deviceId);
      for (const acc of stamped) {
        this.store.insert("cli_agent_accounts", {
          device_id: deviceId,
          account_id: acc.id,
          engine: acc.engine,
          name: acc.name,
          built_in: acc.builtIn ? 1 : 0,
          is_default: acc.isDefault ? 1 : 0,
          shared_home: acc.sharedHome ? 1 : 0,
          continuation_key: acc.continuationKey,
          dir_label: acc.dirLabel ?? "",
          status: acc.status,
          status_detail: acc.statusDetail ?? null,
          quota_json: acc.weekly?.length ? JSON.stringify(acc.weekly) : null,
          api_json: acc.api ? JSON.stringify(acc.api) : null,
          team: acc.team ? 1 : 0,
          updated_at: ts,
        });
      }
    });
    const message: ServerMessage = { type: "cli.accounts", deviceId, accounts: stamped };
    for (const listener of [...this.accountListeners]) {
      try { listener(message); } catch { /* ignore a broken listener */ }
    }
    this.emitList({ upserts: [], removes: [], devices: this.listDevices() });
  }

  private onAuthMessage(deviceId: string, rawFlow: CliAuthFlowView) {
    const flow: CliAuthFlowView = { ...rawFlow, deviceId };
    const mapKey = `${deviceId}\0${flow.flowId}`;
    const existing = this.activeAuthFlows.get(mapKey);
    if (existing) {
      if (flow.updatedAt < existing.updatedAt) return;
      const existingTerminal = existing.phase === "succeeded" || existing.phase === "failed" || existing.phase === "cancelled";
      const nextTerminal = flow.phase === "succeeded" || flow.phase === "failed" || flow.phase === "cancelled";
      if (existingTerminal && !nextTerminal && flow.accountId === existing.accountId && flow.updatedAt === existing.updatedAt) return;
      if (existingTerminal && !nextTerminal && flow.phase !== "starting") return;
    }
    this.activeAuthFlows.set(mapKey, flow);
    if (flow.phase === "succeeded" || flow.phase === "failed" || flow.phase === "cancelled") {
      // Keep terminal flow briefly so polling clients can observe it, then prune.
      const timer = setTimeout(() => {
        if (this.activeAuthFlows.get(mapKey) === flow) this.activeAuthFlows.delete(mapKey);
      }, 60_000);
      timer.unref?.();
    }
    const message: ServerMessage = { type: "cli.auth", flow };
    for (const listener of [...this.authListeners]) {
      try { listener(message); } catch { /* ignore a broken listener */ }
    }
  }

  private failDeviceAuthFlows(deviceId: string, error: string) {
    const prefix = `${deviceId}\0`;
    const ts = now();
    for (const [key, flow] of [...this.activeAuthFlows.entries()]) {
      if (!key.startsWith(prefix)) continue;
      if (flow.phase === "succeeded" || flow.phase === "failed" || flow.phase === "cancelled") continue;
      this.onAuthMessage(deviceId, { ...flow, phase: "failed", error, errorCode: "failed", updatedAt: ts });
    }
  }

  private foldedKeys(): Set<string> {
    return this.workbench?.foldedSessionKeys?.() ?? new Set<string>();
  }

  holdHandoffStart(deviceId: string, engine: CliEngine, cwd: string): { release: (committedKey?: string) => void } {
    const token = id();
    const existingKeys = new Set(
      this.store.all("SELECT key FROM cli_agent_sessions WHERE device_id=? AND engine=?", deviceId, engine).map((r) => String(r.key)),
    );
    this.heldStarts.set(token, { deviceId, engine, cwd, existingKeys, buffered: new Map() });
    return {
      release: (committedKey?: string) => {
        const entry = this.heldStarts.get(token);
        if (!entry) return;
        this.heldStarts.delete(token);
        if (committedKey) {
          entry.buffered.delete(committedKey);
          for (const other of this.heldStarts.values()) {
            other.buffered.delete(committedKey);
            other.existingKeys.add(committedKey);
          }
        }
        const remaining = [...entry.buffered.values()];
        if (remaining.length) this.emitList({ upserts: remaining, removes: [] });
      },
    };
  }

  emitSessionDelta(upsertKeys: readonly string[], removeKeys: readonly string[]) {
    for (const key of upsertKeys) {
      for (const h of this.heldStarts.values()) {
        h.buffered.delete(key);
        h.existingKeys.add(key);
      }
    }
    const upserts = upsertKeys.map((key) => this.viewOf(key)).filter((view): view is CliSessionView => view !== null);
    const removes = removeKeys.map(asKey);
    // Bypass unrelated concurrent holds so a committed handoff replacement is never swallowed.
    if (upserts.length || removes.length) this.emitList({ upserts, removes }, true);
    this.refreshSummary();
  }

  private logicalDirectorySessions(): CliSessionView[] {
    const rows = this.store.all(
      `SELECT * FROM cli_agent_sessions
       WHERE key NOT IN (
         SELECT s.session_key FROM cli_agent_workbench_segments s
         JOIN cli_agent_workbench w ON w.id = s.workbench_id
         WHERE w.deleted_at IS NULL AND w.session_key IS NOT NULL AND s.session_key != w.session_key
       )
       AND key NOT IN (
         SELECT session_key FROM cli_agent_abandoned_starts WHERE session_key IS NOT NULL
       )
       ORDER BY last_activity_at DESC,key LIMIT ?`,
      CLI_LIMITS.listSessions,
    );
    const heldBuffered = new Set<string>();
    for (const h of this.heldStarts.values()) {
      for (const k of h.buffered.keys()) heldBuffered.add(k);
    }
    return rows.filter((row) => !heldBuffered.has(String(row.key))).map((row) => this.view(row));
  }

  list(): { devices: CliDeviceView[]; sessions: CliSessionView[] } {
    const allDeviceRows = this.store.all("SELECT DISTINCT device_id FROM cli_agent_sessions");
    return {
      devices: this.listDevices(allDeviceRows),
      sessions: markMobileRoots(this.store, this.logicalDirectorySessions()),
    };
  }

  /** A batch lookup for the small set of sessions in the activity snapshot. */
  sessionsByKey(keys: string[]): CliSessionView[] {
    const rows = this.store.all("SELECT * FROM cli_agent_sessions WHERE key IN (SELECT value FROM json_each(?))", JSON.stringify(keys));
    return rows.map(row => this.view(row));
  }

  startingSessions(keys: string[]) {
    const paths = new Map(this.store.all(`SELECT session_key,cwd FROM cli_agent_workbench
      WHERE deleted_at IS NULL AND session_key IN (SELECT value FROM json_each(?))`, JSON.stringify(keys))
      .map(row => [String(row.session_key), row.cwd]));
    const waiting = new Set<string>(this.requests(undefined, { includeHidden: true }).map(r => r.key));
    return keys.flatMap((key): CliSessionView[] => {
      const parsed = parseCliKey(key);
      const cwd = this.startedCwds.get(key) ?? paths.get(key);
      if (!parsed || typeof cwd !== "string") return [];
      return [{
        key: asKey(key), deviceId: parsed.deviceId, engine: parsed.engine, nativeId: parsed.nativeId, configDir: "", cwd, title: "",
        state: waiting.has(key) ? "waiting" : "idle", online: this.isDeviceOnline(parsed.deviceId), hidden: false, lastActivityAt: 0,
      }];
    });
  }

  /** A session that was started but is not listed yet, with whatever its CLI asks first. Undefined once it is listed. */
  startingSession(key: string): CliSessionView | undefined {
    const parsed = parseCliKey(key);
    if (!parsed || this.session(key)) return;
    // The queue made for it keeps the folder across a Core restart.
    const cwd = this.startedCwds.get(key) ?? this.store.get("SELECT cwd FROM cli_agent_workbench WHERE session_key=? AND deleted_at IS NULL", key)?.cwd;
    if (typeof cwd !== "string") return;
    return {
      key: asKey(key), deviceId: parsed.deviceId, engine: parsed.engine, nativeId: parsed.nativeId, configDir: "", cwd, title: "",
      state: this.requests(key, { includeHidden: true }).length ? "waiting" : "idle", online: this.isDeviceOnline(parsed.deviceId), hidden: false, lastActivityAt: now(),
    };
  }

  mobileRoots(keys: string[]) {
    return new Set(markMobileRoots(this.store, this.sessionsByKey(keys)).filter(s => s.mobileNotify).map(s => s.key));
  }

  /** Visible, non-archived sessions without the extra device metadata query. */
  visibleSessions(): CliSessionView[] {
    const rows = this.store.all("SELECT * FROM cli_agent_sessions WHERE hidden=0 ORDER BY last_activity_at DESC,key LIMIT ?", CLI_LIMITS.listSessions);
    return rows.map((row) => this.view(row)).filter((session) => !session.archived);
  }

  /** Non-hidden, non-archived sessions within the exact same truncated logical directory scope as `list()`. */
  directoryVisibleSessions(includeChildren = true): CliSessionView[] {
    const sessions = this.logicalDirectorySessions().filter((session) => !session.hidden && !session.archived);
    if (includeChildren) return sessions;
    const childKeys = new Set(this.store.all(
      `SELECT session_key FROM cli_agent_workbench
       WHERE session_key IS NOT NULL AND (parent_id IS NOT NULL OR kind IN ('fork','side','worker'))
       UNION SELECT session_key FROM cli_team_workers WHERE session_key IS NOT NULL`,
    ).map((row) => String(row.session_key)));
    return sessions.filter((session) => !session.forkOf && !session.sideOf && !childKeys.has(session.key));
  }

  /** Whether any client is currently subscribed to live updates for `key`. */
  isWatched(key: string): boolean {
    return (this.watchers.get(key)?.size ?? 0) > 0;
  }

  /** Session keys that currently have at least one active subscriber. */
  watchedKeys(): CliSessionKey[] {
    return [...this.watchers.keys()].map(asKey);
  }

  /** Pushes a next-step suggestion (or empty text to clear it) to subscribers of `key`. */
  publishSuggestion(
    key: CliSessionKey,
    text: string,
    options?: { id?: string; turnId?: string; source?: CliSuggestionSource },
  ): void {
    if (this.closed) return;
    this.notify(key, {
      type: "suggestion",
      key,
      text,
      ...(options?.id ? { id: options.id } : {}),
      ...(options?.turnId ? { turnId: options.turnId } : {}),
      ...(options?.source ? { source: options.source } : {}),
    });
  }

  /** Observes native prompt suggestions pushed by connected devices (e.g. Codex daemon). */
  onDeviceSuggestion(listener: (key: CliSessionKey, text: string, turnId?: string) => void): () => void {
    this.deviceSuggestionListeners.add(listener);
    return () => { this.deviceSuggestionListeners.delete(listener); };
  }

  /** Observes every send/steer op reaching the hub with its actor and session key. */
  onSend(listener: (actor: string, key: CliSessionKey) => void): () => void {
    this.sendListeners.add(listener);
    return () => { this.sendListeners.delete(listener); };
  }

  /** Fires when a session gains its first watcher or loses its last watcher. */
  onWatchChange(listener: (key: CliSessionKey, watched: boolean) => void): () => void {
    this.watchListeners.add(listener);
    return () => { this.watchListeners.delete(listener); };
  }

  session(key: string): CliSessionView | null {
    return parseCliKey(key) ? this.viewOf(key) : null;
  }

  /** Persist user-defined sort scores in one transaction and broadcast a single list delta. */
  reorder(orders: ReadonlyArray<{ key: string; sortOrder: number | null }>): number {
    const updated: CliSessionView[] = [];
    const seen = new Set<string>();
    this.store.transaction(() => {
      for (const { key, sortOrder } of orders) {
        if (!parseCliKey(key) || seen.has(key)) continue;
        seen.add(key);
        const changes = Number(this.store.run("UPDATE cli_agent_sessions SET sort_order=? WHERE key=?", sortOrder, key).changes);
        if (!changes) continue;
        const view = this.viewOf(key);
        if (view) updated.push(view);
      }
    });
    if (updated.length) this.emitList({ upserts: updated, removes: [] });
    return updated.length;
  }

  hide(key: string, hidden: boolean): boolean {
    if (!parseCliKey(key)) return false;
    const changes = Number(this.store.run("UPDATE cli_agent_sessions SET hidden=? WHERE key=?", hidden ? 1 : 0, key).changes);
    if (!changes) return false;
    const view = this.viewOf(key);
    if (view) this.emitList({ upserts: [view], removes: [] });
    this.refreshSummary();
    return true;
  }

  /** Flip `hidden` for multiple sessions in one batch and broadcast a single list delta. */
  hideMany(keys: readonly string[], hidden: boolean): string[] {
    const unique = [...new Set(keys)].filter((key) => parseCliKey(key));
    if (!unique.length) return [];
    const updated: CliSessionView[] = [];
    const value = hidden ? 1 : 0;
    for (const key of unique) {
      const changes = Number(this.store.run("UPDATE cli_agent_sessions SET hidden=? WHERE key=?", value, key).changes);
      if (!changes) continue;
      const view = this.viewOf(key);
      if (view) updated.push(view);
    }
    if (updated.length) {
      this.emitList({ upserts: updated, removes: [] });
      this.refreshSummary();
    }
    return updated.map((view) => view.key);
  }

  private loadAutomationPaused(): boolean {
    const row = this.store.get("SELECT settings_json FROM cli_agent_supervision WHERE scope=?", AUTOMATION_PAUSE_SCOPE);
    if (!row) return false;
    try {
      return (JSON.parse(String(row.settings_json)) as { paused?: unknown }).paused === true;
    } catch {
      return false;
    }
  }

  /** Workspace-wide kill switch for Bot dispatches, Team deliveries and automatic supervision. */
  automationPaused(): boolean {
    return this.paused;
  }

  /** Toggles the workspace-wide automation pause switch (human-only), persists it, audits it and pushes the update. */
  setAutomationPaused(actor: string, paused: boolean): boolean {
    if (!isHumanSendActor(actor)) {
      throw new CliOpError("invalid", "只有用户本人可以切换全部暂停");
    }
    const ts = now();
    this.store.run(
      "INSERT INTO cli_agent_supervision(scope,settings_json,updated_at) VALUES(?,?,?) ON CONFLICT(scope) DO UPDATE SET settings_json=excluded.settings_json,updated_at=excluded.updated_at",
      AUTOMATION_PAUSE_SCOPE,
      JSON.stringify({ paused }),
      ts,
    );
    this.store.audit(paused ? "cli.pause" : "cli.resume", "cli_agents", this.store.workspace, { sessionId: actor, paused });
    const prev = this.paused;
    this.paused = paused;
    this.refreshSummary();
    if (prev !== paused) {
      for (const listener of [...this.automationPauseListeners]) {
        try { listener(paused); } catch { /* ignore a broken listener */ }
      }
    }
    return this.paused;
  }

  onAutomationPauseChange(listener: (paused: boolean) => void): () => void {
    this.automationPauseListeners.add(listener);
    return () => { this.automationPauseListeners.delete(listener); };
  }

  /** Sessions waiting for the user or running, on devices that are online and
   * not hidden. Counts only: the sidebar badge needs nothing else. */
  summary(): { waiting: number; running: number; paused: boolean } {
    let waiting = 0, running = 0;
    // A session with a visible pending permission, question, or secret card is waiting for the user whatever state the file says.
    const { visible: asked, held } = this.pendingRequestKeys();
    const folded = this.foldedKeys();
    for (const row of this.store.all("SELECT key,device_id,state FROM cli_agent_sessions WHERE hidden=0")) {
      const k = String(row.key);
      if (!this.caps.has(String(row.device_id)) || this.archivedKeys.has(k) || folded.has(k)) continue;
      if (asked.has(k) || (row.state === "waiting" && !held.has(k))) waiting++;
      else if (row.state === "running") running++;
    }
    return { waiting, running, paused: this.paused };
  }

  lastEngines(deviceId: string): string[] {
    return [...(this.lastCaps.get(deviceId)?.engines ?? [])];
  }

  /** Active CLI agent session counts and available engines per online device. */
  deviceWorkloads(): Map<string, { activeSessions: number; runningSessions: number; engines: string[] }> {
    const out = new Map<string, { activeSessions: number; runningSessions: number; engines: string[] }>();
    for (const [deviceId, cap] of this.caps) {
      out.set(deviceId, { activeSessions: 0, runningSessions: 0, engines: [...cap.engines] });
    }
    const asked = new Set(this.store.all("SELECT DISTINCT session_key FROM cli_agent_requests WHERE status='pending'").map((row) => String(row.session_key)));
    for (const card of this.secretRequestsProvider?.() ?? []) asked.add(card.key);
    const folded = this.foldedKeys();
    for (const row of this.store.all("SELECT key,device_id,state FROM cli_agent_sessions WHERE hidden=0")) {
      const k = String(row.key);
      const deviceId = String(row.device_id);
      const bucket = out.get(deviceId);
      if (!bucket || this.archivedKeys.has(k) || folded.has(k)) continue;
      if (row.state === "running" || row.state === "waiting" || asked.has(k)) {
        bucket.activeSessions++;
        if (row.state === "running" && !asked.has(k)) bucket.runningSessions++;
      }
    }
    return out;
  }

  /** `changed()` fires only when a count or pause state moves, so a busy session does not wake every client. */
  private refreshSummary() {
    if (this.closed) return;
    const next = this.summary();
    if (next.waiting === this.lastSummary.waiting && next.running === this.lastSummary.running && next.paused === this.lastSummary.paused) return;
    this.lastSummary = next;
    for (const listener of [...this.summaryListeners]) {
      try { listener(next); } catch { /* ignore a broken listener */ }
    }
    this.changed();
  }

  onList(listener: (delta: ListDelta) => void): () => void {
    this.listListeners.add(listener);
    return () => { this.listListeners.delete(listener); };
  }

  onSummary(listener: (summary: { waiting: number; running: number; paused: boolean }) => void): () => void {
    this.summaryListeners.add(listener);
    return () => { this.summaryListeners.delete(listener); };
  }

  summaryConnectionChanged(connectionId?: unknown) {
    const selected = this.store.get("SELECT connection_id FROM cli_summary_settings WHERE id=1")?.connection_id;
    if (selected && (connectionId === undefined || selected === connectionId))
      this.emitList({upserts:[], removes:[], summarySettingsChanged:true});
  }

  /** Pushes the current device aliases to every Agent-mode list subscriber. */
  deviceNamesChanged() {
    if (this.closed) return;
    this.emitList({ upserts: [], removes: [], devices: this.listDevices() });
  }

  private emitList(delta: ListDelta, bypassHold = false) {
    let upserts = delta.upserts;
    if (upserts.length) {
      const folded = this.foldedKeys();
      if (folded.size || (!bypassHold && this.heldStarts.size)) {
        const next: CliSessionView[] = [];
        for (const item of upserts) {
          if (folded.has(item.key)) continue;
          let held = false;
          if (!bypassHold) {
            for (const h of this.heldStarts.values()) {
              if (h.deviceId === item.deviceId && h.engine === item.engine && !h.existingKeys.has(item.key)) {
                h.buffered.set(item.key, item);
                held = true;
                break;
              }
            }
          }
          if (!held) next.push(item);
        }
        upserts = next;
      }
    }
    if (!upserts.length && !delta.removes.length && !delta.devices && !delta.summarySettingsChanged) return;
    const filtered: ListDelta = { ...delta, upserts: markMobileRoots(this.store, upserts) };
    for (const listener of [...this.listListeners]) {
      try { listener(filtered); } catch { /* ignore a broken listener */ }
    }
  }

  /** A device went online or offline: its sessions flip `online` and its row in the device list changes. */
  private emitDeviceDelta(deviceId: string) {
    const folded = this.foldedKeys();
    const upserts = this.store.all("SELECT * FROM cli_agent_sessions WHERE device_id=?", deviceId)
      .filter((row) => !folded.has(String(row.key)))
      .map((row) => this.view(row));
    this.emitList({ upserts, removes: [], devices: this.listDevices() });
  }

  // -------------------------------------------------------------------------
  // Terminal streams

  openStream(sink: StreamSink, key: string, req: string, cols: number, rows: number, observe: boolean) {
    const parsed = parseCliKey(key);
    if (!parsed) { sink.error("invalid", req); return; }
    if (!this.caps.has(parsed.deviceId)) { sink.error("device_offline", req); return; }
    // Allow read-only observation during sync, but gate writable terminal streams until synced (S1.05).
    if (!observe && this.isDeviceSyncing(parsed.deviceId)) { sink.error("busy", req); return; }
    let owned = 0;
    for (const entry of this.byBrowser.values()) if (entry.sink === sink) owned++;
    if (owned >= MAX_STREAMS_PER_SINK) { sink.error("busy", req); return; }
    const entry: StreamEntry = {
      browserSid: this.nextBrowserSid++, deviceSid: this.nextDeviceSid++, deviceId: parsed.deviceId, key, req, sink, observe,
      opened: false, forwarded: 0, credited: 0, queued: 0, openTimer: null,
    };
    // The device is the authority on whether the session has a terminal, so there is no precheck here.
    try {
      this.link.sendCli(parsed.deviceId, { type: "cli.term.open", sid: entry.deviceSid, ref: parsed.ref, cols, rows, observe });
    } catch { sink.error("device_offline", req); return; }
    this.byBrowser.set(entry.browserSid, entry);
    let perDevice = this.byDevice.get(parsed.deviceId);
    if (!perDevice) { perDevice = new Map(); this.byDevice.set(parsed.deviceId, perDevice); }
    perDevice.set(entry.deviceSid, entry);
    entry.openTimer = setTimeout(() => {
      if (!this.byBrowser.has(entry.browserSid) || entry.opened) return;
      this.removeEntry(entry);
      this.tryCloseOnDevice(entry);
      sink.error("unknown", req, "terminal open timed out");
    }, this.tuning.streamOpenMs);
    entry.openTimer.unref?.();
    if (!observe) this.store.audit("cli.term.control", "cli_session", key, { sessionId: sink.sessionId });
  }

  private owned(sink: StreamSink, sid: number): StreamEntry | undefined {
    const entry = this.byBrowser.get(sid);
    return entry && entry.sink === sink ? entry : undefined;
  }

  streamInput(sink: StreamSink, sid: number, payload: Uint8Array) {
    const entry = this.owned(sink, sid);
    if (!entry || !entry.opened) return;
    if (entry.observe) { sink.error("read_only", undefined, `sid ${sid}`); return; }
    if (this.isDeviceSyncing(entry.deviceId)) { sink.error("busy", undefined, `sid ${sid}`); return; }
    if (payload.length > FRAME_PAYLOAD_MAX) return;
    try { this.link.sendCliBinary(entry.deviceId, encodeTermFrame(TERM_INPUT, entry.deviceSid, payload)); } catch { this.linkFailed(entry); }
  }

  streamResize(sink: StreamSink, sid: number, cols: number, rows: number) {
    const entry = this.owned(sink, sid);
    if (!entry || !entry.opened || entry.observe) return;
    if (this.isDeviceSyncing(entry.deviceId)) { sink.error("busy", undefined, `sid ${sid}`); return; }
    try { this.link.sendCli(entry.deviceId, { type: "cli.term.resize", sid: entry.deviceSid, cols, rows }); } catch { this.linkFailed(entry); }
  }

  /** The browser acknowledges bytes it has drawn. Core forwards at most what it has delivered and not yet credited. */
  streamCredit(sink: StreamSink, sid: number, bytes: number) {
    const entry = this.owned(sink, sid);
    if (!entry) return;
    const allowed = Math.min(bytes, entry.forwarded - entry.credited);
    if (allowed <= 0) return;
    entry.credited += allowed;
    try { this.link.sendCli(entry.deviceId, { type: "cli.term.credit", sid: entry.deviceSid, bytes: allowed }); } catch { this.linkFailed(entry); }
  }

  /** The browser closes its own stream; nothing is echoed back. */
  streamClose(sink: StreamSink, sid: number) {
    const entry = this.owned(sink, sid);
    if (!entry) return;
    this.removeEntry(entry);
    this.tryCloseOnDevice(entry);
  }

  closeSink(sink: StreamSink) {
    for (const entry of [...this.byBrowser.values()]) {
      if (entry.sink !== sink) continue;
      this.removeEntry(entry);
      this.tryCloseOnDevice(entry);
    }
  }

  streamCount(): number {
    return this.byBrowser.size;
  }

  private linkFailed(entry: StreamEntry) {
    if (!this.byBrowser.has(entry.browserSid)) return;
    this.removeEntry(entry);
    entry.sink.closed(entry.browserSid, "device_offline");
  }

  private tryCloseOnDevice(entry: StreamEntry) {
    try { this.link.sendCli(entry.deviceId, { type: "cli.term.close", sid: entry.deviceSid }); } catch { /* the device is gone; its terminal side cleans itself up */ }
  }

  private removeEntry(entry: StreamEntry) {
    if (entry.openTimer) { clearTimeout(entry.openTimer); entry.openTimer = null; }
    this.byBrowser.delete(entry.browserSid);
    const perDevice = this.byDevice.get(entry.deviceId);
    perDevice?.delete(entry.deviceSid);
    if (perDevice && !perDevice.size) this.byDevice.delete(entry.deviceId);
  }
}

/** Error codes that make sense to show a user; anything else becomes `unknown`. */
export function errorCodeOf(error: unknown): CliErrorCode {
  if (error instanceof CliOpError) return error.code;
  const code = (error as { code?: unknown } | null)?.code;
  return typeof code === "string" && (CLI_ERROR_CODES as readonly string[]).includes(code) ? (code as CliErrorCode) : "unknown";
}
