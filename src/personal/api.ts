import type { TodoSummary } from "../../shared/personal-todos";
import { httpErrorText, readJson, responseErrorText, safeFetch, userErrorText } from "../lib/http-errors";
import type { FileSyntaxSpan } from "../../shared/chat-file-formats";
import type { ConnectorCatalogEntry, ConnectorView, ConnectorMonitorView, WecomState, WecomAppView } from "../../shared/personal-connectors";
export type { ConnectorTool, ConnectorView, WecomState, WecomAppView } from "../../shared/personal-connectors";
export interface FeishuAppView { id: string; appId: string; brand: string; status: string; error: string | null; ownerBound: boolean; botId: string; botName: string; enabled: boolean; version: number; userAuthorized: boolean; userScopes: string[]; userExpiresAt: number | null; name?: string | null; avatarUrl?: string | null; profileStatus?: string | null; groupCount?: number }
export interface FeishuState { job?: { stage: string; url?: string; scanPath?: string; expiresAt?: number; error?: string }; userAuth?: { id?: string; stage: string; url?: string; expiresAt?: number; error?: string }; apps: FeishuAppView[] }
export interface FeishuJevConfigView {
  aliases: string[];
  directThreshold: number;
  banterThreshold: number;
  banterEnabled: boolean;
  jevContextCount: number;
  botContextCount: number;
  shortAckMaxLen: number;
  shortAckStopwords: string[];
  ignoreMentionOthers: boolean;
  ignoreOtherBots: boolean;
}
export interface FeishuStickerView {
  id: string;
  name: string;
  tags: string[];
  usageHint: string;
  sourceKind: "feishu_sticker" | "local_image";
  hasImage: boolean;
  imageUrl: string | null;
  useCount: number;
  lastUsedAt: number | null;
  createdAt: number;
  updatedAt: number;
}
export interface FeishuGroupView {
  chatId: string;
  name: string | null;
  avatarUrl?: string | null;
  kind: "group" | "topic";
  members: number | null;
  claimed: boolean;
  trigger: "always" | "topic" | "ambient" | "never" | "jev";
  replyInThread: boolean;
  context: string;
  jevConfig?: FeishuJevConfigView;
  jevOverrides?: Partial<FeishuJevConfigView>;
  jevKeyConfigured?: boolean;
  version: number;
}
export type RecordRow = Record<string, string | number | null>;
export interface ToolStep { id: string; tool_name: string; status: string; summary: string; preview: string; created_at: number; /** device.computer / device.phone: the call returned a screen (fetched via preview). */ screen?: boolean }
export interface RoutineOccurrenceDetail { occurrence: RecordRow; task: RecordRow | null; messages: RecordRow[]; steps: ToolStep[]; streaming: string; attempts?: RecordRow[] }
/** A background job as Core derives it; the stage is never computed on the client. */
export interface Job {
  id: string; botId: string; title: string; stage: JobStage; taskId: string | null; originTaskId: string | null;
  todoId: string | null; todoVersion: number | null; todoStatus: string | null; progress: string | null;
  latestReport: { id: string; state: string; summary: string; question: string | null; messageId: string | null; createdAt: number } | null;
  createdAt: number; endedAt: number | null;
  archivedAt?: number | null; version?: number; activityAt?: number;
  canArchive?: boolean; canRestore?: boolean; canStop?: boolean; externalGroup?: boolean;
  /** Set when the job is one part of a request that was split up; `visualId` is its latest picture. */
  splitId?: string | null; splitPosition?: number | null; visualId?: string | null;
  /** The lasting assistant the user made of this helper; it may have been removed since. */
  keptBotId?: string | null;
}
/** One request split into parts that run at the same time, shown as a single card. */
export interface JobSplit { id: string; title: string; stopped: boolean; parts: Job[] }
export type JobStage = "approval" | "question" | "review" | "blocked" | "failed" | "queued" | "running" | "done" | "dropped" | "stopped";
export interface JobDetail { job: Job; task: RecordRow | null; tasks: RecordRow[]; messages: RecordRow[]; steps: ToolStep[]; reports: RecordRow[]; streaming: string }
export const jobStageLabels: Record<JobStage, string> = { approval: "等待批准", question: "等待你回答", review: "待验收", blocked: "受阻", failed: "失败", queued: "排队中", running: "执行中", done: "已完成", dropped: "无需处理", stopped: "已停止" };
/** Jobs still occupying or waiting on the assistant or the user. */
export const openJob = (job: Job) => job.endedAt === null && job.stage !== "stopped";
/** Jobs running or about to run (they make the assistant "working"). */
export const busyJob = (job: Job) => job.stage === "running" || job.stage === "queued" || job.stage === "approval";
export interface PreviewImage { mimeType: string; data: string }
export interface FileAnnotation { id: string; start: number; end: number; body: string }
export interface PreviewItem { kind: "file" | "tool"; fileKind?: import("../../shared/cli-files").CliFileKind; canDownload?: boolean; id?: string; path?: string; title: string; status?: string; exists?: boolean; size?: number; updatedAt?: number; createdAt?: number; arguments?: string; content: string; images?: PreviewImage[]; revision?: string; formatted?: string; format?: string; highlights?: FileSyntaxSpan[]; truncated?: boolean; annotations?: FileAnnotation[] }
/** A model provider ("供应商"). `models` is its 启用 list; null means every model the provider lists. */
export interface ModelOptions { imageInput: boolean | null; reasoning: ReasoningLevel[]; version: number }
export interface Connection {
  id: string; name: string; provider: "openai" | "anthropic" | string; endpoint: string; defaultModel: string;
  enabled: boolean; isDefault: boolean; configured: boolean; version: number;
  models: string[] | null; modelsVersion: number; options: Record<string, ModelOptions>;
  /** Display names the provider's model list reported for ids that differ from them; absent on older Cores. */
  names?: Record<string, string>;
  /** OpenAI-compatible providers only: the models image generation may use there. */
  imageModels?: { models: string[]; version: number };
}
/** What menus show for a model: its provider-reported name, else its id. */
export const modelName = (connection: Connection | undefined, model: string) => connection?.names?.[model] || model;
export type ReasoningLevel = "low" | "medium" | "high" | "xhigh" | "max";
export type ReasoningChoice = ReasoningLevel | "off";
export const reasoningOrder: ReasoningLevel[] = ["low", "medium", "high", "xhigh", "max"];
export const defaultReasoningLevels: readonly ReasoningLevel[] = reasoningOrder;
export const reasoningLabels: Record<ReasoningChoice, string> = { off: "关闭", low: "低", medium: "中", high: "高", xhigh: "很高", max: "最高" };
/** Same rule as Core: use the nearest offered level (lower on a tie), aiming for high when unset. */
export function resolveReasoning(choice: string | null | undefined, offered: readonly ReasoningLevel[]): ReasoningChoice {
  if (!offered.length || choice === "off") return "off";
  const wanted = (reasoningOrder as string[]).includes(String(choice)) ? choice as ReasoningLevel : "high";
  if (offered.includes(wanted)) return wanted;
  const at = reasoningOrder.indexOf(wanted);
  return [...offered].sort((a, b) => Math.abs(reasoningOrder.indexOf(a) - at) - Math.abs(reasoningOrder.indexOf(b) - at) || reasoningOrder.indexOf(a) - reasoningOrder.indexOf(b))[0];
}
/** The models a provider lists, with its saved key unless one is typed. */
export const listConnectionModels = (connectionId: string, apiKey = "") => api<{ models: string[]; hasMore: boolean; names?: Record<string, string> }>("models/list", { connectionId, ...(apiKey.trim() ? { apiKey } : {}) });
/** A plan the assistant proposed for a task, as Core folds it from plan.propose and plan.update. */
export interface NexBotPlanView {
  taskId: string;
  botId: string;
  callId: string;
  title: string;
  note?: string;
  status: "waiting" | "running" | "done" | "stopped" | "rejected" | "failed";
  steps: { title: string; detail?: string; note?: string; state: "todo" | "running" | "done" | "failed" | "stopped" }[];
  summary?: string;
  approvalId?: string;
  argumentHash?: string;
  startedAt: number;
  endedAt?: number;
}
export type ModelStatusReason = "no_provider" | "no_key" | "no_model";
export interface ModelStatus {
  ready: boolean;
  reason?: ModelStatusReason;
  provider?: string;
}
export interface ModelStatusBanner {
  message: string;
  actionLabel: string;
}
/** Resolves model readiness for the active assistant, falling back to default status (and legacy config on older Cores). */
export function resolveModelStatus(state: Pick<State, "config" | "modelStatus" | "modelStatusDefault">, botId?: string): ModelStatus {
  const status = (botId ? state.modelStatus?.[botId] : undefined) ?? state.modelStatusDefault;
  if (status) return status;
  return state.config ? { ready: true } : { ready: false, reason: "no_provider" };
}
/** Banner text and action label for an unready model status; null when ready. */
export function modelStatusBanner(status: ModelStatus): ModelStatusBanner | null {
  if (status.ready) return null;
  const provider = status.provider?.trim() || "当前供应商";
  switch (status.reason) {
    case "no_key":
      return { message: `「${provider}」还没有保存 API Key。`, actionLabel: "去填写" };
    case "no_model":
      return { message: `还差一步：为「${provider}」选择默认模型。`, actionLabel: "选择模型" };
    case "no_provider":
    default:
      return { message: "连接模型后，助手就能开始工作。", actionLabel: "选择模型" };
  }
}
export interface State {
  todoSummary?: TodoSummary;
  historySeq?: number;
  connections?: Connection[];
  modelStatus?: Record<string, ModelStatus>;
  modelStatusDefault?: ModelStatus;
  imageModelSelection?: { models: string[]; version: number };
  modelVisibility?: { models: string[] | null; version: number };
  connectors?: ConnectorView[];
  connectorCatalog?: ConnectorCatalogEntry[];
  connectorMonitors?: ConnectorMonitorView[];
  feishu?: FeishuState;
  wecom?: WecomState;
  sync: { cursor: number; privacyEpoch: number; coreId: string; workspaceCoreId?: string; bootId: string; revision?: number; at?: number;
    callRetention?: { since: number; tasks: string[] };
    /** Messages withdrawn lately, under the privacy epoch that announced them. */
    removed?: Array<{ epoch: number; ids: string[] }> };
  config?: RecordRow; bots: RecordRow[]; conversations: RecordRow[]; approvals: RecordRow[];
  approvalRules?: Array<{ id: string; bot_id: string; label: string; active?: boolean }>;
  memories: RecordRow[]; delegations: RecordRow[]; devices: RecordRow[]; tasks: RecordRow[]; onlineDevices: string[];
  routines: RecordRow[]; occurrences: RecordRow[]; journal: RecordRow[]; usage?: RecordRow[];
  /** Absent from a Core that predates background jobs. */
  jobs?: Job[];
  jobHistoryBotIds?: string[];
  /** Task plans of the open assistant's recent tasks; absent before plans (2026-12-16). */
  plans?: NexBotPlanView[];
  hostDeviceId?: string;
  /** Agent mode summary; absent from a Core that predates it. */
  cliAgents?: { waiting: number; running: number; needsYou?: number; paused?: boolean };
  /** True for the Core's primary/admin workspace; false for isolated non-admin account workspaces. */
  workspaceAdmin?: boolean;
  userAvatar?: import("../../shared/personal-appearance").UserAvatarPreference;
  userProfile?: import("../../shared/user-profile").UserProfile;
  node: { hosted?: boolean; status: string; origin: string; root: string; exec: boolean; computer?: boolean; computerSupported?: boolean; deviceId?: string; connected: boolean; unknownCalls: RecordRow[] };
  dataDir: string; address: string; lanEnabled: boolean;
}
export interface LocalDeviceState { available: boolean; name?: string; status?: string; connected?: boolean; authorized?: boolean; deviceId?: string; root?: string; exec?: boolean; computer?: boolean; computerSupported?: boolean; unknownCalls?: RecordRow[];
  /** Agent sessions of this computer (desktop client only). */
  cliAgents?: { available: boolean; enabled: boolean; hc: "starting" | "ready" | "error"; engines: Array<{ engine: "claude" | "codex"; version: string | null }> } }
export interface ClientUpdateState {
  status: "idle" | "checking" | "current" | "downloading" | "ready" | "installing" | "error" | "unsupported";
  current?: string;
  version?: string;
  progress?: number;
  waiting?: boolean;
  error?: string;
  canCancel?: boolean;
  completedVersion?: string;
  issue?: "scope" | "cleanup" | "profile" | "package" | "network" | "handoff";
}
export interface NativePhotoItem {
  id: string;
  name: string;
  mime: string;
  width: number;
  height: number;
  size: number;
  thumbUrl: string;
}
export interface NativeEncodedPhoto {
  name: string;
  mime: string;
  base64: string;
}
export interface NativeRecentPhotosResult {
  permission: "granted" | "limited" | "denied";
  items: NativePhotoItem[];
}
type Bridge = {
  cancelCliRequest?(id: string): void;
  platform?: "android" | "win32";
  openFloat?(key: string): Promise<void>;
  floatSettings?: import("./cli-agents/float-bridge").FloatSettingsBridge;
  onFloatSession?(callback: (key: string) => void): () => void;
  floating?: import("./cli-agents/float-bridge").FloatBridge;
  saveFile?(name: string, content: string): Promise<unknown>;
  saveTranscriptPdf?(content: string): Promise<unknown>;
  downloadAttachment?(url: string, name: string): Promise<unknown>;
  copyImage?(payload: { url?: string; base64?: string; mime?: string; name?: string }): Promise<unknown>;
  minimize?(): Promise<unknown>;
  workspaceReady?(): Promise<unknown>;
  setActiveView?(view: { kind: "bot"; id: string } | { kind: "cli"; key: string } | { kind: "none" }): Promise<unknown>;
  setCliNotifyPreference?(enabled: boolean): Promise<unknown>;
  notificationState?(): Promise<import("./cli-agents/notifications").AndroidNotificationState>;
  setNotificationRules?(rules: import("./cli-agents/notifications").AndroidNotificationRules): Promise<import("./cli-agents/notifications").AndroidNotificationState>;
  openNotificationSettings?(): Promise<unknown>;
  ensureMicrophone?(): Promise<string>;
  recentPhotos?(requestPermission?: boolean): Promise<NativeRecentPhotosResult>;
  openPhotoSettings?(): Promise<unknown>;
  readPhotos?(ids: string[], original: boolean): Promise<NativeEncodedPhoto[]>;
  pickGalleryPhotos?(maxCount: number, original: boolean): Promise<NativeEncodedPhoto[]>;
  takePhoto?(original: boolean): Promise<NativeEncodedPhoto[]>;
  phoneState?(): Promise<{ status: string; count: number; review: boolean }>;
  phoneSettings?(): Promise<void>;
  deviceState?(): Promise<LocalDeviceState>;
  setCliAgentsEnabled?(enabled: boolean): Promise<LocalDeviceState>;
  setComputerEnabled?(enabled: boolean): Promise<LocalDeviceState>;
  reconcileDevice?(id: string, version: number): Promise<LocalDeviceState>;
  stopDevice?(): Promise<{
    skipped?: boolean;
    loggedOut?: boolean;
    reason?: string;
    loginGeneration?: number;
    tokenVersion?: number;
  } | void>;
  mode?: "client";
  listModels?(settings: { provider: string; endpoint: string; apiKey: string }): Promise<{ models: string[]; hasMore: boolean }>;
  disconnect?(): Promise<{ skipped?: boolean; loggedOut?: boolean; reason?: string } | void>;
  rememberLogin?(session: { token: string; coreId: string; sessionId: string; expiresAt: number }): Promise<void>;
  forgetLogin?(): Promise<{ kept?: boolean; reason?: string } | void>;
  checkSessionAuth?(context?: { loginGeneration?: number; tokenVersion?: number }): Promise<{
    action: "use_newer_token" | "valid" | "invalidated" | "network_error";
    session?: { loginGeneration: number; tokenVersion: number; state?: string };
    reason?: string;
  }>;
  onSessionChanged?(callback: (snapshot: { loginGeneration: number; tokenVersion: number; state?: string }) => void): (() => void) | void;
  openExternal(url: string): Promise<void>;
  coreOrigin?(): Promise<string>;
  focusWindow?(): Promise<void>;
  preferences(): Promise<{ openAtLogin: boolean; notifications: boolean }>;
  quit(): Promise<void>;
  closeWindow(): Promise<void>;
  onClipboardImage?(callback: (image: { name: string; type: string; bytes: Uint8Array }) => void): (() => void) | void;
  updateState?(): Promise<ClientUpdateState>;
  checkUpdate?(): Promise<ClientUpdateState>;
  installUpdate?(): Promise<void>;
  cancelUpdateWait?(): Promise<void>;
  recheckUpdate?(): Promise<void>;
  onUpdateState?(callback: (state: ClientUpdateState) => void): (() => void) | void;
  copySensitive?(text: string): Promise<void>;
  showLinkContextMenu?(target: string): Promise<void>;
  setContentProtection?(on: boolean): Promise<void>;
  setTheme?(theme: "light" | "dark"): Promise<void>;
  /** NexAgent, on the computer that runs the session: open a file with its default app, or show it in its folder. */
  openPath?(path: string): Promise<{ ok: boolean; error?: string }>;
  revealPath?(path: string): Promise<{ ok: boolean; error?: string }>;
  localMediaUrl?(path: string): Promise<{ ok: boolean; url?: string; error?: string }>;
};
export const desktop = typeof window === "undefined" ? undefined : (window as unknown as { nex?: Bridge }).nex;
export interface SessionAuthVersion {
  loginGeneration: number;
  tokenVersion: number;
}
let currentSessionVersion: SessionAuthVersion = { loginGeneration: 0, tokenVersion: 0 };
export function getSessionAuthVersion(): SessionAuthVersion {
  return { ...currentSessionVersion };
}
/** Atomic lexicographic version update — never merges generation and tokenVersion independently (S2.09). */
export function updateSessionAuthVersion(next: SessionAuthVersion): boolean {
  if (
    next.loginGeneration > currentSessionVersion.loginGeneration ||
    (next.loginGeneration === currentSessionVersion.loginGeneration &&
      next.tokenVersion > currentSessionVersion.tokenVersion)
  ) {
    currentSessionVersion = { loginGeneration: next.loginGeneration, tokenVersion: next.tokenVersion };
    return true;
  }
  return false;
}
export function resetSessionAuthVersion(): void {
  currentSessionVersion = { loginGeneration: 0, tokenVersion: 0 };
}
export function isSessionVersionNewer(current: SessionAuthVersion, reported: SessionAuthVersion): boolean {
  return (
    current.loginGeneration > reported.loginGeneration ||
    (current.loginGeneration === reported.loginGeneration && current.tokenVersion > reported.tokenVersion)
  );
}
/**
 * Reports a suspected auth failure captured at `reqVersion` (S2.09 / S2.34).
 * When the desktop Daemon authority (`desktop?.checkSessionAuth`) or desktop floating bridge (`desktop?.floating`)
 * is present, emits `nex-auth-check-needed` carrying `reqVersion` so `LoginGate` verifies with the Daemon BEFORE
 * any workspace/SSE teardown; otherwise preserves the fallback browser/Android event (`nex-session-check` or `nex-session-expired`).
 */
export function hasDesktopAuthAuthority(): boolean {
  if (typeof window === "undefined") return false;
  const bridge = desktop ?? (window as unknown as { nex?: Bridge }).nex;
  return Boolean(bridge?.checkSessionAuth || bridge?.floating);
}
export function reportSuspectedAuthFailure(
  reqVersion: SessionAuthVersion = getSessionAuthVersion(),
  fallbackEvent: "nex-session-check" | "nex-session-expired" = "nex-session-check",
): void {
  if (typeof window === "undefined") return;
  if (hasDesktopAuthAuthority()) {
    window.dispatchEvent(new CustomEvent<SessionAuthVersion>("nex-auth-check-needed", { detail: { ...reqVersion } }));
  } else {
    window.dispatchEvent(new Event(fallbackEvent));
  }
}
/** NexAgent runs in plain browsers, the Windows client (its UI keeps the Core origin and session, so the stream connects directly) and the Android app (native socket relay). */
export const agentModeAvailable = !desktop || desktop.mode === "client" || desktop.platform === "android";
export async function listModels(settings: { provider: string; endpoint: string; apiKey: string }): Promise<{ models: string[]; hasMore: boolean }> {
  const reqVersion = getSessionAuthVersion();
  const response = await safeFetch("/api/models/list", { method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify(settings) });
  if (response.status === 404 && desktop?.listModels && settings.apiKey.trim()) return desktop.listModels(settings);
  if (response.status === 404) throw new Error(desktop?.listModels ? "当前版本暂不能用已保存的 Key 查询模型。请在上方重新填写 Key 后获取，无需先保存。" : "当前服务暂不支持获取模型列表，请手动填写模型 ID");
  const result = await readJson<{ models: string[]; hasMore: boolean; error?: string }>(response);
  if (!response.ok) {
    if (response.status === 401) reportSuspectedAuthFailure(reqVersion);
    throw new Error(response.status === 400 ? userErrorText(result?.error, "获取模型列表失败，请检查服务地址和 Key") : responseErrorText(response.status, result));
  }
  if (!result) throw new Error(httpErrorText(502));
  return result;
}
export async function api<T>(url: string, data?: unknown, signal?: AbortSignal, method: "POST" | "PUT" = "POST", keepalive = false): Promise<T> {
  const reqVersion = getSessionAuthVersion();
  const response = await safeFetch("/api/" + url, data === undefined ? (signal ? { signal } : undefined) : { method, headers: { "Content-Type": "application/json" }, body: JSON.stringify(data), signal, keepalive });
  // a proxy answers a restart or an outage with an HTML page: never parse that as the reply
  const result = await readJson<T & { error?: string; code?: string; quota?: unknown }>(response);
  if (!response.ok) {
    if (!url.startsWith("auth/") && response.status === 401) reportSuspectedAuthFailure(reqVersion);
    throw Object.assign(new Error(responseErrorText(response.status, result)), {
      status: response.status,
      ...(typeof result?.code === "string" ? { code: result.code } : {}),
      ...(result && "quota" in result && result.quota !== undefined ? { quota: result.quota } : {}),
    });
  }
  if (result === null) throw new Error(httpErrorText(502));
  return result;
}
export const statuses: Record<string, string> = { queued: "排队中", running: "执行中", retrying: "等待重试", awaiting_approval: "等你批准", paused: "已暂停", needs_reconciliation: "需核对结果", cancelling: "取消中", succeeded: "已完成", failed: "失败", cancelled: "已取消", rejected: "已拒绝", bound: "已配对", revoked: "已撤销", pending: "待执行", skipped: "已错过" };
export const toolLabels: Record<string, string> = { "user.avatar": "修改用户头像", "html.render": "展示交互内容", "web.fetch": "读取网页", "image.models": "查看生图模型", "image.generate": "生成图片", "attachment.read": "读取附件", "connector.list": "查看连接器", "connector.tools": "读取工具目录", "connector.call": "调用连接器工具", "agent.delegate": "联系同伴", "agent.directory": "查看同伴目录", "agent.create": "招募新同伴", "agent.update": "更新同伴资料", "memory.search": "检索记忆", "memory.read": "读取记忆", "memory.reflect": "综合记忆", "memory.write": "写入长期记忆", "memory.core.update": "更新核心记忆", "memory.delete": "撤回记忆", "memory.forget": "清理记忆", "secret.list": "查看密钥列表", "secret.request": "发起密钥填写卡", "secret.reveal": "发起密钥查看卡", "secret.rename": "修改密钥场景名", "secret.delete": "删除密钥", "tool.search": "查询工具", "todo.list": "查看待办", "todo.save": "保存待办", "todo.delete": "删除待办", "routine.list": "查看计划", "routine.save": "保存例行任务", "routine.toggle": "切换计划状态", "routine.run": "立即运行计划", "routine.delete": "删除定时任务", "device.list": "查看设备目录", "device.read": "读取设备文件", "device.exec": "执行终端命令", "device.inventory": "检查设备目录", "device.info": "读取设备信息", "device.computer": "操作电脑界面", "device.phone": "操作安卓手机", "skill.list": "查看技能目录", "skill.read": "阅读技能说明", "skill.create": "创建自定义技能", "skill.update": "修改自定义技能", "skill.delete": "删除自定义技能", "job.start": "交给后台任务", "job.split": "拆开同时做", "job.keep": "留下帮手", "job.list": "查看后台任务", "job.message": "转交给后台任务", "job.stop": "停止后台任务", "job.report": "提交回报", "job.progress": "记录进度", "cli.list": "查看 Agent 会话", "cli.read": "读取 Agent 会话", "cli.start": "启动 Agent 会话", "cli.send": "发给 Agent 会话", "cli.interrupt": "中断 Agent 会话", "cli.status": "查看派活进度", "cli.review": "更新派活状态", "cli.approve": "审批 Agent 权限" };
export const toolPhrases: Record<string, string> = { "user.avatar": "正在修改用户头像", "html.render": "正在准备展示内容", "web.fetch": "正在读取网页", "image.models": "正在查看生图模型", "image.generate": "正在生成图片", "attachment.read": "正在读取附件", "connector.list": "正在查看连接器", "connector.tools": "正在读取工具目录", "connector.call": "正在调用连接器工具", "agent.delegate": "正在联系同伴", "agent.directory": "正在查看同伴目录", "agent.create": "正在创建新同伴", "agent.update": "正在更新同伴资料", "memory.search": "正在检索记忆", "memory.read": "正在读取记忆", "memory.reflect": "正在综合记忆", "memory.write": "正在记录长期记忆", "memory.core.update": "正在更新核心记忆", "memory.delete": "正在整理记忆", "memory.forget": "正在清理记忆", "secret.list": "正在查看密钥列表", "secret.request": "正在发起密钥填写卡", "secret.reveal": "正在发起密钥查看卡", "secret.rename": "正在修改密钥场景名", "secret.delete": "正在删除密钥", "tool.search": "查询工具", "todo.list": "查看待办", "todo.save": "保存待办", "todo.delete": "删除待办", "routine.list": "正在查看计划", "routine.save": "正在安排例行任务", "routine.toggle": "正在调整计划", "routine.run": "正在执行例行任务", "routine.delete": "正在删除定时任务", "device.list": "正在查看设备目录", "device.read": "正在读取设备文件", "device.exec": "正在执行终端命令", "device.inventory": "正在检查设备状态", "device.info": "正在读取设备信息", "device.computer": "正在操作电脑界面", "device.phone": "正在操作安卓手机", "skill.list": "正在查看技能目录", "skill.read": "正在阅读技能说明", "skill.create": "正在创建自定义技能", "skill.update": "正在修改自定义技能", "skill.delete": "正在删除自定义技能", "job.start": "正在交给后台任务", "job.split": "正在拆开", "job.keep": "正在留下帮手", "job.list": "正在查看后台任务", "job.message": "正在转交给后台任务", "job.stop": "正在停止后台任务", "job.report": "正在提交回报", "job.progress": "正在记录进度", "cli.list": "正在查看 Agent 会话", "cli.read": "正在读取 Agent 会话", "cli.start": "正在启动 Agent 会话", "cli.send": "正在发给 Agent 会话", "cli.interrupt": "正在中断 Agent 会话", "cli.status": "正在查看派活进度", "cli.review": "正在更新派活状态", "cli.approve": "正在审批 Agent 权限" };
export const str = (value: string | number | null | undefined) => String(value ?? "");
export const toolLabel = (tool: string) => toolLabels[tool] ?? (tool.startsWith("pi.") ? `Pi 插件 · ${tool.slice(3)}` : tool);
export const toolPhrase = (tool: string) => toolPhrases[tool] ?? (tool.startsWith("pi.") ? `正在运行插件 ${tool.slice(3)}` : undefined);
export const taskPhrase = (task?: RecordRow) => !task ? "" : task.status === "needs_reconciliation" ? "等待核对执行结果" : task.status === "cancelling" ? "正在停止…" : task.status === "awaiting_approval" ? "等你批准" : (task.active_tool && toolPhrase(str(task.active_tool))) || statuses[str(task.status)] || "执行中";

type WecomConfig = { id?: string; version?: number; wecomBotId: string; secret: string; botId: string; name: string };
export const wecomApi = {
  list: () => api<WecomState>("wecom"),
  save: (config: WecomConfig) => api<{ id: string }>("wecom/save", config),
  bind: ({ id, version }: WecomAppView) => api<{ code: string }>("wecom/bind/start", { id, version }),
  toggle: ({ id, version, enabled }: WecomAppView) => api("wecom/toggle", { id, version, enabled: !enabled }),
  remove: ({ id, version }: WecomAppView) => api("wecom/delete", { id, version }),
};
