import { randomUUID } from "node:crypto";
import { chmod, mkdir, mkdtemp, readFile, rename, rm, stat, writeFile } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import {
  CLI_LIMITS, CLI_MODEL_LIMITS, CLI_EFFORTS, SUMMARY_MAX, SKILL_LIMIT, skillCommandName, type SkillOption,
  cliRef, isCliEffort, parseDeviceCliMessage, resolveCliEffort, truncateUtf8,
  type CliErrorCode, type CliItem, type CliLaunchOptions, type CliModelCatalog,
  type CliOpArgs, type CliRequestResolvedBy, type CliRequestWire, type CliTeamDeviceConfig, type CliTeamStartMeta, type CliTurnReason, type DeviceCliMessage,
} from "../../../shared/cli-agents.ts";
import { downloadCliMedia } from "./attachment-download.ts";
import { CLI_IMAGE_PREFIX, mapCliImageLinks, videoExtensionForMime } from "../../../shared/cli-images.ts";
import {
  isInsideDir,
  isSafeAutoApproveNexCommand,
  sessionInstruction,
} from "./team-cli.ts";
import { execCli } from "../../procs.ts";
import { AgyAcp, AgyAcpError } from "./agy-acp.ts";
import { workerAccountRoot } from "./agy-pi-worker-space.ts";
import { agyWorkerDirectory, createAgyWorkerProfile, forgetAgyWorker, recordAgyWorker, removeAgyWorkerProfile } from "./agy-worker.ts";
import { ElicitationAnswerError, elicitationContent, elicitationFields, elicitationQuestions } from "./agy-elicitation.ts";
import {
  agyArray, agyDesktopWriters, agyJson, agyLastStep, agyModelId, agyProxyEnvironment, agyRecord, agyString, agyTranscript, agyTurnErrorSinceSync, agyWriters, deleteAgyConversation, isAgyId, scanAgyHistory, setAgyArchived,
  type AgyNativeSession, type AgyRecord, type AgyWriters,
} from "./agy-native.ts";
import { revisedUserText, type ReplacementControl } from "./regeneration.ts";
import { appendItemText, buildAssistantItem, buildNoticeItem, buildThinkingItem, buildToolItem, buildUserItem, clipUnits, updateToolItem, type LocalSession } from "./items.ts";
import { TranscriptReader, type ReaderPage } from "./reader.ts";
import { AccountConfigError, HOST_AUTH_STRIP_ENV_VARS, assignEnvVars, stripEnvVars } from "./accounts.ts";
import {
  AGY_MODELS_TIMEOUT_MS,
  AGY_UNIFIED_MARKER_FILE,
  agyIsolationEnv,
  readAgyTokenFile,
  remainingTimeoutMs,
  removeDirBestEffort,
  sameAgyDirIdentity,
  withAgyIsolatedHome,
  type AgyVerifiedDirIdentity,
} from "./agy-profile.ts";
import { normalizeFsKey } from "./codex-shadow-home.ts";
import { allocateOverlaySeq, overlayPage } from "./session-ledger.ts";
import type { StdioProxyClient } from "./stdio-proxy.ts";
import { agyPoolSessionId, type AgyPoolSessionProxy } from "./agy-pool.ts";
import type { StdioProxyProcSummary } from "./stdio-proxy-protocol.ts";
import {
  evaluateMemoryPressure,
  resolveMemoryPressureConfig,
  sampleHostMemory,
  selectPressureEvictionCandidates,
  type AgyEvictionCandidate,
  type AgyHostMemorySample,
  type AgyMemoryPressureLevel,
  type AgyMemoryPressureOptions,
  type AgyMemoryPressureThresholds,
  type AgyNormalizedMemorySample,
  type AgyResolvedMemoryPressureConfig,
} from "./agy-memory-pressure.ts";

export type {
  AgyHostMemorySample,
  AgyMemoryPressureLevel,
  AgyMemoryPressureOptions,
  AgyMemoryPressureThresholds,
  AgyNormalizedMemorySample,
};

/** Normal AGY sessions stay warm for 60 min so follow-up sends stay on the fast ACP path instead of cold-resuming. */
export const AGY_IDLE_MS = 60 * 60_000;
/** Collaboration workers wait for the lead's next message (review fixes, rechecks); a cold resume costs a backend boot. */
export const AGY_WORKER_IDLE_MS = 60 * 60_000;
/** Opening a conversation boots the backend, signs in and fetches models (≈3 s) before a resume loads the whole
 * trajectory; the 8 s default for ordinary requests timed out on a long worker session (2026-12-01). */
export const AGY_SESSION_OPEN_MS = 120_000;
const REQUEST_MS = 5 * 60_000;
const CANCEL_GRACE_MS = 6000;
// Keep an unsaved turn intact for cursor paging; release it on native settlement.
const MAX_RECENT_TURNS = 8;
const MODEL_TTL = 60_000;
const MODEL_DISK_TTL = 7 * 24 * 60 * 60_000;
const MODEL_CACHE_MAX_BYTES = 512 * 1024;
const EFFORT_SUFFIX = /-(low|medium|high|xhigh|max)$/;

export class AgyError extends Error {
  constructor(readonly code: CliErrorCode, message: string) { super(message); }
}

export interface AgyAccountTarget {
  readonly dir: string;
  readonly builtIn: boolean;
  readonly accountId?: string;
  readonly usesPool?: boolean;
}

interface AgyOptions {
  dir: string;
  /** Device data directory, separate from the AGY account directory. */
  dataDir?: string;
  /** Distinguish a re-created account from its predecessor at the same path. */
  workerProfiles?: () => readonly { dir: string; accountId: string; identity: string }[];
  desktopDir?: string;
  /** Optional JSON file persisting the last successful `agy models` catalog per account/dir. */
  modelCacheFile?: string;
  platform: NodeJS.Platform;
  env: NodeJS.ProcessEnv;
  writers?: typeof agyWriters;
  executable: () => Promise<string>;
  origin: () => string;
  changed: () => void;
  emit: (message: DeviceCliMessage) => unknown;
  /** Whether Core is linked and sync-ready to receive approval/question cards. Defaults to true. */
  linked?: () => boolean;
  now?: () => number;
  ended: (id: string, turn: number, reason: CliTurnReason, error?: string) => void;
  teamConfig?: () => CliTeamDeviceConfig;
  isWorker?: (sessionId: string) => boolean;
  teamEnv?: (sessionId: string, isWorker?: boolean) => Promise<Record<string, string>>;
  onTeamBound?: (pendingId: string, realId: string) => void;
  onStreamChunk?: (id: string, info: { model?: string; text: string; turnStartedAt?: number }) => void;
  onStreamDone?: (id: string, info: { model?: string }) => void;
  verifyIsolatedDir?: (dir: string, accountId?: string) => Promise<AgyVerifiedDirIdentity | void>;
  assertCanConnectDir?: (dir: string) => void;
  /** Crash-recovery provenance hooks for owned AGY child processes (S2.07). */
  onProcessSpawned?: (pid: number) => void;
  onProcessExited?: (pid: number) => void;
  /** Optional detached STDIO-RPC proxy (or getter) so running AGY turns survive hot-updates. */
  stdioProxy?: StdioProxyClient | (() => StdioProxyClient | undefined);
  poolProxy?: (accountId: string, sessionId: string) => Promise<AgyPoolSessionProxy | undefined>;
  scopeEpoch?: () => number;
  /** Idle keepalive duration (ms) for normal AGY sessions. Defaults to `AGY_IDLE_MS` (60 min). */
  idleMs?: number;
  /** Idle keepalive duration (ms) for collaboration worker sessions. Defaults to `AGY_WORKER_IDLE_MS` (60 min). */
  workerIdleMs?: number;
  /** Optional host telemetry reader (e.g. DeviceNode's cached DeviceTelemetry) to reuse without extra OS probes. */
  hostMemory?: () => AgyHostMemorySample | null | undefined;
  /** Operational timings only. Never include a session ID, process arguments, or message text. */
  onLifecycle?: (event: string) => void;
  /** Low-overhead host memory pressure reclamation policy for idle sessions. Pass `false` to disable. */
  memoryPressure?: AgyMemoryPressureOptions | false;
}

interface Session {
  id: string;
  dir: string;
  /** Set only for sessions in a separate worker store, never for legacy workers. */
  readonly workerAccount?: string;
  workerProfile?: string;
  readonly builtIn?: boolean;
  readonly accountId?: string;
  readonly usesPool?: boolean;
  cwd: string;
  at: number;
  idleSince?: number;
  activityEpoch: number;
  inFlightOps: number;
  connecting: number;
  opening?: Promise<AgyAcp>;
  cancelled: boolean;
  reclaiming: boolean;
  evicting: boolean;
  settings: CliLaunchOptions;
  isWorker: boolean;
  title: string;
  model?: string;
  acp?: AgyAcp;
  commands?: SkillOption[];
  closing?: Promise<void>;
  idle?: NodeJS.Timeout;
  active?: Turn;
  tails: Turn[];
  allowed: Set<string>;
  version: number;
  count: number;
}

interface Turn {
  baseUnit: number;
  nextSlot: number;
  startedAt: number;
  endedAt?: number;
  waiting: number;
  stopping: boolean;
  cancelTimer?: NodeJS.Timeout;
  recoveryAttempted?: boolean;
  cancelled?: boolean;
  completed: boolean;
  error?: string;
  midTurnError?: string;
  version: number;
  items: CliItem[];
  calls: Map<string, Extract<CliItem, { kind: "tool" }>>;
  lastText?: Extract<CliItem, { kind: "assistant" | "thinking" }>;
  promptIds: number[];
}

interface Request {
  session: Session;
  nativeKey?: string;
  wire: CliRequestWire;
  timer: NodeJS.Timeout;
  cancel: unknown;
  answer: (args: CliOpArgs["answer"]) => unknown;
  replies: Array<(result: unknown) => Promise<void>>;
  announced: boolean;
}

function extractAgyError(value: unknown): string {
  if (typeof value === "string") return value;
  const rec = agyRecord(value);
  const base = agyString(rec.message) || agyString(rec.error) || agyString(rec.details);
  const data = typeof rec.data === "string"
    ? rec.data
    : agyString(agyRecord(rec.data).message) || agyString(agyRecord(rec.data).details);
  if (data && !base.includes(data)) return base ? `${base}: ${data}` : data;
  return base;
}

export function safeError(error: unknown): string {
  const message = error instanceof Error ? error.message : extractAgyError(error);
  if (/账号池令牌已失效|账号池额度已用尽|账号池无法连接|账号池未接入/.test(message)) return message;
  if ((error instanceof AgyAcpError && error.rpcCode === -32000 && /auth/i.test(message)) || /sign.?in|authenticat|logged in|invalid_grant|oauth/i.test(message)) {
    return "请先在该电脑运行 agy 登录 Google";
  }
  // Strip sign-in/request URLs and inline credentials without discarding quota/reset diagnostics.
  const sanitized = message
    .replace(/https?:\/\/\S+/gi, "")
    .replace(/\b(?:access_token|refresh_token|id_token|token|key|secret)=[^\s&;]+/gi, "")
    .replace(/\bauthorization:\s*\S+(?:\s+\S+)?/gi, "")
    .replace(/\s+/g, " ")
    .trim();
  return clipUnits(sanitized, CLI_LIMITS.turnError) || "Antigravity CLI 请求失败";
}

function operationError(error: unknown): AgyError {
  if (error instanceof AgyError) return error;
  if (error instanceof AgyAcpError && error.rpcCode === -32002) return new AgyError("not_found", "Antigravity CLI 找不到原会话");
  return new AgyError("invalid", safeError(error));
}

function agyModelSlug(value: string): string {
  return value.toLowerCase().replace(/[^a-z0-9]+/g, "-").replace(/^-+|-+$/g, "");
}

export function modelsFromOutput(output: string, configured: string, configuredEffort: string): CliModelCatalog {
  const models = new Map<string, CliModelCatalog["models"][number]>();
  const configuredTrimmed = configured.trim();
  const configuredSlug = configuredTrimmed ? agyModelSlug(configuredTrimmed) : "";
  let current: string | undefined;
  let currentEffort: string | undefined;
  let exactMatch = false;
  for (const line of output.split(/\r?\n/)) {
    const [raw, label] = line.trim().split(/\t+/);
    const id = agyModelId(raw);
    if (!id || !label) continue;
    const variant = EFFORT_SUFFIX.exec(id)?.[1];
    const base = variant ? id.slice(0, -(variant.length + 1)) : id;
    const model = models.get(base) ?? { id: base, label: clipUnits(label.replace(/\s+\([^)]*\)$/, ""), CLI_MODEL_LIMITS.label) || base, efforts: [] };
    if (variant && !model.efforts?.includes(variant)) model.efforts?.push(variant);
    models.set(base, model);
    if (configuredTrimmed) {
      if (configuredTrimmed === id || configuredTrimmed === label || configuredSlug === id || configuredSlug === agyModelSlug(label)) {
        current = base;
        currentEffort = variant;
        exactMatch = true;
      } else if (!exactMatch && (configuredTrimmed === base || configuredSlug === base)) {
        current = base;
      }
    }
  }
  const rows = [...models.values()].slice(0, CLI_MODEL_LIMITS.models);
  for (const row of rows) row.efforts = CLI_EFFORTS.agy.filter((effort) => row.efforts?.includes(effort));
  if (!currentEffort && configuredTrimmed) {
    const paren = /\((low|medium|high|xhigh|max)\)\s*$/i.exec(configuredTrimmed)?.[1]?.toLowerCase();
    if (paren && isCliEffort("agy", paren)) currentEffort = paren;
  }
  if (isCliEffort("agy", configuredEffort)) currentEffort = configuredEffort;
  return { models: rows, ...(current ? { current } : {}), ...(currentEffort ? { currentEffort } : {}) };
}

function parseCachedModelCatalog(raw: unknown): CliModelCatalog | null {
  const obj = agyRecord(raw);
  const rawModels = agyArray(obj.models);
  const models: CliModelCatalog["models"] = [];
  for (const item of rawModels) {
    if (models.length >= CLI_MODEL_LIMITS.models) break;
    const row = agyRecord(item);
    const id = agyModelId(row.id);
    const label = clipUnits(agyString(row.label), CLI_MODEL_LIMITS.label);
    if (!id || !label) continue;
    const efforts = agyArray(row.efforts)
      .filter((effort): effort is string => typeof effort === "string" && isCliEffort("agy", effort));
    models.push({
      id,
      label,
      ...(efforts.length ? { efforts: CLI_EFFORTS.agy.filter((effort) => efforts.includes(effort)) } : { efforts: [] }),
    });
  }
  if (!models.length) return null;
  const current = agyModelId(obj.current);
  const rawEffort = agyString(obj.currentEffort);
  const currentEffort = isCliEffort("agy", rawEffort) ? rawEffort : undefined;
  return { models, ...(current ? { current } : {}), ...(currentEffort ? { currentEffort } : {}) };
}

function chosenConfig(response: AgyRecord, id: string, category: string): AgyRecord {
  return agyArray(response.configOptions).map(agyRecord).find((option) => option.id === id || option.category === category) ?? {};
}

export function agyOptionValues(options: unknown): string[] {
  const out: string[] = [];
  const visit = (entries: unknown) => {
    for (const entry of agyArray(entries)) {
      if (typeof entry === "string") {
        if (entry) out.push(entry);
        continue;
      }
      const record = agyRecord(entry);
      const value = agyString(record.value);
      if (value) out.push(value);
      if (Array.isArray(record.options)) visit(record.options);
    }
  };
  visit(options);
  return out;
}

function nativeModel(response: AgyRecord): string | undefined {
  const config = chosenConfig(response, "model", "model");
  return agyModelId(config.currentValue ?? agyRecord(response.models).currentModelId);
}

export function modelsFromSessionResponse(response: AgyRecord): CliModelCatalog {
  const thoughtOption = chosenConfig(response, "thought_level", "thought_level");
  const thoughtLevels = CLI_EFFORTS.agy.filter((level) => agyOptionValues(thoughtOption.options).includes(level));
  const models = new Map<string, CliModelCatalog["models"][number]>();
  const addOption = (rawId: unknown, rawLabel: unknown) => {
    const id = agyModelId(rawId);
    if (!id) return;
    const variant = EFFORT_SUFFIX.exec(id)?.[1];
    const base = variant ? id.slice(0, -(variant.length + 1)) : id;
    const rawText = agyString(rawLabel) || base;
    const label = clipUnits(rawText.replace(/\s+\([^)]*\)$/, ""), CLI_MODEL_LIMITS.label) || base;
    const row = models.get(base) ?? { id: base, label, efforts: [...thoughtLevels] };
    if (variant && isCliEffort("agy", variant) && !row.efforts?.includes(variant)) row.efforts?.push(variant);
    models.set(base, row);
  };
  const visit = (entries: unknown) => {
    for (const entry of agyArray(entries)) {
      if (typeof entry === "string") {
        addOption(entry, entry);
        continue;
      }
      const rec = agyRecord(entry);
      if (rec.value !== undefined) addOption(rec.value, rec.name ?? rec.label ?? rec.value);
      if (rec.modelId !== undefined) addOption(rec.modelId, rec.name ?? rec.label ?? rec.modelId);
      if (Array.isArray(rec.options)) visit(rec.options);
    }
  };
  const modelConfig = chosenConfig(response, "model", "model");
  visit(modelConfig.options);
  visit(agyRecord(response.models).availableModels);
  const rows = [...models.values()].slice(0, CLI_MODEL_LIMITS.models);
  for (const row of rows) row.efforts = CLI_EFFORTS.agy.filter((effort) => row.efforts?.includes(effort));
  const currentRaw = nativeModel(response);
  const currentVariant = currentRaw ? EFFORT_SUFFIX.exec(currentRaw)?.[1] : undefined;
  const current = currentRaw && currentVariant ? currentRaw.slice(0, -(currentVariant.length + 1)) : currentRaw;
  const rawThought = agyString(thoughtOption.currentValue);
  const currentEffort = isCliEffort("agy", rawThought)
    ? rawThought
    : (currentVariant && isCliEffort("agy", currentVariant) ? currentVariant : undefined);
  return {
    models: rows,
    ...(current ? { current } : {}),
    ...(currentEffort ? { currentEffort } : {}),
  };
}

/** Resolve only signed NexAgent media from the bound Core. Never put their ticket in AGY's transcript. */
async function promptContent(text: string, origin: string, acceptsImages: boolean): Promise<{ text: string; prompt: AgyRecord[] }> {
  const media = new Map<string, URL>();
  const boundOrigin = URL.canParse(origin) ? new URL(origin).origin : "";
  const clean = mapCliImageLinks(text, (id, original) => {
    const url = URL.canParse(original) ? new URL(original) : null;
    if (url?.origin === boundOrigin && !url.username && !url.password && url.searchParams.has("ticket")) media.set(id, url);
    return CLI_IMAGE_PREFIX + id;
  });
  if (media.size > 5) throw new AgyError("too_large", "最多添加 5 张图片");
  const videoPaths: string[] = [];
  const attachments: AgyRecord[] = [];
  for (const [id, url] of media.entries()) {
    const { bytes, mimeType, isVideo } = await downloadCliMedia(url).catch(() => {
      throw new AgyError("invalid", "Antigravity CLI 无法读取媒体文件，请重新上传");
    });
    if (!isVideo && !acceptsImages) throw new AgyError("invalid", "当前 Antigravity CLI 模型不支持图片");
    if (isVideo) {
      const dir = path.join(os.tmpdir(), "nexbot-attachments", "agy-videos");
      await mkdir(dir, { recursive: true });
      const target = path.join(dir, `${id}.${videoExtensionForMime(mimeType)}`);
      await writeFile(target, bytes, { mode: 0o600 });
      videoPaths.push(path.resolve(target));
    } else {
      attachments.push({ type: "image", mimeType, data: bytes.toString("base64") });
    }
  }
  const promptText = videoPaths.length ? `${clean}\n\n${videoPaths.map((p) => `附件视频：${p}`).join("\n")}` : clean;
  return { text: clean, prompt: [{ type: "text", text: promptText }, ...attachments] };
}

export class AgyRuntime {
  private enabled = false;
  private disposed = false;
  private readonly sessions = new Map<string, Session>();
  private native = new Map<string, AgyNativeSession>();
  private readonly processes = new Set<AgyAcp>();
  private readonly requests = new Map<string, Request>();
  /** Closures Core missed while disconnected; deduped by id and flushed on relink(). */
  private readonly unsent = new Map<string, CliRequestResolvedBy>();
  private writers: AgyWriters = { sessions: new Set(), unknown: true };
  private desktopWriters: AgyWriters = { sessions: new Set(), unknown: true };
  private writersAt = 0;
  private writersRefresh?: Promise<void>;
  private readonly catalogs = new Map<string, { until: number; tokenKey?: string; result: Promise<CliModelCatalog> }>();
  private readonly refreshingCatalogs = new Set<string>();
  private diskCacheWrite: Promise<void> = Promise.resolve();
  private readonly connectingDirs = new Map<string, number>();
  private readonly openingSessions = new Set<Session>();
  private extraDirs: string[] = [];
  private readonly workerAccounts = new Map<string, { dir: string; account: string; accountId?: string }>();
  private scans?: Promise<void>;
  private readonly scanErrors = new Map<string, unknown>();
  private readonly memoryConfig: AgyResolvedMemoryPressureConfig | null;
  private memoryMonitorTimer?: NodeJS.Timeout;
  private memoryMonitorDueAt = Number.POSITIVE_INFINITY;
  private memoryMonitorGeneration = 0;
  private memoryCheckInFlight?: Promise<string[]>;
  private reportedMemory?: AgyNormalizedMemorySample;
  private cachedFallbackMemory?: AgyNormalizedMemorySample;
  private lastEvictAt = Number.NEGATIVE_INFINITY;
  private reclaimingCount = 0;
  private recovery?: {
    proxy: StdioProxyClient;
    generation: number;
    epoch: number;
    listed: Promise<Map<string, Promise<void>>>;
  };

  constructor(private readonly options: AgyOptions) {
    this.memoryConfig = resolveMemoryPressureConfig(options.memoryPressure);
    this.setExtraDirs([]);
  }

  enable(): void { this.enabled = true; }

  setExtraDirs(dirs: string[]): void {
    this.extraDirs = dirs.filter((d) => d && d !== this.options.dir && d !== this.options.desktopDir);
    this.workerAccounts.clear();
    const { dataDir, platform, workerProfiles } = this.options;
    if (dataDir) {
      // Pool accounts can borrow the same login directory as the built-in
      // account. Register each history separately, including on cold start.
      const profiles = workerProfiles?.() ?? [this.options.dir, ...this.extraDirs].map(dir => ({
        dir, accountId: undefined, identity: undefined,
      }));
      for (const { dir: account, accountId, identity } of profiles) {
        const dir = workerAccountRoot(dataDir, "agy", account, platform, identity);
        this.workerAccounts.set(normalizeFsKey(dir, platform), { dir, account, accountId });
      }
    }
  }

  private workerDir(account: string, accountId?: string): string | undefined {
    const key = normalizeFsKey(account, this.options.platform);
    const matches = [...this.workerAccounts.values()].filter(profile =>
      normalizeFsKey(profile.account, this.options.platform) === key &&
      (!profile.accountId || !accountId || profile.accountId === accountId));
    return matches.length === 1 ? matches[0].dir : undefined;
  }

  workerAccountId(dir: string): string | undefined {
    return this.workerAccounts.get(normalizeFsKey(dir, this.options.platform))?.accountId;
  }

  /** Derive ownership exclusively from the configured account roots. */
  workerAccountDir(dir: string): string | undefined {
    return this.workerAccounts.get(normalizeFsKey(dir, this.options.platform))?.account;
  }

  private accountForHistory(dir: string): string | undefined {
    const { dataDir, platform } = this.options;
    const account = this.workerAccountDir(dir);
    if (!account && dataDir && isInsideDir(path.resolve(dataDir, "workers", "agy"), dir, platform)) {
      throw new AgyError("conflict", "无法确认 Antigravity 工人会话的原账号");
    }
    return account;
  }

  private async checkHistoryDir(dir: string) {
    const worker = this.accountForHistory(dir);
    if (worker && !await agyWorkerDirectory(this.options.dataDir!, dir)) {
      throw new AgyError("conflict", "Antigravity 工人会话目录不可用");
    }
    return worker;
  }

  private mutationDir(id: string, requested: string): string {
    const discovered = this.sessionDir(id);
    if (this.accountForHistory(discovered)) return discovered;
    return requested || discovered;
  }

  /**
   * Accepts a host memory sample from existing telemetry (e.g. `DeviceNode`'s
   * periodic `DeviceTelemetry`) so AGY memory-pressure reclamation reuses it
   * without spawning duplicate OS probes.
   */
  reportHostMemory(sample: AgyHostMemorySample): void {
    if (this.disposed || this.memoryConfig === null) return;
    const now = this.now();
    const normalized = evaluateMemoryPressure(sample, now, this.memoryConfig.thresholds);
    if (!normalized) return;
    if (now - normalized.sampledAt > this.memoryConfig.sampleTtlMs) return;
    if (!this.reportedMemory || normalized.sampledAt >= this.reportedMemory.sampledAt) {
      this.reportedMemory = normalized;
    }
    if (normalized.level === "none") return;
    if (normalized.sampledAt <= this.lastEvictAt) return;
    if (now - this.lastEvictAt < this.memoryConfig.evictCooldownMs) return;
    const minIdleMs = normalized.level === "critical"
      ? this.memoryConfig.criticalMinIdleMs
      : this.memoryConfig.highMinIdleMs;
    if (!this.hasPotentialPressureVictim(now, undefined, minIdleMs)) return;
    void this.reclaimUnderMemoryPressure("reported");
  }

  /** Runs a single-flight host memory pressure check and retires eligible idle workers before idle conversations if needed. */
  checkMemoryPressure(): Promise<string[]> {
    return this.reclaimUnderMemoryPressure("manual");
  }

  async stopSession(id: string, force = true): Promise<boolean> {
    if (this.options.stdioProxy) await this.readySession(id);
    const session = this.sessions.get(id);
    if (!session) return false;
    if (!force && (session.active || session.inFlightOps || session.connecting || session.opening ||
        session.reclaiming || session.evicting || session.closing || this.hasPendingRequest(session) ||
        session.acp?.needsReattach || session.acp?.hasPendingRequests || session.tails.some(t => !t.completed))) {
      throw new AgyError("busy", "session_busy");
    }
    session.cancelled = true;
    this.clearIdleTimer(session);
    await this.withSessionOp(session, async () => {
      await this.retire(session);
      if (this.sessions.get(id) === session) this.sessions.delete(id);
    });
    this.syncMemoryMonitor();
    this.options.changed();
    return true;
  }

  proxyEnvironment(): Promise<Record<string, string>> {
    if (this.options.teamConfig?.().networkProxy === "off") return Promise.resolve({});
    return agyProxyEnvironment(this.options.platform, this.options.env);
  }

  async scan(): Promise<void> {
    if (this.disposed || (!this.enabled && !this.options.desktopDir)) return;
    this.scans ??= (async () => {
      const { dir, desktopDir, platform } = this.options;
      const scanDirs = [dir, ...this.extraDirs, ...Array.from(this.workerAccounts.values(), entry => entry.dir)];
      this.scanErrors.clear();
      let firstError: unknown;
      const recordDirErr = (scanDir: string) => (error: unknown) => {
        firstError ??= error;
        const resolved = path.resolve(scanDir);
        if (!this.scanErrors.has(resolved)) this.scanErrors.set(resolved, error);
      };
      const [cliLists, desktop] = await Promise.all([
        this.enabled ? Promise.all(scanDirs.map(async (d) => {
          const onErr = recordDirErr(d);
          try {
            const worker = !!this.accountForHistory(d);
            if (worker && !await agyWorkerDirectory(this.options.dataDir!, d)) return [];
            return await scanAgyHistory(d, platform, false, onErr, worker);
          } catch (error) { onErr(error); return []; }
        })) : Promise.resolve([]),
        desktopDir ? (() => {
          const onErr = recordDirErr(desktopDir);
          return scanAgyHistory(desktopDir, platform, true, onErr).catch((error) => { onErr(error); return []; });
        })() : [],
      ]);
      const cli = cliLists.flat();
      // The CLI also indexes desktop-only IDs. Prefer the App's actual history
      // over a CLI summary with no local transcript.
      this.native = new Map();
      for (const entry of cli) {
        const id = entry.row.nativeId;
        if (!entry.row.workerSpace || !this.native.has(id)) this.native.set(id, entry);
      }
      for (const entry of desktop) {
        const id = entry.row.nativeId;
        const owner = this.sessions.get(id);
        if (owner ? owner.dir === desktopDir : !this.native.get(id)?.row.transcript) this.native.set(id, entry);
      }
      if (this.writersAt === 0) await this.refreshWriters();
      else if (Date.now() - this.writersAt > 5000) this.scheduleWritersRefresh();
      if (firstError !== undefined) throw firstError;
    })().finally(() => { this.scans = undefined; });
    await this.scans;
  }

  rows(): LocalSession[] {
    const rows = new Map<string, LocalSession>();
    for (const [id, { row, working }] of this.native) {
      if (row.configDir === this.options.desktopDir) {
        const held = this.desktopWriters.sessions.has(id.toLowerCase());
        const next: LocalSession = {
          ...row,
          state: working ? "running" : held ? "idle" : "stopped",
          ...(working || held ? { liveIn: "desktop" } : {}),
          ...(this.desktopWriters.unknown ? { writerUnknown: true } : {}),
        };
        if (working || held) delete next.archived;
        rows.set(id, next);
        continue;
      }
      const key = id.toLowerCase();
      const explicit = this.writers.sessions.has(key);
      const writerPids = explicit ? this.writers.pidsBySession?.get(key) : undefined;
      const next: LocalSession = {
        ...row,
        state: working && (explicit || this.writers.unknown) ? "running" : explicit ? "idle" : "stopped",
        ...(explicit ? { liveIn: "terminal" } : {}),
        ...(writerPids?.length ? { localProcess: { pids: [...writerPids] } } : {}),
        ...(!explicit && this.writers.unknown ? { writerUnknown: true } : {}),
      };
      if (working || explicit) delete next.archived;
      rows.set(id, next);
    }
    for (const [id, session] of this.sessions) {
      const candidate = rows.get(id);
      const row = candidate?.configDir === session.dir ? candidate : undefined;
      const waiting = [...this.requests.values()].some((request) => request.session === session);
      rows.set(id, {
        engine: "agy", nativeId: id, cwd: session.cwd, configDir: session.dir,
        ...(session.workerAccount ? { workerSpace: true } : {}),
        title: row?.title || session.title || path.basename(session.cwd),
        state: waiting ? "waiting" : session.active ? "running" : "idle",
        sendVia: "acp", liveIn: "background", transcript: row?.transcript ?? "",
        ...(row?.createdAt ? { createdAt: row.createdAt } : {}),
        lastActivityAt: Math.max(session.at, row?.lastActivityAt ?? 0),
        ...(session.model ? { model: session.model } : {}),
      });
    }
    return [...rows.values()];
  }

  hasRequest(id: string): boolean { return this.requests.has(id); }

  get pendingRequestCount(): number { return this.requests.size; }

  hasManagedSession(id: string): boolean { return this.sessions.has(id); }
  isManagedWorker(id: string): boolean { return this.sessions.get(id)?.isWorker === true; }

  private getStdioProxy(): StdioProxyClient | undefined {
    const p = this.options.stdioProxy;
    return typeof p === "function" ? p() : p;
  }

  /** True when this AGY session is backed by a live detached proxy and has no open local approval card. */
  canSurviveHandoff(id: string): boolean {
    if (this.disposed || !this.getStdioProxy()?.isConnected()) return false;
    const session = this.sessions.get(id);
    if (!session || !session.id || session.usesPool || !session.acp?.isProxied || session.acp.needsReattach || session.closing || session.evicting || session.reclaiming) return false;
    if ([...this.requests.values()].some((r) => r.session === session)) return false;
    return true;
  }

  private proxyMetadataFor(session: Session): Record<string, unknown> {
    const active = session.active;
    return {
      sessionId: session.id,
      dir: session.dir,
      ...(session.workerProfile ? { workerProfile: session.workerProfile } : {}),
      ...(session.builtIn !== undefined ? { builtIn: session.builtIn } : {}),
      ...(session.accountId ? { accountId: session.accountId } : {}),
      ...(session.usesPool ? { usesPool: true } : {}),
      cwd: session.cwd,
      settings: session.settings,
      isWorker: session.isWorker,
      title: session.title,
      ...(session.model ? { model: session.model } : {}),
      lastActivityAt: session.at,
      ...(session.idleSince !== undefined ? { idleSince: session.idleSince } : {}),
      capabilities: session.acp?.capabilities ?? {},
      nextRpcId: session.acp?.nextRpcId ?? 0,
      allowed: [...session.allowed],
      count: session.count,
      activeTurn: active ? {
        baseUnit: active.baseUnit,
        nextSlot: active.nextSlot,
        startedAt: active.startedAt,
        stopping: active.stopping,
        waiting: active.waiting,
        promptIds: [...active.promptIds],
        items: active.items,
        callIds: [...active.calls.entries()].map(([callId, item]) => [callId, item.id]),
      } : null,
    };
  }

  private syncProxyMetadata(session: Session): Promise<void> {
    if (!session.acp?.isProxied || !session.id) return Promise.resolve();
    return session.acp.updateMetadata(this.proxyMetadataFor(session));
  }

  /**
   * Detaches all proxied AGY processes without terminating them so running turns
   * continue seamlessly across a NexBot Client hot-update. Any non-proxied child
   * processes are still closed normally.
   */
  async detachForHandoff(): Promise<void> {
    if (this.disposed) return;
    this.disposed = true;
    this.stopMemoryMonitor();
    this.reportedMemory = undefined;
    this.cachedFallbackMemory = undefined;
    const proxied = [...this.sessions.values()].filter((s) => s.acp?.isProxied);
    await Promise.allSettled(proxied.map((s) => this.syncProxyMetadata(s)));
    for (const session of this.openingSessions) {
      if (!session.usesPool) continue;
      session.cancelled = true;
      this.clearIdleTimer(session);
      clearTimeout(session.active?.cancelTimer);
    }
    for (const session of this.sessions.values()) {
      this.clearIdleTimer(session);
      clearTimeout(session.active?.cancelTimer);
    }
    for (const request of Array.from(this.requests.values())) {
      this.finishRequest(request, "gone", request.cancel);
    }
    this.unsent.clear();
    const procs = [...this.processes];
    this.processes.clear();
    this.sessions.clear();
    await Promise.allSettled(procs.map((acp) => (acp.isProxied ? acp.detach() : acp.close())));
  }

  /** Only discovery is shared. Commands await their own session's replay, not unrelated children. */
  private async inventory(proxy: StdioProxyClient, epoch: number): Promise<Map<string, Promise<void>>> {
    const validScope = () => !this.disposed && (this.options.scopeEpoch?.() ?? 0) === epoch && this.getStdioProxy() === proxy;
    const connected = await proxy.connectIfRunning();
    if (!validScope()) throw new AgyError("paused", "会话作用域已变更");
    if (!connected) return new Map();
    const generation = proxy.connectionGeneration;
    const cached = this.recovery;
    if (cached && cached.proxy === proxy && cached.generation === generation && cached.epoch === epoch) return cached.listed;
    const current = () => validScope() && proxy.isConnected() && proxy.connectionGeneration === generation;
    const listed = this.listAndAttach(proxy, current);
    const record = { proxy, generation, epoch, listed };
    this.recovery = record;
    const invalidate = () => { if (this.recovery === record) this.recovery = undefined; };
    void listed.then((jobs) => {
      for (const job of jobs.values()) void job.catch(invalidate);
    }, invalidate);
    return listed;
  }

  private async listAndAttach(proxy: StdioProxyClient, current: () => boolean): Promise<Map<string, Promise<void>>> {
    const list = await proxy.list("agy");
    if (!current()) throw new AgyError("busy", "会话连接已变更");
    const liveIds = new Set(list.map((proc) => proc.id));
    for (const session of this.sessions.values()) {
      const acp = session.acp;
      if (acp?.needsReattach && acp.procId && !liveIds.has(acp.procId)) acp.confirmMissing(proxy);
    }
    const jobs = new Map<string, Promise<void>>();
    const bySession = new Map<string, StdioProxyProcSummary>();
    for (const summary of list) {
      const metadata = agyRecord(summary.metadata);
      if (metadata.usesPool === true) {
        if (!summary.exited) await proxy.killProc(summary.id, 500).catch(() => {});
        continue;
      }
      const id = agyString(metadata.sessionId);
      if (!isAgyId(id)) {
        if (!id && !this.connectingDirs.size) {
          // A controller may disappear during session/new, before it has an id.
          const profile = agyString(metadata.workerProfile);
          const stopped = summary.exited ? Promise.resolve(true) : proxy.killProc(summary.id, 500);
          void stopped.then(exited => exited && profile ? removeAgyWorkerProfile(profile) : undefined).catch(() => {});
        }
        continue;
      }
      const prior = bySession.get(id);
      if (prior && !prior.exited && !summary.exited) {
        const conflict = Promise.reject<void>(new AgyError("busy", "同一会话有多个运行进程"));
        jobs.set(id, conflict);
      } else if (!prior || prior.exited) {
        bySession.set(id, summary);
      }
    }
    for (const [id, summary] of bySession) {
      if (jobs.has(id)) continue;
      this.reclaimingCount++;
      this.clearMemoryMonitorTimer();
      const job = this.attachSession(proxy, id, summary, current).finally(() => {
        this.reclaimingCount--;
        this.syncMemoryMonitor();
      });
      jobs.set(id, job);
    }
    return jobs;
  }

  async reclaim(): Promise<void> {
    if (this.disposed) return;
    const proxy = this.getStdioProxy();
    if (!proxy) return;
    const jobs = await this.inventory(proxy, this.options.scopeEpoch?.() ?? 0);
    await Promise.allSettled(jobs.values());
  }

  private async readySession(id: string): Promise<void> {
    const epoch = this.options.scopeEpoch?.() ?? 0;
    const proxy = this.getStdioProxy();
    const scopeChanged = () => this.disposed || epoch !== (this.options.scopeEpoch?.() ?? 0) || proxy !== this.getStdioProxy();
    if (proxy) {
      try {
        const jobs = await this.inventory(proxy, epoch);
        await jobs.get(id);
      } catch (error) {
        if (scopeChanged()) throw new AgyError("paused", "会话作用域已变更");
        if (error instanceof AgyError) throw error;
        throw new AgyError("busy", "Antigravity 会话正在恢复，请稍后重试");
      }
    }
    if (scopeChanged()) {
      throw new AgyError("paused", "会话作用域已变更");
    }
    const session = this.sessions.get(id);
    if (session?.reclaiming || session?.acp?.needsReattach || (session?.acp && !session.acp.belongsTo(proxy))) {
      if (session?.acp?.needsReattach) this.recovery = undefined;
      throw new AgyError("busy", "尚未确认原 Antigravity 进程状态");
    }
  }

  private async attachSession(proxy: StdioProxyClient, sessionId: string, summary: StdioProxyProcSummary, current: () => boolean): Promise<void> {
    const meta = agyRecord(summary.metadata);
    const activeMeta = meta.activeTurn && typeof meta.activeTurn === "object" ? agyRecord(meta.activeTurn) : null;
    const existing = this.sessions.get(sessionId);
    if (existing) {
      if (existing.reclaiming) throw new AgyError("busy", "会话正在接管");
      const prior = existing.acp;
      if (existing.closing || existing.opening || existing.evicting) return;
      if (!prior || prior.procId !== summary.id || !prior.belongsTo(proxy)) {
        if (summary.exited) return;
        throw new AgyError("busy", "无法确认原会话进程");
      }
      if (!prior.needsReattach) return;
      // Only the original client owns the in-flight RPC promises. An active
      // child with no matching turn must never be admitted as an idle writer.
      if (activeMeta && !existing.active && !summary.exited) {
        throw new AgyError("unknown", "原会话仍在运行，无法确认本轮结果");
      }
      existing.reclaiming = true;
      try {
        await prior.reattach(proxy, summary);
        if (!existing.acp && current()) return;
        if (!current() || this.sessions.get(sessionId) !== existing || existing.acp !== prior) {
          throw new AgyError("busy", "原会话已变更");
        }
        if (meta.isWorker === true || this.options.isWorker?.(sessionId)) existing.isWorker = true;
        if (!existing.active) this.restoreIdleTimer(existing);
        void this.syncProxyMetadata(existing);
        this.options.changed();
      } finally {
        existing.reclaiming = false;
      }
      return;
    }

    const cwd = agyString(meta.cwd) || this.options.dir;
    const dir = agyString(meta.dir) || this.options.dir;
    const builtIn = typeof meta.builtIn === "boolean" ? meta.builtIn : undefined;
    const accountId = agyString(meta.accountId) || undefined;
    const settings = agyRecord(meta.settings) as CliLaunchOptions;
    const isWorker = meta.isWorker === true || Boolean(this.options.isWorker?.(sessionId));
    const now = this.now();
    const session = this.session(sessionId, cwd, settings, dir, isWorker, builtIn, accountId);
    if (session.workerAccount) session.workerProfile = agyString(meta.workerProfile);
    const savedAt = typeof meta.lastActivityAt === "number" && Number.isFinite(meta.lastActivityAt) && meta.lastActivityAt > 0
      ? Math.min(now, meta.lastActivityAt)
      : undefined;
    if (savedAt !== undefined) session.at = savedAt;
    session.reclaiming = true;
    session.title = agyString(meta.title);
    session.model = agyString(meta.model) || undefined;
    session.count = typeof meta.count === "number" && Number.isFinite(meta.count) ? meta.count : 0;
    if (Array.isArray(meta.allowed)) {
      for (const entry of meta.allowed) if (typeof entry === "string") session.allowed.add(entry);
    }

    const acp = AgyAcp.createAttached(
      proxy,
      summary,
      {
        nextRpcId: typeof meta.nextRpcId === "number" ? meta.nextRpcId : 0,
        capabilities: agyRecord(meta.capabilities),
      },
      (method, params, request) => this.onRpc(session, acp, method, params, request),
      () => this.disconnected(session, acp),
    );
    session.acp = acp;
    this.bindWorkerProfile(session, acp);

    if (activeMeta) {
      const rawItems = Array.isArray(activeMeta.items) ? (activeMeta.items as CliItem[]) : [];
      const calls = new Map<string, Extract<CliItem, { kind: "tool" }>>();
      const toolById = new Map<string, Extract<CliItem, { kind: "tool" }>>();
      let lastText: Turn["lastText"];
      for (const item of rawItems) {
        if (item.kind === "tool") toolById.set(item.id, item);
        if (item.kind === "assistant" || item.kind === "thinking") lastText = item;
        else lastText = undefined;
      }
      if (Array.isArray(activeMeta.callIds)) {
        for (const pair of activeMeta.callIds) {
          if (Array.isArray(pair) && typeof pair[0] === "string" && typeof pair[1] === "string") {
            const found = toolById.get(pair[1]);
            if (found) calls.set(pair[0], found);
          }
        }
      }
      const promptIds: unknown[] = Array.isArray(activeMeta.promptIds) ? activeMeta.promptIds : [];
      if (!promptIds.length || !promptIds.every((v): v is number => typeof v === "number" && Number.isSafeInteger(v) && v > 0) ||
          new Set(promptIds).size !== promptIds.length ||
          (typeof activeMeta.waiting === "number" && activeMeta.waiting !== promptIds.length)) {
        throw new AgyError("unknown", "无法确认原会话的运行状态");
      }
      const turn: Turn = {
        baseUnit: typeof activeMeta.baseUnit === "number" ? activeMeta.baseUnit : -1,
        nextSlot: typeof activeMeta.nextSlot === "number" ? activeMeta.nextSlot : rawItems.length,
        startedAt: typeof activeMeta.startedAt === "number" ? activeMeta.startedAt : now,
        waiting: promptIds.length,
        stopping: activeMeta.stopping === true,
        completed: false,
        version: 1,
        items: [...rawItems],
        calls,
        lastText,
        promptIds: [...promptIds],
      };
      session.active = turn;
      session.tails.push(turn);
      for (const rpcId of promptIds) {
        const resultPromise = acp.reattachPrompt(rpcId);
        void resultPromise.then(
          (result) => this.promptSettled(session, turn, result, undefined, rpcId),
          (error) => this.promptSettled(session, turn, {}, error, rpcId),
        );
      }
    } else {
      // Restore only pre-existing idle time. Replay can end a turn before startAttach resolves.
      session.idleSince = typeof meta.idleSince === "number" && Number.isFinite(meta.idleSince) && meta.idleSince > 0
        ? Math.min(now, meta.idleSince)
        : savedAt;
    }

    this.processes.add(acp);
    this.sessions.set(sessionId, session);
    try {
      await acp.startAttach();
      if (!session.acp && current()) {
        session.reclaiming = false;
        return;
      }
      if (!current() || this.sessions.get(sessionId) !== session || session.acp !== acp) {
        throw new AgyError("busy", "接管期间会话已变更");
      }
      session.reclaiming = false;
      if (!session.active) this.restoreIdleTimer(session);
      this.enable();
      this.options.changed();
    } catch (error) {
      session.reclaiming = false;
      if (this.sessions.get(sessionId) === session && session.acp === acp) {
        this.clearIdleTimer(session);
        this.sessions.delete(sessionId);
      }
      this.processes.delete(acp);
      void acp.detach().catch(() => {});
      throw error;
    }
  }

  private restoreIdleTimer(session: Session): void {
    const now = this.now();
    session.idleSince ??= now;
    const elapsed = Math.max(0, now - session.idleSince);
    this.armIdle(session, Math.max(0, this.idleLimitMs(this.isWorkerSession(session)) - elapsed));
  }

  /** Live OS PIDs of NexBot-managed AGY ACP child processes (device-only). */
  ownedPids(): ReadonlySet<number> {
    const pids = new Set<number>();
    for (const proc of this.processes) if (proc.pid) pids.add(proc.pid);
    return pids;
  }

  /** Forces one on-demand refresh of external AGY CLI/Desktop writer processes (used only on native caller miss). */
  async refreshWritersNow(): Promise<void> {
    if (this.disposed || (!this.enabled && !this.options.desktopDir)) return;
    await this.refreshWriters();
  }

  commands(id: string): SkillOption[] { return this.sessions.get(id)?.commands ?? []; }

  hasActiveSessionForDir(dir: string): boolean {
    const target = normalizeFsKey(dir, this.options.platform);
    if ((this.connectingDirs.get(target) ?? 0) > 0) return true;
    for (const session of this.sessions.values()) {
      if (normalizeFsKey(session.workerAccount ?? session.dir, this.options.platform) === target) return true;
    }
    return false;
  }

  private async withConnectingDir<T>(dir: string, fn: () => Promise<T>): Promise<T> {
    const key = normalizeFsKey(dir, this.options.platform);
    const prev = this.connectingDirs.get(key) ?? 0;
    if (prev === 0) this.options.assertCanConnectDir?.(dir);
    this.connectingDirs.set(key, prev + 1);
    try {
      return await fn();
    } finally {
      const next = (this.connectingDirs.get(key) ?? 1) - 1;
      if (next <= 0) this.connectingDirs.delete(key);
      else this.connectingDirs.set(key, next);
    }
  }

  private now(): number { return (this.options.now ?? Date.now)(); }

  private isLinked(): boolean { return this.options.linked ? this.options.linked() : true; }

  private emitMessage(message: DeviceCliMessage): boolean {
    return this.options.emit(message) !== false;
  }

  private recordUnsent(id: string, by: CliRequestResolvedBy): void {
    if (this.unsent.has(id) || this.unsent.size < 200) this.unsent.set(id, by);
  }

  relink(): void {
    if (this.disposed || !this.isLinked()) return;
    for (const [id, by] of Array.from(this.unsent.entries())) {
      if (this.emitMessage({ type: "cli.request.resolved", id, by })) {
        this.unsent.delete(id);
      }
    }
    const now = this.now();
    for (const request of Array.from(this.requests.values())) {
      if (request.wire.expiresAt <= now) {
        this.finishRequest(request, "timeout", request.cancel);
        continue;
      }
      if (this.emitMessage({ type: "cli.request", ...request.wire })) {
        request.announced = true;
      }
    }
  }

  /** Closes all open AGY approval/question requests as `gone` (cancelling ACP prompts, never auto-approving) and returns their IDs. */
  resolveAllAsGoneIds(): string[] {
    const ids: string[] = [];
    for (const request of Array.from(this.requests.values())) {
      ids.push(request.wire.id);
      this.finishRequest(request, "gone", request.cancel);
    }
    return ids;
  }

  /** Cancels open AGY requests and drops buffered closures on scope switch without emitting to the new scope. */
  clearRequestsForScopeSwitch(): void {
    this.recovery = undefined;
    this.unsent.clear();
    for (const request of Array.from(this.requests.values())) {
      if (!this.requests.delete(request.wire.id)) continue;
      clearTimeout(request.timer);
      for (const reply of request.replies) void reply(request.cancel).catch(() => {});
    }
    // Pool sessions own a local forwarding service, so scope changes must close
    // their ACP and remove both completed and still-opening sessions.
    const poolSessions = new Set([...this.sessions.values(), ...this.openingSessions].filter((session) => session.usesPool));
    for (const session of poolSessions) {
      const acp = session.acp;
      session.cancelled = true;
      if (session.id && this.sessions.get(session.id) === session) this.sessions.delete(session.id);
      this.clearIdleTimer(session);
      clearTimeout(session.active?.cancelTimer);
      if (!acp) continue;
      this.processes.delete(acp);
      session.acp = undefined;
      void acp.close().finally(() => {
        if (acp.pid) this.options.onProcessExited?.(acp.pid);
      }).catch(() => {});
    }
    // A disconnected proxy does not send an exit event on scope change.
    // Drop its callbacks and timers without stopping the old scope's child.
    for (const [id, session] of this.sessions) {
      const acp = session.acp;
      if (!acp?.isProxied) continue;
      this.sessions.delete(id);
      this.clearIdleTimer(session);
      clearTimeout(session.active?.cancelTimer);
      this.processes.delete(acp);
      void acp.detach().catch(() => {});
    }
    this.syncMemoryMonitor();
    this.options.changed();
  }

  async close(): Promise<void> {
    this.disposed = true;
    this.stopMemoryMonitor();
    this.reportedMemory = undefined;
    this.cachedFallbackMemory = undefined;
    for (const session of this.openingSessions) {
      if (!session.usesPool) continue;
      session.cancelled = true;
      this.clearIdleTimer(session);
      clearTimeout(session.active?.cancelTimer);
    }
    for (const session of this.sessions.values()) {
      this.clearIdleTimer(session);
      clearTimeout(session.active?.cancelTimer);
    }
    for (const request of Array.from(this.requests.values())) this.finishRequest(request, "gone", request.cancel);
    this.unsent.clear();
    this.sessions.clear();
    const procs = [...this.processes];
    this.processes.clear();
    await Promise.allSettled(procs.map((acp) => acp.close()));
  }

  private normalizeTarget(target: string | AgyAccountTarget | undefined): { dir: string; builtIn?: boolean; accountId?: string; usesPool?: boolean } {
    if (!target) return { dir: this.options.dir };
    if (typeof target === "string") return { dir: target || this.options.dir };
    return {
      dir: target.dir || this.options.dir,
      builtIn: target.builtIn,
      ...(target.accountId ? { accountId: target.accountId } : {}),
      ...(target.usesPool ? { usesPool: true } : {}),
    };
  }

  async models(target?: string | AgyAccountTarget, deadlineAt?: number): Promise<CliModelCatalog> {
    if (!this.enabled) return { models: [] };
    const resolved = this.normalizeTarget(target);
    const key = resolved.dir;
    const usesPool = resolved.usesPool === true;
    const isolated = this.isIsolatedTarget(key, resolved);
    const normKey = normalizeFsKey(key, this.options.platform);
    const cacheKey = usesPool && resolved.accountId
      ? `pool:${resolved.accountId}:${normKey}`
      : isolated
        ? (resolved.accountId ? `acc:${resolved.accountId}:${normKey}` : `iso:${normKey}`)
        : normKey;
    if (usesPool) {
      if (!resolved.accountId || !this.options.poolProxy) {
        throw new AgyError("invalid", "账号池未接入，请重新接入");
      }
      const now = Date.now();
      const cached = this.catalogs.get(cacheKey);
      if (cached && cached.until > now) return cached.result;
      const result = this.readPoolModels(key, resolved.accountId, deadlineAt);
      this.catalogs.set(cacheKey, { until: now + MODEL_TTL, result });
      try {
        return await result;
      } catch (error) {
        if (this.catalogs.get(cacheKey)?.result === result) this.catalogs.delete(cacheKey);
        throw error;
      }
    }
    let tokenKey: string | undefined;
    let verifiedDir: AgyVerifiedDirIdentity | undefined;
    if (isolated) {
      if (this.options.verifyIsolatedDir) {
        try {
          const id = await this.options.verifyIsolatedDir(key, resolved.accountId);
          if (id) verifiedDir = id;
        } catch (error) {
          this.catalogs.delete(cacheKey);
          void this.deleteDiskModelCache(cacheKey);
          if (error instanceof AgyError) throw error;
          const code = error instanceof AccountConfigError ? error.code : "conflict";
          throw new AgyError(code, error instanceof Error ? error.message : "账号目录无效或发生冲突");
        }
      }
      const token = await readAgyTokenFile(verifiedDir?.effectiveReal ?? key, this.options.env, this.options.platform);
      if (!token) {
        this.catalogs.delete(cacheKey);
        void this.deleteDiskModelCache(cacheKey);
        throw new AgyError("invalid", "无法读取 Antigravity 模型。请检查此电脑的 agy 登录状态");
      }
      tokenKey = `${token.fileName}:${token.fingerprint}`;
    }
    const now = Date.now();
    const cached = this.catalogs.get(cacheKey);
    if (cached && cached.until > now && (!isolated || cached.tokenKey === tokenKey)) {
      return cached.result;
    }
    const persisted = await this.readDiskModelCache(cacheKey, isolated ? tokenKey : undefined, now);
    if (persisted) {
      this.catalogs.set(cacheKey, {
        until: now + MODEL_TTL,
        ...(tokenKey ? { tokenKey } : {}),
        result: Promise.resolve(persisted),
      });
      this.scheduleModelRefresh(cacheKey, key, isolated, resolved.accountId, tokenKey, verifiedDir);
      return persisted;
    }
    const result = this.readModels(key, isolated, resolved.accountId, deadlineAt);
    this.catalogs.set(cacheKey, { until: now + MODEL_TTL, ...(tokenKey ? { tokenKey } : {}), result });
    try {
      const catalog = await result;
      const stillValid = await this.validateCatalogAfterFetch(key, isolated, resolved.accountId, tokenKey, verifiedDir, catalog);
      if (this.catalogs.get(cacheKey)?.result === result) {
        if (!stillValid) {
          this.catalogs.delete(cacheKey);
        } else {
          void this.writeDiskModelCache(cacheKey, catalog, isolated ? tokenKey : undefined);
        }
      }
      return catalog;
    } catch (error) {
      if (this.catalogs.get(cacheKey)?.result === result) this.catalogs.delete(cacheKey);
      throw error;
    }
  }

  private async validateCatalogAfterFetch(
    key: string,
    isolated: boolean,
    accountId: string | undefined,
    tokenKey: string | undefined,
    verifiedDir: AgyVerifiedDirIdentity | undefined,
    catalog: CliModelCatalog,
  ): Promise<boolean> {
    if (!catalog.models.length) return false;
    if (!isolated) return true;
    let latestDir = verifiedDir?.effectiveReal ?? key;
    let dirOk = true;
    if (this.options.verifyIsolatedDir) {
      try {
        const afterId = await this.options.verifyIsolatedDir(key, accountId);
        if (verifiedDir || afterId) {
          if (!sameAgyDirIdentity(verifiedDir, afterId ?? undefined)) dirOk = false;
          else latestDir = afterId!.effectiveReal;
        }
      } catch {
        dirOk = false;
      }
    }
    const latest = dirOk ? await readAgyTokenFile(latestDir, this.options.env, this.options.platform) : null;
    const latestKey = latest ? `${latest.fileName}:${latest.fingerprint}` : undefined;
    return Boolean(latestKey && latestKey === tokenKey);
  }

  private scheduleModelRefresh(
    cacheKey: string,
    key: string,
    isolated: boolean,
    accountId: string | undefined,
    tokenKey: string | undefined,
    verifiedDir: AgyVerifiedDirIdentity | undefined,
  ): void {
    if (this.disposed || this.refreshingCatalogs.has(cacheKey)) return;
    this.refreshingCatalogs.add(cacheKey);
    void this.readModels(key, isolated, accountId)
      .then(async (catalog) => {
        if (this.disposed) return;
        const stillValid = await this.validateCatalogAfterFetch(key, isolated, accountId, tokenKey, verifiedDir, catalog);
        if (!stillValid) return;
        this.catalogs.set(cacheKey, {
          until: Date.now() + MODEL_TTL,
          ...(tokenKey ? { tokenKey } : {}),
          result: Promise.resolve(catalog),
        });
        await this.writeDiskModelCache(cacheKey, catalog, isolated ? tokenKey : undefined);
      })
      .catch(() => undefined)
      .finally(() => {
        this.refreshingCatalogs.delete(cacheKey);
      });
  }

  private async readDiskCacheEntries(): Promise<Record<string, { savedAt: number; tokenKey?: string; catalog: CliModelCatalog }>> {
    const file = this.options.modelCacheFile;
    if (!file) return {};
    try {
      const info = await stat(file);
      if (!info.isFile() || info.size > MODEL_CACHE_MAX_BYTES) return {};
      const parsed = agyRecord(JSON.parse(await readFile(file, "utf8")));
      const rawEntries = agyRecord(parsed.entries);
      const out: Record<string, { savedAt: number; tokenKey?: string; catalog: CliModelCatalog }> = {};
      for (const [k, v] of Object.entries(rawEntries)) {
        const entry = agyRecord(v);
        const savedAt = typeof entry.savedAt === "number" && Number.isFinite(entry.savedAt) ? entry.savedAt : 0;
        const catalog = parseCachedModelCatalog(entry.catalog);
        if (!savedAt || !catalog) continue;
        const tokenKey = typeof entry.tokenKey === "string" && entry.tokenKey ? entry.tokenKey : undefined;
        out[k] = { savedAt, ...(tokenKey ? { tokenKey } : {}), catalog };
      }
      return out;
    } catch {
      return {};
    }
  }

  private async readDiskModelCache(cacheKey: string, tokenKey: string | undefined, now: number): Promise<CliModelCatalog | null> {
    if (!this.options.modelCacheFile) return null;
    const entries = await this.readDiskCacheEntries();
    const entry = entries[cacheKey];
    if (!entry) return null;
    if (now - entry.savedAt > MODEL_DISK_TTL) return null;
    if (tokenKey !== undefined && entry.tokenKey !== tokenKey) return null;
    return entry.catalog;
  }

  private mutateDiskModelCache(
    mutate: (entries: Record<string, { savedAt: number; tokenKey?: string; catalog: CliModelCatalog }>) => void,
  ): Promise<void> {
    const file = this.options.modelCacheFile;
    if (!file || this.disposed) return Promise.resolve();
    const run = async () => {
      if (this.disposed) return;
      const entries = await this.readDiskCacheEntries();
      const cutoff = Date.now() - MODEL_DISK_TTL;
      for (const [k, entry] of Object.entries(entries)) {
        if (entry.savedAt < cutoff) delete entries[k];
      }
      mutate(entries);
      const dir = path.dirname(file);
      await mkdir(dir, { recursive: true });
      const tmp = path.join(dir, `.agy-models-cache-${randomUUID()}.tmp`);
      try {
        await writeFile(tmp, JSON.stringify({ entries }), { mode: 0o600 });
        await rename(tmp, file);
      } catch {
        await rm(tmp, { force: true }).catch(() => undefined);
      }
    };
    this.diskCacheWrite = this.diskCacheWrite.then(run, run).catch(() => undefined);
    return this.diskCacheWrite;
  }

  private writeDiskModelCache(cacheKey: string, catalog: CliModelCatalog, tokenKey?: string): Promise<void> {
    return this.mutateDiskModelCache((entries) => {
      entries[cacheKey] = {
        savedAt: Date.now(),
        ...(tokenKey ? { tokenKey } : {}),
        catalog,
      };
    });
  }

  private deleteDiskModelCache(cacheKey: string): Promise<void> {
    return this.mutateDiskModelCache((entries) => {
      delete entries[cacheKey];
    });
  }

  private async readModels(dir: string, isolated: boolean, accountId: string | undefined, deadlineAt?: number): Promise<CliModelCatalog> {
    const fail = () => new AgyError("invalid", "无法读取 Antigravity 模型。请检查此电脑的 agy 登录状态");
    const hasExternalDeadline = deadlineAt !== undefined;
    const effectiveDeadline = deadlineAt ?? (Date.now() + AGY_MODELS_TIMEOUT_MS);
    const budgetForAttempt = (attempt: number): number | null => {
      if (!hasExternalDeadline && attempt === 0) return AGY_MODELS_TIMEOUT_MS;
      return remainingTimeoutMs(effectiveDeadline, AGY_MODELS_TIMEOUT_MS);
    };
    const executable = await this.options.executable();
    const [settings, proxy] = await Promise.all([agyJson(path.join(dir, "settings.json")), this.proxyEnvironment()]);
    const configured = agyString(settings.model);
    const configuredEffort = agyString(settings.effort);
    const run = (args: string[], env: NodeJS.ProcessEnv, attempt: number, cwd?: string) => {
      const timeout = budgetForAttempt(attempt);
      if (timeout === null) return Promise.reject(fail());
      return new Promise<CliModelCatalog>((resolve, reject) => {
        execCli(executable, args, {
          ...(cwd ? { cwd } : {}),
          env,
          timeout,
          maxBuffer: 1024 * 1024,
        }, (error, out) => {
          const catalog = modelsFromOutput(out, configured, configuredEffort);
          if (!error && catalog.models.length) resolve(catalog);
          else reject(fail());
        });
      });
    };
    if (isolated) {
      const verifyIsolated = this.options.verifyIsolatedDir;
      const verifyDir = verifyIsolated ? () => verifyIsolated(dir, accountId) : undefined;
      for (let attempt = 0; attempt < 2; attempt += 1) {
        if (budgetForAttempt(attempt) === null) throw fail();
        const res = await withAgyIsolatedHome(
          { appDataDir: dir, baseEnv: this.options.env, platform: this.options.platform, proxyEnv: proxy, verifyDir },
          ({ home, logFile, env }) => run(["--log-file", logFile, "models"], env, attempt, home),
        );
        if (res.kind === "ok") return res.value;
        if (res.kind === "conflict") throw new AgyError("conflict", "账号目录无效或发生冲突");
        if (res.kind === "no_token") throw fail();
      }
      throw fail();
    }
    const env = this.isolatedBaseEnv(dir, { ...proxy, AGY_CLI_DISABLE_AUTO_UPDATE: "true" }, false);
    return run(["models"], env, 0);
  }

  /** Reads models through the account-pool local proxy via an ephemeral ACP `session/new` so
   * model discovery uses the pool rather than bypassing it directly to Google. */
  private async readPoolModels(dir: string, accountId: string, deadlineAt?: number): Promise<CliModelCatalog> {
    const budget = remainingTimeoutMs(deadlineAt, AGY_MODELS_TIMEOUT_MS);
    if (budget === null) throw new AgyError("invalid", "读取账号池模型超时，请重试");
    const [executable, proxyEnv, tokenFile] = await Promise.all([
      this.options.executable(),
      this.proxyEnvironment(),
      readAgyTokenFile(dir, this.options.env, this.options.platform),
    ]);
    const scratch = await mkdtemp(path.join(os.tmpdir(), "nexbot-agy-pool-models-"));
    const sensitiveFiles: string[] = [];
    let poolProxy: AgyPoolSessionProxy | undefined;
    let acp: AgyAcp | undefined;
    let createdId = "";
    try {
      if (this.options.platform !== "win32") await chmod(scratch, 0o700);
      const envOverrides: Record<string, string> = { ...proxyEnv, AGY_CLI_DISABLE_AUTO_UPDATE: "true" };
      const args: string[] = [];
      if (tokenFile) {
        // Stage only the local OAuth token into a throwaway HOME so probing models does not
        // leave a scratch conversation in the user's real AGY history.
        const cliDir = path.join(scratch, ".gemini", "antigravity-cli");
        await mkdir(cliDir, { recursive: true, mode: 0o700 });
        const stagedToken = path.join(cliDir, tokenFile.fileName);
        sensitiveFiles.push(stagedToken);
        await writeFile(stagedToken, tokenFile.raw, { encoding: "utf8", mode: 0o600 });
        if (this.options.platform !== "win32") await chmod(stagedToken, 0o600);
        if (tokenFile.unified) {
          const stagedMarker = path.join(cliDir, AGY_UNIFIED_MARKER_FILE);
          sensitiveFiles.push(stagedMarker);
          await writeFile(stagedMarker, "", { encoding: "utf8", mode: 0o600 });
          if (this.options.platform !== "win32") await chmod(stagedMarker, 0o600);
        }
        envOverrides.HOME = scratch;
        envOverrides.USERPROFILE = scratch;
        envOverrides.AGY_CLI_FORCE_FILE_TOKEN_STORAGE = "1";
        envOverrides.AGY_ACP_FORCE_FILE_STORAGE = "1";
      }
      const env = this.isolatedBaseEnv(dir, envOverrides, false);
      poolProxy = await this.options.poolProxy?.(accountId, agyPoolSessionId(accountId));
      if (!poolProxy) throw new AgyError("invalid", "账号池未接入，请重新接入");
      args.push("--cloud_code_endpoint", poolProxy.endpoint);
      acp = AgyAcp.spawnDirect(executable, scratch, env, () => {}, () => {}, args, poolProxy);
      await acp.initialize();
      const response = await acp.request(
        "session/new",
        { cwd: scratch, mcpServers: [] },
        remainingTimeoutMs(deadlineAt, AGY_MODELS_TIMEOUT_MS) ?? budget,
      );
      if (!tokenFile && isAgyId(response.sessionId)) createdId = response.sessionId;
      const poolErr = poolProxy.lastError?.();
      if (poolErr) throw new AgyError("invalid", poolErr.message);
      const catalog = modelsFromSessionResponse(response);
      if (!catalog.models.length) throw new AgyError("invalid", "无法从账号池读取可用模型列表");
      return catalog;
    } catch (error) {
      const poolErr = poolProxy?.lastError?.();
      if (poolErr) throw new AgyError("invalid", poolErr.message);
      throw operationError(error);
    } finally {
      await acp?.close().catch(() => {});
      if (createdId) await deleteAgyConversation(dir, createdId).catch(() => {});
      await removeDirBestEffort(scratch, sensitiveFiles);
    }
  }

  async start(cwd: string, settings: CliLaunchOptions, team?: CliTeamStartMeta, target?: string | AgyAccountTarget): Promise<string> {
    const resolved = this.normalizeTarget(target);
    const dir = team ? this.workerDir(resolved.dir, resolved.accountId) : resolved.dir;
    if (!dir) throw new AgyError("conflict", "无法确认 Antigravity 工人账号");
    const session = this.session("", cwd, settings, dir, Boolean(team), resolved.builtIn, resolved.accountId, resolved.usesPool);
    const scopeEpoch = this.options.scopeEpoch?.() ?? 0;
    await this.withSessionOp(session, async () => {
      await this.withConnectingDir(resolved.dir, async () => {
        const acp = await this.connect(session, false);
        if (this.disposed || (session.usesPool && (session.cancelled || scopeEpoch !== (this.options.scopeEpoch?.() ?? 0)))) {
          this.processes.delete(acp);
          if (session.acp === acp) session.acp = undefined;
          void acp.close().catch(() => {});
          throw new AgyError("paused", "本机控制已暂停");
        }
        const now = this.now();
        session.at = now;
        session.idleSince = now;
        this.sessions.set(session.id, session);
      });
    });
    void this.syncProxyMetadata(session);
    this.options.changed();
    this.maybeCheckMemoryPressureOnSpawn(session.id);
    return session.id;
  }

  async resume(row: Pick<LocalSession, "nativeId" | "cwd" | "configDir">, settings: CliLaunchOptions, target?: AgyAccountTarget): Promise<void> {
    if (this.options.stdioProxy) await this.readySession(row.nativeId);
    if (!isAgyId(row.nativeId)) throw new AgyError("not_found", "找不到 Antigravity CLI 会话");
    const scopeEpoch = this.options.scopeEpoch?.() ?? 0;
    const known = this.sessions.get(row.nativeId);
    const workerAccount = this.accountForHistory(row.configDir);
    const ownedDir = known?.dir ?? this.native.get(row.nativeId)?.row.configDir;
    if (workerAccount || (ownedDir && this.accountForHistory(ownedDir))) {
      const key = (dir: string) => normalizeFsKey(dir, this.options.platform);
      if (!workerAccount || (ownedDir && key(ownedDir) !== key(row.configDir)) ||
          (this.workerAccountId(row.configDir) && this.workerAccountId(row.configDir) !== target?.accountId) ||
          (target && key(target.dir) !== key(workerAccount)) ||
          (target?.accountId && known?.accountId && target.accountId !== known.accountId)) {
        throw new AgyError("conflict", "Antigravity 工人会话与账号不匹配");
      }
    }
    if (known) {
      if (known.cancelled || this.sessions.get(row.nativeId) !== known) {
        throw new AgyError("stopped", "请先继续此 Antigravity CLI 会话");
      }
      if (!known.isWorker && this.options.isWorker?.(row.nativeId)) known.isWorker = true;
      if (!Object.keys(settings).length) {
        if (!known.active && known.acp && known.inFlightOps === 0 && known.connecting === 0) {
          const now = this.now();
          known.at = now;
          known.idleSince = now;
          known.activityEpoch += 1;
          this.armIdle(known);
        }
        return;
      }
      if (known.active) throw new AgyError("busy", "等当前轮结束后再更改 Antigravity 设置");
      const hadAcp = Boolean(known.acp);
      try {
        await this.withSessionOp(known, async () => {
          const acp = await this.connect(known, true);
          const effectiveSettings = settings.model && settings.effort === undefined && known.settings.effort
            ? { ...settings, effort: known.settings.effort }
            : settings;
          await this.configure(known, acp, effectiveSettings);
          const now = this.now();
          known.at = now;
          known.idleSince = now;
        });
      } catch (error) {
        throw operationError(error);
      } finally {
        this.options.changed();
      }
      if (!hadAcp && known.acp) this.maybeCheckMemoryPressureOnSpawn(known.id);
      return;
    }
    const session = this.session(
      row.nativeId,
      row.cwd,
      settings,
      workerAccount ? row.configDir : target?.dir || row.configDir,
      Boolean(this.options.isWorker?.(row.nativeId)),
      target?.builtIn,
      target?.accountId,
      target?.usesPool,
    );
    await this.withSessionOp(session, async () => {
      await this.withConnectingDir(session.workerAccount ?? session.dir, async () => {
        const acp = await this.connect(session, true);
        if (this.disposed || (session.usesPool && (session.cancelled || scopeEpoch !== (this.options.scopeEpoch?.() ?? 0)))) {
          this.processes.delete(acp);
          if (session.acp === acp) session.acp = undefined;
          void acp.close().catch(() => {});
          throw new AgyError("paused", "本机控制已暂停");
        }
        const now = this.now();
        session.at = now;
        session.idleSince = now;
        this.sessions.set(session.id, session);
      });
    });
    void this.syncProxyMetadata(session);
    this.options.changed();
    this.maybeCheckMemoryPressureOnSpawn(session.id);
  }

  private async refreshAfterMutation(targetDir: string): Promise<void> {
    try {
      await this.scan();
    } catch (error) {
      const targetErr = this.scanErrors.get(path.resolve(targetDir));
      if (targetErr !== undefined) throw targetErr;
      if (!this.scanErrors.size) throw error;
      // Another account directory failed to scan, while `targetDir` succeeded — do not fail this completed mutation.
    }
  }

  /** Natively archives or restores an Antigravity conversation in `annotations/<id>.pbtxt`. */
  async archiveSession(id: string, dir: string, archived: boolean): Promise<void> {
    if (this.options.stdioProxy) await this.readySession(id);
    if (!isAgyId(id)) throw new AgyError("not_found", "找不到 Antigravity 会话");
    const session = this.sessions.get(id);
    const targetDir = this.mutationDir(id, dir);
    if (archived) {
      if (session?.active) throw new AgyError("busy", "会话正在运行，请先停止后再归档");
      if (session) {
        session.cancelled = true;
        this.clearIdleTimer(session);
        await this.withSessionOp(session, async () => {
          await this.retire(session);
          if (this.sessions.get(id) === session) this.sessions.delete(id);
        });
        this.syncMemoryMonitor();
      }
    }
    await this.checkHistoryDir(targetDir);
    await setAgyArchived(targetDir, id, archived);
    await this.refreshAfterMutation(targetDir);
    this.options.changed();
  }

  /** Permanently deletes a local Antigravity conversation after confirming no live writer holds it. */
  async deleteSession(id: string, dir: string): Promise<void> {
    if (this.options.stdioProxy) await this.readySession(id);
    if (!isAgyId(id)) throw new AgyError("not_found", "找不到 Antigravity 会话");
    const session = this.sessions.get(id);
    if (session?.active) throw new AgyError("busy", "会话正在运行，请先停止后再删除");
    const targetDir = this.mutationDir(id, dir);
    await this.requireAvailableWriter(id, targetDir);
    if (session) {
      session.cancelled = true;
      this.clearIdleTimer(session);
      await this.withSessionOp(session, async () => {
        await this.retire(session);
        if (this.sessions.get(id) === session) this.sessions.delete(id);
      });
      this.syncMemoryMonitor();
    }
    const worker = await this.checkHistoryDir(targetDir);
    await deleteAgyConversation(targetDir, id);
    if (worker) forgetAgyWorker(targetDir, id);
    await this.refreshAfterMutation(targetDir);
    this.options.changed();
  }
  private async requireAvailableWriter(id: string, dir = this.sessionDir(id)): Promise<void> {
    await this.refreshWriters();
    if (dir === this.options.desktopDir) {
      // An open ACP client holds its own native presence lock during handoff.
      const locked = this.desktopWriters.unknown || this.desktopWriters.sessions.has(id.toLowerCase()) || this.native.get(id)?.working;
      if (this.writers.sessions.has(id.toLowerCase()) || (!this.sessions.get(id)?.acp && locked)) {
        throw new AgyError("open_elsewhere", "请先在 Antigravity 桌面端结束并关闭此会话");
      }
      return;
    }
    if (this.writers.unknown || this.writers.sessions.has(id.toLowerCase())) {
      throw new AgyError("open_elsewhere", "请先退出电脑上打开此会话的 Antigravity CLI");
    }
  }

  private scheduleWritersRefresh(): void {
    if (this.writersRefresh || this.disposed) return;
    const prevKey = `${this.writers.unknown}:${[...this.writers.sessions].sort().join(",")}|${this.desktopWriters.unknown}:${[...this.desktopWriters.sessions].sort().join(",")}`;
    this.writersRefresh = this.refreshWriters()
      .then(() => {
        if (this.disposed) return;
        const nextKey = `${this.writers.unknown}:${[...this.writers.sessions].sort().join(",")}|${this.desktopWriters.unknown}:${[...this.desktopWriters.sessions].sort().join(",")}`;
        if (nextKey !== prevKey) this.options.changed();
      })
      .catch(() => {})
      .finally(() => { this.writersRefresh = undefined; });
  }

  private async refreshWriters(): Promise<void> {
    const pids = new Set<number>();
    for (const process of this.processes) if (process.pid) pids.add(process.pid);
    [this.writers, this.desktopWriters] = await Promise.all([
      (this.options.writers ?? agyWriters)(this.options.platform, pids),
      this.options.desktopDir && [...this.native.values()].some(entry => entry.row.configDir === this.options.desktopDir)
        ? agyDesktopWriters(this.options.desktopDir, this.options.platform) : { sessions: new Set<string>(), unknown: true },
    ]);
    this.writersAt = Date.now();
  }

  private sessionDir(id: string): string {
    return this.sessions.get(id)?.dir ?? this.native.get(id)?.row.configDir ?? this.options.dir;
  }

  profileArgs(dir: string, isolated?: boolean): string[] {
    if (isolated !== true && dir === this.options.desktopDir) return ["--app-data-dir=antigravity"];
    if (isolated ?? this.isIsolatedDir(dir)) {
      const api = this.options.platform === "win32" ? path.win32 : path.posix;
      return ["--gemini-dir", api.dirname(dir), "--app-data-dir", api.basename(dir) || "antigravity-cli"];
    }
    return [];
  }

  private isIsolatedDir(dir: string): boolean {
    if (!dir || dir === this.options.dir || dir === this.options.desktopDir) return false;
    const key = normalizeFsKey(dir, this.options.platform);
    if (this.options.dir && key === normalizeFsKey(this.options.dir, this.options.platform)) return false;
    if (this.options.desktopDir && key === normalizeFsKey(this.options.desktopDir, this.options.platform)) return false;
    return true;
  }

  private isIsolatedTarget(dir: string, target?: { readonly builtIn?: boolean; readonly usesPool?: boolean }): boolean {
    if (target?.usesPool) return false;
    if (target?.builtIn === false) return true;
    if (target?.builtIn === true) return false;
    return this.isIsolatedDir(dir);
  }

  private isolatedBaseEnv(dir: string, overrides: Record<string, string | undefined>, isolated?: boolean): NodeJS.ProcessEnv {
    const env: NodeJS.ProcessEnv = { ...this.options.env };
    if (isolated ?? this.isIsolatedDir(dir)) {
      stripEnvVars(env, HOST_AUTH_STRIP_ENV_VARS, this.options.platform);
    }
    const cleanOverrides: Record<string, string> = {};
    for (const [k, v] of Object.entries(overrides)) {
      if (v !== undefined) cleanOverrides[k] = v;
    }
    assignEnvVars(env, cleanOverrides, this.options.platform);
    return env;
  }

  private profileEnv(dir: string, isolated?: boolean): Record<string, string> {
    if (!(isolated ?? this.isIsolatedDir(dir))) return {};
    const api = this.options.platform === "win32" ? path.win32 : path.posix;
    return agyIsolationEnv(api.dirname(dir), dir, this.options.env, this.options.platform);
  }

  private session(
    id: string,
    cwd: string,
    settings: CliLaunchOptions,
    dir = this.options.dir,
    isWorker = false,
    builtIn?: boolean,
    accountId?: string,
    usesPool?: boolean,
  ): Session {
    const workerAccount = this.accountForHistory(dir);
    return {
      id,
      dir,
      workerAccount,
      ...(builtIn !== undefined ? { builtIn } : {}),
      ...(accountId ? { accountId } : {}),
      ...(usesPool ? { usesPool: true } : {}),
      cwd,
      settings,
      isWorker: isWorker || !!workerAccount,
      at: this.now(),
      activityEpoch: 0,
      inFlightOps: 0,
      connecting: 0,
      cancelled: false,
      reclaiming: false,
      evicting: false,
      title: "",
      tails: [],
      allowed: new Set(),
      version: 0,
      count: 0,
    };
  }

  private async withSessionOp<T>(session: Session, fn: () => Promise<T>): Promise<T> {
    session.inFlightOps += 1;
    session.activityEpoch += 1;
    if (!session.active) {
      session.idleSince = undefined;
      this.clearIdleTimer(session);
    }
    this.syncMemoryMonitor();
    try {
      return await fn();
    } finally {
      session.inFlightOps = Math.max(0, session.inFlightOps - 1);
      if (
        !this.disposed &&
        session.id &&
        this.sessions.get(session.id) === session &&
        session.acp &&
        !session.active &&
        session.inFlightOps === 0 &&
        session.connecting === 0 &&
        !session.closing &&
        !session.evicting &&
        !session.reclaiming &&
        session.idle === undefined
      ) {
        session.idleSince = this.now();
        this.armIdle(session);
      } else {
        this.syncMemoryMonitor();
      }
    }
  }

  private lifecycle(message: string): void {
    try { this.options.onLifecycle?.(message); } catch { /* Telemetry is best effort. */ }
  }

  private bindWorkerProfile(session: Session, acp: AgyAcp) {
    const id = session.workerProfile;
    if (!id) return;
    acp.onClosed = async () => {
      if (session.workerProfile === id) session.workerProfile = undefined;
      await removeAgyWorkerProfile(id);
    };
  }

  private async connect(session: Session, resume: boolean): Promise<AgyAcp> {
    if (session.reclaiming || session.acp?.needsReattach) throw new AgyError("busy", "会话正在恢复");
    const scopeEpoch = this.options.scopeEpoch?.() ?? 0;
    const scopeValid = () => !this.disposed && !session.cancelled &&
      (!session.usesPool || scopeEpoch === (this.options.scopeEpoch?.() ?? 0));
    if (!scopeValid()) throw new AgyError("paused", "会话作用域已变更");
    if (session.opening) return await session.opening;
    if (session.acp) return session.acp;
    this.openingSessions.add(session);
    let finished = false;
    let openPromise!: Promise<AgyAcp>;
    openPromise = (async () => {
      const started = this.now();
      session.connecting += 1;
      session.activityEpoch += 1;
      session.idleSince = undefined;
      this.clearIdleTimer(session);
      this.syncMemoryMonitor();
      try {
        const account = session.workerAccount ?? session.dir;
        return await this.withConnectingDir(account, async () => {
          await session.closing;
          if (session.acp) return session.acp;
          if (!scopeValid()) throw new AgyError("paused", "会话作用域已变更");
          if (!this.enabled) throw new AgyError("cli_missing", "请安装或更新到 Antigravity CLI 1.5.15 以上");
          const isolated = this.isIsolatedTarget(account, session);
          const verifyDirNow = async (): Promise<AgyVerifiedDirIdentity | undefined> => {
            if (!this.options.verifyIsolatedDir) return undefined;
            try {
              const id = await this.options.verifyIsolatedDir(account, session.accountId);
              return id ?? undefined;
            } catch (error) {
              if (error instanceof AgyError) throw error;
              const code = error instanceof AccountConfigError ? error.code : "conflict";
              throw new AgyError(code, error instanceof Error ? error.message : "账号目录无效或发生冲突");
            }
          };
          let initialIdentity: AgyVerifiedDirIdentity | undefined;
          if (isolated) {
            initialIdentity = await verifyDirNow();
            const token = await readAgyTokenFile(initialIdentity?.effectiveReal ?? account, this.options.env, this.options.platform);
            if (!token) throw new AgyError("invalid", "请先在该电脑登录该 Antigravity 账号");
          }
          const pendingId = session.id || randomUUID();
          const [executable, proxy, teamEnv] = await Promise.all([
            this.options.executable(),
            this.proxyEnvironment(),
            this.options.teamEnv ? this.options.teamEnv(pendingId, session.isWorker).catch(() => ({})) : Promise.resolve({}),
          ]);
          if (!scopeValid()) throw new AgyError("paused", "会话作用域已变更");
          let launchDir = account;
          if (isolated) {
            const finalIdentity = await verifyDirNow();
            if ((initialIdentity || finalIdentity) && !sameAgyDirIdentity(initialIdentity, finalIdentity)) {
              throw new AgyError("conflict", "账号目录发生变更，请重试");
            }
            launchDir = finalIdentity?.effectiveReal ?? initialIdentity?.effectiveReal ?? account;
          }
          if (!scopeValid()) throw new AgyError("paused", "会话作用域已变更");
          const token = isolated || session.workerAccount || session.usesPool
            ? await readAgyTokenFile(launchDir, this.options.env, this.options.platform) : null;
          if (isolated && !token) throw new AgyError("invalid", "请先在该电脑登录该 Antigravity 账号");
          if (!scopeValid()) throw new AgyError("paused", "会话作用域已变更");
          // The first command notification may share a read with the session/new reply.
          let initialCommands: AgyRecord | undefined;
          let acp: AgyAcp;
          let poolProxy: AgyPoolSessionProxy | undefined;
          try {
            if (session.workerAccount) {
              if (this.accountForHistory(session.dir) !== account ||
                  !await agyWorkerDirectory(this.options.dataDir!, session.dir, !resume)) {
                throw new AgyError("conflict", "Antigravity 工人会话目录不可用");
              }
              const source = launchDir;
              const profile = await createAgyWorkerProfile(session.dir, source, token);
              session.workerProfile = profile.id;
              launchDir = profile.app;
              if (isolated) {
                const latest = await verifyDirNow();
                if ((initialIdentity || latest) && !sameAgyDirIdentity(initialIdentity, latest)) {
                  throw new AgyError("conflict", "账号目录发生变更，请重试");
                }
              }
              if (token) {
                const current = await readAgyTokenFile(source, this.options.env, this.options.platform);
                if (current?.fileName !== token.fileName || current.fingerprint !== token.fingerprint) {
                  throw new AgyError("conflict", "Antigravity 登录已变化，请重试");
                }
              }
              if (this.accountForHistory(session.dir) !== account) throw new AgyError("conflict", "账号目录发生变更，请重试");
              if (!scopeValid()) throw new AgyError("paused", "本机控制已暂停");
            }
            const poolAuthEnv: Record<string, string> = session.usesPool && token
              ? { AGY_CLI_FORCE_FILE_TOKEN_STORAGE: "1", AGY_ACP_FORCE_FILE_STORAGE: "1" }
              : {};
            const acpEnv = this.isolatedBaseEnv(launchDir, { ...proxy, ...this.profileEnv(launchDir, isolated), ...poolAuthEnv, ...teamEnv }, isolated);
            if (session.workerAccount) {
              stripEnvVars(acpEnv, ["ANTIGRAVITY_GEMINI_DIR", "ANTIGRAVITY_APP_DATA_DIR"], this.options.platform);
              assignEnvVars(acpEnv, { GEMINI_HOME: path.dirname(launchDir), ANTIGRAVITY_CLI_CONFIG_DIR: launchDir }, this.options.platform);
            }
            const args = this.profileArgs(launchDir, isolated || !!session.workerAccount);
            if (session.usesPool && session.accountId && this.options.poolProxy) {
              poolProxy = await this.options.poolProxy(session.accountId, session.id || pendingId);
              if (!scopeValid()) {
                await poolProxy?.close().catch(() => {});
                throw new AgyError("paused", "会话作用域已变更");
              }
              if (poolProxy) args.push("--cloud_code_endpoint", poolProxy.endpoint);
            }
            if (session.usesPool && !poolProxy) {
              throw new AgyError("invalid", "账号池未接入，请重新接入");
            }
            const onInbound = (method: string, params: AgyRecord, request: string | number | undefined) => {
              if (!session.id && request === undefined && method === "session/update" && agyRecord(params.update).sessionUpdate === "available_commands_update") {
                initialCommands = params;
              } else this.onRpc(session, acp, method, params, request);
            };
            const onDisc = () => this.disconnected(session, acp);
            // Pool forwarding is owned by this ACP process. Letting stdio-proxy
            // host a pool child would leave it pointing at a dead local port
            // after NexBot exits, so pool sessions always use a direct ACP.
            const proxyClient = session.usesPool ? undefined : this.getStdioProxy();
            acp = proxyClient
              ? await AgyAcp.spawnProxied(
                  proxyClient,
                  { executable, cwd: session.cwd, env: acpEnv, profileArgs: args, metadata: this.proxyMetadataFor(session) },
                  onInbound,
                  onDisc,
                )
              : AgyAcp.spawnDirect(executable, session.cwd, acpEnv, onInbound, onDisc, args, poolProxy);
            this.bindWorkerProfile(session, acp);
          } catch (error) {
            if (session.workerProfile) {
              await removeAgyWorkerProfile(session.workerProfile);
              session.workerProfile = undefined;
            }
            throw operationError(error);
          }
          const spawned = this.now();
          this.processes.add(acp);
          session.acp = acp;
          const abortIfCancelled = async (): Promise<void> => {
            if (scopeValid()) return;
            this.processes.delete(acp);
            await acp.close().finally(() => {
              if (acp.pid) this.options.onProcessExited?.(acp.pid);
            }).catch(() => {});
            throw new AgyError("paused", "本机控制已暂停");
          };
          try {
            await abortIfCancelled();
            await acp.initialize();
            const initialized = this.now();
            await abortIfCancelled();
            const base: Record<string, unknown> = { cwd: session.cwd, mcpServers: [] };
            const native = agyRecord(acp.capabilities.sessionCapabilities);
            const method = resume && native.resume && typeof native.resume === "object" ? "session/resume" : "session/load";
            if (resume && method === "session/load" && acp.capabilities.loadSession !== true) {
              throw new AgyError("invalid", "此 Antigravity CLI 版本无法续接会话");
            }
            if (!resume && !session.isWorker) {
              const prompt = sessionInstruction(this.options.teamConfig?.().dispatchMode ?? "prompt");
              if (prompt) base._meta = { antigravity: { systemPrompt: { append: prompt } } };
            }
            const response = resume
              ? await acp.request(method, { ...base, sessionId: session.id }, AGY_SESSION_OPEN_MS)
              : await acp.request("session/new", base, AGY_SESSION_OPEN_MS);
            await abortIfCancelled();
            if (!resume) {
              if (!isAgyId(response.sessionId)) throw new AgyError("invalid", "Antigravity CLI 返回了无效会话");
              session.id = response.sessionId;
              if (initialCommands) this.onRpc(session, acp, "session/update", initialCommands, undefined);
              initialCommands = undefined;
              if (pendingId !== session.id) this.options.onTeamBound?.(pendingId, session.id);
            }
            const opened = this.now();
            acp.poolProxy?.setSessionId?.(session.id);
            await this.configure(session, acp, session.settings, response, !resume);
            await abortIfCancelled();
            if (resume) {
              this.lifecycle(`resume worker=${session.isWorker} prepareAndSpawnMs=${spawned - started} handshakeMs=${initialized - spawned} loadMs=${opened - initialized} totalMs=${this.now() - started}`);
            }
            if (!resume && session.workerAccount) recordAgyWorker(session);
            void this.syncProxyMetadata(session);
            return acp;
          } catch (error) {
            const poolErr = acp.poolProxy?.lastError?.();
            await this.retire(session);
            if (poolErr && !(error instanceof AgyError && error.code === "paused")) {
              throw new AgyError("invalid", poolErr.message);
            }
            throw operationError(error);
          }
        });
      } finally {
        this.openingSessions.delete(session);
        finished = true;
        session.connecting = Math.max(0, session.connecting - 1);
        if (session.opening === openPromise) session.opening = undefined;
        this.syncMemoryMonitor();
      }
    })();
    if (!finished) session.opening = openPromise;
    return await openPromise;
  }

  private async configure(session: Session, acp: AgyAcp, settings: CliLaunchOptions, initial?: AgyRecord, newSession = false): Promise<void> {
    let response = initial ?? {};
    // Antigravity's own modes: `auto_edit` lets file edits through; asking and full access both run `default`, and
    // full access is answered by this executor (see `answer`). `auto_edit` goes in as the assistants' driver sets it.
    const wanted = settings.permissions === "edits" ? "auto_edit" : "default";
    if (newSession || settings.permissions === "ask" || settings.permissions === "edits") {
      const mode = chosenConfig(response, "mode", "mode");
      const current = agyString(mode.currentValue ?? agyRecord(response.modes).currentModeId);
      if ((!initial || current) && current !== wanted) {
        const configured = wanted === "default"
          ? await acp.request("session/set_mode", { sessionId: session.id, modeId: "default" })
          : await acp.request("session/set_config_option", { sessionId: session.id, configId: agyString(mode.id) || "mode", value: wanted });
        response = { ...response, ...configured };
      }
    }
    if (settings.permissions) session.settings.permissions = settings.permissions;
    for (const [kind, configId] of [["model", "model"], ["effort", "thought_level"]] as const) {
      const value = settings[kind];
      if (!value) continue;
      const option = chosenConfig(response, configId, configId);
      let desired = value;
      if (kind === "effort") {
        if (Array.isArray(response.configOptions) && !agyString(option.id)) {
          delete session.settings.effort;
          continue;
        }
        if (Array.isArray(option.options)) {
          const allowed = agyOptionValues(option.options).filter((level) => isCliEffort("agy", level));
          if (!allowed.length) {
            delete session.settings.effort;
            continue;
          }
          const resolved = resolveCliEffort("agy", allowed, value);
          if (!resolved) {
            delete session.settings.effort;
            continue;
          }
          desired = resolved;
        }
      }
      if (option.currentValue !== desired) {
        const configured = await acp.request("session/set_config_option", { sessionId: session.id, configId: agyString(option.id) || configId, value: desired });
        response = { ...response, ...configured };
      }
      session.settings[kind] = desired;
      if (kind === "model") session.model = nativeModel(response) ?? desired;
    }
    session.model = nativeModel(response) ?? session.model;
  }

  private disconnected(session: Session, acp: AgyAcp): void {
    if (!acp || session.acp !== acp) return;
    if (acp.needsReattach) {
      this.recovery = undefined;
      this.clearIdleTimer(session);
      session.activityEpoch++;
      this.syncMemoryMonitor();
      // Keep ownership, the active turn and its original RPCs. A stale
      // controller must not close a child now owned by its successor.
      if (session.active && !session.active.recoveryAttempted && !session.reclaiming &&
          !this.disposed && this.options.linked?.() && acp.belongsTo(this.getStdioProxy())) {
        session.active.recoveryAttempted = true;
        void this.reclaim().catch(() => {});
      }
      return;
    }
    session.acp = undefined;
    session.commands = undefined;
    session.idleSince = undefined;
    session.activityEpoch += 1;
    this.clearIdleTimer(session);
    for (const request of this.requests.values()) if (request.session === session) this.finishRequest(request, "gone");
    // Read before AgyAcp.close() tears down the local pool forwarding service,
    // even when the child exited while idle.
    const poolErr = acp.poolProxy?.lastError?.();
    if (session.active) {
      session.active.error = poolErr ? poolErr.message : "Antigravity CLI 已断开，当前轮结果未知";
      this.endTurn(session, session.active);
    }
    this.syncMemoryMonitor();
    // Leave the process classified as ours until the child group is gone.
    const closing = Promise.resolve().then(() => acp.close());
    session.closing = closing;
    void closing.then(
      () => {
        this.processes.delete(acp);
        if (acp.pid) this.options.onProcessExited?.(acp.pid);
        if (session.closing === closing) session.closing = undefined;
        this.syncMemoryMonitor();
      },
      () => { /* Retain the failure so this session cannot acquire a second writer. */ },
    );
  }

  private async retire(session: Session, targetAcp?: AgyAcp): Promise<void> {
    const acp = targetAcp ?? session.acp;
    if (acp && (!targetAcp || session.acp === targetAcp)) await acp.close();
    await session.closing;
  }

  private idleLimitMs(isWorker: boolean): number {
    const configured = isWorker ? this.options.workerIdleMs : this.options.idleMs;
    if (typeof configured === "number" && Number.isFinite(configured) && configured > 0) {
      return Math.trunc(configured);
    }
    return isWorker ? AGY_WORKER_IDLE_MS : AGY_IDLE_MS;
  }

  private isWorkerSession(session: Session): boolean {
    if (session.isWorker) return true;
    if (session.id && this.options.isWorker?.(session.id)) {
      session.isWorker = true;
      return true;
    }
    return false;
  }

  private hasPendingRequest(session: Session): boolean {
    for (const request of this.requests.values()) {
      if (request.session === session) return true;
    }
    return false;
  }

  private isSessionIdleAndUnprotected(session: Session): boolean {
    if (!session.id || !session.acp || session.acp.needsReattach) return false;
    if (session.active) return false;
    if (session.closing || session.evicting || session.reclaiming || session.opening) return false;
    if (session.connecting > 0 || session.inFlightOps > 0) return false;
    if (this.hasPendingRequest(session)) return false;
    if (session.acp.hasPendingRequests) return false;
    if (session.tails.some((turn) => !turn.completed)) return false;
    return true;
  }

  private isEvictableUnderPressure(session: Session, now: number, minIdleMs: number): boolean {
    if (this.disposed || this.reclaimingCount > 0) return false;
    if (!this.isSessionIdleAndUnprotected(session)) return false;
    // Do not discard the only handle to a worker waiting for its first task.
    if (this.isWorkerSession(session) && !session.count && !this.native.get(session.id)?.row.transcript) return false;
    const idleSince = session.idleSince ?? session.at;
    return now - idleSince >= minIdleMs;
  }

  private clearIdleTimer(session: Session): void {
    if (session.idle !== undefined) {
      clearTimeout(session.idle);
      session.idle = undefined;
    }
  }

  private async retireIdleSession(
    session: Session,
    targetAcp: AgyAcp,
    expectedEpoch: number,
    reason: "idle" | "memory_pressure",
  ): Promise<boolean> {
    // Re-verify synchronously right before starting retirement so no active, pending,
    // starting/closing, or recovering session can be killed across an await boundary.
    if (this.disposed) return false;
    if (this.sessions.get(session.id) !== session) return false;
    if (session.acp !== targetAcp) return false;
    if (session.activityEpoch !== expectedEpoch) return false;
    if (reason === "memory_pressure" && this.reclaimingCount > 0) return false;
    if (!this.isSessionIdleAndUnprotected(session)) return false;

    const worker = this.isWorkerSession(session);
    const idleMs = Math.max(0, this.now() - (session.idleSince ?? session.at));
    session.evicting = true;
    this.clearIdleTimer(session);
    try {
      await this.retire(session, targetAcp);
    } catch {
      // Keep the rejected closing promise on the managed session to block a second writer.
      return false;
    } finally {
      session.evicting = false;
      this.syncMemoryMonitor();
    }
    if (
      !this.disposed &&
      this.sessions.get(session.id) === session &&
      !session.active &&
      !session.acp &&
      !session.closing &&
      !session.opening &&
      session.connecting === 0 &&
      session.inFlightOps === 0 &&
      !session.reclaiming
    ) {
      session.tails = session.tails.filter((turn) => !turn.completed || Boolean(turn.error));
      if (!this.isWorkerSession(session) && session.count === 0 && !this.native.get(session.id)?.row.transcript) {
        this.sessions.delete(session.id);
        this.options.changed();
      }
    }
    this.lifecycle(`retire reason=${reason} worker=${worker} idleMs=${idleMs}`);
    return true;
  }

  private clearMemoryMonitorTimer(): void {
    if (this.memoryMonitorTimer !== undefined) {
      clearTimeout(this.memoryMonitorTimer);
      this.memoryMonitorTimer = undefined;
    }
    this.memoryMonitorDueAt = Number.POSITIVE_INFINITY;
  }

  private stopMemoryMonitor(): void {
    this.memoryMonitorGeneration += 1;
    this.clearMemoryMonitorTimer();
  }

  private hasPotentialPressureVictim(now: number, excludeId?: string, minIdleMs?: number): boolean {
    if (this.disposed || this.memoryConfig === null || this.reclaimingCount > 0) return false;
    const thresholdMs = minIdleMs ?? this.memoryConfig.criticalMinIdleMs;
    for (const session of this.sessions.values()) {
      if (excludeId && session.id === excludeId) continue;
      if (this.isEvictableUnderPressure(session, now, thresholdMs)) return true;
    }
    return false;
  }

  private collectEvictionCandidates(now: number): AgyEvictionCandidate[] {
    const candidates: AgyEvictionCandidate[] = [];
    for (const session of this.sessions.values()) {
      if (!this.isEvictableUnderPressure(session, now, 0)) continue;
      candidates.push({
        id: session.id,
        idleSince: session.idleSince ?? session.at,
        lastActivityAt: session.at,
        isWorker: this.isWorkerSession(session),
        activityEpoch: session.activityEpoch,
      });
    }
    return candidates;
  }

  private syncMemoryMonitor(urgent = false): void {
    if (this.disposed || this.memoryConfig === null || this.reclaimingCount > 0) {
      this.clearMemoryMonitorTimer();
      return;
    }
    const now = this.now();
    let earliestEligibleAt = Number.POSITIVE_INFINITY;
    for (const session of this.sessions.values()) {
      if (!this.isEvictableUnderPressure(session, now, 0)) continue;
      const eligibleAt = (session.idleSince ?? session.at) + this.memoryConfig.criticalMinIdleMs;
      if (eligibleAt < earliestEligibleAt) earliestEligibleAt = eligibleAt;
    }
    if (!Number.isFinite(earliestEligibleAt)) {
      this.clearMemoryMonitorTimer();
      return;
    }
    if (this.memoryCheckInFlight) return;
    const baseInterval = urgent ? this.memoryConfig.recheckIntervalMs : this.memoryConfig.checkIntervalMs;
    const cooldownRemaining = this.lastEvictAt === Number.NEGATIVE_INFINITY
      ? 0
      : Math.max(0, this.lastEvictAt + this.memoryConfig.evictCooldownMs - now);
    const eligibleWait = Math.max(0, earliestEligibleAt - now);
    const delay = Math.max(1, baseInterval, cooldownRemaining, eligibleWait);
    const nextDueAt = now + delay;
    if (this.memoryMonitorTimer !== undefined && this.memoryMonitorDueAt <= nextDueAt) return;
    this.clearMemoryMonitorTimer();
    const generation = this.memoryMonitorGeneration;
    this.memoryMonitorDueAt = nextDueAt;
    this.memoryMonitorTimer = setTimeout(() => {
      this.memoryMonitorTimer = undefined;
      this.memoryMonitorDueAt = Number.POSITIVE_INFINITY;
      if (this.disposed || generation !== this.memoryMonitorGeneration) return;
      void this.reclaimUnderMemoryPressure("timer");
    }, delay);
    this.memoryMonitorTimer.unref();
  }

  private maybeCheckMemoryPressureOnSpawn(excludeId?: string): void {
    if (this.disposed || this.memoryConfig === null || this.reclaimingCount > 0 || this.memoryCheckInFlight) return;
    const now = this.now();
    if (this.lastEvictAt !== Number.NEGATIVE_INFINITY && now - this.lastEvictAt < this.memoryConfig.evictCooldownMs) return;
    if (!this.hasPotentialPressureVictim(now, excludeId)) return;
    void this.reclaimUnderMemoryPressure("spawn");
  }

  private async getHostMemorySample(
    now: number,
    config: AgyResolvedMemoryPressureConfig,
    trigger: "timer" | "reported" | "spawn" | "manual",
  ): Promise<AgyNormalizedMemorySample | null> {
    const isReusable = (sample: AgyNormalizedMemorySample | null | undefined, ttlMs: number): sample is AgyNormalizedMemorySample =>
      Boolean(sample && now - sample.sampledAt <= ttlMs && sample.sampledAt > this.lastEvictAt);

    let external: AgyNormalizedMemorySample | null = null;
    if (isReusable(this.reportedMemory, config.sampleTtlMs)) {
      external = this.reportedMemory;
    }
    if (this.options.hostMemory) {
      try {
        const pulled = evaluateMemoryPressure(this.options.hostMemory(), now, config.thresholds);
        if (isReusable(pulled, config.sampleTtlMs) && (!external || pulled.sampledAt >= external.sampledAt)) {
          external = pulled;
        }
      } catch {
        // Ignore failing external telemetry getter and fall back safely.
      }
    }
    if (external) return external;

    const fallbackTtl = trigger === "spawn" ? Math.min(config.sampleTtlMs, 10_000) : 0;
    if (fallbackTtl > 0 && isReusable(this.cachedFallbackMemory, fallbackTtl)) {
      return this.cachedFallbackMemory;
    }

    let raw: AgyHostMemorySample | null | undefined;
    try {
      raw = config.sampleMemory
        ? await config.sampleMemory()
        : await sampleHostMemory({ platform: process.platform, env: this.options.env, now });
    } catch {
      return null;
    }
    const normalized = evaluateMemoryPressure(raw, this.now(), config.thresholds);
    if (!isReusable(normalized, config.sampleTtlMs)) return null;
    this.cachedFallbackMemory = normalized;
    return normalized;
  }

  private reclaimUnderMemoryPressure(trigger: "timer" | "reported" | "spawn" | "manual"): Promise<string[]> {
    if (this.disposed || this.memoryConfig === null) return Promise.resolve([]);
    if (this.memoryCheckInFlight) return this.memoryCheckInFlight;
    const config = this.memoryConfig;
    const generation = this.memoryMonitorGeneration;
    this.clearMemoryMonitorTimer();
    const startNow = this.now();
    if (
      this.reclaimingCount > 0 ||
      !this.hasPotentialPressureVictim(startNow) ||
      (this.lastEvictAt !== Number.NEGATIVE_INFINITY && startNow - this.lastEvictAt < config.evictCooldownMs)
    ) {
      this.syncMemoryMonitor(false);
      return Promise.resolve([]);
    }
    let finished = false;
    let run!: Promise<string[]>;
    run = (async (): Promise<string[]> => {
      let urgentRecheck = false;
      try {
        const sample = await this.getHostMemorySample(startNow, config, trigger);
        if (this.disposed || generation !== this.memoryMonitorGeneration || this.reclaimingCount > 0) return [];
        if (!sample || sample.level === "none") return [];

        const evalNow = this.now();
        const candidates = this.collectEvictionCandidates(evalNow);
        const selected = selectPressureEvictionCandidates(candidates, sample.level, evalNow, config);
        if (selected.length === 0) return [];

        const evicted: string[] = [];
        for (const candidate of selected) {
          if (this.disposed || generation !== this.memoryMonitorGeneration || this.reclaimingCount > 0) break;
          const session = this.sessions.get(candidate.id);
          if (!session?.acp || session.activityEpoch !== candidate.activityEpoch) continue;
          const minIdleMs = sample.level === "critical" ? config.criticalMinIdleMs : config.highMinIdleMs;
          const checkNow = this.now();
          if (!this.isEvictableUnderPressure(session, checkNow, minIdleMs)) continue;
          // A previous retirement awaited the child exit. During that time the
          // remaining live set or a conversation's role may have changed.
          if (evicted.length && sample.level === "high" &&
              !selectPressureEvictionCandidates(this.collectEvictionCandidates(checkNow), sample.level, checkNow, config)
                .some(next => next.id === candidate.id)) continue;
          const idleSince = session.idleSince ?? session.at;
          const targetAcp = session.acp;
          const epoch = session.activityEpoch;
          const ok = await this.retireIdleSession(session, targetAcp, epoch, "memory_pressure");
          if (!ok) continue;
          this.lastEvictAt = this.now();
          this.cachedFallbackMemory = undefined;
          evicted.push(candidate.id);
          try {
            config.onEvicted?.({
              sessionId: candidate.id,
              level: sample.level,
              idleMs: Math.max(0, checkNow - idleSince),
              sample,
            });
          } catch {
            // Never break reclamation over an observer error.
          }
        }
        if (evicted.length > 0 && this.hasPotentialPressureVictim(this.now())) {
          urgentRecheck = true;
        }
        return evicted;
      } finally {
        finished = true;
        if (this.memoryCheckInFlight === run) this.memoryCheckInFlight = undefined;
        this.syncMemoryMonitor(urgentRecheck);
      }
    })();
    if (!finished) this.memoryCheckInFlight = run;
    return run;
  }

  private armIdle(session: Session, delayOverride?: number): void {
    this.clearIdleTimer(session);
    if (!session.acp || this.disposed) {
      this.syncMemoryMonitor();
      return;
    }
    const acp = session.acp;
    if (session.idleSince === undefined) session.idleSince = this.now();
    const delay = delayOverride !== undefined
      ? Math.max(0, Math.trunc(delayOverride))
      : this.idleLimitMs(this.isWorkerSession(session));
    session.idle = setTimeout(() => {
      session.idle = undefined;
      if (this.disposed || session.acp !== acp || this.sessions.get(session.id) !== session) {
        this.syncMemoryMonitor();
        return;
      }
      // A turn, approval, or in-flight operation is active when the timer fires: look again after another idle period.
      if (!this.isSessionIdleAndUnprotected(session)) {
        if (session.acp === acp && !this.disposed) this.armIdle(session);
        return;
      }
      void this.retireIdleSession(session, acp, session.activityEpoch, "idle");
    }, delay);
    session.idle.unref();
    this.syncMemoryMonitor();
  }

  async send(id: string, text: string, steer = false, replacement?: ReplacementControl, plainText = false): Promise<{ turn: number; started: boolean }> {
    if (this.options.stdioProxy) await this.readySession(id);
    const session = this.sessions.get(id);
    if (!session) throw new AgyError("stopped", "请先继续此 Antigravity CLI 会话");
    let turn = session.active;
    if (steer && (!turn || turn.stopping)) throw new AgyError("turn_changed", "目标轮次已经结束");
    if (replacement && (steer || !turn || turn.stopping || !session.acp)) throw new AgyError("turn_changed", "目标轮次已经结束");
    if (!steer && !replacement && turn) throw new AgyError("busy", "当前轮次还在运行");
    const hadAcp = Boolean(session.acp);
    const result = await this.withSessionOp(session, async () => {
      const acp = await this.connect(session, true);
      const content = plainText
        ? { text, prompt: [{ type: "text", text }] }
        : await promptContent(text, this.options.origin(), agyRecord(acp.capabilities.promptCapabilities).image === true);
      if (steer && session.active !== turn) throw new AgyError("turn_changed", "目标轮次已经结束");
      const current = () => !this.disposed && this.sessions.get(id) === session && session.acp === acp &&
        !session.reclaiming && !acp.needsReattach && acp.belongsTo(this.getStdioProxy());
      if (!current()) throw new AgyError("busy", "会话已变更");
      const bound = () => current() && replacement?.current();
      if (replacement) {
        if (!bound() || !turn || session.active !== turn || turn.stopping) throw new AgyError("turn_changed", "目标轮次已经结束");
        await replacement.interrupt();
        if (!bound() || !turn.cancelled || turn.error || session.active) throw new AgyError("turn_changed", "目标轮次已经结束");
        turn = undefined;
      }
      this.clearIdleTimer(session);
      if (!turn) {
        const baseUnit = (await agyLastStep(session.dir, id)) ?? -1;
        if (!current()) throw new AgyError("busy", "会话已变更");
        if (replacement && !bound()) throw new AgyError("turn_changed", "目标轮次已经结束");
        if (session.active) throw new AgyError("busy", "当前轮次还在运行");
        turn = { baseUnit, nextSlot: 0, startedAt: this.now(), waiting: 0, stopping: false, completed: false, version: 0, items: [], calls: new Map(), promptIds: [] };
        session.active = turn;
        session.tails.push(turn);
        if (session.tails.length > MAX_RECENT_TURNS) session.tails.shift();
        session.count += 1;
      }
      const active = turn;
      const turnNumber = session.count;
      const ts = this.now();
      session.title ||= clipUnits(revisedUserText(content.text).trim().split("\n", 1)[0], CLI_LIMITS.title);
      session.at = ts;
      session.idleSince = undefined;
      active.lastText = undefined;
      active.items.push({ ...buildUserItem({ id: randomUUID(), ts, text: content.text }), seq: allocateOverlaySeq(active, session.tails) });
      active.version++;
      active.waiting++;
      acp.poolProxy?.clearLastError?.();
      const call = acp.prompt({ sessionId: id, prompt: content.prompt });
      active.promptIds.push(call.id);
      void this.syncProxyMetadata(session);
      void call.result.then(
        (res) => this.promptSettled(session, active, res, undefined, call.id),
        (error) => this.promptSettled(session, active, {}, error, call.id),
      );
      this.options.changed();
      try { await call.written; } catch { throw new AgyError("unknown", "写入 Antigravity CLI 的结果未知"); }
      return { turn: turnNumber, started: !steer };
    });
    if (!hadAcp && session.acp) this.maybeCheckMemoryPressureOnSpawn(session.id);
    return result;
  }

  async interrupt(id: string): Promise<{ outcome: string }> {
    if (this.options.stdioProxy) await this.readySession(id);
    const session = this.sessions.get(id);
    const turn = session?.active;
    if (!session?.acp || !turn) throw new AgyError("turn_changed", "目标轮次已经结束");
    const acp = session.acp;
    turn.stopping = true;
    await this.withSessionOp(session, async () => {
      try { await acp.cancel(id); } catch { throw new AgyError("unknown", "Antigravity CLI 停止结果未知"); }
      for (const request of this.requests.values()) if (request.session === session) this.finishRequest(request, "gone", request.cancel);
      if (session.active === turn && !turn.cancelTimer) {
        turn.cancelTimer = setTimeout(() => {
          if (session.active === turn) void this.retire(session).catch(() => {});
        }, CANCEL_GRACE_MS);
        turn.cancelTimer.unref();
      }
    });
    return { outcome: "sent" };
  }

  async answer(args: CliOpArgs["answer"]): Promise<{ outcome: string }> {
    const request = this.requests.get(args.id);
    if (request && this.options.stdioProxy) await this.readySession(request.session.id);
    if (!request || this.requests.get(args.id) !== request) throw new AgyError("not_found", "此请求已关闭");
    return await this.withSessionOp(request.session, async () => {
      const result = request.answer(args);
      this.finishRequest(request, "nexbot");
      const outcomes = await Promise.allSettled(request.replies.map((reply) => reply(result)));
      if (!outcomes.some((outcome) => outcome.status === "fulfilled")) {
        throw new AgyError("unknown", "Antigravity CLI 未确认答复");
      }
      return { outcome: "delivered" };
    });
  }

  private promptSettled(session: Session, turn: Turn, response: AgyRecord, error?: unknown, rpcId?: number): void {
    if (this.disposed || this.sessions.get(session.id) !== session || session.active !== turn) return;
    if (rpcId !== undefined) {
      const idx = turn.promptIds.indexOf(rpcId);
      if (idx >= 0) turn.promptIds.splice(idx, 1);
    }
    turn.waiting--;
    if (error) {
      const poolErr = session.acp?.poolProxy?.lastError?.();
      turn.error = poolErr ? poolErr.message : safeError(error);
    } else if (response.error !== undefined) {
      const msg = extractAgyError(response.error);
      if (msg) turn.error = safeError(msg);
    }
    if (!turn.error && turn.midTurnError) {
      turn.error = turn.midTurnError;
    }
    if (response.stopReason === "cancelled") {
      turn.stopping = true;
      turn.cancelled = true;
    }
    if (turn.waiting <= 0) {
      if (!turn.stopping && !turn.error && session.id) {
        const found = agyTurnErrorSinceSync(session.dir, session.id, turn.baseUnit);
        if (found) turn.error = safeError(found);
      }
      this.endTurn(session, turn);
    }
  }

  private endTurn(session: Session, turn: Turn): void {
    if (session.active !== turn) return;
    clearTimeout(turn.cancelTimer);
    for (const request of this.requests.values()) if (request.session === session) this.finishRequest(request, "gone");
    const endedAt = this.now();
    if (turn.error) {
      turn.items.push({ ...buildNoticeItem({ id: randomUUID(), ts: endedAt, level: "error", text: turn.error }), seq: allocateOverlaySeq(turn, session.tails) });
    } else if (turn.stopping) {
      turn.items.push({ kind: "turn", id: randomUUID(), ts: endedAt, phase: "aborted", seq: allocateOverlaySeq(turn, session.tails) });
    }
    for (const tool of turn.calls.values()) if (tool.status === "running") tool.status = turn.stopping || turn.error ? "error" : "ok";
    turn.version++;
    turn.completed = true;
    turn.endedAt = endedAt;
    session.active = undefined;
    session.at = endedAt;
    if (session.workerAccount) {
      try { recordAgyWorker(session); } catch { /* The initial record still permits cold discovery. */ }
    }
    session.idleSince = session.acp ? endedAt : undefined;
    session.activityEpoch += 1;
    void this.syncProxyMetadata(session);
    this.armIdle(session);
    this.options.changed();
    this.options.ended(session.id, session.count, turn.stopping ? "interrupted" : turn.error ? "error" : "end", turn.error);
  }

  private onRpc(session: Session, acp: AgyAcp, method: string, params: AgyRecord, rpcId: string | number | undefined): void {
    if (session.acp !== acp || params.sessionId !== session.id || !session.id || this.disposed) {
      if (rpcId !== undefined) void acp.refuse(rpcId, -32602).catch(() => {});
      return;
    }
    session.activityEpoch += 1;
    if (method === "session/update" && rpcId === undefined) {
      this.update(session, agyRecord(params.update));
      return;
    }
    if (rpcId === undefined) return;
    const reply = (result: unknown) => acp.respond(rpcId, result);
    if (method === "session/request_permission") this.permission(session, params, reply);
    // a form is the default mode (MCP), so a request that names none is one
    else if (method === "elicitation/create" && (params.mode === undefined || params.mode === "form")) this.question(session, params, reply);
    else void acp.refuse(rpcId).catch(() => {});
  }

  private update(session: Session, update: AgyRecord): void {
    if (update.sessionUpdate === "available_commands_update") {
      const commands = new Map<string, SkillOption>();
      for (const entry of agyArray(update.availableCommands)) {
        const row = agyRecord(entry);
        const name = agyString(row.name).replace(/^\//, "");
        if (name.length > 128 || !skillCommandName.test(name) || commands.has(name)) continue;
        commands.set(name, { name, description: clipUnits(agyString(row.description), 300) });
        if (commands.size === SKILL_LIMIT) break;
      }
      session.commands = [...commands.values()];
      return;
    }
    if (update.sessionUpdate === "config_option_update" || update.sessionUpdate === "session_info_update") {
      session.model = nativeModel(update) ?? session.model;
      session.title = clipUnits(agyString(update.title), CLI_LIMITS.title) || session.title;
      this.options.changed();
    }
    const turn = session.active;
    if (!turn) return;
    if (update.sessionUpdate === "agent_message_chunk" || update.sessionUpdate === "agent_thought_chunk") {
      const text = agyRecord(update.content).text;
      if (typeof text !== "string" || !text) return;
      const kind = update.sessionUpdate === "agent_message_chunk" ? "assistant" : "thinking";
      const previous = turn.lastText;
      if (previous?.kind === kind) {
        appendItemText(previous, text);
      } else {
        const next: NonNullable<Turn["lastText"]> = kind === "thinking"
          ? { ...buildThinkingItem({ id: randomUUID(), ts: Date.now(), text }), seq: allocateOverlaySeq(turn, session.tails) }
          : { ...buildAssistantItem({ id: randomUUID(), ts: Date.now(), text }), seq: allocateOverlaySeq(turn, session.tails) };
        turn.lastText = next;
        turn.items.push(next);
      }
      if (session.id) {
        this.options.onStreamChunk?.(session.id, { model: session.model, text, turnStartedAt: turn.startedAt });
      }
    } else if (update.sessionUpdate === "tool_call" || update.sessionUpdate === "tool_call_update") {
      const callId = agyString(update.toolCallId);
      if (!callId) return;
      if (session.id && turn.lastText) {
        this.options.onStreamDone?.(session.id, { model: session.model });
      }
      turn.lastText = undefined;
      let item = turn.calls.get(callId);
      if (!item) {
        item = { ...buildToolItem({ id: randomUUID(), ts: Date.now(), name: "Antigravity", status: "running" }), seq: allocateOverlaySeq(turn, session.tails) };
        turn.calls.set(callId, item);
        turn.items.push(item);
      }
      updateToolItem(item, {
        name: agyString(update.title) || undefined,
        status: update.status === "completed" ? "ok" : update.status === "failed" ? "error" : undefined,
        rawInput: update.rawInput,
        rawOutput: update.rawOutput,
      });
    } else if (update.sessionUpdate === "error" || update.error !== undefined) {
      const message = extractAgyError(update.error ?? update.content ?? update);
      if (message) turn.midTurnError = safeError(message);
    } else return;
    turn.version++;
  }

  private permission(session: Session, params: AgyRecord, reply: (result: unknown) => Promise<void>): void {
    const toolCall = agyRecord(params.toolCall);
    const toolCallId = agyString(toolCall.toolCallId);
    const opts = agyArray(params.options).map(agyRecord);
    const allow = agyString(opts.find((option) => option.kind === "allow_once")?.optionId);
    const deny = agyString(opts.find((option) => option.kind === "reject_once")?.optionId);
    const cancelled = { outcome: { outcome: "cancelled" } };
    const selected = (id: string) => id ? { outcome: { outcome: "selected", optionId: id } } : cancelled;
    if (session.active?.stopping) { void reply(cancelled).catch(() => {}); return; }
    const input = toolCall.rawInput === undefined ? "" : JSON.stringify(toolCall.rawInput);
    const key = input.length > 0 && input.length <= CLI_LIMITS.requestDetail ? `${agyString(toolCall.title)}\n${input}` : "";
    const rawInput = agyRecord(toolCall.rawInput);
    const toolKind = agyString(toolCall.kind);
    const cmdLine = agyString(rawInput.CommandLine);
    const cmdShort = agyString(rawInput.command);
    const consistentCmd = !cmdLine || !cmdShort || cmdLine === cmdShort;
    const rawCmd = consistentCmd ? (cmdLine || cmdShort) : "";
    const cmdCwd = agyString(rawInput.Cwd ?? rawInput.cwd);
    const cwdAllowed = !cmdCwd || isInsideDir(session.cwd, cmdCwd, this.options.platform);
    const allowNex =
      (this.options.teamConfig?.().allowNexInAsk ?? true) &&
      (!toolKind || toolKind === "execute") &&
      cwdAllowed &&
      isSafeAutoApproveNexCommand(rawCmd, cmdCwd || session.cwd, this.options.platform);
    if (allow && (session.settings.permissions === "full" || allowNex || (key && session.allowed.has(key)))) {
      void reply(selected(allow)).catch(() => {});
      return;
    }
    this.openRequest(session, {
      kind: "permission", tool: "Antigravity",
      summary: truncateUtf8(agyString(toolCall.title), SUMMARY_MAX),
      detail: clipUnits(input, CLI_LIMITS.requestDetail),
      ...(key && allow ? { always: true } : {}),
    }, reply, cancelled, (args) => {
      if (args.always && args.decision === "allow" && key && allow && session.allowed.size < 128) session.allowed.add(key);
      return selected(args.decision === "allow" ? allow : deny);
    }, toolCallId ? `perm:${toolCallId}` : undefined);
  }

  private question(session: Session, params: AgyRecord, reply: (result: unknown) => Promise<void>): void {
    const cancel = { action: "cancel" };
    const elicitationId = agyString(params.elicitationId);
    const fields = elicitationFields(params.requestedSchema, agyString(params.message));
    if (session.active?.stopping || !fields) { void reply(cancel).catch(() => {}); return; }
    this.openRequest(session, {
      kind: "question", tool: "Antigravity",
      summary: truncateUtf8(agyString(params.message) || fields[0]!.label, SUMMARY_MAX),
      questions: elicitationQuestions(fields),
    }, reply, cancel, (args) => {
      if (args.decision !== "allow") return { action: "decline" };
      try {
        return { action: "accept", content: elicitationContent(fields, args.answers, args.message) };
      } catch (error) {
        if (error instanceof ElicitationAnswerError) throw new AgyError("invalid", error.message);
        throw error;
      }
    }, elicitationId ? `q:${elicitationId}` : undefined);
  }

  private openRequest(
    session: Session, fields: Omit<CliRequestWire, "id" | "ref" | "expiresAt">,
    reply: (result: unknown) => Promise<void>, cancel: unknown, answer: Request["answer"], nativeKey?: string,
  ): void {
    if (nativeKey) {
      for (const existing of this.requests.values()) {
        if (existing.session === session && existing.nativeKey === nativeKey) {
          existing.replies.push(reply);
          return;
        }
      }
    }
    const wire = {
      ...fields, id: randomUUID(), ref: cliRef("agy", session.id), expiresAt: this.now() + REQUEST_MS,
    };
    if (!session.active || this.requests.size >= CLI_LIMITS.requestsPerSession || !parseDeviceCliMessage({ type: "cli.request", ...wire })) {
      void reply(cancel).catch(() => {});
      return;
    }
    const timer = setTimeout(() => this.finishRequest(request, "timeout", cancel), REQUEST_MS);
    timer.unref();
    const request: Request = { wire, timer, session, nativeKey, cancel, replies: [reply], answer, announced: false };
    this.requests.set(wire.id, request);
    session.activityEpoch += 1;
    this.syncMemoryMonitor();
    this.options.changed();
    if (this.isLinked() && this.emitMessage({ type: "cli.request", ...wire })) {
      request.announced = true;
    }
  }

  private finishRequest(request: Request, resolvedBy: CliRequestResolvedBy, respond?: unknown): void {
    if (!this.requests.delete(request.wire.id)) return;
    clearTimeout(request.timer);
    if (respond !== undefined) {
      for (const reply of request.replies) void reply(respond).catch(() => {});
    }
    if (resolvedBy === "nexbot") {
      this.emitMessage({ type: "cli.request.resolved", id: request.wire.id, by: resolvedBy });
    } else if (request.announced || resolvedBy === "gone") {
      const sent = (this.isLinked() || resolvedBy === "gone") && this.emitMessage({ type: "cli.request.resolved", id: request.wire.id, by: resolvedBy });
      if (!sent) this.recordUnsent(request.wire.id, resolvedBy);
    }
    this.syncMemoryMonitor();
    this.options.changed();
  }

  /** A watch polls only the open session. ACP items cover the gap before AGY exports native steps. */
  async marker(id: string): Promise<string> {
    const file = await agyTranscript(this.sessionDir(id), id);
    const info = file ? await stat(file).catch(() => null) : null;
    const tail = this.sessions.get(id)?.tails ?? [];
    return `${file}:${info?.size ?? 0}:${info?.mtimeMs ?? 0}:${tail.map((turn) => `${turn.startedAt}:${turn.version}`).join(",")}`;
  }

  /** Keep the line and native-id index only for the lifetime of the watch/read.
   * An ACP text delta must not rescan the entire exported history. */
  openHistory(id: string) {
    let current: { path: string; ino: number; size: number; mtimeMs: number; reader: TranscriptReader } | undefined;
    let closed = false;
    return {
      close: () => { closed = true; current?.reader.close(); current = undefined; },
      page: async (options: { before?: string; limit: number }): Promise<ReaderPage> => {
        const file = await agyTranscript(this.sessionDir(id), id);
        const info = file ? await stat(file).catch(() => undefined) : undefined;
        if (closed) return { items: [], more: false };
        if (current && (!info || file !== current.path || info.ino !== current.ino || info.size < current.size ||
          (info.size === current.size && info.mtimeMs !== current.mtimeMs))) {
          current.reader.close();
          current = undefined;
        }
        if (info) {
          const reader = current?.reader ?? new TranscriptReader({ path: file, engine: "agy", watch: false });
          current = { path: file, ino: info.ino, size: info.size, mtimeMs: info.mtimeMs, reader };
        }
        const reader = current?.reader;
        return overlayPage(
          async query => await reader?.page(query) ?? { items: [], more: false },
          async () => await agyLastStep(this.sessionDir(id), id) ?? -1,
          this.sessions.get(id), options,
        );
      },
    };
  }

  async page(id: string, options: { before?: string; limit?: number } = {}, limit = options.limit ?? 40): Promise<ReaderPage> {
    const history = this.openHistory(id);
    try { return await history.page({ ...options, limit }); } finally { history.close(); }
  }
}
