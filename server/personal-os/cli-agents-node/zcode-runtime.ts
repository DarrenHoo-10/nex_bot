// Managed ZCode runtime over ZCode's stdio NDJSON `app-server` protocol
// (modeled on `agy.ts`). Handles session discovery (SQLite + live managed
// sessions), creating/resuming sessions, streaming replies, steering,
// interrupts, permission/question cards, model catalog and skills.
import { createHash, randomUUID } from "node:crypto";
import { mkdir, realpath, writeFile } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import {
  CLI_EFFORTS,
  CLI_LIMITS,
  CLI_MODEL_LIMITS,
  MAX_SESSIONS,
  PAGE_SIZE,
  SUMMARY_MAX,
  cliRef,
  isCliEffort,
  isCliModel,
  isCliNativeId,
  parseDeviceCliMessage,
  truncateUtf8,
  type CliContextUsage,
  type CliEngine,
  type CliErrorCode,
  type CliItem,
  type CliLaunchOptions,
  type CliModelCatalog,
  type CliModelProviderKind,
  type CliOpArgs,
  type CliPermissionMode,
  type CliRequestQuestion,
  type CliRequestResolvedBy,
  type CliRequestWire,
  type CliTurnReason,
  type DeviceCliMessage,
  type SkillOption,
} from "../../../shared/cli-agents.ts";
import { downloadCliMedia } from "./attachment-download.ts";
import { CLI_IMAGE_PREFIX, mapCliImageLinks, videoExtensionForMime } from "../../../shared/cli-images.ts";
import { execCli } from "../../procs.ts";
import {
  appendItemText,
  buildAssistantItem,
  buildNoticeItem,
  buildThinkingItem,
  buildToolItem,
  buildUserItem,
  clipUnits,
  updateToolItem,
  type LocalSession,
  type TranscriptImage,
} from "./items.ts";
import type { ReaderPage } from "./reader.ts";
import { revisedUserText, type ReplacementControl } from "./regeneration.ts";
import { allocateOverlaySeq, overlayPage } from "./session-ledger.ts";
import type { StdioProxyClient } from "./stdio-proxy.ts";
import { prependPath } from "./team-cli.ts";
import {
  ZcodeAppServer,
  ZcodeProtocolError,
  asZcodeArray,
  asZcodeRecord,
  asZcodeString,
  type ZcodeRecord,
  type ZcodeRpcId,
} from "./zcode-protocol.ts";
import {
  ZcodeDb,
  defaultZcodeHome,
  personalProviderConfigPath,
  readZcodeProviderMeta,
  resolveZcodeDbPath,
  resolveZcodeLaunch,
  type ZcodeHostChannel,
  type ZcodeLaunchSpec,
  type ZcodeProviderConfigMeta,
  type ZcodeSessionRow,
} from "./zcode.ts";

const IDLE_MS = 5 * 60_000;
const REQUEST_MS = 5 * 60_000;
const CANCEL_GRACE_MS = 6000;
// Keep an unsaved turn intact for cursor paging; release it on native settlement.
const MAX_RECENT_TURNS = 8;
const MODEL_TTL = 60_000;
const V4_ATTACHMENT_CHUNK_BYTES = 512 * 1024;

export class ZcodeError extends Error {
  constructor(
    readonly code: CliErrorCode,
    message: string,
  ) {
    super(message);
  }
}

export interface ZcodeRuntimeOptions {
  /** ZCode DB homes to read; defaults to `[~/.zcode/cli]` when probed. */
  homes?: string[];
  platform: NodeJS.Platform;
  env: NodeJS.ProcessEnv;
  homedir?: string;
  /** Optional external host channel (kept for host-channel tests). */
  host?: ZcodeHostChannel | null;
  resolveCli?: (engine: CliEngine) => Promise<string | null>;
  resolveLaunch?: () => Promise<ZcodeLaunchSpec | null>;
  /** One shared app-server: only expose the launcher, never a per-session credential. */
  nexBin?: () => string;
  origin: () => string;
  changed: () => void;
  emit: (message: DeviceCliMessage) => unknown;
  /** Whether Core is linked and sync-ready to receive approval/question cards. Defaults to true. */
  linked?: () => boolean;
  now?: () => number;
  ended: (id: string, turn: number, reason: CliTurnReason, error?: string) => void;
  onStreamChunk?: (id: string, info: { model?: string; text: string; turnStartedAt?: number }) => void;
  onStreamDone?: (id: string, info: { model?: string }) => void;
  /** Crash-recovery provenance hooks for owned ZCode child processes (S2.07). */
  onProcessSpawned?: (pid: number) => void;
  onProcessExited?: (pid: number) => void;
  /** Optional detached STDIO-RPC proxy (or getter) so running ZCode turns survive hot-updates. */
  stdioProxy?: StdioProxyClient | (() => StdioProxyClient | undefined);
}

interface ModelMeta {
  id: string;
  providerId: string;
  modelId: string;
  label: string;
  providerLabel: string;
  efforts: string[];
  defaultLevel?: string;
  requiresReasoning: boolean;
  supportsImage: boolean;
  contextWindow?: number;
}

type ZcodeDiagnosticKind = "timeout" | "closed" | "rpc_error" | "invalid" | "busy" | "cli_missing" | "paused" | "unknown";

interface ZcodeDiagnostic {
  op: string;
  kind: ZcodeDiagnosticKind;
  rpcCode?: number;
  at: number;
}

function classifyDiagnostic(error: unknown): { kind: ZcodeDiagnosticKind; rpcCode?: number } {
  if (error instanceof ZcodeError) {
    switch (error.code) {
      case "invalid":
      case "busy":
      case "cli_missing":
      case "paused":
        return { kind: error.code };
      default:
        return { kind: "unknown" };
    }
  }
  if (error instanceof ZcodeProtocolError) {
    if (typeof error.rpcCode === "number" && Number.isFinite(error.rpcCode)) {
      return { kind: "rpc_error", rpcCode: Math.trunc(error.rpcCode) };
    }
    if (error.message === "ZCode 响应超时") return { kind: "timeout" };
    if (error.message === "ZCode 已断开" || error.message === "无法启动 ZCode" || error.message === "ZCode 仍在退出") {
      return { kind: "closed" };
    }
    return { kind: "unknown" };
  }
  return { kind: "unknown" };
}

interface ModelSelection {
  providerId: string;
  modelId: string;
  reasoningLevel?: string;
}

interface Session {
  id: string;
  cwd: string;
  configDir: string;
  at: number;
  settings: CliLaunchOptions;
  title: string;
  model?: string;
  modelSelection?: ModelSelection;
  context?: CliContextUsage;
  idle?: NodeJS.Timeout;
  active?: Turn;
  tails: Turn[];
  allowed: Set<string>;
  count: number;
  subscribed: boolean;
}

interface Turn {
  baseUnit: number;
  nextSlot: number;
  startedAt: number;
  endedAt?: number;
  stopping: boolean;
  cancelTimer?: NodeJS.Timeout;
  cancelled?: boolean;
  completed: boolean;
  error?: string;
  version: number;
  items: CliItem[];
  calls: Map<string, Extract<CliItem, { kind: "tool" }>>;
  lastText?: Extract<CliItem, { kind: "assistant" | "thinking" }>;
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

interface ZcodeAttachment {
  kind: "image";
  filename: string;
  mimeType: string;
  bytes: Buffer;
  dataBase64: string;
  sizeBytes: number;
}

interface V4AttachmentRef {
  ref: string;
  fileName: string;
  mime: string;
  bytes: number;
}

function safeError(error: unknown): string {
  const message = error instanceof Error ? error.message : typeof error === "string" ? error : "";
  if (/sign.?in|authenticat|logged in|api.?key|unauthori[sz]ed|credential|oauth/i.test(message)) {
    return "请先在该电脑打开 ZCode 检查账号或模型配置";
  }
  if (/https?:\/\/|token=|authorization:/i.test(message)) return "ZCode 请求失败";
  return clipUnits(message.replace(/\s+/g, " ").trim(), CLI_LIMITS.turnError) || "ZCode 请求失败";
}

function operationError(error: unknown): ZcodeError {
  if (error instanceof ZcodeError) return error;
  if (error instanceof ZcodeProtocolError) {
    if (error.rpcCode === -32004 || /session not found/i.test(error.message)) {
      return new ZcodeError("not_found", "ZCode 找不到原会话");
    }
    if (error.rpcCode === -32010 || /already running/i.test(error.message)) {
      return new ZcodeError("busy", "当前轮次还在运行");
    }
  }
  return new ZcodeError("invalid", safeError(error));
}

function toZcodeMode(mode: CliPermissionMode | undefined): string {
  switch (mode) {
    case "plan":
      return "plan";
    case "ask":
      return "guarded";
    case "edits":
      return "edit";
    case "full":
    default:
      return "yolo";
  }
}

async function canonicalCwd(cwd: string): Promise<string> {
  try {
    return await realpath(cwd);
  } catch {
    return path.resolve(cwd);
  }
}

function parseModelId(id: string): { providerId: string; modelId: string } | null {
  const slash = id.indexOf("/");
  if (slash <= 0 || slash >= id.length - 1) return null;
  return { providerId: id.slice(0, slash), modelId: id.slice(slash + 1) };
}

function formatModelRef(ref: ZcodeRecord): { id: string; providerId: string; modelId: string } | null {
  const providerId = asZcodeString(ref.providerId).trim();
  const modelId = asZcodeString(ref.modelId).trim();
  if (!providerId || !modelId) return null;
  return { id: `${providerId}/${modelId}`, providerId, modelId };
}

const ZCODE_ACCOUNT_PROVIDERS: Record<string, { label: string; badge: string }> = {
  "account:bigmodel-individual-coding-plan": { label: "BigModel", badge: "个人" },
  "account:bigmodel-team-coding-plan": { label: "BigModel", badge: "团队" },
  "account:bigmodel-start-plan": { label: "Start Plan", badge: "免费" },
  "account:bigmodel-offpeak-idle-plan": { label: "BigModel", badge: "闲时" },
  "account:bigmodel-highspeed-card": { label: "BigModel", badge: "高速" },
  "account:zai-individual-coding-plan": { label: "Z.AI", badge: "个人" },
  "account:zai-team-coding-plan": { label: "Z.AI", badge: "团队" },
  "account:zai-start-plan": { label: "Start Plan", badge: "免费" },
  "account:zai-offpeak-idle-plan": { label: "Z.AI", badge: "闲时" },
  "account:zai-highspeed-card": { label: "Z.AI", badge: "高速" },
};

const ZCODE_PLAN_NAME_RE = /(?:coding[\s-]?plan|token[\s-]?plan|agent[\s-]?plan|step[\s-]?plan|start[\s-]?plan|\bm[\s-]?plan\b)/i;
const ZCODE_PLAN_URL_RE = /(?:\/api\/(?:coding|plan)(?:\/|$)|\/step_plan(?:\/|$)|coding\.dashscope\.|token-plan|zcode-plan)/i;

function classifyZcodeProvider(
  providerId: string,
  rawProviderLabel: string,
  configMeta?: ZcodeProviderConfigMeta,
): { label: string; badge: string; kind: CliModelProviderKind } {
  const knownAccount = ZCODE_ACCOUNT_PROVIDERS[providerId];
  if (knownAccount) return { ...knownAccount, kind: "plan" };
  const fallbackLabel = rawProviderLabel || configMeta?.providerName || providerId;
  if (providerId.startsWith("account:") || configMeta?.accessType === "zhipu-account") {
    return { label: fallbackLabel, badge: "套餐", kind: "plan" };
  }
  if (
    configMeta?.accessType === "zhipu-coding-plan-api-key"
    || ZCODE_PLAN_NAME_RE.test(fallbackLabel)
    || ZCODE_PLAN_NAME_RE.test(providerId)
    || ZCODE_PLAN_URL_RE.test(configMeta?.baseUrl ?? "")
  ) {
    return { label: fallbackLabel, badge: "套餐", kind: "plan" };
  }
  return { label: fallbackLabel, badge: "API", kind: "api" };
}

function readThoughtLevel(value: unknown): string {
  const direct = asZcodeString(value).trim();
  if (direct) return direct;
  const obj = asZcodeRecord(value);
  return asZcodeString(obj.current).trim() || asZcodeString(obj.defaultLevel).trim();
}

function readExplicitCurrentThoughtLevel(value: unknown): string | undefined {
  const direct = asZcodeString(value).trim();
  if (direct) return direct;
  const current = asZcodeString(asZcodeRecord(value).current).trim();
  return current || undefined;
}

function parseAvailableModels(
  settings: ZcodeRecord,
  providerMeta: ReadonlyMap<string, ZcodeProviderConfigMeta> = new Map(),
): {
  catalog: CliModelCatalog;
  meta: Map<string, ModelMeta>;
  disabledReasons: string[];
} {
  const modelSettings = asZcodeRecord(settings.model);
  const available = asZcodeArray(modelSettings.available);
  const meta = new Map<string, ModelMeta>();
  const disabledSet = new Set<string>();
  const planOptions: CliModelCatalog["models"] = [];
  const apiOptions: CliModelCatalog["models"] = [];
  for (const entry of available) {
    const rec = asZcodeRecord(entry);
    const disabled = asZcodeString(rec.disabledReason).trim();
    if (disabled) {
      if (disabledSet.size < 5) disabledSet.add(disabled);
      continue;
    }
    const ref = formatModelRef(asZcodeRecord(rec.ref)) ?? formatModelRef(rec);
    if (!ref || !isCliModel(ref.id) || meta.has(ref.id)) continue;
    const label = clipUnits(asZcodeString(rec.label).trim() || ref.modelId, CLI_MODEL_LIMITS.label);
    const rawProviderLabel = asZcodeString(rec.providerLabel).trim();
    const providerInfo = classifyZcodeProvider(ref.providerId, rawProviderLabel, providerMeta.get(ref.providerId));
    const provider = clipUnits(ref.providerId, CLI_MODEL_LIMITS.provider);
    const providerLabel = clipUnits(providerInfo.label, CLI_MODEL_LIMITS.providerLabel);
    const providerBadge = clipUnits(providerInfo.badge, CLI_MODEL_LIMITS.providerBadge);
    const reasoning = asZcodeRecord(rec.reasoning);
    const rawLevels = asZcodeArray(reasoning.levels)
      .map((item) => (typeof item === "string" ? item.trim() : asZcodeString(asZcodeRecord(item).value).trim()))
      .filter(Boolean);
    const efforts = CLI_EFFORTS.zcode.filter((level) => rawLevels.includes(level));
    const rawDefaultLevel = asZcodeString(reasoning.defaultLevel).trim();
    const defaultLevel = rawDefaultLevel && efforts.includes(rawDefaultLevel) ? rawDefaultLevel : efforts[0];
    const inputFormat = asZcodeRecord(asZcodeRecord(rec.properties).inputFormat);
    const supportsImage = inputFormat.supportsImage !== false;
    const contextWindow = Number(rec.contextWindow);
    const item: ModelMeta = {
      id: ref.id,
      providerId: ref.providerId,
      modelId: ref.modelId,
      label,
      providerLabel,
      efforts,
      ...(defaultLevel ? { defaultLevel } : {}),
      requiresReasoning: rawLevels.length > 0,
      supportsImage,
      ...(Number.isFinite(contextWindow) && contextWindow > 0 ? { contextWindow: Math.trunc(contextWindow) } : {}),
    };
    meta.set(ref.id, item);
    const option = {
      id: ref.id,
      label,
      ...(providerLabel ? { description: providerLabel } : {}),
      ...(efforts.length ? { efforts } : { efforts: [] }),
      provider,
      providerLabel,
      providerBadge,
      providerKind: providerInfo.kind,
    };
    if (providerInfo.kind === "plan") planOptions.push(option);
    else apiOptions.push(option);
  }
  const options = [...planOptions, ...apiOptions].slice(0, CLI_MODEL_LIMITS.models);
  const currentRef = formatModelRef(asZcodeRecord(modelSettings.current));
  const current = currentRef && meta.has(currentRef.id) ? currentRef.id : options[0]?.id;
  const rawThought = readThoughtLevel(settings.thoughtLevel);
  const currentEffort = isCliEffort("zcode", rawThought) ? rawThought : undefined;
  return {
    catalog: {
      models: options,
      ...(current ? { current } : {}),
      ...(currentEffort ? { currentEffort } : {}),
    },
    meta,
    disabledReasons: [...disabledSet],
  };
}

/** Resolves only signed NexAgent media from the bound Core. Tickets never enter ZCode. */
async function promptAttachments(
  text: string,
  origin: string,
  supportsImage: boolean,
): Promise<{ text: string; attachments: ZcodeAttachment[] }> {
  const media = new Map<string, URL>();
  const boundOrigin = URL.canParse(origin) ? new URL(origin).origin : "";
  const clean = mapCliImageLinks(text, (id, original) => {
    const url = URL.canParse(original) ? new URL(original) : null;
    if (url?.origin === boundOrigin && !url.username && !url.password && url.searchParams.has("ticket")) {
      media.set(id, url);
    }
    return CLI_IMAGE_PREFIX + id;
  });
  if (media.size > 5) throw new ZcodeError("too_large", "最多添加 5 张图片");
  const attachments: ZcodeAttachment[] = [];
  const videoPaths: string[] = [];
  for (const [id, url] of media.entries()) {
    const { bytes, mimeType, isVideo } = await downloadCliMedia(url).catch(() => {
      throw new ZcodeError("invalid", "ZCode 无法读取媒体文件，请重新上传");
    });
    if (!isVideo && !supportsImage) throw new ZcodeError("invalid", "当前 ZCode 模型不支持图片");
    if (isVideo) {
      const dir = path.join(os.tmpdir(), "nexbot-attachments", "zcode-videos");
      await mkdir(dir, { recursive: true });
      const target = path.join(dir, `${id}.${videoExtensionForMime(mimeType)}`);
      await writeFile(target, bytes, { mode: 0o600 });
      videoPaths.push(path.resolve(target));
    } else {
      const ext = mimeType.split("/")[1] || "png";
      attachments.push({
        kind: "image",
        filename: `${id}.${ext}`,
        mimeType,
        bytes,
        dataBase64: bytes.toString("base64"),
        sizeBytes: bytes.length,
      });
    }
  }
  const finalText = videoPaths.length ? `${clean}\n\n${videoPaths.map((p) => `附件视频：${p}`).join("\n")}` : clean;
  return { text: finalText, attachments };
}

export class ZcodeRuntime {
  readonly id = "zcode" as const;
  private enabled = false;
  private launchable = false;
  private disposed = false;
  private launchSpec: ZcodeLaunchSpec | null = null;
  private readonly dbs: ZcodeDb[];
  private readonly primaryHome: string;
  private readonly explicitDbPath?: string;
  private connectionId = `nexagent-${randomUUID()}`;
  private readonly sessions = new Map<string, Session>();
  private native = new Map<string, { home: string; row: ZcodeSessionRow }>();
  private server: ZcodeAppServer | null = null;
  private connecting: Promise<ZcodeAppServer> | null = null;
  private serverIdle: NodeJS.Timeout | null = null;
  private readonly serverLeases = new WeakMap<ZcodeAppServer, number>();
  private readonly taintedServers = new WeakSet<ZcodeAppServer>();
  private readonly processes = new Set<ZcodeAppServer>();
  private readonly requests = new Map<string, Request>();
  /** Closures Core missed while disconnected; deduped by id and flushed on relink(). */
  private readonly unsent = new Map<string, CliRequestResolvedBy>();
  private modelMeta = new Map<string, ModelMeta>();
  private catalog?: { until: number; result: Promise<CliModelCatalog> };
  private scans?: Promise<void>;
  private diagnostic?: ZcodeDiagnostic;

  constructor(private readonly options: ZcodeRuntimeOptions) {
    const homes = options.homes ?? [];
    const envDbPath = options.env.ZCODE_SESSION_DB_PATH?.trim();
    if (!homes.length && envDbPath) {
      const parent = path.dirname(envDbPath);
      this.primaryHome = path.basename(parent).toLowerCase() === "db" ? path.dirname(parent) : parent;
      this.explicitDbPath = envDbPath;
      this.dbs = [new ZcodeDb(this.primaryHome, { dbFile: envDbPath, ignorePids: () => this.ownPids() })];
    } else {
      this.primaryHome = homes[0] ?? defaultZcodeHome(options.homedir, options.env);
      const dirs = homes.length ? homes : [this.primaryHome];
      this.dbs = dirs.map((home) => new ZcodeDb(home, { ignorePids: () => this.ownPids() }));
    }
  }

  enable(launchable = true): void {
    this.enabled = true;
    this.launchable = this.launchable || launchable;
  }

  hasManagedSession(id: string): boolean {
    return this.sessions.has(id);
  }

  private getStdioProxy(): StdioProxyClient | undefined {
    const p = this.options.stdioProxy;
    return typeof p === "function" ? p() : p;
  }

  /** True when this ZCode session runs on a live detached proxied app-server with no open local approval/dialog request. */
  canSurviveHandoff(id: string): boolean {
    if (this.disposed || !this.getStdioProxy()?.isConnected()) return false;
    if (!this.server?.isProxied || this.server.isClosed) return false;
    const session = this.sessions.get(id);
    if (!session || !session.subscribed) return false;
    if ([...this.requests.values()].some((r) => r.session === session)) return false;
    return true;
  }

  private proxyMetadata(): Record<string, unknown> {
    const sessions = [...this.sessions.values()].map((s) => ({
      id: s.id,
      cwd: s.cwd,
      configDir: s.configDir,
      at: s.at,
      settings: s.settings,
      title: s.title,
      ...(s.model ? { model: s.model } : {}),
      ...(s.modelSelection ? { modelSelection: s.modelSelection } : {}),
      allowed: [...s.allowed],
      count: s.count,
      subscribed: s.subscribed,
      activeTurn: s.active ? {
        baseUnit: s.active.baseUnit,
        nextSlot: s.active.nextSlot,
        startedAt: s.active.startedAt,
        stopping: s.active.stopping,
        cancelled: Boolean(s.active.cancelled),
        version: s.active.version,
        items: s.active.items,
        callIds: [...s.active.calls.entries()].map(([callId, item]) => [callId, item.id]),
      } : null,
    }));
    return {
      kind: "zcode-app-server",
      nextRpcId: this.server?.nextRpcId ?? 0,
      connectionId: this.connectionId,
      sessions,
    };
  }

  private syncProxyMetadata(): Promise<void> {
    if (!this.server?.isProxied || this.server.isClosed) return Promise.resolve();
    return this.server.updateMetadata(this.proxyMetadata());
  }

  /**
   * Detaches the shared proxied ZCode app-server without killing it so active
   * turns survive hot-updates. Closes local DB handles and non-proxied servers.
   */
  async detachForHandoff(): Promise<void> {
    if (this.disposed) return;
    this.disposed = true;
    if (this.server?.isProxied && !this.server.isClosed) {
      await this.syncProxyMetadata().catch(() => {});
    }
    clearTimeout(this.serverIdle ?? undefined);
    this.serverIdle = null;
    for (const session of this.sessions.values()) {
      clearTimeout(session.idle);
      clearTimeout(session.active?.cancelTimer);
    }
    for (const request of Array.from(this.requests.values())) this.finishRequest(request, "gone", request.cancel);
    this.unsent.clear();
    this.sessions.clear();
    for (const db of this.dbs) db.close();
    const procs = [...this.processes];
    this.processes.clear();
    this.server = null;
    await Promise.allSettled(procs.map((proc) => (proc.isProxied ? proc.detach() : proc.close())));
  }

  /** Reclaims a live (or recently exited with unread output) proxied ZCode app-server after daemon boot. */
  async reclaim(): Promise<void> {
    const proxy = this.getStdioProxy();
    if (this.disposed || !proxy?.isConnected() || this.server) return;
    const summaries = await proxy.list("zcode").catch(() => []);
    if (!summaries.length) return;
    const primary = summaries.find((s) => !s.exited) ?? summaries[0]!;
    for (const extra of summaries) {
      if (extra !== primary && !extra.exited) void proxy.killProc(extra.id, 500).catch(() => {});
    }
    const meta = asZcodeRecord(primary.metadata);
    const savedConnId = asZcodeString(meta.connectionId);
    if (savedConnId) this.connectionId = savedConnId;
    const nextRpcId = typeof meta.nextRpcId === "number" && Number.isFinite(meta.nextRpcId) ? meta.nextRpcId : 0;

    let proc!: ZcodeAppServer;
    proc = ZcodeAppServer.createAttached(
      proxy,
      primary,
      { nextRpcId },
      (method, params, rpcId) => this.onRpc(proc, method, params, rpcId),
      () => this.onDisconnected(proc),
    );
    this.processes.add(proc);
    this.server = proc;

    const rawSessions = Array.isArray(meta.sessions) ? meta.sessions : [];
    for (const rawEntry of rawSessions) {
      const entry = asZcodeRecord(rawEntry);
      const id = asZcodeString(entry.id);
      if (!isCliNativeId(id) || this.sessions.has(id)) continue;
      const cwd = asZcodeString(entry.cwd) || this.primaryHome;
      const configDir = asZcodeString(entry.configDir) || this.primaryHome;
      const selObj = entry.modelSelection && typeof entry.modelSelection === "object" ? asZcodeRecord(entry.modelSelection) : null;
      const modelSelection: ModelSelection | undefined = selObj && asZcodeString(selObj.providerId) && asZcodeString(selObj.modelId)
        ? {
            providerId: asZcodeString(selObj.providerId),
            modelId: asZcodeString(selObj.modelId),
            ...(asZcodeString(selObj.reasoningLevel) ? { reasoningLevel: asZcodeString(selObj.reasoningLevel) } : {}),
          }
        : undefined;
      const allowed = new Set<string>();
      if (Array.isArray(entry.allowed)) {
        for (const item of entry.allowed) if (typeof item === "string") allowed.add(item);
      }
      const session: Session = {
        id,
        cwd,
        configDir,
        at: typeof entry.at === "number" && Number.isFinite(entry.at) ? entry.at : Date.now(),
        settings: asZcodeRecord(entry.settings) as CliLaunchOptions,
        title: asZcodeString(entry.title),
        ...(asZcodeString(entry.model) ? { model: asZcodeString(entry.model) } : {}),
        ...(modelSelection ? { modelSelection } : {}),
        tails: [],
        allowed,
        count: typeof entry.count === "number" && Number.isFinite(entry.count) ? entry.count : 0,
        subscribed: entry.subscribed !== false,
      };
      const activeMeta = entry.activeTurn && typeof entry.activeTurn === "object" ? asZcodeRecord(entry.activeTurn) : null;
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
        const turn: Turn = {
          baseUnit: typeof activeMeta.baseUnit === "number" ? activeMeta.baseUnit : 0,
          nextSlot: typeof activeMeta.nextSlot === "number" ? activeMeta.nextSlot : rawItems.length,
          startedAt: typeof activeMeta.startedAt === "number" ? activeMeta.startedAt : Date.now(),
          stopping: activeMeta.stopping === true,
          ...(activeMeta.cancelled === true ? { cancelled: true } : {}),
          completed: false,
          version: typeof activeMeta.version === "number" ? activeMeta.version : 1,
          items: [...rawItems],
          calls,
          lastText,
        };
        session.active = turn;
        session.tails.push(turn);
      }
      this.sessions.set(id, session);
    }

    try {
      await proc.startAttach();
      this.enable(true);
      for (const session of this.sessions.values()) {
        if (!session.active) this.armSessionIdle(session);
      }
      if (this.sessions.size === 0) this.armServerIdle();
      this.options.changed();
    } catch {
      this.processes.delete(proc);
      if (this.server === proc) this.server = null;
      this.sessions.clear();
    }
  }

  /** Live OS PIDs of NexBot-managed ZCode app-server processes (device-only). */
  ownedPids(): ReadonlySet<number> {
    return this.ownPids();
  }

  private ownPids(): ReadonlySet<number> {
    const pids = new Set<number>();
    for (const proc of this.processes) if (proc.pid) pids.add(proc.pid);
    return pids;
  }

  private async resolveLaunch(): Promise<ZcodeLaunchSpec | null> {
    if (this.launchSpec) return this.launchSpec;
    const spec = this.options.resolveLaunch
      ? await this.options.resolveLaunch()
      : await resolveZcodeLaunch({
          platform: this.options.platform,
          env: this.options.env,
          homedir: this.options.homedir,
          resolveCli: this.options.resolveCli,
        });
    if (spec) this.launchSpec = spec;
    return spec;
  }

  /** Probes whether ZCode is installed (launchable). If only a leftover database
   * exists, enables read-only history scanning without advertising ZCode as a
   * startable engine. */
  async probe(): Promise<{ available: boolean; version: string | null }> {
    const spec = await this.resolveLaunch();
    if (spec) {
      this.enable(true);
      return { available: true, version: spec.version };
    }
    for (const db of this.dbs) {
      if (await db.exists()) {
        this.enable(false);
        break;
      }
    }
    return { available: false, version: null };
  }

  async scan(): Promise<void> {
    if (!this.enabled || this.disposed) return;
    this.scans ??= (async () => {
      const next = new Map<string, { home: string; row: ZcodeSessionRow }>();
      const ignorePids = this.ownPids();
      for (const db of this.dbs) {
        for (const row of db.scan({ ignorePids })) {
          const prev = next.get(row.id);
          if (!prev || row.timeUpdated > prev.row.timeUpdated) {
            next.set(row.id, { home: db.home, row });
          }
        }
      }
      this.native = next;
      for (const session of this.sessions.values()) {
        const scanned = next.get(session.id);
        if (scanned?.home === session.configDir) session.context = scanned.row.context;
      }
    })().finally(() => {
      this.scans = undefined;
    });
    await this.scans;
  }

  private withWindow(context: CliContextUsage | undefined, model?: string): CliContextUsage | undefined {
    const window = model && this.modelMeta.get(model)?.contextWindow;
    return context && window && !context.window ? { ...context, window } : context;
  }

  rows(): LocalSession[] {
    if (!this.enabled) return [];
    const rows = new Map<string, LocalSession>();
    const host = this.options.host;

    for (const [id, { home, row }] of this.native) {
      const context = this.withWindow(row.context, row.model);
      const local: LocalSession = {
        engine: "zcode",
        nativeId: id,
        configDir: home,
        cwd: row.directory || home,
        title: row.title,
        state: row.waiting ? "waiting" : row.running ? "running" : row.opened ? "idle" : "stopped",
        ...(row.opened ? { liveIn: "desktop" as const } : {}),
        ...(row.archived && !row.running && !row.waiting ? { archived: true } : {}),
        ...(row.parentId && isCliNativeId(row.parentId) ? { forkOf: row.parentId } : {}),
        ...(row.timeCreated > 0 ? { createdAt: row.timeCreated } : {}),
        lastActivityAt: row.timeUpdated,
        transcript: "",
        ...(row.pids?.length ? { localProcess: { pids: [...row.pids], ...(row.sharedPid ? { sharedPid: true } : {}) } } : {}),
        ...(row.version ? { cliVersion: row.version } : {}),
        ...(row.model ? { model: row.model } : {}),
        ...(context ? { context } : {}),
      };
      if (row.opened && host) {
        local.sendVia = "host";
        local.route = { via: "host", home, sessionId: id };
      }
      rows.set(id, local);
    }

    for (const [id, session] of this.sessions) {
      const existing = rows.get(id);
      const waiting = [...this.requests.values()].some((request) => request.session === session);
      const model = session.model ?? existing?.model;
      const context = this.withWindow(session.context, model);
      rows.set(id, {
        engine: "zcode",
        nativeId: id,
        configDir: session.configDir || existing?.configDir || this.primaryHome,
        cwd: session.cwd,
        title: session.title || existing?.title || path.basename(session.cwd),
        state: waiting ? "waiting" : session.active ? "running" : "idle",
        sendVia: "host",
        liveIn: "background",
        transcript: "",
        ...(existing?.createdAt ? { createdAt: existing.createdAt } : {}),
        lastActivityAt: Math.max(session.at, existing?.lastActivityAt ?? 0),
        ...(existing?.cliVersion ? { cliVersion: existing.cliVersion } : {}),
        ...(model ? { model } : {}),
        ...(context ? { context } : {}),
      });
    }

    return [...rows.values()].sort((a, b) => b.lastActivityAt - a.lastActivityAt).slice(0, MAX_SESSIONS);
  }

  hasRequest(id: string): boolean {
    return this.requests.has(id);
  }

  get pendingRequestCount(): number {
    return this.requests.size;
  }

  private now(): number {
    return (this.options.now ?? Date.now)();
  }

  private isLinked(): boolean {
    return this.options.linked ? this.options.linked() : true;
  }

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

  /** Closes all open ZCode approval/question requests as `gone` (cancelling prompts, never auto-approving) and returns their IDs. */
  resolveAllAsGoneIds(): string[] {
    const ids: string[] = [];
    for (const request of Array.from(this.requests.values())) {
      ids.push(request.wire.id);
      this.finishRequest(request, "gone", request.cancel);
    }
    return ids;
  }

  /** Cancels open ZCode requests and clears buffered closures on scope switch without emitting to the new scope. */
  clearRequestsForScopeSwitch(): void {
    this.unsent.clear();
    for (const request of Array.from(this.requests.values())) {
      if (!this.requests.delete(request.wire.id)) continue;
      clearTimeout(request.timer);
      for (const reply of request.replies) void reply(request.cancel).catch(() => {});
    }
    this.options.changed();
  }

  async close(): Promise<void> {
    this.disposed = true;
    clearTimeout(this.serverIdle ?? undefined);
    this.serverIdle = null;
    for (const session of this.sessions.values()) {
      clearTimeout(session.idle);
      clearTimeout(session.active?.cancelTimer);
    }
    for (const request of Array.from(this.requests.values())) this.finishRequest(request, "gone", request.cancel);
    this.unsent.clear();
    this.sessions.clear();
    for (const db of this.dbs) db.close();
    await Promise.allSettled([...this.processes].map((proc) => proc.close()));
    this.server = null;
  }

  // -------------------------------------------------------------------------
  // Server process management

  private async ensureServer(): Promise<ZcodeAppServer> {
    if (this.disposed) throw new ZcodeError("paused", "本机控制已暂停");
    if (!this.launchable) throw new ZcodeError("cli_missing", "找不到可用的 ZCode，请先在本机安装 ZCode");
    if (this.server && !this.server.isClosed) {
      clearTimeout(this.serverIdle ?? undefined);
      this.serverIdle = null;
      return this.server;
    }
    if (this.connecting) return this.connecting;
    this.connecting = (async () => {
      const spec = await this.resolveLaunch();
      if (!spec) throw new ZcodeError("cli_missing", "找不到可用的 ZCode，请先在本机安装 ZCode");
      if (this.disposed) throw new ZcodeError("paused", "本机控制已暂停");
      const homedir = this.options.homedir ?? os.homedir();
      const spawnCwd = await canonicalCwd(homedir);
      const env: NodeJS.ProcessEnv = { ...this.options.env, ...spec.env };
      if (this.options.nexBin) {
        const key = this.options.platform === "win32" ? Object.keys(env).find((k) => k.toUpperCase() === "PATH") ?? "PATH" : "PATH";
        env[key] = prependPath(this.options.nexBin(), env[key], this.options.platform);
        for (const name of ["NEX_SESSION", "NEX_PIPE", "NEX_HTTP"]) delete env[name];
      }
      if (this.explicitDbPath) {
        env.ZCODE_SESSION_DB_PATH = this.explicitDbPath;
      } else if (this.options.homes?.length && !env.ZCODE_SESSION_DB_PATH) {
        env.ZCODE_SESSION_DB_PATH = resolveZcodeDbPath(this.primaryHome);
      }
      const spawnSpec = { command: spec.command, args: [...spec.argsPrefix, "app-server"], cwd: spawnCwd, env };
      let proc!: ZcodeAppServer;
      const onInbound = (method: string, params: ZcodeRecord, rpcId: ZcodeRpcId | undefined) => this.onRpc(proc, method, params, rpcId);
      const onDisc = () => this.onDisconnected(proc);
      const proxyClient = this.getStdioProxy();
      proc = proxyClient
        ? await ZcodeAppServer.spawnProxied(
            proxyClient,
            { ...spawnSpec, metadata: this.proxyMetadata() },
            onInbound,
            onDisc,
          )
        : new ZcodeAppServer(spawnSpec, onInbound, onDisc);
      this.processes.add(proc);
      if (proc.pid) this.options.onProcessSpawned?.(proc.pid);
      this.server = proc;
      return proc;
    })().finally(() => {
      this.connecting = null;
    });
    return this.connecting;
  }

  private onDisconnected(proc: ZcodeAppServer): void {
    if (this.server === proc) this.server = null;
    for (const request of this.requests.values()) this.finishRequest(request, "gone");
    for (const session of this.sessions.values()) {
      session.subscribed = false;
      if (session.active) {
        session.active.error = "ZCode 已断开，当前轮结果未知";
        this.endTurn(session, session.active);
      }
    }
    void Promise.resolve()
      .then(() => proc.close())
      .then(() => {
        this.processes.delete(proc);
        // Only mark the persisted runtime launch ended when `proc.close()` actually succeeded (S2.07).
        if (proc.pid) this.options.onProcessExited?.(proc.pid);
      })
      .catch(() => {
        this.processes.delete(proc);
      });
  }

  get lastDiagnostic(): Readonly<ZcodeDiagnostic> | undefined {
    return this.diagnostic;
  }

  private recordDiagnostic(op: string, error: unknown): void {
    const { kind, rpcCode } = classifyDiagnostic(error);
    this.diagnostic = { op, kind, ...(rpcCode !== undefined ? { rpcCode } : {}), at: Date.now() };
    console.warn(rpcCode !== undefined ? `[zcode] ${op}: ${kind} (${rpcCode})` : `[zcode] ${op}: ${kind}`);
  }

  private borrowServer(server: ZcodeAppServer): void {
    this.serverLeases.set(server, (this.serverLeases.get(server) ?? 0) + 1);
  }

  private releaseServerBorrow(server: ZcodeAppServer): void {
    const next = (this.serverLeases.get(server) ?? 1) - 1;
    if (next <= 0) this.serverLeases.delete(server);
    else this.serverLeases.set(server, next);
    this.reapOrArmServer(server);
  }

  private activeBorrowCount(server: ZcodeAppServer): number {
    return this.serverLeases.get(server) ?? 0;
  }

  private reapOrArmServer(server: ZcodeAppServer): void {
    if (this.sessions.size === 0 && this.activeBorrowCount(server) === 0 && this.taintedServers.has(server)) {
      this.taintedServers.delete(server);
      if (this.server === server) this.server = null;
      if (!server.isClosed) void server.close().catch(() => {});
      return;
    }
    if (this.server === server && !server.isClosed) {
      this.armServerIdle();
    }
  }

  private armServerIdle(): void {
    clearTimeout(this.serverIdle ?? undefined);
    this.serverIdle = null;
    if (this.disposed || this.sessions.size > 0 || !this.server || this.activeBorrowCount(this.server) > 0) return;
    const target = this.server;
    this.serverIdle = setTimeout(() => {
      if (this.sessions.size === 0 && this.server === target && this.activeBorrowCount(target) === 0) {
        this.server = null;
        void target.close().catch(() => {});
      }
    }, IDLE_MS);
    this.serverIdle.unref();
  }

  private armSessionIdle(session: Session): void {
    clearTimeout(session.idle);
    if (this.disposed) return;
    session.idle = setTimeout(() => {
      // a turn still running when the timer fires: look again after another idle period
      if (session.active) return this.armSessionIdle(session);
      void this.releaseSession(session).catch(() => {});
    }, IDLE_MS);
    session.idle.unref();
  }

  private async releaseSession(session: Session): Promise<void> {
    clearTimeout(session.idle);
    if (session.active) return;
    const server = this.server;
    this.sessions.delete(session.id);
    if (server && !server.isClosed) {
      await server.request("session/close", { sessionId: session.id }, 5000).catch(() => {});
      void this.syncProxyMetadata();
    }
    this.options.changed();
    if (server) this.reapOrArmServer(server);
    else this.armServerIdle();
  }

  /** Natively archives or restores a ZCode session in `db.sqlite` and `tasks-index.sqlite`. */
  async archiveSession(id: string, archived: boolean): Promise<void> {
    const managed = this.sessions.get(id);
    if (archived) {
      if (managed?.active) throw new ZcodeError("busy", "会话正在运行，请先停止后再归档");
      if (managed) await this.releaseSession(managed);
    }
    let updated = false;
    for (const db of this.dbs) {
      if (db.setArchived(id, archived)) updated = true;
    }
    if (!updated) throw new ZcodeError("not_found", "找不到 ZCode 会话");
    await this.scan();
    this.options.changed();
  }

  /** Permanently marks a ZCode session deleted in `db.sqlite` and `tasks-index.sqlite`. */
  async deleteSession(id: string): Promise<void> {
    const managed = this.sessions.get(id);
    if (managed?.active) throw new ZcodeError("busy", "会话正在运行，请先停止后再删除");
    if (managed) await this.releaseSession(managed);
    if (this.isOpenElsewhere(id)) {
      throw new ZcodeError("open_elsewhere", "会话正在 ZCode 中运行，请先关闭后再删除");
    }
    let deleted = false;
    for (const db of this.dbs) {
      if (db.deleteSession(id)) deleted = true;
    }
    if (!deleted) throw new ZcodeError("not_found", "找不到 ZCode 会话");
    await this.scan();
    this.options.changed();
  }

  // -------------------------------------------------------------------------
  // Models & Skills

  async models(): Promise<CliModelCatalog> {
    if (!this.enabled || !this.launchable) return { models: [] };
    const now = Date.now();
    if (this.catalog && this.catalog.until > now) return this.catalog.result;
    const result = this.readModels();
    this.catalog = { until: now + MODEL_TTL, result };
    try {
      const catalog = await result;
      if (!catalog.models.length && this.catalog?.result === result) this.catalog = undefined;
      return catalog;
    } catch (error) {
      if (this.catalog?.result === result) this.catalog = undefined;
      throw error;
    }
  }

  private providerMeta(): Map<string, ZcodeProviderConfigMeta> {
    const homedir = this.options.homedir ?? os.homedir();
    const env = { ...this.options.env, ...this.launchSpec?.env };
    return readZcodeProviderMeta(personalProviderConfigPath(homedir, env));
  }

  private async readModels(): Promise<CliModelCatalog> {
    const server = await this.ensureServer();
    this.borrowServer(server);
    let response: ZcodeRecord;
    try {
      const workspacePath = await canonicalCwd(this.options.homedir ?? os.homedir());
      response = await server.request(
        "session/create",
        {
          workspace: { workspacePath, workspaceKey: workspacePath },
          persistence: "deferred",
        },
        12_000,
      );
    } catch (error) {
      this.taintedServers.add(server);
      this.recordDiagnostic("readModels", error);
      throw operationError(error);
    } finally {
      this.releaseServerBorrow(server);
    }
    const probeId = asZcodeString(asZcodeRecord(response.session).sessionId);
    if (probeId) {
      void server.request("session/close", { sessionId: probeId }, 5000).catch(() => {});
    }
    const parsed = parseAvailableModels(asZcodeRecord(response.settings), this.providerMeta());
    this.modelMeta = parsed.meta;
    if (!parsed.catalog.models.length && parsed.disabledReasons.length) {
      throw new ZcodeError("invalid", `ZCode 没有可用的模型（${parsed.disabledReasons[0]}），请检查 ZCode 登录状态或模型配置`);
    }
    return parsed.catalog;
  }

  async skills(cwd: string): Promise<{ skills: SkillOption[] }> {
    if (!this.launchable) return { skills: [] };
    const spec = await this.resolveLaunch();
    if (!spec) return { skills: [] };
    const safeCwd = await canonicalCwd(cwd);
    const env: NodeJS.ProcessEnv = { ...this.options.env, ...spec.env };
    return new Promise((resolve) => {
      execCli(
        spec.command,
        [...spec.argsPrefix, "skills", "list", "--json"],
        { cwd: safeCwd, env, timeout: 6000, maxBuffer: 2 * 1024 * 1024 },
        (error, stdout) => {
          if (error || !stdout) {
            resolve({ skills: [] });
            return;
          }
          try {
            const parsed = asZcodeRecord(JSON.parse(stdout));
            const seen = new Set<string>();
            const list: SkillOption[] = [];
            for (const entry of asZcodeArray(parsed.skills)) {
              const rec = asZcodeRecord(entry);
              const name = asZcodeString(rec.name).trim();
              if (!name || seen.has(name)) continue;
              seen.add(name);
              const description = clipUnits(asZcodeString(rec.description).trim(), 200);
              list.push({ name, description });
              if (list.length >= 200) break;
            }
            resolve({ skills: list });
          } catch {
            resolve({ skills: [] });
          }
        },
      );
    });
  }

  // -------------------------------------------------------------------------
  // Start / Resume / Configure

  private resolveSelection(modelId: string | undefined, effort: string | undefined): {
    selection?: ModelSelection;
    thoughtLevel?: string;
    fullId?: string;
    supportsReasoning?: boolean;
  } {
    if (!modelId) {
      return effort ? { thoughtLevel: effort } : {};
    }
    const meta = this.modelMeta.get(modelId);
    const parsed = meta ? { providerId: meta.providerId, modelId: meta.modelId } : parseModelId(modelId);
    if (!parsed) return effort ? { thoughtLevel: effort } : {};
    let reasoningLevel: string | undefined;
    if (meta) {
      if (meta.requiresReasoning && meta.efforts.length > 0) {
        reasoningLevel = effort && meta.efforts.includes(effort)
          ? effort
          : (meta.defaultLevel ?? meta.efforts[0]);
      } else {
        reasoningLevel = undefined;
      }
    } else {
      reasoningLevel = effort;
    }
    return {
      selection: {
        providerId: parsed.providerId,
        modelId: parsed.modelId,
        ...(reasoningLevel ? { reasoningLevel } : {}),
      },
      ...(reasoningLevel ? { thoughtLevel: reasoningLevel } : {}),
      fullId: `${parsed.providerId}/${parsed.modelId}`,
      ...(meta ? { supportsReasoning: meta.requiresReasoning && meta.efforts.length > 0 } : {}),
    };
  }

  private normalizeModelSelection(selection: ModelSelection | undefined): ModelSelection | undefined {
    if (!selection) return undefined;
    const fullId = `${selection.providerId}/${selection.modelId}`;
    const meta = this.modelMeta.get(fullId);
    if (!meta) return selection;
    if (!meta.requiresReasoning || meta.efforts.length === 0) {
      if (!selection.reasoningLevel) return selection;
      return { providerId: selection.providerId, modelId: selection.modelId };
    }
    const level =
      selection.reasoningLevel && meta.efforts.includes(selection.reasoningLevel)
        ? selection.reasoningLevel
        : (meta.defaultLevel ?? meta.efforts[0]);
    return {
      providerId: selection.providerId,
      modelId: selection.modelId,
      ...(level ? { reasoningLevel: level } : {}),
    };
  }

  private absorbSettings(session: Session, settings: ZcodeRecord): void {
    const parsed = parseAvailableModels(settings, this.providerMeta());
    if (parsed.meta.size > 0) this.modelMeta = parsed.meta;
    const modelSettings = asZcodeRecord(settings.model);
    const currentRef = formatModelRef(asZcodeRecord(modelSettings.current));
    const thoughtLevel = readThoughtLevel(settings.thoughtLevel) || undefined;
    if (currentRef) {
      session.model = currentRef.id;
      const meta = this.modelMeta.get(currentRef.id);
      let level: string | undefined;
      if (meta) {
        if (meta.requiresReasoning && meta.efforts.length > 0) {
          level = thoughtLevel && meta.efforts.includes(thoughtLevel)
            ? thoughtLevel
            : (meta.defaultLevel ?? meta.efforts[0]);
        } else {
          level = undefined;
          delete session.settings.effort;
        }
      } else {
        level = thoughtLevel;
      }
      session.modelSelection = {
        providerId: currentRef.providerId,
        modelId: currentRef.modelId,
        ...(level ? { reasoningLevel: level } : {}),
      };
    }
  }

  /** Picks the closest available model when a session's persisted model (e.g. a Desktop-only OAuth account:* plan)
   * is unavailable in standalone app-server: prefers the same model id (plans before APIs), else the catalog default. */
  private pickFallbackModel(available: CliModelCatalog, wantedId?: string): string | undefined {
    const wantedModelId = wantedId ? parseModelId(wantedId)?.modelId.toLowerCase() : undefined;
    if (wantedModelId) {
      const sameModel = available.models.find((entry) => parseModelId(entry.id)?.modelId.toLowerCase() === wantedModelId);
      if (sameModel) return sameModel.id;
    }
    return available.current ?? available.models[0]?.id;
  }

  private toWireModelParam(selection: ModelSelection): ZcodeRecord {
    return {
      providerId: selection.providerId,
      modelId: selection.modelId,
      ...(selection.reasoningLevel ? { options: { reasoningLevel: selection.reasoningLevel } } : {}),
    };
  }

  async start(cwd: string, settings: CliLaunchOptions): Promise<string> {
    if (!this.enabled || !this.launchable) {
      throw new ZcodeError("cli_missing", "找不到可用的 ZCode，请先在本机安装 ZCode");
    }
    const safeCwd = await canonicalCwd(cwd);
    if ((settings.model || settings.effort) && this.modelMeta.size === 0) {
      await this.models().catch((error) => this.recordDiagnostic("start.modelsWarmup", error));
    }
    const server = await this.ensureServer();
    this.borrowServer(server);
    try {
      const resolved = this.resolveSelection(settings.model, settings.effort);
      const params: ZcodeRecord = {
        workspace: { workspacePath: safeCwd, workspaceKey: safeCwd },
        mode: toZcodeMode(settings.permissions ?? "full"),
        persistence: "immediate",
      };
      if (resolved.selection) params.model = this.toWireModelParam(resolved.selection);
      if (resolved.thoughtLevel) params.thoughtLevel = resolved.thoughtLevel;

      let response: ZcodeRecord;
      try {
        response = await server.request("session/create", params, 20_000);
      } catch (error) {
        throw operationError(error);
      }
      const sessionObj = asZcodeRecord(response.session);
      const id = asZcodeString(sessionObj.sessionId);
      if (!isCliNativeId(id)) throw new ZcodeError("invalid", "ZCode 返回了无效会话");

      const session: Session = {
        id,
        cwd: safeCwd,
        configDir: this.primaryHome,
        at: Date.now(),
        settings: { ...settings, permissions: settings.permissions ?? "full" },
        title: clipUnits(asZcodeString(sessionObj.title), CLI_LIMITS.title),
        tails: [],
        allowed: new Set(),
        count: 0,
        subscribed: false,
      };
      const responseSettings = asZcodeRecord(response.settings);
      this.absorbSettings(session, responseSettings);
      if (!settings.model && (!session.model || !this.modelMeta.has(session.model))) {
        const available = parseAvailableModels(responseSettings, this.providerMeta()).catalog;
        const fallback = this.pickFallbackModel(available, session.model);
        if (fallback) {
          await this.applySettings(server, session, { model: fallback, ...(settings.effort ? { effort: settings.effort } : {}) });
        }
      }
      try {
        await server.request("session/subscribe", { sessionId: id, deliveryKind: "desktop-continuous", includeSnapshot: false }, 10_000);
        session.subscribed = true;
      } catch (error) {
        void server.request("session/close", { sessionId: id }, 5000).catch(() => {});
        throw operationError(error);
      }

      this.sessions.set(id, session);
      void this.syncProxyMetadata();
      this.armSessionIdle(session);
      this.options.changed();
      return id;
    } finally {
      this.releaseServerBorrow(server);
    }
  }

  private isOpenElsewhere(id: string): boolean {
    const own = this.ownPids();
    return this.dbs.some((db) => db.isRunningExternally(id, own));
  }

  async resume(row: Pick<LocalSession, "nativeId" | "cwd" | "configDir">, settings: CliLaunchOptions): Promise<void> {
    if (!isCliNativeId(row.nativeId)) throw new ZcodeError("not_found", "找不到 ZCode 会话");
    const known = this.sessions.get(row.nativeId);
    if (known) {
      const server = await this.ensureServer();
      this.borrowServer(server);
      try {
        if (!known.subscribed) {
          await this.attachExisting(server, known, { ...known.settings, ...settings });
        } else if (Object.keys(settings).length > 0) {
          if (known.active) throw new ZcodeError("busy", "等当前轮结束后再更改 ZCode 设置");
          await this.applySettings(server, known, settings);
        }
        this.armSessionIdle(known);
        this.options.changed();
      } finally {
        this.releaseServerBorrow(server);
      }
      return;
    }

    const safeCwd = await canonicalCwd(row.cwd);
    const server = await this.ensureServer();
    this.borrowServer(server);
    try {
      const configDir = row.configDir || this.primaryHome;
      const scanned = this.native.get(row.nativeId);
      const session: Session = {
        id: row.nativeId,
        cwd: safeCwd,
        configDir,
        context: scanned?.home === configDir ? scanned.row.context : undefined,
        at: Date.now(),
        settings: { ...settings },
        title: "",
        tails: [],
        allowed: new Set(),
        count: 0,
        subscribed: false,
      };
      await this.attachExisting(server, session, settings);
      this.sessions.set(session.id, session);
      void this.syncProxyMetadata();
      this.armSessionIdle(session);
      this.options.changed();
    } finally {
      this.releaseServerBorrow(server);
    }
  }

  private async attachExisting(server: ZcodeAppServer, session: Session, settings: CliLaunchOptions): Promise<void> {
    try {
      const response = await server.request(
        "session/resume",
        {
          sessionId: session.id,
          workspace: { workspacePath: session.cwd, workspaceKey: session.cwd },
          ...(settings.effort ? { thoughtLevel: settings.effort } : {}),
        },
        20_000,
      );
      const sessionObj = asZcodeRecord(response.session);
      session.title = clipUnits(asZcodeString(sessionObj.title), CLI_LIMITS.title) || session.title;
      const responseSettings = asZcodeRecord(response.settings);
      this.absorbSettings(session, responseSettings);

      // If the persisted session used a model unavailable in standalone app-server
      // (e.g. a Desktop-only OAuth account:* model), switch cleanly to the user's
      // requested model or the first available model so sending succeeds.
      const hasRestoreWarning = Boolean(response.restoreWarning);
      const modelUnavailable = !session.model || (this.modelMeta.size > 0 && !this.modelMeta.has(session.model));
      const desired: CliLaunchOptions = { ...settings };
      if (!desired.model && (hasRestoreWarning || modelUnavailable)) {
        const parsed = parseAvailableModels(responseSettings, this.providerMeta());
        const fallback = this.pickFallbackModel(parsed.catalog, session.model);
        if (!fallback) {
          const detail = parsed.disabledReasons[0];
          throw new ZcodeError(
            "invalid",
            detail
              ? `ZCode 没有可用的模型（${detail}），请检查 ZCode 登录状态或模型配置`
              : "ZCode 没有可用的模型，请先在 ZCode 中配置模型",
          );
        }
        desired.model = fallback;
      }
      if (Object.keys(desired).length > 0) {
        await this.applySettings(server, session, desired);
      }
      await server.request(
        "session/subscribe",
        { sessionId: session.id, deliveryKind: "desktop-continuous", includeSnapshot: false },
        10_000,
      );
      session.subscribed = true;
    } catch (error) {
      throw operationError(error);
    }
  }

  private assertAppliedSettings(
    settings: ZcodeRecord | undefined,
    expected: { modelId?: string; thoughtLevel?: string },
  ): { observedModelId?: string; observedThoughtLevel?: string } {
    if (!settings) return {};
    const observedModelId = formatModelRef(asZcodeRecord(asZcodeRecord(settings.model).current))?.id;
    if (expected.modelId && observedModelId && observedModelId !== expected.modelId) {
      throw new ZcodeError("invalid", "ZCode 未确认切换目标模型，请检查模型配置后重试");
    }
    const observedThoughtLevel = readExplicitCurrentThoughtLevel(settings.thoughtLevel);
    if (expected.thoughtLevel && observedThoughtLevel && observedThoughtLevel !== expected.thoughtLevel) {
      throw new ZcodeError("invalid", "ZCode 未确认切换思考强度，请重试");
    }
    return { observedModelId, observedThoughtLevel };
  }

  private async applySettings(server: ZcodeAppServer, session: Session, settings: CliLaunchOptions): Promise<void> {
    try {
      if (settings.permissions) {
        await server.request("session/setMode", { sessionId: session.id, mode: toZcodeMode(settings.permissions) }, 10_000);
        session.settings.permissions = settings.permissions;
      }
      if (settings.model) {
        if (this.modelMeta.size === 0) {
          await this.models().catch((error) => this.recordDiagnostic("applySettings.modelsWarmup", error));
        }
        const targetMeta = this.modelMeta.get(settings.model);
        const inheritedEffort =
          settings.effort ??
          (targetMeta && targetMeta.requiresReasoning && targetMeta.efforts.length > 0 && session.settings.effort && targetMeta.efforts.includes(session.settings.effort)
            ? session.settings.effort
            : undefined);
        const resolved = this.resolveSelection(settings.model, inheritedEffort);
        if (resolved.selection) {
          const appliedModelId = resolved.fullId ?? settings.model;
          const result = await server.request(
            "session/setModel",
            { sessionId: session.id, model: this.toWireModelParam(resolved.selection) },
            10_000,
          );
          const resultSettings = result.settings ? asZcodeRecord(result.settings) : undefined;
          // Validate target model before mutating session state via absorbSettings.
          // `session/setModel` does not take a top-level `thoughtLevel` parameter (only optional
          // `model.options.reasoningLevel`), so thoughtLevel mismatches are resolved by `session/setThoughtLevel` below.
          const { observedModelId, observedThoughtLevel } = this.assertAppliedSettings(resultSettings, {
            modelId: appliedModelId,
          });
          if (resultSettings) this.absorbSettings(session, resultSettings);
          const postMeta = this.modelMeta.get(appliedModelId);
          const postSupportsReasoning = postMeta
            ? (postMeta.requiresReasoning && postMeta.efforts.length > 0)
            : resolved.supportsReasoning;
          const normalizedSelection = this.normalizeModelSelection(resolved.selection) ?? resolved.selection;
          const targetBaseSelection: ModelSelection = {
            providerId: normalizedSelection.providerId,
            modelId: normalizedSelection.modelId,
          };
          session.model = appliedModelId;
          session.settings.model = settings.model;
          if (postSupportsReasoning === false) {
            session.modelSelection = targetBaseSelection;
            delete session.settings.effort;
          } else if (resolved.thoughtLevel) {
            const absorbedMatchesTarget =
              observedModelId === appliedModelId &&
              session.modelSelection?.providerId === targetBaseSelection.providerId &&
              session.modelSelection?.modelId === targetBaseSelection.modelId;
            const preThoughtSelection: ModelSelection = absorbedMatchesTarget && session.modelSelection
              ? session.modelSelection
              : {
                  ...targetBaseSelection,
                  ...(observedThoughtLevel
                    ? { reasoningLevel: observedThoughtLevel }
                    : normalizedSelection.reasoningLevel
                      ? { reasoningLevel: normalizedSelection.reasoningLevel }
                      : {}),
                };
            session.modelSelection = this.normalizeModelSelection(preThoughtSelection) ?? normalizedSelection;
            if (observedThoughtLevel === resolved.thoughtLevel) {
              session.modelSelection = normalizedSelection;
              session.settings.effort = resolved.thoughtLevel;
            } else {
              const thoughtResult = await server.request(
                "session/setThoughtLevel",
                { sessionId: session.id, thoughtLevel: resolved.thoughtLevel },
                10_000,
              );
              const thoughtSettings = thoughtResult.settings ? asZcodeRecord(thoughtResult.settings) : undefined;
              this.assertAppliedSettings(thoughtSettings, {
                modelId: appliedModelId,
                thoughtLevel: resolved.thoughtLevel,
              });
              if (thoughtSettings) this.absorbSettings(session, thoughtSettings);
              session.model = appliedModelId;
              session.modelSelection = this.normalizeModelSelection({
                ...targetBaseSelection,
                reasoningLevel: resolved.thoughtLevel,
              });
              session.settings.model = settings.model;
              session.settings.effort = resolved.thoughtLevel;
            }
          } else {
            session.modelSelection = normalizedSelection;
          }
        }
      } else if (settings.effort) {
        const expectedModelId =
          session.model ?? (session.modelSelection ? `${session.modelSelection.providerId}/${session.modelSelection.modelId}` : undefined);
        const result = await server.request(
          "session/setThoughtLevel",
          { sessionId: session.id, thoughtLevel: settings.effort },
          10_000,
        );
        const resultSettings = result.settings ? asZcodeRecord(result.settings) : undefined;
        this.assertAppliedSettings(resultSettings, {
          modelId: expectedModelId,
          thoughtLevel: settings.effort,
        });
        if (resultSettings) this.absorbSettings(session, resultSettings);
        const currentMeta = session.model ? this.modelMeta.get(session.model) : undefined;
        if (currentMeta && (!currentMeta.requiresReasoning || currentMeta.efforts.length === 0)) {
          delete session.settings.effort;
          session.modelSelection = this.normalizeModelSelection(session.modelSelection);
        } else {
          session.settings.effort = settings.effort;
          if (session.modelSelection) {
            session.modelSelection = this.normalizeModelSelection({ ...session.modelSelection, reasoningLevel: settings.effort });
          }
        }
      }
    } catch (error) {
      throw operationError(error);
    }
  }

  // -------------------------------------------------------------------------
  // Send / Steer / Interrupt / Answer

  private async uploadV4Attachments(
    server: ZcodeAppServer,
    session: Session,
    attachments: readonly ZcodeAttachment[],
  ): Promise<V4AttachmentRef[]> {
    const refs: V4AttachmentRef[] = [];
    for (const item of attachments) {
      const uploadId = `upl_${randomUUID().replace(/-/g, "")}`;
      const totalBytes = item.bytes.byteLength;
      const totalChunks = totalBytes === 0 ? 0 : Math.ceil(totalBytes / V4_ATTACHMENT_CHUNK_BYTES);
      const checksum = `sha256:${createHash("sha256").update(item.bytes).digest("hex")}`;
      try {
        await server.request(
          "v4/attachment/begin",
          {
            workspace: { workspacePath: session.cwd, workspaceKey: session.cwd },
            connectionId: this.connectionId,
            uploadId,
            sessionId: session.id,
            fileName: item.filename,
            mime: item.mimeType,
            totalBytes,
            totalChunks,
            checksum,
          },
          10_000,
        );
        for (let chunkIndex = 0; chunkIndex < totalChunks; chunkIndex += 1) {
          const slice = item.bytes.subarray(
            chunkIndex * V4_ATTACHMENT_CHUNK_BYTES,
            (chunkIndex + 1) * V4_ATTACHMENT_CHUNK_BYTES,
          );
          await server.request(
            "v4/attachment/chunk",
            {
              connectionId: this.connectionId,
              uploadId,
              sessionId: session.id,
              chunkIndex,
              dataBase64: slice.toString("base64"),
            },
            10_000,
          );
        }
        const committed = await server.request(
          "v4/attachment/commit",
          {
            connectionId: this.connectionId,
            uploadId,
            sessionId: session.id,
          },
          10_000,
        );
        const ref = asZcodeString(committed.ref);
        if (!ref) throw new ZcodeError("invalid", "ZCode 未返回附件引用");
        refs.push({ ref, fileName: item.filename, mime: item.mimeType, bytes: totalBytes });
      } catch (error) {
        void server
          .request("v4/attachment/abort", { connectionId: this.connectionId, uploadId, sessionId: session.id }, 5000)
          .catch(() => {});
        throw error instanceof ZcodeError ? error : new ZcodeError("invalid", "ZCode 引导消息附件上传失败");
      }
    }
    return refs;
  }

  async send(id: string, text: string, steer = false, replacement?: ReplacementControl): Promise<{ turn: number; started: boolean; accepted?: boolean }> {
    const session = this.sessions.get(id);
    if (!session) throw new ZcodeError("stopped", "请先继续此 ZCode 会话");
    let turn = session.active;
    if (steer && (!turn || turn.stopping)) throw new ZcodeError("turn_changed", "目标轮次已经结束");
    if (replacement && (steer || !turn || turn.stopping || !session.subscribed || !this.server || this.server.isClosed)) throw new ZcodeError("turn_changed", "目标轮次已经结束");
    if (!steer && !replacement && turn) throw new ZcodeError("busy", "当前轮次还在运行");

    const server = await this.ensureServer();
    this.borrowServer(server);
    try {
      if (!session.subscribed) {
        await this.attachExisting(server, session, session.settings);
      }

      const meta = session.model ? this.modelMeta.get(session.model) : undefined;
      const content = await promptAttachments(text, this.options.origin(), meta?.supportsImage !== false);
      if (replacement) {
        const bound = () => this.sessions.get(id) === session && session.subscribed && this.server === server && !server.isClosed && replacement.current();
        if (!bound() || !turn || session.active !== turn || turn.stopping) throw new ZcodeError("turn_changed", "目标轮次已经结束");
        await replacement.interrupt();
        // A local cancel timer alone is not a server acknowledgement.
        if (!bound() || !turn.cancelled || turn.error || session.active) throw new ZcodeError("turn_changed", "目标轮次已经结束");
        turn = undefined;
      }
      if (steer && session.active !== turn) throw new ZcodeError("turn_changed", "目标轮次已经结束");

      const v4Attachments =
        steer && content.attachments.length > 0 ? await this.uploadV4Attachments(server, session, content.attachments) : [];
      if (steer && session.active !== turn) throw new ZcodeError("turn_changed", "目标轮次已经结束");

      clearTimeout(session.idle);
      if (!turn) {
        if (session.active) throw new ZcodeError("busy", "当前轮次还在运行");
        const baseUnit = this.dbFor(id).lastSequence(id);
        turn = { baseUnit, nextSlot: 0, startedAt: Date.now(), stopping: false, completed: false, version: 0, items: [], calls: new Map() };
        session.active = turn;
        session.tails.push(turn);
        if (session.tails.length > MAX_RECENT_TURNS) session.tails.shift();
        session.count += 1;
      }

      const active = turn;
      const turnNumber = session.count;
      const ts = Date.now();
      session.title ||= clipUnits(revisedUserText(content.text).trim().split("\n", 1)[0] ?? "", CLI_LIMITS.title);
      session.at = ts;
      active.lastText = undefined;
      const optimistic: CliItem = { ...buildUserItem({ id: randomUUID(), ts, text: content.text }), seq: allocateOverlaySeq(active, session.tails) };
      active.items.push(optimistic);
      active.version += 1;
      void this.syncProxyMetadata();

      const normalizedSelection = this.normalizeModelSelection(session.modelSelection);
      session.modelSelection = normalizedSelection;
      if (normalizedSelection && !normalizedSelection.reasoningLevel) {
        const currentMeta = this.modelMeta.get(`${normalizedSelection.providerId}/${normalizedSelection.modelId}`);
        if (currentMeta && (!currentMeta.requiresReasoning || currentMeta.efforts.length === 0)) {
          delete session.settings.effort;
        }
      }
      const modelSelection = normalizedSelection ? this.toWireModelParam(normalizedSelection) : undefined;
      try {
        if (steer) {
          const ack = await server.request(
            "v4/command",
            {
              workspace: { workspacePath: session.cwd, workspaceKey: session.cwd },
              commandId: randomUUID(),
              clientId: "nexagent",
              sessionId: id,
              type: "sendText",
              payload: {
                text: content.text,
                ...(v4Attachments.length ? { attachments: v4Attachments } : {}),
                requestedDelivery: "guide",
                ...(modelSelection ? { modelSelection } : {}),
              },
              issuedAt: ts,
            },
            15_000,
          );
          const status = asZcodeString(ack.status);
          if (status !== "accepted") {
            const idx = active.items.indexOf(optimistic);
            if (idx >= 0) {
              active.items.splice(idx, 1);
              active.version += 1;
            }
            const reasonCode = asZcodeString(ack.reasonCode);
            if (status === "stale" || /turn|idle|ended|completed/i.test(reasonCode)) {
              throw new ZcodeError("turn_changed", "目标轮次已经结束");
            }
            throw new ZcodeError("invalid", safeError(asZcodeString(ack.message) || reasonCode || "ZCode 拒绝了引导消息"));
          }
          const ackResult = asZcodeRecord(ack.result);
          const delivery = asZcodeString(ackResult.delivery) || asZcodeString(asZcodeRecord(ackResult.input).delivery);
          this.options.changed();
          return { turn: turnNumber, started: delivery === "startNow", accepted: true };
        } else {
          const sendAttachments = content.attachments.map(({ kind, filename, mimeType, dataBase64, sizeBytes }) => ({
            kind,
            filename,
            mimeType,
            dataBase64,
            sizeBytes,
          }));
          await server.request(
            "session/send",
            {
              sessionId: id,
              content: content.text,
              ...(sendAttachments.length ? { attachments: sendAttachments } : {}),
              ...(modelSelection ? { modelSelection } : {}),
            },
            15_000,
          );
        }
      } catch (error) {
        if (!steer && session.active === active) {
          active.error = safeError(error);
          this.endTurn(session, active);
        } else if (steer) {
          const idx = active.items.indexOf(optimistic);
          if (idx >= 0) {
            active.items.splice(idx, 1);
            active.version += 1;
          }
        }
        throw operationError(error);
      }

      this.options.changed();
      return { turn: turnNumber, started: true };
    } finally {
      this.releaseServerBorrow(server);
    }
  }

  async interrupt(id: string): Promise<{ outcome: string }> {
    const session = this.sessions.get(id);
    const turn = session?.active;
    if (!session || !turn || !this.server || this.server.isClosed) {
      throw new ZcodeError("turn_changed", "目标轮次已经结束");
    }
    turn.stopping = true;
    for (const request of this.requests.values()) {
      if (request.session === session) this.finishRequest(request, "gone", request.cancel);
    }
    try {
      await this.server.request("session/stop", { sessionId: id }, 8000);
    } catch {
      throw new ZcodeError("unknown", "ZCode 停止结果未知");
    }
    if (session.active === turn && !turn.cancelTimer) {
      turn.cancelTimer = setTimeout(() => {
        if (session.active === turn) this.endTurn(session, turn);
      }, CANCEL_GRACE_MS);
      turn.cancelTimer.unref();
    }
    return { outcome: "sent" };
  }

  async answer(args: CliOpArgs["answer"]): Promise<{ outcome: string }> {
    const request = this.requests.get(args.id);
    if (!request) throw new ZcodeError("not_found", "此请求已关闭");
    const result = request.answer(args);
    this.finishRequest(request, "nexbot");
    const outcomes = await Promise.allSettled(request.replies.map((reply) => reply(result)));
    if (!outcomes.some((outcome) => outcome.status === "fulfilled")) {
      throw new ZcodeError("unknown", "ZCode 未确认答复");
    }
    return { outcome: "delivered" };
  }

  private endTurn(session: Session, turn: Turn): void {
    if (session.active !== turn) return;
    clearTimeout(turn.cancelTimer);
    for (const request of this.requests.values()) {
      if (request.session === session) this.finishRequest(request, "gone");
    }
    if (turn.error) {
      turn.items.push({ ...buildNoticeItem({ id: randomUUID(), ts: Date.now(), level: "error", text: turn.error }), seq: allocateOverlaySeq(turn, session.tails) });
    } else if (turn.stopping) {
      turn.items.push({ kind: "turn", id: randomUUID(), ts: Date.now(), phase: "aborted", seq: allocateOverlaySeq(turn, session.tails) });
    }
    for (const tool of turn.calls.values()) {
      if (tool.status === "running") tool.status = turn.stopping || turn.error ? "error" : "ok";
    }
    turn.version += 1;
    turn.completed = true;
    turn.endedAt = Date.now();
    session.active = undefined;
    session.at = turn.endedAt;
    void this.syncProxyMetadata();
    // turn.completed counts all requests, including repeated prompts and compaction.
    session.context = this.dbFor(session.id).latestContext(session.id);
    this.armSessionIdle(session);
    this.options.changed();
    this.options.ended(session.id, session.count, turn.stopping ? "interrupted" : turn.error ? "error" : "end", turn.error);
  }

  // -------------------------------------------------------------------------
  // Server -> Client RPC & Event Handling

  private onRpc(proc: ZcodeAppServer, method: string, params: ZcodeRecord, rpcId: ZcodeRpcId | undefined): void {
    if (this.disposed) {
      if (rpcId !== undefined) void proc.refuse(rpcId, -32601).catch(() => {});
      return;
    }
    if (method === "session/event" && rpcId === undefined) {
      this.onSessionEvent(params);
      return;
    }
    if (rpcId === undefined) return;

    if (method === "session/readReplyLanguage") {
      void proc.respond(rpcId, { language: null }).catch(() => {});
      return;
    }
    const sessionId = asZcodeString(params.sessionId);
    const session = sessionId ? this.sessions.get(sessionId) : undefined;
    const reply = (result: unknown) => proc.respond(rpcId, result);

    if (method === "interaction/requestPermission" && session) {
      this.onPermissionRequest(session, params, reply);
      return;
    }
    if (method === "interaction/requestUserInput" && session) {
      this.onUserInputRequest(session, params, reply);
      return;
    }
    // Reply immediately to unsupported host-only RPCs (e.g. runtime preferences / official MCP auth)
    // so ZCode falls back without hitting its 15 s request timeout.
    void proc.refuse(rpcId, -32601).catch(() => {});
  }

  private onSessionEvent(params: ZcodeRecord): void {
    const sessionId = asZcodeString(params.sessionId);
    const session = sessionId ? this.sessions.get(sessionId) : undefined;
    if (!session) return;
    const type = asZcodeString(params.type);
    const payload = asZcodeRecord(params.payload);

    if (type === "session.titleUpdated") {
      const title = clipUnits(asZcodeString(payload.title), CLI_LIMITS.title);
      if (title) {
        session.title = title;
        this.options.changed();
      }
      return;
    }

    const turn = session.active;
    if (!turn) return;

    if (type === "model.streaming") {
      const kind = asZcodeString(payload.kind);
      const delta = asZcodeString(payload.delta);
      if (!delta) return;
      if (kind === "text_delta" || kind === "reasoning_delta") {
        const itemKind = kind === "text_delta" ? "assistant" : "thinking";
        const previous = turn.lastText;
        if (previous?.kind === itemKind) {
          appendItemText(previous, delta);
        } else {
          const next: NonNullable<Turn["lastText"]> =
            itemKind === "thinking"
              ? { ...buildThinkingItem({ id: randomUUID(), ts: Date.now(), text: delta }), seq: allocateOverlaySeq(turn, session.tails) }
              : { ...buildAssistantItem({ id: randomUUID(), ts: Date.now(), text: delta }), seq: allocateOverlaySeq(turn, session.tails) };
          turn.lastText = next;
          turn.items.push(next);
        }
        turn.version += 1;
        this.options.onStreamChunk?.(session.id, { model: session.model, text: delta, turnStartedAt: turn.startedAt });
      }
      return;
    }

    if (type === "tool.updated") {
      const kind = asZcodeString(payload.kind);
      const callId = asZcodeString(payload.toolCallId);
      if (!callId || kind === "batch") return;
      if (turn.lastText) this.options.onStreamDone?.(session.id, { model: session.model });
      turn.lastText = undefined;
      let item = turn.calls.get(callId);
      if (!item) {
        item = {
          ...buildToolItem({
            id: randomUUID(),
            ts: Date.now(),
            name: asZcodeString(payload.toolName) || "ZCode",
            input: payload.input,
            status: "running",
          }),
          seq: allocateOverlaySeq(turn, session.tails),
        };
        turn.calls.set(callId, item);
        turn.items.push(item);
      }
      if (kind === "scheduled") {
        updateToolItem(item, {
          name: asZcodeString(payload.toolName) || undefined,
          rawInput: payload.input,
        });
      } else if (kind === "result") {
        updateToolItem(item, {
          name: asZcodeString(payload.toolName) || undefined,
          status: "ok",
          rawOutput: payload.result,
        });
      } else if (kind === "error") {
        const errObj = asZcodeRecord(payload.error);
        updateToolItem(item, {
          name: asZcodeString(payload.toolName) || undefined,
          status: "error",
          rawOutput: asZcodeString(errObj.message) || payload.error,
        });
      } else if (kind === "progress") {
        const preview = asZcodeString(payload.stdoutTail) || asZcodeString(payload.stderrTail);
        if (preview) updateToolItem(item, { rawOutput: preview });
      }
      turn.version += 1;
      return;
    }

    if (type === "turn.completed") {
      const response = asZcodeString(payload.response).trim();
      const hasAssistant = turn.items.some((item) => item.kind === "assistant");
      if (response && !hasAssistant) {
        turn.items.push({ ...buildAssistantItem({ id: randomUUID(), ts: Date.now(), text: response }), seq: allocateOverlaySeq(turn, session.tails) });
      }
      this.endTurn(session, turn);
      return;
    }

    if (type === "turn.failed") {
      const errObj = asZcodeRecord(payload.error);
      const message = asZcodeString(errObj.message) || asZcodeString(payload.message);
      turn.cancelled = /abort|cancel|interrupt/i.test(message) || errObj.type === "AbortError";
      if (!turn.stopping) {
        if (turn.cancelled) turn.stopping = true;
        else turn.error = safeError(message || "ZCode 执行失败");
      }
      this.endTurn(session, turn);
    }
  }

  private onPermissionRequest(session: Session, params: ZcodeRecord, reply: (result: unknown) => Promise<void>): void {
    const deny = { decision: "deny", reason: "Cancelled" };
    if (session.active?.stopping) {
      void reply(deny).catch(() => {});
      return;
    }
    const toolName = asZcodeString(params.toolName) || "ZCode";
    const reason = asZcodeString(params.reason);
    let input = "";
    let key = "";
    try {
      input = params.input === undefined ? "" : JSON.stringify(params.input);
      key = `${toolName}\0${createHash("sha256").update(input).digest("hex")}`;
    } catch {
      input = "";
      key = "";
    }
    if (session.settings.permissions === "full" || (key && session.allowed.has(key))) {
      void reply({ decision: "allow" }).catch(() => {});
      return;
    }
    const nativeRequestId = asZcodeString(params.requestId).trim() || undefined;
    this.openRequest(
      session,
      {
        kind: "permission",
        tool: clipUnits(toolName, CLI_LIMITS.requestTool),
        summary: truncateUtf8(reason || toolName, SUMMARY_MAX),
        ...(input ? { detail: clipUnits(input, CLI_LIMITS.requestDetail) } : {}),
        ...(key ? { always: true } : {}),
      },
      reply,
      deny,
      (args) => {
        if (args.decision === "allow") {
          if (args.always && key && session.allowed.size < 128) session.allowed.add(key);
          return { decision: "allow" };
        }
        return { decision: "deny", ...(args.message ? { reason: args.message } : {}) };
      },
      nativeRequestId,
    );
  }

  private onUserInputRequest(session: Session, params: ZcodeRecord, reply: (result: unknown) => Promise<void>): void {
    const cancel = { action: "cancel" };
    if (session.active?.stopping) {
      void reply(cancel).catch(() => {});
      return;
    }
    const toolName = asZcodeString(params.toolName) || "ZCode";
    const prompt = asZcodeString(params.prompt);
    const schema = asZcodeRecord(params.schema);
    const isPlanApproval = asZcodeString(schema.interaction) === "plan_approval";
    const rawQuestions = asZcodeArray(params.questions);
    const questions: CliRequestQuestion[] = [];
    const valueMaps = new Map<string, Map<string, string>>();
    for (const raw of rawQuestions) {
      const q = asZcodeRecord(raw);
      const text = clipUnits(asZcodeString(q.question).trim(), CLI_LIMITS.requestQuestion);
      if (!text) continue;
      const header = clipUnits(asZcodeString(q.header).trim(), CLI_LIMITS.requestOption);
      const map = new Map<string, string>();
      const opts = asZcodeArray(q.options)
        .map((entry) => {
          if (typeof entry === "string") {
            const label = clipUnits(entry, CLI_LIMITS.requestOption);
            if (label) map.set(label, entry);
            return { label };
          }
          const o = asZcodeRecord(entry);
          const rawLabel = asZcodeString(o.label ?? o.value).trim();
          const label = clipUnits(rawLabel, CLI_LIMITS.requestOption);
          if (!label) return null;
          const rawValue = asZcodeString(o.value).trim() || rawLabel;
          map.set(label, rawValue);
          const description = clipUnits(asZcodeString(o.description).trim(), CLI_LIMITS.requestDescription);
          return { label, ...(description ? { description } : {}) };
        })
        .filter((opt): opt is { label: string; description?: string } => opt !== null && opt.label.length > 0)
        .slice(0, CLI_LIMITS.requestOptions);
      valueMaps.set(text, map);
      questions.push({
        question: text,
        ...(header ? { header } : {}),
        options: opts,
        ...(q.multiSelect === true ? { multiSelect: true } : {}),
      });
      if (questions.length >= CLI_LIMITS.requestQuestions) break;
    }

    const structured = questions.length > 0;
    if (!structured) {
      const choices = asZcodeArray(params.choices)
        .filter((c): c is string => typeof c === "string" && c.trim().length > 0)
        .slice(0, CLI_LIMITS.requestOptions)
        .map((label) => ({ label: clipUnits(label.trim(), CLI_LIMITS.requestOption) }));
      const label = clipUnits(prompt || "ZCode 需要你的确认", CLI_LIMITS.requestQuestion);
      questions.push({ question: label, options: choices.length ? choices : [{ label: "确认" }, { label: "取消" }] });
    }

    const mapChoice = (questionText: string, answer: string): string => {
      const map = valueMaps.get(questionText);
      if (!map || !map.size) return answer;
      const direct = map.get(answer);
      if (direct !== undefined) return direct;
      return answer
        .split(/,\s*/)
        .map((part) => map.get(part) ?? part)
        .join(", ");
    };

    const nativeRequestId = asZcodeString(params.requestId).trim() || undefined;
    this.openRequest(
      session,
      {
        kind: "question",
        tool: clipUnits(toolName, CLI_LIMITS.requestTool),
        summary: truncateUtf8(prompt || questions[0]?.question || "ZCode 提问", SUMMARY_MAX),
        questions,
      },
      reply,
      cancel,
      (args) => {
        if (args.decision !== "allow") {
          return { action: "decline", ...(args.message ? { reason: args.message } : {}) };
        }
        const mappedAnswers: Record<string, string> = {};
        for (const [questionText, value] of Object.entries(args.answers ?? {})) {
          mappedAnswers[questionText] = mapChoice(questionText, value);
        }
        const firstMapped = Object.values(mappedAnswers)[0] ?? args.message ?? "";
        if (isPlanApproval) {
          return { action: "accept", content: { answers: mappedAnswers, answer: firstMapped } };
        }
        if (structured) {
          return { action: "accept", content: { answers: mappedAnswers } };
        }
        return { action: "accept", content: { answer: firstMapped } };
      },
      nativeRequestId,
    );
  }

  private openRequest(
    session: Session,
    fields: Omit<CliRequestWire, "id" | "ref" | "expiresAt">,
    reply: (result: unknown) => Promise<void>,
    cancel: unknown,
    answer: Request["answer"],
    nativeRequestId?: string,
  ): void {
    const nativeKey = nativeRequestId ? `${session.id}\0${nativeRequestId}` : undefined;
    if (nativeKey) {
      const existing = [...this.requests.values()].find((req) => req.nativeKey === nativeKey);
      if (existing) {
        existing.replies.push(reply);
        existing.wire.expiresAt = Date.now() + REQUEST_MS;
        clearTimeout(existing.timer);
        existing.timer = setTimeout(() => this.finishRequest(existing, "timeout", existing.cancel), REQUEST_MS);
        existing.timer.unref();
        return;
      }
    }
    const wire: CliRequestWire = {
      ...fields,
      id: randomUUID(),
      ref: cliRef("zcode", session.id),
      expiresAt: this.now() + REQUEST_MS,
    };
    if (!session.active || this.requests.size >= CLI_LIMITS.requestsPerSession || !parseDeviceCliMessage({ type: "cli.request", ...wire })) {
      void reply(cancel).catch(() => {});
      return;
    }
    const timer = setTimeout(() => this.finishRequest(request, "timeout", cancel), REQUEST_MS);
    timer.unref();
    const request: Request = { wire, nativeKey, timer, session, cancel, replies: [reply], answer, announced: false };
    this.requests.set(wire.id, request);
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
    this.options.changed();
  }

  // -------------------------------------------------------------------------
  // PageableChat implementation (SQLite history + live streaming tails)

  private dbFor(id: string): ZcodeDb {
    const knownHome = this.sessions.get(id)?.configDir ?? this.native.get(id)?.home;
    return this.dbs.find((db) => db.home === knownHome) ?? this.dbs[0]!;
  }

  async marker(id: string): Promise<string> {
    const dbMarker = await this.dbFor(id).marker(id);
    const tail = this.sessions.get(id)?.tails ?? [];
    return `${dbMarker}|${tail.map((turn) => `${turn.startedAt}:${turn.version}`).join(",")}`;
  }

  imageSource(id: string, itemId: string, locator: string): TranscriptImage | undefined {
    return this.dbFor(id).imageSource(id, itemId, locator);
  }

  async page(id: string, options: { before?: string; limit?: number } = {}, limit = options.limit ?? PAGE_SIZE): Promise<ReaderPage> {
    const db = this.dbFor(id);
    return overlayPage(query => db.page(id, query), () => db.lastSequence(id), this.sessions.get(id), { ...options, limit });
  }
}
