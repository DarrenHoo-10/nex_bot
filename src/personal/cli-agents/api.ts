import { isSwitchSignal } from "../../../shared/public-errors";
// HTTP side of Agent mode (plan 5.4). Not the shared `api()` wrapper: that one
// keeps only the error text, and this page needs Core's `code` to say what
// happened. Responses are validated with the shared parsers.
import { api, desktop, getSessionAuthVersion, reportSuspectedAuthFailure } from "../api";
import { cliRequestTimeoutMs } from "../../../shared/cli-request-timeouts.mjs";
export { cliRequestTimeoutMs };
import {
  CLI_ATTACH_MAX_BYTES,
  CLI_ATTACH_NAME_MAX,
  CLI_ERROR_TEXT,
  CLI_TRANSLATION_POLICY_VERSION,
  isCliEngine,
  isCliErrorCode,
  parseCliAccountView,
  parseCliAccountViews,
  parseCliAgyPoolLocalImport,
  parseCliShellImports,
  parseCliAuthFlowView,
  parseCliHarnessStatus,
  parseCliHarnessStatuses,
  parseCliHarnessUpgradeResult,
  parseCliKey,
  parseCliModelCatalog,
  parseSkillCatalog,
  parseCliDirListing,
  parseCliDeviceView,
  parseCliGitBranches,
  parseCliItems,
  parseCliPasteRanges,
  type CliPasteRange,
  parseCliSessionActivity,
  MAX_ITEMS_PER_MESSAGE,
  parseCliNamedWorktree,
  parseCliNamedWorktrees,
  parseCliNoteContext,
  type CliNoteContext,
  type CliSessionSortUpdate,
  parseCliRequestView,
  parseCliSessionView,
  type CliAccountUpsertInput,
  type CliAccountView,
  type CliAgyPoolLocalImport,
  type CliShellImport,
  type CliAuthFlowView,
  type CliAuthStartInput,
  type CliAuthSubmitInput,
  type CliDelivery,
  type CliDeviceView,
  type CliPermissionMode,
  type CliEngine,
  type CliErrorCode,
  type CliForkPoint,
  type CliGitBranches,
  type CliHarnessStatus,
  type CliHarnessUpgradeResult,
  type CliItem,
  type CliLaunchOptions,
  type ClaudeSessionSettings,
  type CliModelCatalog,
  type CliNamedWorktree,
  type CliDirListing,
  type CliAnswerDecision,
  type CliRequestView,
  type CliSessionKey,
  type CliSessionView,
  type CliTranslationDecider,
  type CliTranslationVerdict,
  type CliTranslationVerdictRecord,
} from "../../../shared/cli-agents";
import { compressPickedImage } from "./image-preview";
import { agentWorkspaceScope, localCacheScope, rememberSentPreview } from "../local-content-cache";
import { CLI_OSS_UPLOAD_THRESHOLD, CLI_OSS_PREFIX_BYTES, isCliOssObject } from "../../../shared/cli-oss";
import { CLI_VIDEO_MAX_BYTES, cliImageId, isVideoFileName } from "../../../shared/cli-images";
import {
  parseTeamHandoffPreview,
  parseTeamRun,
  parseTeamRuns,
  parseTeamSettings,
  type CliTeamHandoffPreview,
  type CliTeamHandoffRequest,
  type CliTeamHandoffResult,
  type CliTeamRetryOptions,
  type CliTeamRunView,
  type CliTeamSettings,
} from "./team";
import {
  applyWorkerHistoryBatches,
  parseWorkerHistoryBatchResult,
  parseWorkerHistoryPreview,
  WORKER_HISTORY_BATCH_LIMIT,
  type WorkerHistoryBatchOutcome,
  type WorkerHistoryBatchResult,
  type WorkerHistoryItem,
  type WorkerHistoryMutationAction,
  type WorkerHistoryTarget,
} from "./worker-history";
import { workerHistoryText } from "./worker-history-i18n";
import {
  parseDispatchDefaults,
  type CliDispatchConfig,
  type CliDispatchDefaults,
} from "../../../shared/cli-dispatch";
import { parseBoard } from "./board";
import type { CliBoard } from "../../../shared/cli-board";
import type {
  CliStatsActivityResponse,
  CliStatsModelsResponse,
  CliStatsOverviewResponse,
  CliStatsQuotasResponse,
  CliStatsSkillsResponse,
} from "../../../shared/cli-stats";

import { httpErrorText, readJson, userErrorText } from "../../lib/http-errors";

export function markSeen(target: { key: CliSessionKey; source?: import("../../../shared/cli-agents").CliSeenSource } | { all: true }) {
  return call<{ ok: true }>("/seen", target);
}

export function reportDraft(key: CliSessionKey, active: boolean) {
  return call<{ ok: true }>("/draft", { key, active });
}

export function cancelDispatch(target: { id?: string; key?: CliSessionKey }) {
  return api<{ ok: true; cancelled: boolean; id?: string; key?: CliSessionKey }>("bots/dispatches/cancel", target);
}

export function fetchSummarySettings(signal: AbortSignal) {
  return call<{available:boolean}>("/summary-settings",undefined,"GET",signal);
}

export function fetchAutoApproval(signal?: AbortSignal) {
  return call<import("../../../shared/auto-approval").ApprovalConfig>("/auto-approval", undefined, "GET", signal);
}

export function saveAutoApproval({ enabled, selection, script, version }: import("../../../shared/auto-approval").ApprovalSettings) {
  return call<import("../../../shared/auto-approval").ApprovalConfig>("/auto-approval", { enabled, selection, script, version }, "PUT");
}

export function fetchApprovalHistory(signal?: AbortSignal) {
  return call<import("../../../shared/auto-approval").ApprovalReview[]>("/auto-approval/history", undefined, "GET", signal);
}

export function fetchSessionSummary(key: string, signal: AbortSignal) {
  return call<{summary?:import("../../../shared/cli-timeline").SavedSessionSummary}>("/session-summary?key="+encodeURIComponent(key),undefined,"GET",signal);
}

export function fetchTimeline(from: number, to: number, signal: AbortSignal) {
  return call<import("../../../shared/cli-timeline").CliTimeline>(`/timeline?from=${from}&to=${to}`, undefined, "GET", signal);
}

export async function fetchBoard(signal?: AbortSignal): Promise<CliBoard> {
  return parseBoard(await call<unknown>("/board", undefined, "GET", signal));
}

export class CliApiError extends Error {
  /** `detail` is the wording Core sent in the response, which may be the device's own message. */
  constructor(message: string, readonly code?: CliErrorCode, readonly status = 0, readonly detail?: string) {
    super(message);
    this.name = "CliApiError";
  }
}

/** The one line the page shows for a failed call: Core's wording when it sent some, else the code's standard text. */
export function cliErrorText(error: unknown, fallback = "操作失败"): string {
  if (error instanceof CliApiError) {
    if (error.code) return userErrorText(error.detail, CLI_ERROR_TEXT[error.code]);
    return userErrorText(error, fallback);
  }
  return userErrorText(error, fallback);
}

/** A caller can cancel any request. The deadline covers response headers and the entire body. */
async function call<T>(path: string, body?: unknown, method = "POST", signal?: AbortSignal, timeoutMs?: number): Promise<T> {
  signal?.throwIfAborted();
  const reqVersion = getSessionAuthVersion();
  const controller = new AbortController();
  const cancel = () => controller.abort(signal?.reason);
  signal?.addEventListener("abort", cancel, { once: true });
  const timeout = new CliApiError(httpErrorText(408), undefined, 408);
  // The Android bridge executes prepare, OSS POST and completion as one native request.
  const nativeUpload = desktop?.platform === "android" && body instanceof Blob && body.size > CLI_OSS_UPLOAD_THRESHOLD;
  const timer = setTimeout(() => controller.abort(timeout), nativeUpload ? 360_000 : (timeoutMs ?? cliRequestTimeoutMs(path)));
  // Electron protocol.handle creates a new Request without the renderer signal.
  // This token belongs to one HTTP attempt, independent of the durable send IDs.
  const token = desktop?.cancelCliRequest ? crypto.randomUUID() : undefined;
  const headers: Record<string, string> = {};
  if (token) headers["X-Nex-Cli-Request"] = token;
  const aborted = new Promise<never>((_, reject) => {
    controller.signal.addEventListener("abort", () => {
      reject(controller.signal.reason);
      if (token) {
        try { desktop?.cancelCliRequest?.(token); } catch { /* window closed */ }
      }
    }, { once: true });
  });
  let response: Response;
  let data: unknown;
  try {
    const init: RequestInit = { signal: controller.signal, headers };
    if (body !== undefined) {
      init.method = method;
      headers["Content-Type"] = body instanceof Blob ? body.type || "application/octet-stream" : "application/json";
      init.body = body instanceof Blob ? body : JSON.stringify(body);
    }
    response = await Promise.race([fetch(`/api/cli-agents${path}`, init), aborted]);
    data = await Promise.race([readJson(response), aborted]);
    controller.signal.throwIfAborted();
  } catch {
    controller.signal.throwIfAborted();
    throw new CliApiError(httpErrorText(0));
  } finally {
    clearTimeout(timer);
    signal?.removeEventListener("abort", cancel);
  }
  const record = (data && typeof data === "object" ? data : {}) as { error?: unknown; code?: unknown };
  if (!response.ok) {
    if (response.status === 401) reportSuspectedAuthFailure(reqVersion);
    if (response.status === 402) window.dispatchEvent(new CustomEvent("nex-subscription-required", { detail: record }));
    const code = isCliErrorCode(record.code) ? record.code : undefined;
    const control = code === "busy" && typeof record.error === "string" && isSwitchSignal(record.error);
    const detail = control ? String(record.error) : userErrorText(record.error, "") || undefined;
    throw new CliApiError(detail ?? httpErrorText(response.status), code, response.status, detail);
  }
  return data as T;
}

/** A file on the session's computer, for the file viewer. */
export function fetchFile(key: string, path: string, signal?: AbortSignal) {
  return call<import("../../../shared/cli-files").CliFileView>(`/file?key=${encodeURIComponent(key)}&path=${encodeURIComponent(path)}`, undefined, "GET", signal);
}

/** A sandboxed page address that runs an HTML file with its folder's assets. */
export function filePage(key: string, path: string) {
  return call<{ url: string; path: string }>("/file/site", { key, path });
}

/** The bytes of a file: images and video in the viewer, or a download. */
export function fileRawUrl(key: string, path: string, download = false) {
  return `/api/cli-agents/file/raw?key=${encodeURIComponent(key)}&path=${encodeURIComponent(path)}${download ? "&download=1" : ""}`;
}

export interface CliSnapshot {
  devices: CliDeviceView[];
  sessions: CliSessionView[];
  requests: CliRequestView[];
  workbench: CliWorkbenchSession[];
  deletedKeys?: CliSessionKey[];
  teams?: CliTeamRunView[];
  paused?: boolean;
}

export async function fetchSnapshot(signal?: AbortSignal): Promise<CliSnapshot> {
  const data = await call<Record<string, unknown>>("", undefined, "GET", signal);
  const devices = (Array.isArray(data.devices) ? data.devices : []).map(parseCliDeviceView).filter((row): row is CliDeviceView => row !== null);
  const sessions = (Array.isArray(data.sessions) ? data.sessions : []).map(parseCliSessionView).filter((row): row is CliSessionView => row !== null);
  const requests = (Array.isArray(data.requests) ? data.requests : []).map(parseCliRequestView).filter((row): row is CliRequestView => row !== null);
  const deletedKeys = Array.isArray(data.deletedKeys)
    ? data.deletedKeys.filter((row): row is CliSessionKey => typeof row === "string" && parseCliKey(row) !== null)
    : undefined;
  return { devices, sessions, requests, workbench: parseWorkbenchRows(data.workbench),
    ...(deletedKeys ? { deletedKeys } : {}),
    ...(Array.isArray(data.teams) ? { teams: parseTeamRuns(data.teams) } : {}),
    ...(typeof data.paused === "boolean" ? { paused: data.paused } : {}) };
}

function hasTranslationTag(row: Record<string, unknown>) {
  return row.decision !== undefined || row.policyVersion !== undefined || row.sourceHash !== undefined || row.retryAt !== undefined;
}

function parseTranslationVerdictRecord(value: unknown): CliTranslationVerdictRecord | undefined {
  if (!value || typeof value !== "object" || Array.isArray(value)) return undefined;
  const row = value as Record<string, unknown>;
  const verdict: CliTranslationVerdict | undefined = row.verdict === "chinese" || row.verdict === "non_chinese" ? row.verdict : undefined;
  const decidedBy: CliTranslationDecider | undefined = row.decidedBy === "jev" || row.decidedBy === "rule" ? row.decidedBy : undefined;
  if (!verdict || typeof row.offerManual !== "boolean") return undefined;
  const { decision, policyVersion, sourceHash, confidence, retryAt } = row;
  if (!hasTranslationTag(row)) {
    return { verdict, offerManual: row.offerManual, decidedBy: decidedBy ?? "rule" };
  }
  if (!decidedBy || (decision !== "skip" && decision !== "translate") || policyVersion !== CLI_TRANSLATION_POLICY_VERSION ||
      typeof sourceHash !== "string" || !/^[0-9a-f]{64}$/.test(sourceHash)) return undefined;
  if (confidence !== undefined && (typeof confidence !== "number" || !Number.isFinite(confidence) || confidence < 0 || confidence > 1)) return undefined;
  if (retryAt !== undefined && (decidedBy !== "rule" || typeof retryAt !== "number" || !Number.isSafeInteger(retryAt) || retryAt <= 0)) return undefined;
  return { verdict, offerManual: row.offerManual, decidedBy, decision, policyVersion, sourceHash, confidence, retryAt };
}

function parseTranslationVerdicts(value: unknown): Record<string, CliTranslationVerdictRecord> | undefined {
  if (!value || typeof value !== "object" || Array.isArray(value)) return undefined;
  const out: Record<string, CliTranslationVerdictRecord> = {};
  for (const [id, entry] of Object.entries(value as Record<string, unknown>)) {
    const parsed = parseTranslationVerdictRecord(entry);
    if (parsed) out[id] = parsed;
  }
  return Object.keys(out).length ? out : undefined;
}

/** HTTP and the local preview contain whole turns, not necessarily one WS frame. */
export function parseConversationItems(raw: unknown): CliItem[] | null {
  if (!Array.isArray(raw)) return null;
  const items: CliItem[] = [];
  for (let i = 0; i < raw.length; i += MAX_ITEMS_PER_MESSAGE) {
    const chunk = parseCliItems(raw.slice(i, i + MAX_ITEMS_PER_MESSAGE));
    if (!chunk || chunk.some(item => !item.turnId || item.kind === "tool" || item.kind === "thinking")) return null;
    items.push(...chunk);
  }
  return items;
}

export async function fetchSessionActivity(key: CliSessionKey, signal: AbortSignal) {
  const data = await call<Record<string, unknown>>(`/items?key=${encodeURIComponent(key)}&view=activity`, undefined, "GET", signal);
  const activity = data.view === "activity" && parseCliSessionActivity(data);
  if (!activity) throw new CliApiError("工作区状态不可用");
  return activity;
}

export async function fetchTurnDetails(key: CliSessionKey, turnId: string, epoch: number, before: string | undefined, signal: AbortSignal) {
  const params = new URLSearchParams({ key, view: "detail", turnId, epoch: String(epoch) });
  if (before) params.set("before", before);
  const data = await call<Record<string, unknown>>(`/items?${params}`, undefined, "GET", signal);
  const segMatch = /^s(\d+)(?:@(\d+))?:/.exec(turnId);
  const expectedEpoch = segMatch ? (segMatch[2] !== undefined ? Number(segMatch[2]) : undefined) : epoch;
  if (data.view !== "detail" || (expectedEpoch !== undefined && data.epoch !== expectedEpoch) || (data.key !== undefined && data.key !== key) || (data.turnId !== undefined && data.turnId !== turnId)) {
    throw new CliApiError("本轮记录已变化");
  }
  const items = parseCliItems(data.items);
  if (!items || items.some(item => item.turnId && item.turnId !== turnId)) throw new CliApiError("执行记录格式不对");
  return { items, more: data.more === true };
}

export async function fetchItems(key: CliSessionKey, before?: string, signal?: AbortSignal): Promise<{
  items: CliItem[];
  view?: "conversation";
  more: boolean;
  nextBefore?: string;
  epoch?: number;
  translationEnabled?: boolean;
  translationAuto?: boolean;
  translationVerdicts?: Record<string, CliTranslationVerdictRecord>;
}> {
  const query = `?key=${encodeURIComponent(key)}&view=conversation${before ? `&before=${encodeURIComponent(before)}` : ""}`;
  const data = await call<Record<string, unknown>>(`/items${query}`, undefined, "GET", signal);
  const items = data.view === "conversation" ? parseConversationItems(data.items) : parseCliItems(data.items);
  const epoch = typeof data.epoch === "number" && Number.isSafeInteger(data.epoch) && data.epoch >= 1 ? data.epoch : undefined;
  if (!items || data.view === "detail" || (data.view === "conversation" && !epoch)) throw new CliApiError("记录格式不对");
  const translationVerdicts = parseTranslationVerdicts(data.translationVerdicts);
  return {
    items,
    more: data.more === true,
    ...(typeof data.nextBefore === "string" && data.nextBefore ? { nextBefore: data.nextBefore } : {}),
    ...(data.view === "conversation" ? { view: data.view } : {}),
    ...(epoch !== undefined ? { epoch } : {}),
    ...(typeof data.translationEnabled === "boolean" ? { translationEnabled: data.translationEnabled } : {}),
    ...(typeof data.translationAuto === "boolean" ? { translationAuto: data.translationAuto } : {}),
    ...(translationVerdicts ? { translationVerdicts } : {}),
  };
}

export interface CliTranslationPolicy {
  enabled: boolean | null;
  auto: boolean;
}

export async function fetchTranslationPolicy(signal?: AbortSignal): Promise<CliTranslationPolicy> {
  const data = await call<{ version?: unknown; available?: unknown; auto?: unknown }>("/translation-settings", undefined, "GET", signal);
  return {
    enabled: typeof data.version === "number" && data.version > 0 ? data.available === true : null,
    auto: data.auto === true,
  };
}

export async function fetchTranslationEnabled(signal?: AbortSignal): Promise<boolean | null> {
  return (await fetchTranslationPolicy(signal)).enabled;
}

export interface CliTranslationReplyOutcome extends Partial<CliTranslationVerdictRecord> {
  translation?: string;
}

async function translationSourceHash(source: string) {
  const digest = await globalThis.crypto?.subtle?.digest("SHA-256", new TextEncoder().encode(source)).catch(() => undefined);
  return digest && Array.from(new Uint8Array(digest), byte => byte.toString(16).padStart(2, "0")).join("");
}

export async function translateReply(
  key: CliSessionKey,
  itemId: string,
  source: string,
  signal: AbortSignal,
  options?: { manual?: boolean; settled?: boolean; verdict?: CliTranslationVerdictRecord },
): Promise<CliTranslationReplyOutcome> {
  // Only a skip tag can satisfy this request locally. Translated text belongs to
  // Core's selected model, and a streaming edit may reuse the same item ID.
  const tag = !options?.manual ? parseTranslationVerdictRecord(options?.verdict) : undefined;
  let hash: string | undefined;
  if (tag?.decision === "skip" && (tag.retryAt === undefined || tag.retryAt > Date.now())) {
    hash = await translationSourceHash(source);
    signal.throwIfAborted();
    if (hash && tag.sourceHash === hash) return tag;
  }
  const result = await call<Record<string, unknown>>(
    "/translate",
    {
      key,
      itemId,
      source,
      ...(options?.manual ? { manual: true } : {}),
      ...(options?.settled ? { settled: true } : {}),
    },
    "POST",
    signal,
  );
  const verdict = parseTranslationVerdictRecord(result);
  if (hasTranslationTag(result)) {
    if (!verdict?.sourceHash) return {};
    hash ??= await translationSourceHash(source);
    signal.throwIfAborted();
    if (hash && hash !== verdict.sourceHash) return {};
    if (!options?.manual && verdict.decision === "skip") return verdict;
  }
  const translation = typeof result.translation === "string" && result.translation !== source ? result.translation : undefined;
  return { ...verdict, ...(translation ? { translation } : {}) };
}

/** `parentId` binds the started session to a pending branch row; `forkFrom` makes it a real context fork of that session (same computer and tool).
 * `model` / `effort` (see CLI_MODELS / CLI_EFFORTS) need a computer whose capability lists `launchOptions`. */
export const startSession = (
  deviceId: string,
  engine: CliEngine,
  cwd: string,
  options: { accountId?: string; branch?: string; branchDirty?: "discard" | "keep"; branchCreate?: boolean; worktreeBranch?: string; worktreeBaseBranch?: string; worktreeName?: string; requestId?: string; parentId?: string; forkFrom?: CliSessionKey; forkAt?: CliForkPoint; createDir?: boolean } & CliLaunchOptions = {},
) =>
  call<{ key: CliSessionKey; cwd?: string }>("/start", {
    deviceId, engine, cwd,
    ...(options.accountId ? { accountId: options.accountId } : {}),
    ...(options.createDir ? { createDir: true } : {}),
    ...(options.branch ? { branch: options.branch } : {}),
    ...(options.branch && options.branchDirty ? { branchDirty: options.branchDirty } : {}),
    ...(options.branch && options.branchCreate ? { branchCreate: true } : {}),
    ...(options.worktreeBranch ? { worktreeBranch: options.worktreeBranch } : {}),
    ...(options.worktreeBaseBranch ? { worktreeBaseBranch: options.worktreeBaseBranch } : {}),
    ...(options.worktreeName ? { worktreeName: options.worktreeName } : {}),
    ...(options.requestId ? { requestId: options.requestId } : {}),
    ...(options.parentId ? { parentId: options.parentId } : {}),
    ...(options.forkFrom ? { forkFrom: options.forkFrom } : {}),
    ...(options.forkFrom && options.forkAt ? { forkAt: options.forkAt } : {}),
    ...launchBody(options),
  });
export const continueSession = (key: CliSessionKey, options: CliLaunchOptions & { accountId?: string } = {}) => call<{ key: CliSessionKey; pendingHandoff?: boolean }>("/continue", { key, ...(options.accountId ? { accountId: options.accountId } : {}), ...launchBody(options) });

function launchBody(options: CliLaunchOptions): CliLaunchOptions {
  return {
    ...(options.model ? { model: options.model } : {}),
    ...(options.effort ? { effort: options.effort } : {}),
    ...(options.permissions ? { permissions: options.permissions } : {}),
  };
}

/** The sub-folders of a folder on a computer; "" lists its drives and home folder. */
export async function listDirs(deviceId: string, path: string): Promise<CliDirListing> {
  const data = await call<unknown>(`/dirs?deviceId=${encodeURIComponent(deviceId)}&path=${encodeURIComponent(path)}`, undefined, "GET");
  const listing = parseCliDirListing(data);
  if (!listing) throw new CliApiError("目录格式不对");
  return listing;
}

/** Local Git branches and working-tree cleanliness of `cwd` on a computer. */
export async function fetchBranches(deviceId: string, cwd: string, signal?: AbortSignal): Promise<CliGitBranches> {
  const data = await call<unknown>(`/branches?deviceId=${encodeURIComponent(deviceId)}&cwd=${encodeURIComponent(cwd)}`, undefined, "GET", signal);
  const result = parseCliGitBranches(data);
  if (!result) throw new CliApiError("分支列表格式不对");
  return result;
}

/** User-named favorite worktrees for this account (optionally scoped by device & repo). */
export async function fetchNamedWorktrees(deviceId?: string, repoRoot?: string, signal?: AbortSignal): Promise<CliNamedWorktree[]> {
  const query = new URLSearchParams();
  if (deviceId) query.set("deviceId", deviceId);
  if (repoRoot) query.set("repoRoot", repoRoot);
  const qs = query.toString();
  const data = await call<{ worktrees?: unknown }>(`/worktrees${qs ? `?${qs}` : ""}`, undefined, "GET", signal);
  return parseCliNamedWorktrees(data.worktrees) ?? [];
}

/** Binds or updates a user-named favorite worktree alias. */
export async function saveNamedWorktree(input: { deviceId: string; repoRoot: string; path: string; name: string }): Promise<CliNamedWorktree> {
  const data = await call<{ worktree?: unknown }>("/worktrees", input);
  const parsed = parseCliNamedWorktree(data.worktree);
  if (!parsed) throw new CliApiError("工作树映射格式不对");
  return parsed;
}

/** Renames an existing named worktree alias. */
export async function renameNamedWorktree(id: string, name: string): Promise<CliNamedWorktree> {
  const data = await call<{ worktree?: unknown }>("/worktrees/rename", { id, name });
  const parsed = parseCliNamedWorktree(data.worktree);
  if (!parsed) throw new CliApiError("工作树映射格式不对");
  return parsed;
}

/** Removes a named worktree alias mapping (does not touch the local directory). */
export async function deleteNamedWorktree(id: string): Promise<{ ok: boolean }> {
  return call<{ ok: boolean }>("/worktrees/delete", { id });
}

export async function fetchSkills(deviceId: string, engine: CliEngine, cwd: string, key: string | undefined, signal: AbortSignal) {
  const query = new URLSearchParams({ deviceId, engine, cwd });
  if (key) query.set("key", key);
  const catalog = parseSkillCatalog(await call<unknown>(`/skills?${query}`, undefined, "GET", signal));
  if (!catalog) throw new CliApiError("技能列表格式不对");
  return [...catalog.skills, ...(catalog.commands ?? []).map(row => ({ ...row, kind: "command" as const }))];
}

/** A computer's model lists, read again after this long (the CLI's settings may change). */
const MODELS_TTL_MS = 60_000;
const modelLists = new Map<string, { at: number; value: Promise<CliModelCatalog> }>();

/** The rows the CLI's own `/model` picker shows on that computer. One request per computer and CLI a minute; a failure is not kept. */
export function fetchModels(deviceId: string, engine: CliEngine, accountId?: string): Promise<CliModelCatalog> {
  const id = `${deviceId}\n${engine}\n${accountId ?? ""}`;
  const cached = modelLists.get(id);
  if (cached && Date.now() - cached.at < MODELS_TTL_MS) return cached.value;
  const qs = new URLSearchParams({ deviceId, engine });
  if (accountId) qs.set("accountId", accountId);
  const value = call<unknown>(`/models?${qs}`, undefined, "GET").then((data) => {
    const catalog = parseCliModelCatalog(data);
    if (!catalog) throw new CliApiError("模型列表格式不对");
    return catalog;
  });
  modelLists.set(id, { at: Date.now(), value });
  value.catch(() => { if (modelLists.get(id)?.value === value) modelLists.delete(id); });
  return value;
}

export async function fetchAccounts(deviceId: string, signal?: AbortSignal): Promise<CliAccountView[]> {
  const data = await call<{ accounts?: unknown }>(`/accounts?deviceId=${encodeURIComponent(deviceId)}`, undefined, "GET", signal);
  return parseCliAccountViews(data.accounts) ?? [];
}

/** What this computer's NexBot can do besides sign-ins; an older one can do neither. */
export async function fetchAccountSupport(deviceId: string): Promise<{ api: boolean; shell: boolean; pool: boolean }> {
  const data = await call<{ api?: unknown; shell?: unknown }>(`/accounts?deviceId=${encodeURIComponent(deviceId)}`, undefined, "GET");
  return { api: data.api === true, shell: data.shell === true, pool: (data as { pool?: unknown }).pool === true };
}

export async function scanShellAccounts(deviceId: string): Promise<CliShellImport[]> {
  const data = await call<{ imports?: unknown }>("/accounts/shell-scan", { deviceId });
  const parsed = parseCliShellImports(data.imports);
  if (!parsed) throw new CliApiError("终端配置格式不对");
  return parsed;
}

export async function scanAgyPool(deviceId: string): Promise<CliAgyPoolLocalImport> {
  const data = await call<unknown>("/accounts/pool-scan", { deviceId });
  const parsed = parseCliAgyPoolLocalImport(data);
  if (!parsed) throw new CliApiError("账号池检测结果格式不对");
  return parsed;
}

export async function importShellAccounts(deviceId: string, ids: readonly string[]): Promise<CliAccountView[]> {
  const data = await call<{ accounts?: unknown }>("/accounts/shell-import", { deviceId, ids });
  forgetModels(deviceId);
  return parseCliAccountViews(data.accounts) ?? [];
}

export async function upsertAccount(deviceId: string, input: CliAccountUpsertInput): Promise<CliAccountView> {
  const data = await call<{ account?: unknown }>("/accounts/upsert", { deviceId, ...input });
  const parsed = parseCliAccountView(data.account);
  if (!parsed) throw new CliApiError("账号格式不对");
  forgetModels(deviceId);
  return parsed;
}

export async function removeAccount(deviceId: string, id: string): Promise<{ ok: true }> {
  const res = await call<{ ok: true }>("/accounts/remove", { deviceId, id });
  forgetModels(deviceId);
  return res;
}

export async function setDefaultAccount(deviceId: string, id: string): Promise<{ ok: true }> {
  const res = await call<{ ok: true }>("/accounts/default", { deviceId, id });
  forgetModels(deviceId);
  return res;
}

export async function probeAccounts(deviceId: string, id?: string, includeQuota = true): Promise<CliAccountView[]> {
  const data = await call<{ accounts?: unknown }>("/accounts/probe", { deviceId, ...(id ? { id } : {}), includeQuota });
  return parseCliAccountViews(data.accounts) ?? [];
}

export async function fetchHarnessStatus(deviceId: string, refresh = false): Promise<CliHarnessStatus[]> {
  const data = await call<{ harnesses?: unknown }>("/harnesses/status", { deviceId, ...(refresh ? { refresh: true } : {}) });
  if (refresh) forgetModels(deviceId);
  return parseCliHarnessStatuses(data.harnesses) ?? [];
}

export async function installHarness(deviceId: string, engine: CliEngine): Promise<CliHarnessStatus> {
  const data = await call<unknown>("/harnesses/install", { deviceId, engine });
  const harness = parseCliHarnessStatus(data);
  if (!harness?.installed || harness.engine !== engine) throw new CliApiError("安装结果格式不对");
  forgetModels(deviceId);
  return harness;
}

export async function upgradeHarness(deviceId: string, engine: CliEngine): Promise<CliHarnessUpgradeResult> {
  const data = await call<unknown>("/harnesses/upgrade", { deviceId, engine });
  const parsed = parseCliHarnessUpgradeResult(data);
  if (!parsed) throw new CliApiError("升级结果格式不对");
  return parsed;
}

export async function authStart(deviceId: string, input: CliAuthStartInput): Promise<CliAuthFlowView> {
  const data = await call<{ flow?: unknown }>("/auth/start", { deviceId, ...input });
  const parsed = parseCliAuthFlowView(data.flow);
  if (!parsed) throw new CliApiError("登录状态格式不对");
  return parsed;
}

export async function authSubmit(deviceId: string, input: CliAuthSubmitInput): Promise<CliAuthFlowView> {
  const data = await call<{ flow?: unknown }>("/auth/submit", { deviceId, ...input });
  const parsed = parseCliAuthFlowView(data.flow);
  if (!parsed) throw new CliApiError("登录状态格式不对");
  return parsed;
}

export async function fetchAuthFlow(deviceId: string, flowId: string): Promise<CliAuthFlowView | null> {
  const qs = new URLSearchParams({ deviceId, flowId });
  const data = await call<{ flow?: unknown }>(`/auth/flow?${qs}`, undefined, "GET");
  return data.flow ? parseCliAuthFlowView(data.flow) : null;
}

export function materializeHandoff(key: CliSessionKey, options?: CliLaunchOptions): Promise<{ key: CliSessionKey; permissions?: CliPermissionMode; applied?: boolean }> {
  return call<{ key: CliSessionKey; permissions?: CliPermissionMode; applied?: boolean }>("/sessions/materialize-handoff", { key, ...(options ? launchBody(options) : {}) });
}

export function authCancel(deviceId: string, flowId: string): Promise<{ ok: true }> {
  return call<{ ok: true }>("/auth/cancel", { deviceId, flowId });
}

export async function switchSessionAccount(
  key: CliSessionKey,
  accountId: string,
  forceStop = false,
  expectedStartOpId?: string,
): Promise<{ mode: "noop" | "native" | "handoff"; session: CliWorkbenchSession }> {
  const data = await call<{ mode: "noop" | "native" | "handoff"; session: unknown }>("/sessions/switch-account", {
    key,
    accountId,
    forceStop,
    ...(expectedStartOpId ? { expectedStartOpId } : {}),
  });
  const parsed = parseWorkbench(data.session);
  if (!parsed) throw new CliApiError("会话状态格式不对");
  return { mode: data.mode, session: parsed };
}

/** Drops a computer's model lists, so a CLI found since they were read gets its own. */
export function forgetModels(deviceId: string): void {
  // deleting the entry being visited is safe in a Map iteration
  for (const id of modelLists.keys()) if (id.startsWith(`${deviceId}\n`)) modelLists.delete(id);
}

/** Has the computer look for its CLIs again (one installed since it connected shows up); its new row also reaches every page. */
export async function probeDevice(deviceId: string): Promise<CliDeviceView | null> {
  const data = await call<{ device?: unknown }>("/probe", { deviceId });
  forgetModels(deviceId);
  if (data.device === null || data.device === undefined) return null;
  const device = parseCliDeviceView(data.device);
  if (!device) throw new CliApiError("电脑信息格式不对");
  return device;
}

export interface CliSearchHit { key: CliSessionKey; snippet: string }

/** Sessions whose messages hold every word of `query`, newest activity first. */
export async function searchSessions(query: string, signal?: AbortSignal): Promise<CliSearchHit[]> {
  const data = await call<{ hits?: unknown }>(`/search?q=${encodeURIComponent(query)}`, undefined, "GET", signal);
  if (!Array.isArray(data.hits)) throw new CliApiError("搜索结果格式不对");
  const hits: CliSearchHit[] = [];
  for (const entry of data.hits) {
    const hit = entry && typeof entry === "object" ? entry as Record<string, unknown> : null;
    if (!hit || typeof hit.key !== "string" || !parseCliKey(hit.key) || typeof hit.snippet !== "string") continue;
    hits.push({ key: hit.key as CliSessionKey, snippet: hit.snippet });
  }
  return hits;
}

type UploadPlan = { mode: "core" } | {
  mode: "oss"; objectUrl: string; fields: Record<string, string>; ticket: string; fileKey: string;
};

async function uploadPayload(key: CliSessionKey, kind: "images" | "attach", name: string, file: Blob): Promise<{ path?: unknown }> {
  const route = `/${kind}?key=${encodeURIComponent(key)}&name=${encodeURIComponent(name)}`;
  const inline = () => call<{ path?: unknown }>(route, file);
  // Android's isolated WebView can talk only to Core. Its native transport handles OSS.
  if (file.size <= CLI_OSS_UPLOAD_THRESHOLD || desktop?.platform === "android" || !globalThis.crypto?.subtle) return inline();
  const scope = agentWorkspaceScope();
  const plan = await call<UploadPlan>("/uploads/prepare", { key, kind, name, size: file.size }).catch(error => {
    if (error instanceof CliApiError && error.status === 404 && !error.code) return { mode: "core" as const };
    throw error;
  });
  if (scope !== agentWorkspaceScope()) throw new CliApiError("登录已失效");
  if (plan?.mode === "core") return inline();
  if (plan?.mode !== "oss" || !isCliOssObject(plan.objectUrl)) {
    throw new CliApiError("附件上传地址无效");
  }
  const object = new URL(plan.objectUrl);
  if (object.pathname !== "/" + plan.fields.key) throw new CliApiError("附件地址不匹配");
  const aes = await crypto.subtle.importKey("raw", Uint8Array.from(atob(plan.fileKey), c => c.charCodeAt(0)), "AES-GCM", false, ["encrypt"]);
  const parts: BlobPart[] = [];
  for (const part of [file.slice(0, CLI_OSS_PREFIX_BYTES), file.slice(CLI_OSS_PREFIX_BYTES)]) {
    const iv = crypto.getRandomValues(new Uint8Array(12));
    parts.push(iv, await crypto.subtle.encrypt({ name: "AES-GCM", iv }, aes, await part.arrayBuffer()));
  }
  const form = new FormData();
  for (const [field, value] of Object.entries(plan.fields)) form.append(field, value);
  form.append("file", new Blob(parts, { type: "application/octet-stream" }), "upload.enc");
  if (scope !== agentWorkspaceScope()) throw new CliApiError("登录已失效");
  // A simple PostObject request works without granting the web origin read access
  // to the bucket. Only Core's authenticated read can confirm the opaque response.
  try {
    const response = await fetch(object.origin + "/", {
      method: "POST", body: form, credentials: "omit", mode: "no-cors",
      referrerPolicy: "no-referrer", signal: AbortSignal.timeout(120_000),
    });
    if (!response.ok && response.type !== "opaque") throw new Error();
  } catch { throw new CliApiError("附件上传失败，请重试"); }
  if (scope !== agentWorkspaceScope()) throw new CliApiError("登录已失效");
  return call("/uploads/complete", { key, ticket: plan.ticket, objectUrl: plan.objectUrl });
}

/** Uploads any file (including screenshots) directly to the session's computer and returns its local path for pasting into the terminal. */
export async function attachTerminalFile(key: CliSessionKey, file: File): Promise<{ path: string }> {
  if (file.size <= 0) throw new CliApiError("空文件无法上传", "invalid", 400);
  if (file.size > CLI_ATTACH_MAX_BYTES) throw new CliApiError("附件不能超过 8 MB", "too_large", 413);
  const name = (file.name || "file").slice(-CLI_ATTACH_NAME_MAX);
  const data = await uploadPayload(key, "attach", name, file);
  if (typeof data.path !== "string" || !data.path) throw new CliApiError("附件上传结果格式不对");
  return { path: data.path };
}

/** Images and videos are stored in Core. Other files use the existing device attachment route. */
export async function uploadAttachment(key: CliSessionKey, file: File): Promise<{ path: string }> {
  const video = file.type.startsWith("video/") || isVideoFileName(file.name);
  const image = !video && (file.type.startsWith("image/") || /\.(?:png|jpe?g|webp)$/i.test(file.name));
  if (video && file.size > CLI_VIDEO_MAX_BYTES) throw new CliApiError("视频不能超过 25 MB", "too_large", 413);
  if (!image && !video && file.size > CLI_ATTACH_MAX_BYTES) throw new CliApiError("附件不能超过 8 MB", "too_large", 413);
  // Core takes a name of up to 200 units; the end keeps the extension
  const name = (file.name || "file").slice(-CLI_ATTACH_NAME_MAX);
  const media = image || video;
  const scope = localCacheScope();
  const payload = image ? await compressPickedImage(file) : file;
  const data = await uploadPayload(key, media ? "images" : "attach", name, payload);
  if (typeof data.path !== "string" || !data.path) throw new CliApiError("附件上传结果格式不对");
  if (media && !cliImageId(data.path)) throw new CliApiError(video ? "Core 版本过旧，升级后可发送视频" : "Core 版本过旧，升级后可发送图片");
  if (image) rememberSentPreview(scope, data.path, payload);
  return { path: data.path };
}
/** `delivery` and `waiting` come only from a session outside nex_bot's terminals; the
 * workbench contract answers with the outbox entry instead. */
export interface SendResult { turn: number; started?: boolean; delivery?: CliDelivery; waiting?: boolean; nativeQueued?: boolean; held?: boolean }
export interface WorkbenchSendResult {
  messageId: string;
  operationId?: string;
  status: string;
  version: number;
  queued: boolean;
  errorCode?: CliErrorCode;
  errorMessage?: string;
}
export type SendOutcome = SendResult & Partial<WorkbenchSendResult>;

export interface SendOptions {
  pasteRanges?: CliPasteRange[];
  claudeSettings?: ClaudeSessionSettings;
  delivery?: "send" | "queue" | "steer";
  clientMessageId?: string;
  requestId?: string;
  questionId?: string;
  interruptWaiting?: boolean;
  /** edit-and-resend: the transcript message this send revises */
  revisesMessageId?: string;
}

/** The original dispatch identity stays with the restored draft, not all messages with the same text. */
export interface SendRetry {
  key: CliSessionKey;
  text: string;
  options: SendOptions;
  scope: ReturnType<typeof agentWorkspaceScope>;
}

export class UncertainSendError extends CliApiError {
  constructor(status: number, readonly retry?: SendRetry) {
    super("发送失败，请重试", "unknown", status, "发送失败，请重试");
  }
}

export async function sendMessage(key: CliSessionKey, text: string, options: SendOptions = {}): Promise<SendOutcome> {
  const scope = agentWorkspaceScope();
  const { requestId, clientMessageId } = options;
  const withContract = clientMessageId !== undefined || requestId !== undefined || options.delivery !== undefined;
  const waiting = options.delivery === "steer" && (options.questionId || options.interruptWaiting);
  let data: Record<string, unknown>;
  try {
    data = await call<Record<string, unknown>>(
      options.revisesMessageId ? "/regenerate" : waiting ? "/steer-waiting" : "/send",
      withContract ? { key, text, ...options, delivery: options.delivery ?? "send" } : { key, text, pasteRanges: options.pasteRanges },
    );
    if (!data) throw new CliApiError(httpErrorText(0));
  } catch (error) {
    if (!(error instanceof CliApiError) || error.code || ![0, 408, 502, 504].includes(error.status)) throw error;
    if (!clientMessageId || !requestId || scope !== agentWorkspaceScope()) throw new UncertainSendError(error.status);
    // A lost response can follow a successful write. Only read the receipt here.
    const query = new URLSearchParams({ key, requestId, clientMessageId });
    const receipt = await call<Record<string, unknown>>(`/send-receipt?${query}`, undefined, "GET").catch(() => null);
    if (!receipt || typeof receipt.messageId !== "string" || typeof receipt.status !== "string" || scope !== agentWorkspaceScope()) {
      throw new UncertainSendError(error.status, { key, text, options, scope });
    }
    data = receipt;
  }
  return {
    turn: typeof data.turn === "number" ? data.turn : 0,
    ...(typeof data.started === "boolean" ? { started: data.started } : {}),
    ...(data.delivery === "confirmed" || data.delivery === "unconfirmed" ? { delivery: data.delivery } : {}),
    ...(data.waiting === true ? { waiting: true } : {}),
    ...(data.nativeQueued === true ? { nativeQueued: true } : {}),
    ...(data.held === true ? { held: true } : {}),
    ...(typeof data.messageId === "string" ? { messageId: data.messageId } : {}),
    ...(typeof data.status === "string" ? { status: data.status } : {}),
    ...(typeof data.version === "number" ? { version: data.version } : {}),
    ...(data.queued === true ? { queued: true } : {}),
    ...(typeof data.operationId === "string" ? { operationId: data.operationId } : {}),
    ...(isCliErrorCode(data.errorCode) ? { errorCode: data.errorCode } : {}),
    ...(typeof data.errorMessage === "string" && data.errorMessage.trim() ? { errorMessage: data.errorMessage } : {}),
  };
}

/** Stops the running turn; Core pauses the session's queue first. */
export const stopSession = (key: CliSessionKey, requestId: string) => call<{ outcome: string }>("/interrupt", { key, requestId });
export const resumeQueue = (key: CliSessionKey) => call<{ ok: boolean }>("/queue/resume", { key });
export const editQueued = (entryId: string, expectedVersion: number, text: string) =>
  call<{ entry: unknown }>("/queue/edit", { entryId, expectedVersion, text });
export const withdrawQueued = (entryId: string, expectedVersion: number) =>
  call<{ entry: unknown }>("/queue/withdraw", { entryId, expectedVersion });
export const steerQueued = (entryId: string, expectedVersion: number, options: Pick<SendOptions, "questionId" | "interruptWaiting"> = {}) =>
  call<{ entry: { status: string } }>(options.questionId || options.interruptWaiting ? "/steer-waiting" : "/queue/steer", { entryId, expectedVersion, ...options });
export const interruptSession = (key: CliSessionKey) => call<{ outcome: string }>("/interrupt", { key });
export const hideSession = (key: CliSessionKey, hidden: boolean) => call<{ ok: boolean }>("/hide", { key, hidden });
export const reorderSessions = (orders: readonly CliSessionSortUpdate[]) =>
  call<{ ok: boolean; count: number }>("/sessions/reorder", { orders });
export const hideSessions = async (keys: readonly CliSessionKey[], hidden: boolean): Promise<{ ok: boolean; count: number }> => {
  const unique = [...new Set(keys)];
  if (!unique.length) return { ok: true, count: 0 };
  if (unique.length === 1) {
    await hideSession(unique[0], hidden);
    return { ok: true, count: 1 };
  }
  return call<{ ok: boolean; count: number }>("/hide", { keys: unique, hidden });
};

/** Discussion and skip discard draft answers and never grant session permission. */
export const answerRequest = (id: string, decision: CliAnswerDecision, answers?: Record<string, string>, always?: boolean) =>
  call<{ outcome: string }>("/answer", { id, decision, ...(decision === "allow" && answers ? { answers } : {}), ...(decision === "allow" && always ? { always: true } : {}) });

export const forkSession = (key: CliSessionKey, botId: string, itemId?: string) =>
  call<{ botId: string; conversationId: string }>(itemId === undefined ? "/fork" : "/fork-message", { key, botId, itemId });

// ---------------------------------------------------------------------------
// Workbench tree, queue and Git (workbench plan sections 3 and 4)

export interface CliWorkbenchSession {
  id: string;
  sessionKey?: CliSessionKey | null;
  deviceId?: string | null;
  engine?: CliEngine | null;
  cwd: string;
  parentId?: string | null;
  kind: "main" | "fork" | "side" | "worker";
  title: string;
  archived: boolean;
  deleted?: boolean;
  version: number;
  activeAccountId?: string;
  segmentCount?: number;
  hasPendingHandoff?: boolean;
}

export interface CliQueueEntry {
  pasteRanges?: CliPasteRange[];
  id: string;
  command?: "compact";
  clientMessageId?: string;
  delivery?: "send" | "queue" | "steer";
  seq: number;
  text: string;
  status: "pending" | "claimed" | "sent" | "confirmed" | "failed" | "withdrawn" | "uncertain";
  version: number;
  createdAt: number;
  updatedAt: number;
  revisesMessageId?: string;
  errorCode?: string;
  errorMessage?: string;
}

export interface CliQueue {
  workbenchId: string;
  sessionKey: CliSessionKey;
  paused: boolean;
  pauseReason?: string;
  entries: CliQueueEntry[];
}

export interface CliGitInfo {
  source: "worktree" | "folder" | "none" | "failed";
  project?: string;
  worktree?: string;
  worktreeName?: string;
  branch?: string;
  head?: string;
  files?: string[];
  added?: number;
  removed?: number;
  error?: string;
}

function parseWorkbench(value: unknown): CliWorkbenchSession | null {
  const row = value && typeof value === "object" ? value as Record<string, unknown> : null;
  if (!row || typeof row.id !== "string") return null;
  return {
    id: row.id,
    sessionKey: typeof row.sessionKey === "string" ? row.sessionKey as CliSessionKey : null,
    deviceId: typeof row.deviceId === "string" ? row.deviceId : null,
    engine: isCliEngine(row.engine) ? row.engine : null,
    cwd: typeof row.cwd === "string" ? row.cwd : "",
    parentId: typeof row.parentId === "string" ? row.parentId : null,
    kind: row.kind === "fork" || row.kind === "side" || row.kind === "worker" ? row.kind : "main",
    title: typeof row.title === "string" ? row.title : "",
    archived: row.archived === true,
    version: typeof row.version === "number" ? row.version : 0,
    ...(typeof row.activeAccountId === "string" && row.activeAccountId ? { activeAccountId: row.activeAccountId } : {}),
    ...(typeof row.segmentCount === "number" && row.segmentCount > 1 ? { segmentCount: row.segmentCount } : {}),
    ...(row.hasPendingHandoff === true ? { hasPendingHandoff: true } : {}),
  };
}

export function parseWorkbenchRows(value: unknown): CliWorkbenchSession[] {
  return Array.isArray(value) ? value.map(parseWorkbench).filter((row): row is CliWorkbenchSession => row !== null) : [];
}

function queueResponse({ queue: value }: { queue: unknown }): CliQueue {
  const row = value && typeof value === "object" ? value as Record<string, unknown> : null;
  if (!row || typeof row.workbenchId !== "string" || typeof row.sessionKey !== "string") throw new CliApiError("队列状态读取失败");
  const entries = Array.isArray(row.entries) ? row.entries : [];
  return {
    workbenchId: row.workbenchId,
    sessionKey: row.sessionKey as CliSessionKey,
    paused: row.paused === true,
    pauseReason: typeof row.pauseReason === "string" ? row.pauseReason : undefined,
    entries: entries
      .filter((entry): entry is Record<string, unknown> => !!(entry && typeof entry === "object"))
      .map((entry) => ({
        id: String(entry.id),
        seq: Number(entry.seq) || 0,
        command: entry.command === "compact" ? "compact" : undefined,
        pasteRanges: parseCliPasteRanges(entry.text, entry.pasteRanges),
        clientMessageId: typeof entry.clientMessageId === "string" ? entry.clientMessageId : undefined,
        delivery: entry.delivery === "queue" || entry.delivery === "send" || entry.delivery === "steer" ? entry.delivery : undefined,
        text: typeof entry.text === "string" ? entry.text : "",
        status: typeof entry.status === "string" ? entry.status as CliQueueEntry["status"] : "pending",
        version: Number(entry.version) || 0,
        createdAt: Number(entry.createdAt) || 0,
        updatedAt: Number(entry.updatedAt) || 0,
        ...(typeof entry.revisesMessageId === "string" ? { revisesMessageId: entry.revisesMessageId } : {}),
        ...(typeof entry.errorCode === "string" ? { errorCode: entry.errorCode } : {}),
        ...(typeof entry.errorMessage === "string" ? { errorMessage: entry.errorMessage } : {}),
      })),
  };
}

export async function fetchQueue(key: CliSessionKey): Promise<CliQueue> {
  return queueResponse(await call(`/queue?key=${encodeURIComponent(key)}`, undefined, "GET"));
}

export async function compactSession(key: CliSessionKey, options: { instructions?: string } | { retryEntryId: string; expectedVersion: number }): Promise<CliQueue> {
  return queueResponse(await call("/compact", { key, requestId: crypto.randomUUID(), ...options }));
}

export async function fetchGit(key: CliSessionKey, signal?: AbortSignal): Promise<CliGitInfo> {
  const data = await call<Record<string, unknown>>(`/sessions/git?key=${encodeURIComponent(key)}`, undefined, "GET", signal);
  const source = data.source;
  if (source !== "worktree" && source !== "folder" && source !== "none" && source !== "failed") throw new CliApiError("Git 状态读取失败");
  return {
    source,
    ...(typeof data.project === "string" ? { project: data.project } : {}),
    ...(typeof data.worktree === "string" ? { worktree: data.worktree } : {}),
    ...(typeof data.worktreeName === "string" && data.worktreeName.trim() ? { worktreeName: data.worktreeName.trim() } : {}),
    ...(typeof data.branch === "string" ? { branch: data.branch } : {}),
    ...(typeof data.head === "string" ? { head: data.head } : {}),
    ...(Array.isArray(data.files) ? { files: data.files.filter((file): file is string => typeof file === "string") } : {}),
    ...(typeof data.added === "number" ? { added: data.added } : {}),
    ...(typeof data.removed === "number" ? { removed: data.removed } : {}),
    ...(typeof data.error === "string" ? { error: data.error } : {}),
  };
}

export const branchSession = (parentKey: CliSessionKey, title: string, requestId: string, kind: "fork" | "side" = "fork") =>
  call<{ id: string; parentId: string | null; version: number }>("/sessions/branch", { parentKey, requestId, ...(title ? { title } : {}), ...(kind === "side" ? { kind } : {}) });

// ---------------------------------------------------------------------------
// Notes: annotations on a conversation's messages, kept in Core

export interface CliNote {
  id: string;
  message: string;
  num: number;
  start: number;
  end: number;
  quote: string;
  context?: CliNoteContext;
  body: string;
  version: number;
}

function parseNote(value: unknown): CliNote | null {
  const row = value && typeof value === "object" ? value as Record<string, unknown> : null;
  if (!row || typeof row.id !== "string" || typeof row.message !== "string" || typeof row.quote !== "string" || typeof row.body !== "string") return null;
  return {
    id: row.id, message: row.message, quote: row.quote, body: row.body,
    context: parseCliNoteContext(row.context),
    num: typeof row.num === "number" ? row.num : 1,
    start: typeof row.start === "number" ? row.start : 0,
    end: typeof row.end === "number" ? row.end : 0,
    version: typeof row.version === "number" ? row.version : 1,
  };
}

export async function fetchNotes(key: CliSessionKey): Promise<CliNote[]> {
  const data = await call<{ notes?: unknown }>(`/notes?key=${encodeURIComponent(key)}`, undefined, "GET");
  return (Array.isArray(data.notes) ? data.notes : []).map(parseNote).filter((note): note is CliNote => note !== null);
}

export async function createNote(key: CliSessionKey, note: Omit<CliNote, "version" | "start" | "end"> & { start?: number; end?: number }): Promise<CliNote> {
  const data = await call<{ note?: unknown }>("/notes", { key, ...note });
  const saved = parseNote(data.note);
  if (!saved) throw new CliApiError("注释保存失败");
  return saved;
}

export async function updateNote(id: string, expectedVersion: number, body: string): Promise<CliNote> {
  const data = await call<{ note?: unknown }>("/notes/update", { id, expectedVersion, body });
  const saved = parseNote(data.note);
  if (!saved) throw new CliApiError("注释保存失败");
  return saved;
}

export const deleteNote = (id: string, expectedVersion: number) => call<{ ok: boolean }>("/notes/delete", { id, expectedVersion });
/** A logical row the client has seen (with its version), or just the native
 * key of a session that has no logical row yet; Core creates it on demand. */
export type WorkbenchRef = { id: string; expectedVersion: number } | { key: CliSessionKey };
export const renameWorkbenchSession = (ref: WorkbenchRef, title: string) =>
  call<{ session: unknown }>("/sessions/rename", { ...ref, title });
export const archiveWorkbenchSession = (ref: WorkbenchRef, archived: boolean) =>
  call<{ session: unknown }>(archived ? "/sessions/archive" : "/sessions/restore", ref);
export const deleteWorkbenchSession = (ref: WorkbenchRef) =>
  call<{ session: unknown; deletedKeys?: CliSessionKey[] }>("/sessions/delete", ref);

const WORKER_HISTORY_PATH = "/sessions/worker-history";

export async function previewWorkerHistory(signal?: AbortSignal): Promise<WorkerHistoryItem[]> {
  const data = await call<unknown>(WORKER_HISTORY_PATH, { action: "preview" }, "POST", signal, 60_000);
  const items = parseWorkerHistoryPreview(data);
  if (!items) throw new CliApiError(workerHistoryText("workerHistory.invalidResponse"));
  return items;
}

export async function mutateWorkerHistory(
  action: WorkerHistoryMutationAction,
  items: readonly WorkerHistoryTarget[],
  signal?: AbortSignal,
): Promise<WorkerHistoryBatchResult> {
  if (!items.length) return { succeeded: [], failed: [] };
  if (items.length > WORKER_HISTORY_BATCH_LIMIT) {
    throw new CliApiError(workerHistoryText("workerHistory.actionFailed"), "invalid", 400);
  }
  const payload = items.map(({ key, lastActivityAt }) => ({ key, lastActivityAt }));
  const timeoutMs = Math.min(330_000, Math.max(120_000, payload.length * 10_000));
  const data = await call<unknown>(WORKER_HISTORY_PATH, { action, items: payload }, "POST", signal, timeoutMs);
  const parsed = parseWorkerHistoryBatchResult(data, payload.map((item) => item.key));
  if (!parsed) throw new CliApiError(workerHistoryText("workerHistory.invalidResponse"));
  return parsed;
}

export function applyWorkerHistory(
  action: WorkerHistoryMutationAction,
  items: readonly WorkerHistoryTarget[],
  options?: { signal?: AbortSignal; onProgress?: (completed: number, total: number) => void },
): Promise<WorkerHistoryBatchOutcome> {
  return applyWorkerHistoryBatches(action, items, mutateWorkerHistory, options);
}

/** `triage` classifies finished turns with a model; `decide` and `wake` only act on its verdict. */
export interface SupervisionSettings { transientRetry: boolean; usageLimit: boolean; wakeup: boolean; triage: boolean; decide: boolean; wake: boolean }
export const SUPERVISION_KEYS = ["transientRetry", "usageLimit", "wakeup", "triage", "decide", "wake"] as const;
const SUPERVISION_DEFAULTS: SupervisionSettings = { transientRetry: true, usageLimit: false, wakeup: false, triage: false, decide: false, wake: false };

export interface SupervisionView {
  /** the switches in force for every folder without its own setting */
  settings: SupervisionSettings;
  /** folders with settings of their own */
  overrides: number;
  /** actions waiting for their time */
  pending: number;
}

function parseSupervision(data: unknown): SupervisionView {
  const record = (value: unknown) => (value && typeof value === "object" && !Array.isArray(value) ? value as Record<string, unknown> : {});
  const root = record(data);
  const defaults = record(root.defaults), global = record(root.global);
  const settings = { ...SUPERVISION_DEFAULTS };
  for (const key of SUPERVISION_KEYS) {
    const value = typeof global[key] === "boolean" ? global[key] : defaults[key];
    if (typeof value === "boolean") settings[key] = value;
  }
  const actions = Array.isArray(root.actions) ? root.actions : [];
  return {
    settings,
    overrides: Array.isArray(root.workspaces) ? root.workspaces.length : 0,
    pending: actions.filter((action) => record(action).status === "pending").length,
  };
}

export async function fetchSupervision(): Promise<SupervisionView> {
  return parseSupervision(await call<unknown>("/supervision"));
}

/** Changes some switches for every folder; the answer is the new state. */
export async function saveSupervision(settings: Partial<SupervisionSettings>): Promise<SupervisionView> {
  return parseSupervision(await call<unknown>("/supervision", { settings }, "PUT"));
}

export async function fetchAutomationPause(signal?: AbortSignal): Promise<{ paused: boolean }> {
  const data = await call<{ paused?: unknown }>("/pause", undefined, "GET", signal);
  return { paused: data.paused === true };
}

export async function setAutomationPause(paused: boolean): Promise<{ paused: boolean }> {
  const data = await call<{ paused?: unknown }>("/pause", { paused }, "PUT");
  return { paused: data.paused === true };
}

// ---------------------------------------------------------------------------
// Multi-agent collaboration ("协作")

export async function fetchTeams(lead?: CliSessionKey, signal?: AbortSignal): Promise<CliTeamRunView[]> {
  const query = lead ? `?lead=${encodeURIComponent(lead)}` : "";
  const data = await call<{ runs?: unknown }>(`/teams${query}`, undefined, "GET", signal);
  return parseTeamRuns(data.runs);
}

export async function pauseTeam(runId: string): Promise<CliTeamRunView | null> {
  const data = await call<{ run?: unknown }>(`/teams/${encodeURIComponent(runId)}/pause`, {});
  return parseTeamRun(data.run);
}

export async function resumeTeam(runId: string): Promise<CliTeamRunView | null> {
  const data = await call<{ run?: unknown }>(`/teams/${encodeURIComponent(runId)}/resume`, {});
  return parseTeamRun(data.run);
}

export async function cancelTeam(runId: string): Promise<CliTeamRunView | null> {
  const data = await call<{ run?: unknown }>(`/teams/${encodeURIComponent(runId)}/cancel`, {});
  return parseTeamRun(data.run);
}

export async function stopTeamWorker(runId: string, workerName: string): Promise<CliTeamRunView | null> {
  const data = await call<{ run?: unknown }>(
    `/teams/${encodeURIComponent(runId)}/workers/${encodeURIComponent(workerName)}/stop`,
    {},
  );
  return parseTeamRun(data.run);
}

export async function retryTeamWorker(runId: string, workerName: string, options: CliTeamRetryOptions = {}): Promise<CliTeamRunView | null> {
  const data = await call<{ run?: unknown }>(
    `/teams/${encodeURIComponent(runId)}/workers/${encodeURIComponent(workerName)}/retry`,
    // An unpicked model or effort means the engine default, not an empty override.
    { requestId: crypto.randomUUID(), ...Object.fromEntries(Object.entries(options).filter(([, value]) => value)) },
  );
  return parseTeamRun(data.run);
}

export async function fetchWorkerHandoff(runId: string, workerName: string, signal?: AbortSignal): Promise<CliTeamHandoffPreview> {
  const data = await call<unknown>(
    `/teams/${encodeURIComponent(runId)}/workers/${encodeURIComponent(workerName)}/handoff`,
    undefined,
    "GET",
    signal,
  );
  const parsed = parseTeamHandoffPreview(data);
  if (!parsed) throw new CliApiError("交接信息格式不对");
  return parsed;
}

export async function handoffTeamWorker(
  runId: string,
  workerName: string,
  payload: CliTeamHandoffRequest,
): Promise<CliTeamHandoffResult> {
  const body: CliTeamHandoffRequest = {
    requestId: payload.requestId,
    engine: payload.engine,
    ...(payload.accountId ? { accountId: payload.accountId } : {}),
    ...(payload.model ? { model: payload.model } : {}),
    ...(payload.effort ? { effort: payload.effort } : {}),
    ...(payload.note?.trim() ? { note: payload.note.trim() } : {}),
  };
  const data = await call<{ worker?: unknown; run?: unknown }>(
    `/teams/${encodeURIComponent(runId)}/workers/${encodeURIComponent(workerName)}/handoff`,
    body,
  );
  if (typeof data.worker !== "string" || !data.worker.trim()) {
    throw new CliApiError("换人接手结果格式不对");
  }
  const run = data.run ? parseTeamRun(data.run) : undefined;
  return { worker: data.worker.trim(), ...(run ? { run } : {}) };
}

export async function fetchTeamSettings(): Promise<CliTeamSettings> {
  const data = await call<{ settings?: unknown }>("/team-settings", undefined, "GET");
  return parseTeamSettings(data.settings ?? data);
}

export async function saveTeamSettings(patch: Partial<CliTeamSettings>): Promise<CliTeamSettings> {
  const data = await call<{ settings?: unknown }>("/team-settings", { settings: patch }, "PUT");
  return parseTeamSettings(data.settings ?? data);
}

export async function fetchDispatchDefaults(): Promise<CliDispatchDefaults> {
  const data = await call<unknown>("/dispatch-defaults", undefined, "GET");
  return parseDispatchDefaults(data);
}

export async function saveGlobalDispatchDefaults(config: CliDispatchConfig | null): Promise<CliDispatchDefaults> {
  const data = await call<unknown>("/dispatch-defaults", { global: config }, "PUT");
  return parseDispatchDefaults(data);
}

export async function saveBotDispatchDefaults(botId: string, config: CliDispatchConfig | null): Promise<CliDispatchDefaults> {
  const data = await call<unknown>("/dispatch-defaults", { botId, config }, "PUT");
  return parseDispatchDefaults(data);
}

/** Changes only the roles; the Bot's device and Harness stay as they are. */
export async function saveBotTeam(botId: string, team: NonNullable<CliDispatchConfig["team"]>): Promise<CliDispatchDefaults> {
  return parseDispatchDefaults(await call<unknown>("/dispatch-defaults", { botId, config: { team } }, "PUT"));
}

// ---------------------------------------------------------------------------
// Unified Statistics & Quota Monitoring (NexAgent × TokenDance)

export interface CliStatsQuery {
  range?: "today" | "7d" | "30d" | "90d" | "all" | "custom";
  from?: string;
  to?: string;
  agent?: string;
  model?: string;
  deviceId?: string;
  installationId?: string;
  mode?: "by_model" | "by_harness" | "total" | "structure";
  tzOffsetMinutes?: number;
  cursor?: string;
  limit?: number;
}

function statsQueryString(query?: CliStatsQuery): string {
  if (!query) return "";
  const params = new URLSearchParams();
  if (query.range) params.set("range", query.range);
  if (query.from) params.set("from", query.from);
  if (query.to) params.set("to", query.to);
  if (query.agent) params.set("agent", query.agent);
  if (query.model) params.set("model", query.model);
  if (query.deviceId) params.set("deviceId", query.deviceId);
  if (query.installationId) params.set("installationId", query.installationId);
  if (query.mode) params.set("mode", query.mode);
  if (typeof query.tzOffsetMinutes === "number" && Number.isFinite(query.tzOffsetMinutes)) {
    params.set("tzOffsetMinutes", String(Math.trunc(query.tzOffsetMinutes)));
  }
  if (query.cursor) params.set("cursor", query.cursor);
  if (typeof query.limit === "number" && Number.isFinite(query.limit) && query.limit > 0) {
    params.set("limit", String(Math.trunc(query.limit)));
  }
  const text = params.toString();
  return text ? `?${text}` : "";
}

export async function fetchStatsOverview(query?: CliStatsQuery, signal?: AbortSignal): Promise<CliStatsOverviewResponse> {
  return call<CliStatsOverviewResponse>(`/stats/overview${statsQueryString(query)}`, undefined, "GET", signal);
}

export async function fetchStatsModels(query?: CliStatsQuery, signal?: AbortSignal): Promise<CliStatsModelsResponse> {
  return call<CliStatsModelsResponse>(`/stats/models${statsQueryString(query)}`, undefined, "GET", signal);
}

export async function fetchStatsSkills(query?: CliStatsQuery, signal?: AbortSignal): Promise<CliStatsSkillsResponse> {
  return call<CliStatsSkillsResponse>(`/stats/skills${statsQueryString(query)}`, undefined, "GET", signal);
}

export async function fetchStatsQuotas(
  query?: Pick<CliStatsQuery, "deviceId" | "installationId">,
  signal?: AbortSignal,
): Promise<CliStatsQuotasResponse> {
  return call<CliStatsQuotasResponse>(`/stats/quotas${statsQueryString(query)}`, undefined, "GET", signal);
}

export async function fetchStatsActivity(query?: CliStatsQuery, signal?: AbortSignal): Promise<CliStatsActivityResponse> {
  return call<CliStatsActivityResponse>(`/stats/activity${statsQueryString(query)}`, undefined, "GET", signal);
}
