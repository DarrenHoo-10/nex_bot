// The legacy worker binds IPC at import. Keep its reduction and handover
// algorithms here while both entry points ship independently.
import { mkdirSync, writeFileSync } from "node:fs";
import { reason, ModelFailure } from "./failure.ts";
import path from "node:path";
import type { Bridge, ProjectedInput } from "./bridge.ts";
import { convertToLlm, createAgentSession, DefaultResourceLoader, defineTool, ModelRuntime, SessionManager, SettingsManager, type AgentSession, type FileEntry } from "@earendil-works/pi-coding-agent";
import type { TSchema } from "typebox";
import type { HandoverContextReply, ModelPermit, PreparedHandoverBrief, WorkerEvent } from "./contracts.ts";
import type { CacheTelemetry, MaintenanceOutcome, SummarySegment } from "./protocol.ts";
import {
  CALIBRATION,
  COLLAPSE_TOKENS,
  CONTEXT_OVERHEAD,
  backgroundHandoverTimeoutMs,
  HANDOVER_BG_FIRST_TEXT_TIMEOUT_MS,
  HANDOVER_EMERGENCY_FIRST_TEXT_TIMEOUT_MS,
  HANDOVER_EMERGENCY_TIMEOUT_MS,
  HANDOVER_IDLE_TIMEOUT_MS,
  HANDOVER_INSTRUCTION,
  HANDOVER_SWAP_LONG_GAP_MS,
  HANDOVER_SWAP_SHORT_GAP_MS,
  type CompactionBatchBudget,
  type CompactionDecisionReason,
  appendStableSegment,
  applyRequestPrompt,
  calibrationTrusted,
  classifyRawStreamChunk,
  collapseCandidates,
  collapseToolResult,
  collectAllowedHandoverCitationIds,
  compactionBatchBudget,
  compactionFailureReason,
  computeCompactionPayloadBudget,
  contextPressure,
  decideCompactionActivation,
  dropStaleSystemEntries,
  editedTargets,
  effectiveTokens,
  entryPage,
  entryText,
  episodeStart as legacyEpisodeStart,
  extractActiveStableSegments,
  extractPreparedStableSegments,
  fitCompactionPrefixToBudget,
  foldBlocked,
  formatHandoverRequest,
  handoverKeepCut,
  handoverReasoning,
  historySource,
  hygieneScope,
  imageCandidates,
  imageMarkers,
  isContextOverflow,
  isImagePart,
  isTurnStart,
  isValidBodyTextDelta,
  isWarmCacheWithHeadroom,
  localContext,
  modelConnectionError,
  modelInputBudget,
  openAiBase,
  protectedResults,
  rangeTarget,
  reductionLimits,
  safeKeepCut,
  selectIncrementalCompactionBatch,
  systemPromptText,
  tailCut,
  targetStart,
  tokens,
  unwrapCodeFence,
  validateHandoverSummary,
  validateSegmentChainCoverage,
} from "./context.ts";
import { assertPublicUrlSync, publicFetch, PublicNetGuardError } from "./net-guard.ts";

function envProxyAppliesToHost(hostname: string, protocol: string): boolean {
  if (process.env.NODE_USE_ENV_PROXY !== "1") return false;
  const proxy = protocol === "https:"
    ? (process.env.HTTPS_PROXY || process.env.https_proxy || process.env.HTTP_PROXY || process.env.http_proxy)
    : (process.env.HTTP_PROXY || process.env.http_proxy);
  if (!proxy?.trim()) return false;
  const noProxy = (process.env.NO_PROXY || process.env.no_proxy || "")
    .split(",")
    .map((s) => s.trim().toLowerCase())
    .filter(Boolean);
  const host = hostname.toLowerCase().replace(/\.+$/, "");
  for (const raw of noProxy) {
    if (raw === "*") return false;
    const rule = raw.replace(/:\d+$/, "").replace(/^\.+/, "");
    if (!rule) continue;
    if (host === rule || host.endsWith("." + rule)) return false;
  }
  return true;
}

function allowedPrivateHostViaProxy(input: string | URL | Request, allowedHosts: readonly string[] | undefined): string | undefined {
  if (!allowedHosts?.length) return undefined;
  const rawUrl = typeof input === "string" ? input : input instanceof URL ? input.href : input.url;
  const parsed = assertPublicUrlSync(rawUrl, { allowHttp: false });
  const host = parsed.hostname.toLowerCase().replace(/\.+$/, "");
  const matched = allowedHosts.some((name) => name.trim().toLowerCase().replace(/\.+$/, "") === host);
  if (!matched) return undefined;
  return envProxyAppliesToHost(host, parsed.protocol) ? parsed.href : undefined;
}

let session: AgentSession | undefined;
let activeTools: Array<{ name: string; description: string; parameters: TSchema }> = [];
let extensionPrompt = "";
let bridge: Bridge;
const rpc = (event: WorkerEvent) => bridge.rpc(event);
const send = (event: WorkerEvent) => bridge.notify(event);
const projected = new Set<string>();
let activeInvoke: string | undefined;
// Estimate of the payload most recently sent; reported with its receipt so Core can calibrate.
let requestEstimate: number | undefined;
let purpose: "answer" | "compact" = "answer";
let config: Bridge["config"];
let manager: SessionManager;
// Effective calibration ratio for this worker; only moves upward conservatively from receipts or overflow.
let taskCalibration = 1;
let retryLocalOnly = false;

// Turn-start swap/new-topic check runs once at the first model boundary of a task.
let turnStartChecked = false;
// At most one small-scope emergency remote compaction per foreground run when local reduction still overflows.
let emergencyCompactionAttempted = false;
// Set while a background maintenance run is running; a stop request aborts it.
let maintenance: AbortController | undefined;
// Set by a stop request or a disconnect: pending Core replies are rejected, which must not read as a failed summary.
let stopped = false;
// Active compaction deadline and hard wire cap, shared by the stream and its HTTP request.
let currentCompactTotalMs = HANDOVER_EMERGENCY_TIMEOUT_MS;
let currentCompactMaxRequestTokens: number | undefined;
// Monotonic timing state for staged observability (metadata-only).
let lastContextPrepMs: number | undefined;
let lastContextEstimate: number | undefined;
let lastPreparedDeferredReason: CompactionDecisionReason | undefined;
let liveCacheTelemetry: CacheTelemetry | undefined;
let answerCallStartedAt: number | undefined;
let answerFirstValidTextMs: number | undefined;
let answerEmptyHeartbeats = 0;

type ActivatedHandover = { summary: string; checkpoint: string; episode?: string };
type WrittenHandover = {
  text: string;
  segments: SummarySegment[];
  invokeId: string;
  notesSnapshot: Record<string, number>;
  gatheredAt: number;
  originalTokens: number;
  savedTokens: number;
  durationMs: number;
  inputTokens: number;
  outputTokens: number;
  cacheRead: number;
  cacheWrite: number;
  batchScalePct: number;
};
type StreamHandoverFn = (params: {
  coveredEntries: FileEntry[];
  firstEntry: string;
  lastEntry: string;
  maintain: boolean;
  emergency?: boolean;
  batchBudget: CompactionBatchBudget;
  spanOriginalTokens?: number;
  priorHandoverBody?: string;
  priorSegments?: SummarySegment[];
  signal?: AbortSignal;
  collapseBeforeRetry?: () => Promise<void>;
}) => Promise<WrittenHandover>;
let streamHandover: StreamHandoverFn | undefined;
// Reduction targets Core is backing off from: skipped in the background; a foreground fold can retry once.
let retryable = new Set<string>();
// Remember failed targets across tool continuations, including the safe reason for the user.
const failedHere = new Map<string, string>();
let compressionOffline = false;
function recordFailure(target: string, error: unknown, errClass?: string) {
  const detail = compactionFailureReason(error);
  failedHere.set(target, detail);
  // After a hard provider outage, don't spend the turn repeating the same outage per tool.
  if (/HTTP (?:429|5\d\d)|连接异常|服务超时/.test(detail)) compressionOffline = true;
  // Reflect cooldown locally so repeated attempts in the same worker shrink batch / respect backoff immediately.
  const prev = config.compactionState?.cooldown;
  const attempts = (prev?.attempts ?? 0) + 1;
  const maxAttempts = prev?.maxAttempts ?? 4;
  const delay = attempts <= 1 ? 60_000 : attempts === 2 ? 300_000 : attempts === 3 ? 900_000 : 3_600_000;
  const batchScalePct = attempts <= 1 ? 75 : attempts === 2 ? 50 : 25;
  config.compactionState = {
    ...config.compactionState,
    cooldown: {
      checkpointId: config.compactionState?.lastCheckpointId ?? "none",
      strategy: "incremental",
      attempts,
      maxAttempts,
      nextAt: Date.now() + delay,
      batchScalePct,
      exhausted: attempts >= maxAttempts,
      lastErrorClass: errClass ?? prev?.lastErrorClass,
    },
  };
}
function isSharedCooldownActive(): boolean {
  const cool = config.compactionState?.cooldown;
  if (!cool) return false;
  return cool.exhausted || Date.now() < cool.nextAt;
}
function snapshot(): FileEntry[] {
  const header = manager.getHeader();
  if (!header) throw new Error("Session header missing");
  return [header, ...manager.getEntries()];
}
export function cancel() {
  stopped = true;
  session?.agent.abort();
  maintenance?.abort();
}

const queued: ProjectedInput[] = [];
export function steer(input: ProjectedInput) {
  if (!session) { queued.push(input); return; }
  project(input, true);
}

function project(input: ProjectedInput, steering: boolean) {
  if (projected.has(input.id)) return;
  projected.add(input.id);
  const details = { inputId: input.id, hash: input.hash, seq: input.seq };
  if (steering && session) session.agent.steer({ role: "custom", customType: "nex.input", content: input.content, display: false, details, timestamp: Date.now() });
  else manager.appendCustomMessageEntry("nex.input", input.content, false, details);
}

// SDK prompt/tool declarations have transient IDs. They cannot serve as
// persistent handover boundaries even when adjacent to the current input.
function contextEntries() {
  return manager.buildContextEntries().filter(item => item.type === "custom_message" || item.type === "compaction"
    || (item.type === "message" && ["assistant", "toolResult", "user"].includes(item.message.role)));
}

function systemMessage(content: string) {
  return { role: "system" as const, content, toolsAdded: activeTools, timestamp: Date.now() };
}
function tailBudgetFor(limits: ReturnType<typeof reductionLimits>, prompt: number, tools: number) {
  return Math.max(0, Math.floor(limits.soft * .3) - CONTEXT_OVERHEAD - prompt - tools - 4096);
}
function withExtensionPrompt(basePrompt: string): string {
  return extensionPrompt ? `${basePrompt}\n\n${extensionPrompt}` : basePrompt;
}
function episodeStart(all: FileEntry[], leading: FileEntry, lastId: string) {
  if (leading.type === "compaction") {
    const info = leading.details as { sourceFirst?: string; episode?: string } | undefined;
    if (info?.sourceFirst && !info.episode && !all.some(e => e.id === info.sourceFirst)
      && bridge.boundary(info.sourceFirst)) return info.sourceFirst;
  }
  return legacyEpisodeStart(all, leading, lastId);
}

function entryTimestamp(all: readonly FileEntry[], entryId: string): number {
  const found = all.find((entry) => entry.type !== "session" && entry.id === entryId);
  const parsed = found && found.type !== "session" ? Date.parse(found.timestamp) : NaN;
  return bridge.boundary(entryId)?.ms ?? (Number.isFinite(parsed) ? parsed : Date.now());
}
function liveTurnStart(entries: readonly FileEntry[], liveInputs: ReadonlySet<string>): number {
  const starts = entries.flatMap((entry, index) => isTurnStart(entry) ? [index] : []);
  return starts.find((index) => {
    const entry = entries[index];
    return entry.type === "custom_message" && liveInputs.has((entry.details as { inputId?: string } | undefined)?.inputId ?? "");
  }) ?? starts.at(-1) ?? entries.length;
}
/**
 * Context management at each model boundary (turn start, mid-turn continuations, and background maintenance).
 * Prepared handovers swap in without waiting when gap/savings/topic/pressure rules match; fresh handovers are
 * always written by the conversation's own chat model over the streaming prefix channel.
 */
async function reduceContext(signal: AbortSignal | undefined, maintain: boolean, localOnly = false) {
  let messages = manager.buildSessionContext().messages;
  const clean = (input: typeof messages) => {
    return [systemMessage(withExtensionPrompt(config.systemPrompt)), ...input.filter(message => message.role !== 'system')];
  };
  messages = clean(messages);
  const overhead = CONTEXT_OVERHEAD;
  const extraToolTokens = tokens(activeTools);
  const volatileTokens = tokens(config.volatilePrompt), promptTokens = tokens(withExtensionPrompt(config.systemPrompt)) + volatileTokens;
  let estimated = tokens(messages) + overhead + volatileTokens;
  const count = () => estimated;
  const limits = reductionLimits({ ...config, calibration: taskCalibration }), { hard, soft, calibration, ceiling } = limits;
  const trusted = calibrationTrusted(limits);
  const liveInputs = new Set([...(config.taskInputIds ?? []), ...projected]);
  const level = () => count() * calibration;
  const unfit = () => contextPressure(count(), config.contextWindow, limits) === 'overflow';
  const cancelled = () => !!signal?.aborted || stopped;
  const refresh = (next = manager.buildSessionContext().messages) => {
    messages = clean(next);
    estimated = tokens(messages) + overhead + volatileTokens;
  };
  const save = async () => { await rpc({ type: 'snapshot', entries: snapshot() }); refresh(); };
  const guard = async (step: () => Promise<void>) => { try { await step(); } catch (error) { if (cancelled()) throw error; } };
  const projectionOf = () => new Map(manager.buildSessionProjection().entries.map(item => [item.sourceEntry.id, item.messages]));
  const page = (entry: FileEntry) => {
    const limit = Math.max(1, Math.min(12000, Math.floor(hard * .1)));
    manager.appendContextEdit(entry.id, { content: [{ type: 'text', text: JSON.stringify({ notice: '工具原文超过本次输入容量，以下为分页内容，并非完整结果。用 memory.source(ref,offset,limit) 继续读取。', ref: `entry:${entry.id}`, query: `entry:${entry.id}`, ...entryPage(entry.id, entryText(entry), 0, limit) }) }] });
  };
  const pageOversized = async (minEntryIndex = 0) => {
    const fixed = overhead + promptTokens + extraToolTokens;
    const resultBudget = hard - effectiveTokens(fixed, limits) - 4096;
    let paged = false;
    const projectedItems = manager.buildSessionProjection().entries;
    for (let idx = Math.max(0, minEntryIndex); idx < projectedItems.length; idx++) {
      const { sourceEntry, messages: projectedMessages } = projectedItems[idx];
      const message = projectedMessages[0];
      if (sourceEntry.type !== 'message' || message?.role !== 'toolResult' || effectiveTokens(tokens(message.content), limits) <= resultBudget) continue;
      page(sourceEntry); paged = true;
    }
    if (paged) await save();
  };
  const olderScope = (items: ReturnType<typeof manager.buildSessionProjection>['entries']) => {
    const older = hygieneScope(items, maintain);
    if (older && !maintain) {
      const current = tailCut(items.map(item => item.sourceEntry), 0, undefined, liveInputs);
      for (const item of items.slice(current)) older.delete(item.sourceEntry.id);
    }
    return older;
  };
  type CollapsePlan = { edits: Array<{ id: string; content: Array<{ type: 'text'; text: string }> }>; saving: number };
  const olderCollapsePlan = (): CollapsePlan => {
    const items = manager.buildSessionProjection().entries, older = olderScope(items);
    if (!older) return { edits: [], saving: 0 };
    const marker = imageMarkers(items);
    const edits: CollapsePlan['edits'] = [];
    let saving = 0;
    for (const item of collapseCandidates(items, older, editedTargets(manager.getBranch()))) {
      const message = item.messages[0];
      if (message?.role !== 'toolResult') continue;
      const content = collapseToolResult(item.sourceEntry.id, message, marker(message.toolCallId));
      if (!content) continue;
      const delta = tokens(message.content) - tokens(content);
      if (delta <= 0) continue;
      edits.push({ id: item.sourceEntry.id, content });
      saving += delta;
    }
    return { edits, saving };
  };
  const collapseOlder = async (existing?: CollapsePlan) => {
    const plan = existing ?? olderCollapsePlan();
    if (!plan.edits.length) return;
    for (const edit of plan.edits) manager.appendContextEdit(edit.id, { content: edit.content });
    await save();
  };
  const markOldImages = async () => {
    const items = manager.buildSessionProjection().entries, older = olderScope(items);
    if (!older) return;
    const marker = imageMarkers(items);
    let changed = false;
    for (const item of imageCandidates(items, older)) {
      const entry = item.sourceEntry, message = item.messages[0];
      if (!message || (message.role !== 'user' && message.role !== 'toolResult' && message.role !== 'custom') || !Array.isArray(message.content)) continue;
      const text = message.role === 'toolResult' ? marker(message.toolCallId) : '[图片]';
      manager.appendContextEdit(entry.id, { content: message.content.map(part => isImagePart(part) ? { type: 'text' as const, text } : part) as never });
      changed = true;
    }
    if (changed) await save();
  };
  const trimCurrentTurn = async () => {
    const projectedEntries = manager.buildSessionProjection().entries;
    const start = tailCut(projectedEntries.map(item => item.sourceEntry), 0, undefined, liveInputs);
    const keep = protectedResults(projectedEntries, start);
    const edited = editedTargets(manager.getBranch());
    const marker = imageMarkers(projectedEntries);
    let changed = false;
    for (let index = start; index < projectedEntries.length; index++) {
      const item = projectedEntries[index];
      const entry = item.sourceEntry, message = item.messages[0];
      if (entry.type !== 'message' || message?.role !== 'toolResult' || edited.has(entry.id) || keep(index, message.toolCallId) || tokens(message.content) <= COLLAPSE_TOKENS) continue;
      const content = collapseToolResult(entry.id, message, marker(message.toolCallId));
      if (!content) continue;
      manager.appendContextEdit(entry.id, { content });
      changed = true;
    }
    if (changed) await save();
  };

  const estimateAfterSwap = (body: string, currentEntries: FileEntry[], keepIndex: number) => {
    const proj = projectionOf();
    const keptMessages = currentEntries.slice(keepIndex).flatMap((entry) => proj.get(entry.id) ?? []).filter((message) => message.role !== 'system');
    const summaryMessage = { role: 'compactionSummary', summary: body, tokensBefore: count(), timestamp: Date.now() };
    const rebuilt = [systemMessage(withExtensionPrompt(config.systemPrompt)), summaryMessage, ...keptMessages];
    return tokens(rebuilt) + overhead + volatileTokens;
  };
  const discardPrepared = async () => {
    if (!config.preparedHandover) return;
    config.preparedHandover = undefined;
    try { await rpc({ type: 'handover_discard', entries: snapshot(), inputs: [...projected] }); }
    catch (error) { if (cancelled()) throw error; }
  };
  const validatePrepared = async (currentEntries: FileEntry[], current: number): Promise<PreparedHandoverBrief | undefined> => {
    const prepared = config.preparedHandover;
    if (!prepared) return undefined;
    // Invalidate prepared handover immediately if user corrected/revoked rules since preparation.
    const liveRuleRev = config.compactionState?.ruleRevision;
    if (
      liveRuleRev !== undefined
      && prepared.ruleRevision !== undefined
      && prepared.ruleRevision !== liveRuleRev
    ) {
      await discardPrepared();
      return undefined;
    }
    const branch = manager.getBranch();
    const firstBranchIdx = branch.findIndex((entry) => entry.id === prepared.firstEntry);
    const lastBranchIdx = branch.findIndex((entry) => entry.id === prepared.lastEntry);
    const lastContextIdx = currentEntries.findIndex((entry) => entry.id === prepared.lastEntry);
    if ((firstBranchIdx < 0 && !bridge.boundary(prepared.firstEntry)) || lastBranchIdx < 0 || firstBranchIdx > lastBranchIdx || lastContextIdx < 0 || lastContextIdx >= current) {
      await discardPrepared();
      return undefined;
    }
    // Validate segment coverage continuity (no missing/fabricated IDs, no overlaps, no gaps) when segmented metadata is present.
    if (prepared.segments && prepared.segments.length > 0) {
      const chainCheck = validateSegmentChainCoverage(prepared.segments, branch, {
        resolveAnchor: (id) => bridge.boundary(id),
      });
      if (!chainCheck.valid || prepared.segments.at(-1)?.lastEntry !== prepared.lastEntry) {
        await discardPrepared();
        return undefined;
      }
    }
    // Validate integrity & citations strictly against covered entries + historical boundaries <= lastEntry.
    const coveredIds = new Set(currentEntries.slice(0, lastContextIdx + 1).map((entry) => entry.id));
    const allowedIds = collectAllowedHandoverCitationIds({
      branch,
      coveredIds,
      lastEntryId: prepared.lastEntry,
      anchorFirstId: bridge.boundary(prepared.firstEntry) ? prepared.firstEntry : undefined,
    });
    const isSegmented = Boolean(prepared.segments && prepared.segments.length > 0);
    if (isSegmented) {
      const proj = projectionOf();
      const coveredRaw = tokens(
        currentEntries.slice(0, lastContextIdx + 1).flatMap((entry) => proj.get(entry.id) ?? []).filter((m) => m.role !== "system"),
      );
      const spanBaseline = Math.max(
        coveredRaw,
        prepared.segments?.reduce((sum, seg) => sum + seg.originalTokens, 0) ?? 0,
      );
      const check = validateHandoverSummary({
        text: prepared.body,
        coveredIds,
        allowedPriorIds: allowedIds,
        originalTokens: coveredRaw,
        spanOriginalTokens: spanBaseline,
        requireCitation: true,
      });
      if (!check.valid) {
        await discardPrepared();
        return undefined;
      }
    } else {
      // Legacy pre-upgrade prepared row without `segments`: require non-empty body and reject any
      // fabricated or uncovered-tail `entry:<id>` citations while preserving historical plain-text bodies.
      if (!prepared.body.trim()) {
        await discardPrepared();
        return undefined;
      }
      for (const match of prepared.body.matchAll(/\bentry:([A-Za-z0-9_.:-]{2,128})/g)) {
        const refId = match[1];
        if (!coveredIds.has(refId) && !allowedIds.has(refId)) {
          await discardPrepared();
          return undefined;
        }
      }
    }
    return prepared;
  };
  const activatePrepared = async (
    prepared: PreparedHandoverBrief,
    currentEntries: FileEntry[],
    candidateKeepIndex: number,
    isEpisodeBoundary: boolean,
    decisionReason: CompactionDecisionReason,
  ): Promise<boolean> => {
    const proj = projectionOf();
    const keepIndex = safeKeepCut(currentEntries, prepared.lastEntry, candidateKeepIndex, proj);
    const keepEntry = keepIndex >= 0 ? currentEntries[keepIndex] : undefined;
    if (!keepEntry) return false;
    // Require real space savings before swapping in a prepared handover (except explicit topic swap).
    const beforeCal = count() * calibration;
    const afterCal = estimateAfterSwap(prepared.body, currentEntries, keepIndex) * calibration;
    if (!isEpisodeBoundary && afterCal >= beforeCal) return false;
    const savedTokens = Math.max(0, Math.round((beforeCal - afterCal) / calibration));
    const preparedSegments = extractPreparedStableSegments(prepared);
    try {
      const result = await rpc({
        type: 'compact',
        compactMode: 'activate_prepared',
        firstEntry: prepared.firstEntry,
        lastEntry: prepared.lastEntry,
        startedAt: prepared.startedAt,
        endedAt: prepared.endedAt,
        isEpisodeBoundary,
        contextTokens: count(),
        savedTokens,
        segments: preparedSegments,
        ruleRevision: prepared.ruleRevision ?? config.compactionState?.ruleRevision,
        decisionReason,
        checkpointId: config.compactionState?.lastCheckpointId,
        strategy: 'incremental',
        entries: snapshot(),
        inputs: [...projected],
      }) as ActivatedHandover;
      if (cancelled()) throw new Error('压缩已取消');
      manager.appendCompaction(result.summary, keepEntry.id, count(), {
        checkpoint: result.checkpoint,
        sourceFirst: prepared.firstEntry,
        sourceLast: prepared.lastEntry,
        segments: preparedSegments,
        ...(result.episode ? { episode: result.episode } : {}),
      });
      config.preparedHandover = undefined;
      await save();
      return true;
    } catch (error) {
      if (cancelled()) throw error;
      config.preparedHandover = undefined;
      return false;
    }
  };

  let maintenanceOutcome: MaintenanceOutcome = { status: "not_needed" };
  // Modern Core provides unified `compactionState` cooldown; only legacy callers without
  // `compactionState` fall back to `blockedRanges` so shrunken retries from the same `firstEntry` are never blocked.
  const useLegacyBlocked = !config.compactionState;
  const compactFixedOverhead = tokens([systemMessage(withExtensionPrompt(config.systemPrompt))]) + extraToolTokens + overhead;
  const baseInstructionTokens = tokens(HANDOVER_INSTRUCTION) + 256;
  const selectionPayloadBudget = (budget: CompactionBatchBudget, priorBody?: string) =>
    computeCompactionPayloadBudget({
      contextWindow: config.contextWindow,
      maxOutputTokens: config.maxOutputTokens,
      limits,
      batchBudget: budget,
      fixedOverheadTokens: compactFixedOverhead,
      instructionTokens: baseInstructionTokens + (priorBody ? tokens(priorBody) : 0),
      priorSummaryTokens: priorBody ? tokens(priorBody) : 0,
    });
  const writeAndActivateBatch = async (params: {
    currentEntries: FileEntry[];
    coveredEntries: FileEntry[];
    firstEntry: string;
    lastEntry: string;
    candidateKeepIndex: number;
    isEpisodeBoundary: boolean;
    respectBackoff: boolean;
    emergency?: boolean;
    batchBudget: CompactionBatchBudget;
    spanOriginalTokens?: number;
    priorHandoverBody?: string;
    priorSegments?: SummarySegment[];
    decisionReason?: CompactionDecisionReason;
    hasMore?: boolean;
  }): Promise<{ ok: boolean; written?: WrittenHandover; errorClass?: string }> => {
    if (!streamHandover || compressionOffline) return { ok: false, errorClass: "compaction_failed" };
    const { currentEntries, coveredEntries, firstEntry: rawFirst, lastEntry, candidateKeepIndex, isEpisodeBoundary, respectBackoff, emergency, batchBudget, spanOriginalTokens, priorHandoverBody, priorSegments, decisionReason } = params;
    const proj = projectionOf();
    const keepIndex = safeKeepCut(currentEntries, lastEntry, candidateKeepIndex, proj);
    const keepEntry = keepIndex >= 0 ? currentEntries[keepIndex] : undefined;
    if (!keepEntry || !coveredEntries.length) return { ok: false, errorClass: "invalid_summary" };
    const all = snapshot();
    const activeSegments = priorSegments ?? extractActiveStableSegments(currentEntries);
    const firstEntry = activeSegments[0]?.firstEntry || episodeStart(all, coveredEntries[0], lastEntry) || rawFirst;
    const target = rangeTarget(firstEntry, lastEntry);
    const blockedSet = respectBackoff && useLegacyBlocked
      ? new Set([...retryable, ...failedHere.keys()])
      : new Set(failedHere.keys());
    const source = historySource(coveredEntries, proj);
    if (blockedSet.has(target) || (useLegacyBlocked && foldBlocked(source, blockedSet))) {
      return { ok: false, errorClass: "compaction_failed" };
    }
    const startedAt = entryTimestamp(all, firstEntry);
    const endedAt = entryTimestamp(all, lastEntry);
    try {
      const written = await streamHandover({
        coveredEntries,
        firstEntry,
        lastEntry,
        maintain,
        emergency,
        batchBudget,
        spanOriginalTokens,
        priorHandoverBody,
        priorSegments: activeSegments,
        signal,
        collapseBeforeRetry: emergency ? undefined : async () => {
          await pageOversized();
          await collapseOlder();
        },
      });
      if (cancelled()) throw new Error('压缩已取消');
      const result = await rpc({
        type: 'compact',
        compactMode: 'activate',
        firstEntry,
        lastEntry,
        startedAt,
        endedAt,
        gatheredAt: written.gatheredAt,
        isEpisodeBoundary,
        contextTokens: count(),
        originalTokens: written.originalTokens,
        savedTokens: written.savedTokens,
        batchScalePct: written.batchScalePct,
        segments: written.segments,
        ruleRevision: config.compactionState?.ruleRevision,
        decisionReason: decisionReason ?? (emergency ? "hard_limit" : "headroom_low"),
        checkpointId: config.compactionState?.lastCheckpointId,
        strategy: 'incremental',
        text: written.text,
        invokeId: written.invokeId,
        notesSnapshot: written.notesSnapshot,
        durationMs: written.durationMs,
        inputTokens: written.inputTokens,
        outputTokens: written.outputTokens,
        cacheRead: written.cacheRead,
        cacheWrite: written.cacheWrite,
        entries: snapshot(),
        inputs: [...projected],
      }) as ActivatedHandover;
      if (cancelled()) throw new Error('压缩已取消');
      manager.appendCompaction(result.summary, keepEntry.id, count(), {
        checkpoint: result.checkpoint,
        sourceFirst: firstEntry,
        sourceLast: lastEntry,
        segments: written.segments,
        ...(result.episode ? { episode: result.episode } : {}),
      });
      config.preparedHandover = undefined;
      failedHere.delete(target);
      await save();
      return { ok: true, written };
    } catch (error) {
      if (cancelled()) throw error;
      const errClass = reason(error instanceof Error ? error : new Error(String(error)));
      recordFailure(target, error, errClass);
      return { ok: false, errorClass: errClass };
    }
  };

  const prepareHandoverBackground = async (): Promise<MaintenanceOutcome> => {
    if (cancelled()) return { status: "interrupted" };
    if (!streamHandover) return { status: "not_needed" };
    const cool = config.compactionState?.cooldown;
    if (isSharedCooldownActive()) {
      return cool?.exhausted
        ? { status: "failed", errorClass: cool.lastErrorClass ?? "compaction_failed" }
        : { status: "retryable_failure", retryAt: cool?.nextAt, errorClass: cool?.lastErrorClass ?? "compaction_failed" };
    }
    const currentEntries = contextEntries();
    const proj = projectionOf();
    const batchBudget = compactionBatchBudget({
      contextWindow: config.contextWindow,
      maxOutputTokens: config.maxOutputTokens,
      batchScalePct: cool?.batchScalePct,
      failureAttempts: cool?.attempts,
      emergency: false,
    });
    const hasTopicBoundary = Boolean(config.compactionState?.explicitTopicBoundaryEntry);
    const selBudget = selectionPayloadBudget(batchBudget, config.compactionState?.preparedBody);
    const batch = selectIncrementalCompactionBatch(currentEntries, proj, {
      budget: batchBudget,
      maintain: true,
      preparedFirstEntry: config.compactionState?.preparedFirstEntry,
      preparedLastEntry: config.compactionState?.preparedLastEntry,
      preparedBody: config.compactionState?.preparedBody,
      explicitTopicBoundaryEntry: config.compactionState?.explicitTopicBoundaryEntry,
      retainTurns: hasTopicBoundary ? 0 : undefined,
      historyMaxTokens: selBudget.historyMaxTokens,
      historyTargetTokens: selBudget.historyTargetTokens,
    });
    if (!batch || batch.rawCoveredTokens < 1_000) {
      return { status: "not_needed" };
    }
    // Resolve immutable prior segments (either already-prepared chain or currently active compaction segments).
    let priorSegments: SummarySegment[] = [];
    if (batch.priorHandoverBody) {
      if (config.compactionState?.preparedSegments && config.compactionState.preparedSegments.length > 0) {
        priorSegments = config.compactionState.preparedSegments;
      } else if (config.compactionState?.preparedFirstEntry && config.compactionState?.preparedLastEntry) {
        priorSegments = extractPreparedStableSegments({
          firstEntry: config.compactionState.preparedFirstEntry,
          lastEntry: config.compactionState.preparedLastEntry,
          startedAt: entryTimestamp(snapshot(), config.compactionState.preparedFirstEntry),
          endedAt: entryTimestamp(snapshot(), config.compactionState.preparedLastEntry),
          body: batch.priorHandoverBody,
        });
      }
    } else {
      priorSegments = extractActiveStableSegments(currentEntries);
    }
    const all = snapshot();
    const firstEntry = priorSegments[0]?.firstEntry
      || (batch.priorHandoverBody ? batch.firstEntry : (episodeStart(all, batch.coveredEntries[0], batch.lastEntry) || batch.firstEntry));
    const target = rangeTarget(firstEntry, batch.lastEntry);
    const blockedSet = useLegacyBlocked ? new Set([...retryable, ...failedHere.keys()]) : new Set(failedHere.keys());
    const source = historySource(batch.coveredEntries, proj);
    if (blockedSet.has(target) || (useLegacyBlocked && foldBlocked(source, blockedSet))) {
      return { status: "not_needed" };
    }
    const startedAt = entryTimestamp(all, firstEntry);
    const endedAt = entryTimestamp(all, batch.lastEntry);
    try {
      const written = await streamHandover({
        coveredEntries: batch.coveredEntries,
        firstEntry,
        lastEntry: batch.lastEntry,
        maintain: true,
        emergency: false,
        batchBudget,
        spanOriginalTokens: batch.spanOriginalTokens,
        priorHandoverBody: batch.priorHandoverBody,
        priorSegments,
        signal,
      });
      if (cancelled()) return { status: "interrupted" };
      await rpc({
        type: 'compact',
        compactMode: 'prepare',
        firstEntry,
        lastEntry: batch.lastEntry,
        startedAt,
        endedAt,
        gatheredAt: written.gatheredAt,
        originalTokens: written.originalTokens,
        savedTokens: written.savedTokens,
        batchScalePct: written.batchScalePct,
        segments: written.segments,
        ruleRevision: config.compactionState?.ruleRevision,
        checkpointId: config.compactionState?.lastCheckpointId,
        strategy: 'incremental',
        text: written.text,
        invokeId: written.invokeId,
        notesSnapshot: written.notesSnapshot,
        durationMs: written.durationMs,
        inputTokens: written.inputTokens,
        outputTokens: written.outputTokens,
        cacheRead: written.cacheRead,
        cacheWrite: written.cacheWrite,
        entries: snapshot(),
        inputs: [],
      });
      failedHere.delete(target);
      return {
        status: "succeeded",
        hasMore: batch.hasMore,
        batchInputTokens: written.inputTokens,
        batchOutputTokens: written.outputTokens,
        savedTokens: written.savedTokens,
      };
    } catch (error) {
      if (cancelled()) return { status: "interrupted" };
      const errClass = reason(error instanceof Error ? error : new Error(String(error)));
      recordFailure(target, error, errClass);
      const updated = config.compactionState?.cooldown;
      return updated?.exhausted
        ? { status: "failed", errorClass: errClass }
        : { status: "retryable_failure", retryAt: updated?.nextAt, errorClass: errClass };
    }
  };

  // Turn-start swap / explicit new topic (before the first model request of the task).
  // Never blocks foreground waiting for a remote compaction; uses validated prepared handover only.
  if (!turnStartChecked && !maintain && !localOnly) {
    turnStartChecked = true;
    if (config.openingGap) {
      const opening = manager.getBranch().find(
        (entry) => entry.type === 'custom_message' && entry.customType === 'nex.input' && (entry.details as { inputId?: string } | undefined)?.inputId === config.openingGap!.inputId,
      );
      if (opening) {
        const entries = contextEntries();
        const current = entries.findIndex((entry) => entry.id === opening.id);
        if (current > 0) {
          const tailBudget = tailBudgetFor(limits, promptTokens, extraToolTokens);
          if (config.openingGap.topic) {
            const prepared = await validatePrepared(entries, current);
            if (prepared) {
              const keepIndex = handoverKeepCut(entries, { lastEntryId: prepared.lastEntry, tailBudget, projection: projectionOf(), protectedInputs: liveInputs, topicOnly: true });
              // Only consume the explicit topic boundary when prepared handover covers right up to `current`.
              const coversToBoundary = keepIndex >= current;
              await activatePrepared(prepared, entries, keepIndex, coversToBoundary, "explicit_topic");
            }
            // If no valid prepared handover covers up to `current`, preserve the explicit topic boundary
            // for background preparation rather than blocking foreground on remote compaction.
          } else if (config.openingGap.gapMs >= HANDOVER_SWAP_LONG_GAP_MS) {
            const prepared = await validatePrepared(entries, current);
            if (prepared) {
              const keepIndex = handoverKeepCut(entries, { lastEntryId: prepared.lastEntry, tailBudget, projection: projectionOf(), protectedInputs: liveInputs });
              await activatePrepared(prepared, entries, keepIndex, true, "cold_session");
            }
          } else if (config.openingGap.gapMs >= HANDOVER_SWAP_SHORT_GAP_MS) {
            const prepared = await validatePrepared(entries, current);
            if (prepared) {
              const keepIndex = handoverKeepCut(entries, { lastEntryId: prepared.lastEntry, tailBudget, projection: projectionOf(), protectedInputs: liveInputs });
              const beforeCal = count() * calibration;
              const afterCal = estimateAfterSwap(prepared.body, entries, keepIndex) * calibration;
              const decision = decideCompactionActivation({
                unfit: unfit(),
                currentTokens: beforeCal,
                postSwapTokens: afterCal,
                contextWindow: config.contextWindow,
                hardLimit: Math.min(hard, ceiling),
                explicitTopic: false,
                openingGapMs: config.openingGap.gapMs,
                telemetry: liveCacheTelemetry,
              });
              if (decision.decision === "activate") {
                await activatePrepared(prepared, entries, keepIndex, true, decision.reason);
              } else if (decision.decision === "defer_hot_cache") {
                lastPreparedDeferredReason = decision.reason;
              }
            }
          }
        }
      }
    }
  }

  refresh();
  const pressure = contextPressure(count(), config.contextWindow, limits);
  const urgent = localOnly || pressure === 'urgent' || pressure === 'overflow';
  const target = maintain ? limits.target : Math.floor(config.contextWindow * (!localOnly && pressure === 'tidy' ? .6 : .35));
  const aboveTarget = () => level() > target || (!trusted && count() >= ceiling);
  const aboveSoft = () => level() > soft || (!trusted && count() >= ceiling);
  const beforeCount = count();

  if (localOnly) {
    await guard(pageOversized);
    await guard(() => collapseOlder());
    await guard(markOldImages);
    await guard(trimCurrentTurn);
  } else if (maintain) {
    if (cancelled()) {
      maintenanceOutcome = { status: "interrupted" };
    } else if (config.maintainReason === 'prepare') {
      maintenanceOutcome = await prepareHandoverBackground();
    } else if (!aboveSoft()) {
      // Priority 75%-79% zone: stage a prepared handover without churning the active chat's warm cache prefix.
      maintenanceOutcome = await prepareHandoverBackground();
    } else {
      const startTokens = count();
      // Try cheap local hygiene first; if that already brings pressure below soft budget, record local_only.
      if (aboveTarget()) await guard(pageOversized);
      if (aboveTarget()) await guard(() => collapseOlder());
      await guard(markOldImages);
      refresh();
      const localSaved = Math.max(0, startTokens - count());
      if (!aboveSoft() && !unfit()) {
        maintenanceOutcome = localSaved > 0
          ? { status: "local_only", savedTokens: localSaved }
          : { status: "not_needed" };
      } else if (!unfit() && level() < config.contextWindow * 0.85) {
        // Above soft (80%-84%) but below urgent (85%): stage prepared handover rather than mutating the hot prefix early.
        maintenanceOutcome = await prepareHandoverBackground();
      } else if (isSharedCooldownActive()) {
        const cool = config.compactionState?.cooldown;
        maintenanceOutcome = cool?.exhausted
          ? { status: "failed", errorClass: cool.lastErrorClass ?? "compaction_failed" }
          : { status: "retryable_failure", retryAt: cool?.nextAt, errorClass: cool?.lastErrorClass ?? "compaction_failed" };
      } else {
        const entries = contextEntries();
        const proj = projectionOf();
        const cool = config.compactionState?.cooldown;
        const batchBudget = compactionBatchBudget({
          contextWindow: config.contextWindow,
          maxOutputTokens: config.maxOutputTokens,
          batchScalePct: cool?.batchScalePct,
          failureAttempts: cool?.attempts,
          emergency: false,
        });
        const selBudget = selectionPayloadBudget(batchBudget);
        const batch = selectIncrementalCompactionBatch(entries, proj, {
          budget: batchBudget,
          maintain: true,
          explicitTopicBoundaryEntry: config.compactionState?.explicitTopicBoundaryEntry,
          historyMaxTokens: selBudget.historyMaxTokens,
          historyTargetTokens: selBudget.historyTargetTokens,
        });
        if (!batch) {
          maintenanceOutcome = localSaved > 0
            ? { status: "local_only", savedTokens: localSaved }
            : { status: "not_needed" };
        } else {
          const outcome = await writeAndActivateBatch({
            currentEntries: entries,
            coveredEntries: batch.coveredEntries,
            firstEntry: batch.firstEntry,
            lastEntry: batch.lastEntry,
            candidateKeepIndex: batch.keepIndex,
            isEpisodeBoundary: false,
            respectBackoff: true,
            emergency: false,
            batchBudget,
            spanOriginalTokens: batch.spanOriginalTokens,
            hasMore: batch.hasMore,
          });
          if (cancelled()) {
            maintenanceOutcome = { status: "interrupted" };
          } else if (outcome.ok && outcome.written) {
            maintenanceOutcome = {
              status: "succeeded",
              hasMore: batch.hasMore,
              batchInputTokens: outcome.written.inputTokens,
              batchOutputTokens: outcome.written.outputTokens,
              savedTokens: outcome.written.savedTokens + localSaved,
            };
          } else {
            const updated = config.compactionState?.cooldown;
            maintenanceOutcome = updated?.exhausted
              ? { status: "failed", errorClass: outcome.errorClass ?? "compaction_failed" }
              : {
                  status: "retryable_failure",
                  retryAt: updated?.nextAt,
                  errorClass: outcome.errorClass ?? "compaction_failed",
                };
          }
        }
      }
    }
  } else {
    // Normal foreground path: NEVER wait for remote compaction before answering.
    // Cache-aware activation: hot sessions with safe headroom keep prepared handover staged;
    // cold sessions, invalidated prefixes (model/route change), low headroom, hard limits,
    // explicit topic boundaries, and worthwhile net savings activate immediately.
    if (config.preparedHandover) {
      const entries = contextEntries();
      const current = liveTurnStart(entries, liveInputs);
      const tailBudget = tailBudgetFor(limits, promptTokens, extraToolTokens);
      const prepared = await validatePrepared(entries, current);
      if (prepared) {
        const keepIndex = handoverKeepCut(entries, { lastEntryId: prepared.lastEntry, tailBudget, projection: projectionOf(), protectedInputs: liveInputs });
        const beforeCal = count() * calibration;
        const afterCal = estimateAfterSwap(prepared.body, entries, keepIndex) * calibration;
        const decision = decideCompactionActivation({
          unfit: unfit(),
          currentTokens: beforeCal,
          postSwapTokens: afterCal,
          contextWindow: config.contextWindow,
          hardLimit: Math.min(hard, ceiling),
          explicitTopic: false,
          openingGapMs: config.openingGap?.gapMs,
          telemetry: liveCacheTelemetry,
        });
        if (decision.decision === "activate") {
          await activatePrepared(prepared, entries, keepIndex, false, decision.reason);
        } else if (decision.decision === "defer_hot_cache") {
          lastPreparedDeferredReason = decision.reason;
        }
      }
    }
    refresh();
    // 2) Local paging & folding only (fast, zero remote wait).
    // When prompt cache is warm with safe headroom, page only newly arrived oversized tool outputs
    // instead of piecemeal-rewriting already-warm older tool outputs in the cached prefix.
    const postPreparedPressure = contextPressure(count(), config.contextWindow, limits);
    const protectWarmPrefix = isWarmCacheWithHeadroom({
      telemetry: liveCacheTelemetry,
      currentTokens: level(),
      contextWindow: config.contextWindow,
      hardLimit: Math.min(hard, ceiling),
      unfit: unfit(),
    });
    if (protectWarmPrefix) {
      const currentStart = tailCut(manager.buildSessionProjection().entries.map((item) => item.sourceEntry), 0, undefined, liveInputs);
      await guard(() => pageOversized(currentStart));
    } else if (postPreparedPressure === 'tidy') {
      const plan = olderCollapsePlan();
      if (plan.edits.length && plan.saving * calibration >= config.contextWindow * .05) {
        await guard(() => collapseOlder(plan));
        if (aboveTarget()) await guard(markOldImages);
      }
    } else if (postPreparedPressure !== 'none') {
      if (aboveTarget()) await guard(() => pageOversized(0));
      if (aboveTarget()) await guard(() => collapseOlder());
      await guard(markOldImages);
      if ((urgent || postPreparedPressure === 'urgent' || postPreparedPressure === 'overflow') && aboveTarget()) {
        await guard(trimCurrentTurn);
      }
    }
  }
  refresh();
  // 3) In-memory local folding (preserves recent complete turns, paired tool calls, constraints & citations).
  if (!maintain && (unfit() || level() >= config.contextWindow * .85 || (localOnly && count() >= beforeCount))) {
    const items = manager.buildSessionProjection().entries;
    const start = tailCut(items.map(item => item.sourceEntry), 0, undefined, liveInputs);
    const goal = trusted ? target / calibration : Math.min(target / calibration, ceiling * .8);
    refresh(localContext(items, start, Math.max(1, count() - goal)));
  }
  // 4) Emergency small-scope remote compaction: ONLY when STILL over hard limit after all local reduction.
  // Hard 15s total limit, respects shared cooldown, at most one attempt per run; on failure originals stay intact.
  if (!maintain && !localOnly && unfit() && !emergencyCompactionAttempted && !isSharedCooldownActive() && !compressionOffline) {
    emergencyCompactionAttempted = true;
    const entries = contextEntries();
    const proj = projectionOf();
    const cool = config.compactionState?.cooldown;
    const emergencyBudget = compactionBatchBudget({
      contextWindow: config.contextWindow,
      maxOutputTokens: config.maxOutputTokens,
      batchScalePct: cool?.batchScalePct,
      failureAttempts: cool?.attempts,
      emergency: true,
    });
    const emergencySel = selectionPayloadBudget(emergencyBudget);
    const batch = selectIncrementalCompactionBatch(entries, proj, {
      budget: emergencyBudget,
      maintain: false,
      protectedInputs: liveInputs,
      explicitTopicBoundaryEntry: config.compactionState?.explicitTopicBoundaryEntry,
      historyMaxTokens: emergencySel.historyMaxTokens,
      historyTargetTokens: emergencySel.historyTargetTokens,
    });
    if (batch) {
      await guard(async () => {
        await writeAndActivateBatch({
          currentEntries: entries,
          coveredEntries: batch.coveredEntries,
          firstEntry: batch.firstEntry,
          lastEntry: batch.lastEntry,
          candidateKeepIndex: batch.keepIndex,
          isEpisodeBoundary: false,
          respectBackoff: true,
          emergency: true,
          batchBudget: emergencyBudget,
          spanOriginalTokens: batch.spanOriginalTokens,
        });
      });
      refresh();
      if (unfit() || level() >= config.contextWindow * .85) {
        await guard(pageOversized);
        await guard(() => collapseOlder());
        await guard(markOldImages);
        await guard(trimCurrentTurn);
        refresh();
        if (unfit() || level() >= config.contextWindow * .85) {
          const items = manager.buildSessionProjection().entries;
          const start = tailCut(items.map(item => item.sourceEntry), 0, undefined, liveInputs);
          const goal = trusted ? target / calibration : Math.min(target / calibration, ceiling * .8);
          refresh(localContext(items, start, Math.max(1, count() - goal)));
        }
      }
    }
  }
  return { messages, count, level, unfit, calibration, trusted, hard: Math.min(hard, ceiling), ceiling, window: config.contextWindow, maintenanceOutcome };
}

export async function run(value: Bridge) {
  bridge = value;
  config = value.config;
  taskCalibration = reductionLimits(config).calibration;
  retryLocalOnly = false;
  turnStartChecked = false;
  emergencyCompactionAttempted = false;
  lastContextPrepMs = undefined;
  lastContextEstimate = undefined;
  lastPreparedDeferredReason = undefined;
  liveCacheTelemetry = config.compactionState?.cacheTelemetry
    ? { ...config.compactionState.cacheTelemetry }
    : undefined;
  answerCallStartedAt = undefined;
  answerFirstValidTextMs = undefined;
  answerEmptyHeartbeats = 0;
  retryable = new Set(config.blockedRanges.map(range => rangeTarget(range.firstEntry, range.lastEntry)));
  const isMaintain = config.mode === "maintain";
  mkdirSync(config.dir, { recursive: true });
  const cwd = path.join(config.dir, "work"), agentDir = path.join(config.dir, "pi");
  mkdirSync(cwd, { recursive: true }); mkdirSync(agentDir, { recursive: true });
  writeFileSync(path.join(agentDir, "auth.json"), "{}", { mode: 0o600 });
  manager = SessionManager.inMemory(cwd, undefined, config.entries && dropStaleSystemEntries(config.entries));

  if (!isMaintain) {
    if (systemPromptText(manager.getBranch().findLast((e) => !!systemPromptText(e))) !== config.systemPrompt) manager.appendMessage({ role: "system", content: config.systemPrompt, timestamp: Date.now() });
    for (const input of config.inputs) project(input, false);
  }

  const runtime = await ModelRuntime.create({ authPath: path.join(agentDir, "auth.json"), modelsPath: null, allowModelNetwork: false, refreshOnCreate: false });
  const anthropic = config.apiProtocol === "anthropic_messages";
  const api = anthropic ? "anthropic-messages" : "openai-completions";
  // Pi selects its OAuth serializer (including identity block and beta headers)
  // from this non-secret discriminator. The actual credential arrives in fetch.
  const serializerKey = config.authScheme === "anthropic_oauth" ? "sk-ant-oat-placeholder" : "per-request";
  runtime.registerProvider("nex", { name: "NexBot API", apiKey: serializerKey, baseUrl: anthropic ? config.endpoint : openAiBase(config.endpoint), api,
    models: [{ id: config.model, name: config.model, api, reasoning: !!config.reasoning && config.reasoning !== "off",
      thinkingLevelMap: { xhigh: "xhigh", max: "max" }, input: config.imageInput === false ? ["text"] : ["text", "image"],
      cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 }, contextWindow: config.contextWindow, maxTokens: config.maxOutputTokens }] });
  const model = runtime.getModel("nex", config.model);
  if (!model) throw new Error("Model registration failed");
  const managed = config.tools.map(tool => defineTool({
    name: tool.name, label: tool.name, description: tool.description, parameters: tool.inputSchema as TSchema,
    execute: async providerId => {
      if (isMaintain) throw new Error("维护运行不能调用工具");
      const source = manager.getBranch().findLast(entry => entry.type === "message" && entry.message.role === "assistant" &&
        entry.message.content.some(part => part.type === "toolCall" && part.id === providerId && part.name === tool.name));
      if (source?.type !== "message") throw new Error("Invalid source");
      return bridge.tool(providerId, source.id, snapshot());
    },
  }));
  const inputBudget = modelInputBudget(config.contextWindow, config.maxOutputTokens);
  const settings = SettingsManager.inMemory({ defaultTools: [], cacheWarming: "off", defaultProjectTrust: "always", compaction: { enabled: false, reserveTokens: config.contextWindow - inputBudget, keepRecentTokens: Math.min(20_000, Math.floor(inputBudget / 3)) }, retry: { enabled: false, provider: { maxRetries: 0 } } });
  const loader = new DefaultResourceLoader({
    cwd,
    agentDir,
    settingsManager: settings,
    noExtensions: true,
    noSkills: true,
    noPromptTemplates: true,
    noThemes: true,
    noContextFiles: true,

    systemPrompt: config.systemPrompt,
  });
  await loader.reload();
  session = (await createAgentSession({
    cwd,
    agentDir,
    model,
    modelRuntime: runtime,
    sessionManager: manager,
    settingsManager: settings,
    resourceLoader: loader,
    noTools: "builtin",
    customTools: managed,
    thinkingLevel: config.reasoning ?? "off",
  })).session;
  if (stopped) { session.dispose(); return; }
  for (const input of queued.splice(0)) project(input, true);
  await session.bindExtensions({ mode: "rpc", onError: () => {} });
  session.setActiveToolsByName(config.tools.map(tool => tool.name));
  const refreshExtensionState = () => {
    activeTools = config.tools.map(tool => ({ name: tool.name, description: tool.description, parameters: tool.inputSchema as TSchema }));
    const toolLines: string[] = [];
    const guidelines = new Set<string>();
    for (const tool of config.tools) {
      const snippet = tool.promptSnippet?.trim();
      if (snippet) toolLines.push(`- ${tool.name}: ${snippet}`);
      for (const rule of tool.promptGuidelines ?? []) {
        const cleaned = rule.trim();
        if (cleaned) guidelines.add(cleaned);
      }
    }
    const appended = loader.getAppendSystemPrompt().map((part) => part.trim()).filter(Boolean);
    const sections: string[] = [];
    if (toolLines.length) sections.push(`已启用的 Pi 插件工具（可直接调用，无需经过 broker）：\n${toolLines.join("\n")}`);
    if (guidelines.size) sections.push(`Pi 插件使用规范：\n${[...guidelines].map((rule) => `- ${rule}`).join("\n")}`);
    if (appended.length) sections.push(appended.join("\n\n"));
    extensionPrompt = sections.join("\n\n");
  };
  refreshExtensionState();
  bridge.initialized();

  const extendedBudget = config.reasoning === "max" ? 32768 : config.reasoning === "xhigh" ? 24576 : undefined;
  const originalFetch = globalThis.fetch, endpoint = new URL(config.endpoint);
  let httpFailure: { status: number } | undefined;
  let requestFailure: Error | undefined;
  let onCompactRawFrame: ((frameText: string) => void) | undefined;
  globalThis.fetch = async (input, init) => {
    activeInvoke = undefined;
    requestEstimate = undefined;
    httpFailure = undefined;
    requestFailure = undefined;
    const url = new URL(typeof input === "string" ? input : input instanceof URL ? input.href : input.url);
    let sending = false;
    try {
      if (url.origin !== endpoint.origin || url.username || url.password || !url.pathname.startsWith(endpoint.pathname.replace(/\/$/, "") + "/")) throw new Error("Blocked model network destination");
      if (stopped) throw new Error("Cancelled");
      const permit = await rpc({ type: "request", entries: isMaintain ? undefined : snapshot(), inputs: [...projected], purpose }) as ModelPermit & { credential: string; expiresAt: number };
      activeInvoke = permit.invokeId;
      if (typeof init?.body !== "string") throw new Error("Unsupported model request body");
      const payload = JSON.parse(init.body);
      refreshExtensionState();
      // Preserve the live session's exact stable system prompt and tool declaration order so compaction
      // reuses the conversation's warm prompt cache (~88%+ cache hits). Never inject volatile/ephemeral
      // prompts or private runtime state into compaction requests; tool execution stays disabled.
      config.systemPrompt = permit.systemPrompt;
      if (purpose === 'answer') config.volatilePrompt = permit.volatilePrompt;
      applyRequestPrompt(anthropic ? "anthropic" : "openai", payload, {
        volatilePrompt: purpose === 'answer' ? permit.volatilePrompt : '',
        systemPrompt: withExtensionPrompt(permit.systemPrompt),
      });
      const estimated = tokens(payload);
      requestEstimate = estimated;
      const limits = reductionLimits({ ...config, calibration: taskCalibration });
      const used = Math.ceil(effectiveTokens(estimated, limits));
      const available = Math.floor(config.contextWindow - used - 256);
      const outputKey = !anthropic && payload.max_completion_tokens !== undefined ? 'max_completion_tokens' : 'max_tokens';
      const requested = Number(payload[outputKey] ?? config.maxOutputTokens);
      if (
        available < 256
        || (purpose === 'compact' && (
          used >= limits.ceiling
          || (currentCompactMaxRequestTokens !== undefined && used > currentCompactMaxRequestTokens)
        ))
      ) {
        throw new Error('当前请求超出上下文窗口或批次预算，原文已保留');
      }
      payload[outputKey] = Math.min(requested, available);
      const body = JSON.stringify(payload);
      sending = true;
      if (purpose === 'answer') {
        answerCallStartedAt = performance.now();
        answerFirstValidTextMs = undefined;
        answerEmptyHeartbeats = 0;
      }
      const compactTotalMs = currentCompactTotalMs;
      const fetchSignal = purpose === 'compact'
        ? (init?.signal ? AbortSignal.any([init.signal, AbortSignal.timeout(compactTotalMs)]) : AbortSignal.timeout(compactTotalMs))
        : (init?.signal ? AbortSignal.any([init.signal, AbortSignal.timeout(180_000)]) : AbortSignal.timeout(180_000));
      if (!permit.credential || Date.now() >= permit.expiresAt) throw new Error("Expired permit");
      const headers = new Headers(init.headers);
      headers.delete("authorization");
      headers.delete("x-api-key");
      if (config.authScheme === "x_api_key") headers.set("x-api-key", permit.credential);
      else headers.set("authorization", "Bearer " + permit.credential);
      const requestInit: RequestInit = { ...init, headers, body, redirect: "error", signal: fetchSignal };
      const proxiedAllowedUrl = config.restrictPrivateNetwork
        ? allowedPrivateHostViaProxy(input, config.allowedPrivateModelHosts)
        : undefined;
      const response = config.restrictPrivateNetwork
        ? (proxiedAllowedUrl
            ? await originalFetch(proxiedAllowedUrl, requestInit)
            : await publicFetch(input, requestInit, {
                allowHttp: false,
                ...(config.allowedPrivateModelHosts?.length ? { allowPrivateHosts: config.allowedPrivateModelHosts } : {}),
              }))
        : await originalFetch(input, requestInit);
      if (!response.ok) httpFailure = { status: response.status };
      if (purpose === 'compact' && response.ok && response.body && onCompactRawFrame) {
        const onFrame = onCompactRawFrame;
        const reader = response.body.getReader();
        const decoder = new TextDecoder("utf-8");
        let pendingText = "";
        const flushFrames = (final = false) => {
          const parts = pendingText.split(/\r?\n\r?\n/);
          pendingText = final ? "" : (parts.pop() ?? "");
          for (const frame of parts) {
            if (frame.length > 0) onFrame(frame);
          }
          if (final && parts.length === 0 && pendingText.trim()) onFrame(pendingText);
        };
        const passthrough = new ReadableStream<Uint8Array>({
          async pull(controller) {
            try {
              const { done, value } = await reader.read();
              if (done) {
                pendingText += decoder.decode();
                flushFrames(true);
                controller.close();
                return;
              }
              if (value && value.byteLength > 0) {
                pendingText += decoder.decode(value, { stream: true });
                flushFrames(false);
              }
              controller.enqueue(value);
            } catch (err) {
              controller.error(err);
            }
          },
          async cancel(reason) {
            try { await reader.cancel(reason); } catch { /* ignore */ }
          },
        });
        return new Response(passthrough, {
          status: response.status,
          statusText: response.statusText,
          headers: response.headers,
        });
      }
      return response;
    } catch (error) {
      requestFailure = error instanceof PublicNetGuardError ? error : sending ? modelConnectionError(error, url) : error instanceof Error ? error : new Error("Core 拒绝了模型请求");
      throw error;
    }
  };

  // Prompt-cache-preserving incremental segmented compaction (APEC-style):
  // - Reuses the conversation's exact model, auth, serializer, stable system prompt, tool declaration
  //   order, and unmodified history prefix ONLY when raw fits inside the batch + window budget.
  // - When immutable prior segments [S1..Sk] exist, the model writes ONLY the new segment S_new;
  //   the program preserves S1..Sk byte-for-byte and appends S_new (archiving oldest only over cap).
  // - Tool execution is disabled and any toolCall in the response is rejected.
  streamHandover = async ({ coveredEntries, firstEntry, lastEntry, maintain, emergency, batchBudget, spanOriginalTokens, priorHandoverBody, priorSegments, signal, collapseBeforeRetry }) => {
    const cancelled = () => stopped || !!signal?.aborted;
    const coveredIdList = coveredEntries.map((entry) => entry.id);
    const ctx = await rpc({
      type: "handover_context",
      coveredIds: coveredIdList,
      entries: maintain ? undefined : snapshot(),
      inputs: [...projected],
    }) as HandoverContextReply;
    const coveredIds = new Set(coveredIdList);
    const activePriorSegments = priorSegments ?? [];
    const priorBodiesForCitations = activePriorSegments.length > 0
      ? activePriorSegments.map((s) => s.body).join("\n")
      : priorHandoverBody;
    // Strictly bound allowed citations to covered entries + genuine historical boundaries <= lastEntry;
    // never allow uncovered tail entries or fabricated entry IDs.
    const allowedPriorIds = collectAllowedHandoverCitationIds({
      branch: manager.getBranch(),
      coveredIds,
      lastEntryId: lastEntry,
      priorHandoverBody: priorBodiesForCitations,
      anchorFirstId: bridge.boundary(firstEntry) ? firstEntry : undefined,
    });
    // When prior segments come from the currently active `compaction` entry (`entries[0]`), keep
    // that exact compactionSummary in `messages[0]` before `coveredItems` so the compaction call
    // itself shares the live conversation's warm prompt-cache prefix byte-for-byte without
    // duplicating the prior summary text inside the trailing instruction.
    const projectionEntries = manager.buildSessionProjection().entries;
    const leadingCompactionProjection = projectionEntries[0]?.sourceEntry.type === "compaction"
      ? projectionEntries[0]
      : undefined;
    const activePriorInPrefix = Boolean(
      activePriorSegments.length > 0
      && leadingCompactionProjection
      && !priorHandoverBody,
    );
    const activePrefixMessages = activePriorInPrefix
      ? leadingCompactionProjection!.messages.filter((m) => m.role !== "system")
      : [];
    const userInstruction = formatHandoverRequest({
      workingNote: ctx.workingNote,
      jobReports: ctx.jobReports,
      entryIndex: ctx.entryIndex,
      priorHandoverBody: activePriorSegments.length > 0 ? undefined : priorHandoverBody,
      priorSegments: activePriorSegments,
      priorSegmentsInPrefix: activePriorInPrefix,
    });
    const limits = reductionLimits({ ...config, calibration: taskCalibration });
    const fixedOverheadTokens = tokens([systemMessage(withExtensionPrompt(config.systemPrompt))])
      + tokens(activeTools)
      + CONTEXT_OVERHEAD
      + tokens(activePrefixMessages);
    const priorSummaryTokens = activePriorSegments.length > 0
      ? activePriorSegments.reduce((sum, seg) => sum + seg.summaryTokens, 0)
      : (priorHandoverBody ? tokens(priorHandoverBody) : 0);
    const payloadBudget = computeCompactionPayloadBudget({
      contextWindow: config.contextWindow,
      maxOutputTokens: config.maxOutputTokens,
      limits,
      batchBudget,
      fixedOverheadTokens,
      instructionTokens: tokens(userInstruction),
      priorSummaryTokens: activePriorSegments.length > 0 ? 0 : priorSummaryTokens,
    });
    const getCoveredItems = () => manager.buildSessionProjection().entries.filter(
      (item) => item.sourceEntry.type !== "compaction" && coveredIds.has(item.sourceEntry.id),
    );
    const buildLlmMessages = (prefixMessages: readonly { role: string }[]) =>
      convertToLlm([
        ...activePrefixMessages,
        ...prefixMessages.filter((message) => message.role !== "system"),
        { role: "user", content: userInstruction, timestamp: Date.now() },
      ] as never);

    let coveredItems = getCoveredItems();
    const deltaOriginalTokens = tokens(coveredItems.flatMap((item) => item.messages).filter((message) => message.role !== "system"));
    const priorOriginalTokens = activePriorSegments.reduce((sum, seg) => sum + seg.originalTokens, 0);
    // Unified original_tokens across TS and Rust: cumulative raw tokens of `[firstEntry .. lastEntry]`.
    const effectiveSpanOriginalTokens = Math.max(
      spanOriginalTokens ?? deltaOriginalTokens,
      priorOriginalTokens + deltaOriginalTokens,
      deltaOriginalTokens + priorSummaryTokens,
    );

    let fitted = fitCompactionPrefixToBudget({
      coveredItems,
      payloadBudget,
      limits,
      contextWindow: config.contextWindow,
    });
    if ((!fitted.fitsBatch || !fitted.fitsWindow) && collapseBeforeRetry) {
      await collapseBeforeRetry();
      coveredItems = getCoveredItems();
      fitted = fitCompactionPrefixToBudget({
        coveredItems,
        payloadBudget,
        limits,
        contextWindow: config.contextWindow,
      });
    }
    const llmMessages = buildLlmMessages(fitted.messages);
    const actualRaw = fixedOverheadTokens + tokens(llmMessages);
    const actualUsed = Math.ceil(effectiveTokens(actualRaw, limits));
    const actualAvailable = Math.floor(config.contextWindow - actualUsed - 256);
    const fitsAny = actualUsed < limits.ceiling && actualAvailable >= 256;

    if (!fitsAny) {
      const err = new Error("待整理对话超出模型窗口或批次预算，无法生成交接说明");
      if (!cancelled()) {
        try {
          await rpc({
            type: "compact",
            compactMode: "record_failure",
            firstEntry,
            lastEntry,
            checkpointId: config.compactionState?.lastCheckpointId,
            strategy: "incremental",
            batchScalePct: batchBudget.scalePct,
            text: "context_overflow",
          });
        } catch { /* best-effort */ }
      }
      throw err;
    }

    const maxTokens = Math.max(256, Math.min(config.maxOutputTokens, batchBudget.outputMax, actualAvailable));
    const totalTimeoutMs = emergency
      ? Math.min(HANDOVER_EMERGENCY_TIMEOUT_MS, config.handoverTotalTimeoutMs ?? HANDOVER_EMERGENCY_TIMEOUT_MS)
      : (config.handoverTotalTimeoutMs ?? backgroundHandoverTimeoutMs(
          maintain ? config.compactionState?.cooldown?.attempts : 0,
          config.compactionState?.cooldown?.lastErrorClass,
        ));
    const firstTextTimeoutMs = emergency
      ? Math.min(HANDOVER_EMERGENCY_FIRST_TEXT_TIMEOUT_MS, totalTimeoutMs)
      : Math.min(HANDOVER_BG_FIRST_TEXT_TIMEOUT_MS, totalTimeoutMs);
    const idleTimeoutMs = Math.min(config.handoverIdleTimeoutMs ?? HANDOVER_IDLE_TIMEOUT_MS, totalTimeoutMs);
    currentCompactTotalMs = totalTimeoutMs;
    // Allow modest JSON envelope overhead above pre-serialized estimate while still enforcing batch cap.
    currentCompactMaxRequestTokens = Math.min(
      limits.ceiling - 1,
      Math.max(payloadBudget.maxRequestTokens, actualUsed) + 1024,
    );

    const timeoutController = new AbortController();
    let firstTextTimer: NodeJS.Timeout | undefined;
    let idleTimer: NodeJS.Timeout | undefined;
    let totalTimer: NodeJS.Timeout | undefined;
    let timeoutReason: string | undefined;
    let stage: NonNullable<WorkerEvent["compactTrace"]>["stage"] = "stream";
    let streamMs: number | undefined;
    let hasBodyText = false;
    let compactFirstValidTextMs: number | undefined;
    let emptyHeartbeatCount = 0;

    // Semantic idle timer: reset ONLY by actual semantic text/thinking progress, never empty HTTP heartbeats.
    const armIdle = () => {
      if (timeoutController.signal.aborted) return;
      clearTimeout(idleTimer);
      idleTimer = setTimeout(() => {
        if (timeoutController.signal.aborted) return;
        stage = "idle_timeout";
        timeoutReason = `交接说明超过 ${Math.max(1, Math.round(idleTimeoutMs / 1000))} 秒无有效输出`;
        timeoutController.abort(new Error(timeoutReason));
      }, idleTimeoutMs);
      idleTimer.unref?.();
    };
    firstTextTimer = setTimeout(() => {
      if (hasBodyText || timeoutController.signal.aborted) return;
      stage = "first_text_timeout";
      timeoutReason = `交接说明超过 ${Math.max(1, Math.round(firstTextTimeoutMs / 1000))} 秒未输出首个有效正文`;
      timeoutController.abort(new Error(timeoutReason));
    }, firstTextTimeoutMs);
    firstTextTimer.unref?.();
    totalTimer = setTimeout(() => {
      if (timeoutController.signal.aborted) return;
      stage = "total_timeout";
      timeoutReason = `交接说明超过总时限（${Math.max(1, Math.round(totalTimeoutMs / 1000))} 秒）`;
      timeoutController.abort(new Error(timeoutReason));
    }, totalTimeoutMs);
    totalTimer.unref?.();
    const combinedSignal = signal ? AbortSignal.any([signal, timeoutController.signal]) : timeoutController.signal;

    const reasoning = handoverReasoning(anthropic ? "anthropic" : "openai", config.reasoning, maintain, emergency);
    const preserveAnthropicThinking = anthropic && !emergency;
    purpose = "compact";
    activeInvoke = undefined;
    const startedMs = Date.now();
    const monoStart = performance.now();
    let receipt: WorkerEvent = { type: "snapshot", purpose: "compact", modelStatus: "failed", inputTokens: 0, outputTokens: 0 };
    try {
      onCompactRawFrame = (frameText: string) => {
        if (classifyRawStreamChunk(frameText) === "empty_heartbeat") {
          emptyHeartbeatCount++;
        }
      };
      armIdle();
      const stream = runtime.streamSimple(
        model,
        {
          systemPrompt: withExtensionPrompt(config.systemPrompt),
          messages: llmMessages,
          tools: activeTools,
        },
        {
          signal: combinedSignal,
          maxTokens,
          maxRetries: 0,
          fetch: globalThis.fetch,
          reasoning,
          ...(anthropic && {
            cacheRetention: "long" as const,
            ...(preserveAnthropicThinking && extendedBudget ? { thinkingBudgets: { high: extendedBudget } } : {}),
          }),
        },
      );
      for await (const ev of stream) {
        if (ev.type === "text_delta") {
          if (isValidBodyTextDelta(ev.delta)) {
            if (!hasBodyText) {
              hasBodyText = true;
              compactFirstValidTextMs = Math.max(0, Math.round(performance.now() - monoStart));
              clearTimeout(firstTextTimer);
              firstTextTimer = undefined;
            }
            armIdle();
          } else {
            emptyHeartbeatCount++;
          }
        } else if (ev.type === "thinking_delta" && isValidBodyTextDelta(ev.delta)) {
          armIdle();
        }
      }
      const result = await stream.result();
      streamMs = Math.max(0, Math.round(performance.now() - monoStart));
      if (!timeoutReason) stage = "finish";
      const usage = result.usage;
      const inputTokens = usage.input + usage.cacheRead + usage.cacheWrite;
      const outputTokens = usage.output;
      const cacheRead = usage.cacheRead;
      const cacheWrite = usage.cacheWrite;
      const durationMs = Math.max(0, Date.now() - startedMs);
      receipt = {
        ...receipt,
        inputTokens,
        outputTokens,
        cacheRead,
        cacheWrite,
        estimatedTokens: requestEstimate,
        firstValidTextMs: compactFirstValidTextMs,
        emptyHeartbeatCount,
      };
      if (cancelled()) {
        receipt.modelStatus = "cancelled";
        throw new Error("压缩已取消");
      }
      if (!activeInvoke) throw new Error("模型请求回执缺失");
      if (timeoutReason) throw new Error(timeoutReason);
      if (result.stopReason === "length") throw new Error("交接说明输出被截断");
      if (result.stopReason !== "stop") throw new Error(result.errorMessage ?? "交接说明生成未完整结束");
      if (result.content.some((part) => part.type === "toolCall")) throw new Error("交接说明包含工具调用");
      const rawSegmentText = unwrapCodeFence(result.content.flatMap((part) => part.type === "text" ? [part.text] : []).join(""));
      // Validate ONLY the newly generated segment body against the new covered turns.
      stage = "segment";
      const segmentValidation = validateHandoverSummary({
        text: rawSegmentText,
        coveredIds,
        allowedPriorIds,
        originalTokens: deltaOriginalTokens,
        spanOriginalTokens: activePriorSegments.length > 0 ? deltaOriginalTokens : effectiveSpanOriginalTokens,
        priorSummaryTokens: activePriorSegments.length > 0 ? 0 : priorSummaryTokens,
      });
      if (!segmentValidation.valid) throw new Error(segmentValidation.reason ?? "段落档案无效");
      // Programmatically append S_new onto immutable [S1..Sk] without touching earlier segments.
      const allBranch = snapshot();
      const firstNonCompaction = coveredEntries.find((entry) => entry.type !== "compaction");
      const segFirstEntry = firstNonCompaction?.id ?? firstEntry;
      stage = "merge";
      const assembled = appendStableSegment(
        activePriorSegments,
        {
          firstEntry: segFirstEntry,
          lastEntry,
          startedAt: entryTimestamp(allBranch, segFirstEntry),
          endedAt: entryTimestamp(allBranch, lastEntry),
          originalTokens: deltaOriginalTokens,
          body: rawSegmentText,
        },
        { contextWindow: config.contextWindow },
      );
      stage = "coverage";
      const chainCheck = validateSegmentChainCoverage(assembled.segments, manager.getBranch(), {
        resolveAnchor: (id) => bridge.boundary(id),
      });
      if (!chainCheck.valid) throw new Error(chainCheck.reason ?? "分段范围校验失败");
      stage = "reduction";
      const combinedTokens = tokens(assembled.summary);
      if (effectiveSpanOriginalTokens > 0 && combinedTokens >= effectiveSpanOriginalTokens) {
        throw new Error("摘要未缩小");
      }
      receipt.modelStatus = "succeeded";
      return {
        text: assembled.summary,
        segments: assembled.segments,
        invokeId: activeInvoke,
        notesSnapshot: ctx.notesSnapshot,
        gatheredAt: ctx.gatheredAt,
        originalTokens: effectiveSpanOriginalTokens,
        savedTokens: Math.max(0, effectiveSpanOriginalTokens - combinedTokens),
        durationMs,
        inputTokens,
        outputTokens,
        cacheRead,
        cacheWrite,
        batchScalePct: batchBudget.scalePct,
      };
    } catch (error) {
      if (cancelled()) {
        receipt.modelStatus = "cancelled";
        throw error;
      }
      const failure = timeoutReason ? new Error(timeoutReason) : (requestFailure ?? (error instanceof Error ? error : new Error(String(error))));
      try {
        await rpc({
          type: "compact",
          compactMode: "record_failure",
          firstEntry,
          lastEntry,
          checkpointId: config.compactionState?.lastCheckpointId,
          strategy: "incremental",
          batchScalePct: batchBudget.scalePct,
          text: reason(failure, httpFailure?.status),
          compactTrace: {
            stage, limitMs: totalTimeoutMs,
            elapsedMs: Math.max(0, Math.round(performance.now() - monoStart)),
            ...(streamMs !== undefined ? { streamMs } : {}),
            ...(compactFirstValidTextMs !== undefined ? { firstTextMs: compactFirstValidTextMs } : {}),
          },
        });
      } catch { /* best-effort failure recording */ }
      throw failure;
    } finally {
      onCompactRawFrame = undefined;
      currentCompactMaxRequestTokens = undefined;
      clearTimeout(firstTextTimer);
      clearTimeout(idleTimer);
      clearTimeout(totalTimer);
      const invokeId = activeInvoke;
      purpose = "answer";
      activeInvoke = undefined;
      requestEstimate = undefined;
      requestFailure = undefined;
      httpFailure = undefined;
      if (invokeId && !stopped) {
        try { await rpc({ ...receipt, invokeId }); } catch { /* best-effort receipt */ }
      }
    }
  };

  if (isMaintain) {
    maintenance = new AbortController();
    try {
      const state = await reduceContext(maintenance.signal, true);
      await rpc({
        type: "done",
        entries: config.maintainReason === "prepare" ? undefined : snapshot(),
        inputs: [],
        text: "",
        maintenanceOutcome: state.maintenanceOutcome,
      });
    } finally {
      globalThis.fetch = originalFetch;
      session.dispose();
    }
    return;
  }

  const transform = session.agent.transformContext;
  session.agent.transformContext = async (_messages, signal) => {
    refreshExtensionState();
    const localOnly = retryLocalOnly;
    retryLocalOnly = false;
    const prepStart = performance.now();
    const state = await reduceContext(signal, false, localOnly);
    lastContextPrepMs = Math.max(0, Math.round(performance.now() - prepStart));
    lastContextEstimate = Math.max(0, Math.round(state.level()));
    if (state.unfit()) {
      const wan = (value: number) => `${(value / 10_000).toFixed(1)} 万`;
      const detail = state.trusted || state.level() >= state.hard ? `约 ${wan(state.level())} Token，上限 ${wan(state.hard)}` : `约 ${wan(state.count())} Token，已到模型窗口 ${wan(state.window)}的九成`;
      const live = new Set(contextEntries().map(entry => entry.id));
      const failure = [...failedHere].findLast(([target]) => live.has(targetStart(target)));
      if (failure) {
        const detailReason = failure[1] ? `（${failure[1]}）` : '';
        throw new Error(`上下文应急压缩失败${detailReason}，预估输入仍超限（${detail}）。原文已保留，请稍后重试或新开话题。`);
      }
      throw new Error(`资料太多，超过了模型一次能读的量（${detail}）。原文已保留，可分段读取或换用窗口更大的模型。`);
    }
    return transform ? transform(state.messages, signal) : state.messages;
  };
  if (anthropic) {
    const stream = session.agent.streamFunction;
    session.agent.streamFunction = (requestModel, context, options) => stream(requestModel, context, {
      ...options, cacheRetention: "long",
      ...(extendedBudget && { thinkingBudgets: { ...options?.thinkingBudgets, high: extendedBudget } }),
    });
  }
  let streamedLength = 0;
  let finalStart = 0;
  let startsParagraph = false;
  session.subscribe((event) => {
    if (event.type === "message_start" && event.message.role === "assistant") finalStart = streamedLength;
    if (event.type === "message_update" && event.assistantMessageEvent.type === "text_delta") {
      const delta = event.assistantMessageEvent.delta;
      if (delta) {
        if (isValidBodyTextDelta(delta)) {
          if (answerFirstValidTextMs === undefined && answerCallStartedAt !== undefined) {
            answerFirstValidTextMs = Math.max(0, Math.round(performance.now() - answerCallStartedAt));
          }
        } else {
          answerEmptyHeartbeats++;
        }
        const text = startsParagraph ? "\n\n" + delta : delta;
        send({ type: "delta", text });
        streamedLength += text.length;
        startsParagraph = false;
      } else {
        answerEmptyHeartbeats++;
      }
    }
    if (event.type === "message_end" && event.message.role === "assistant") {
      startsParagraph = streamedLength > 0;
      const usage = event.message.usage;
      const inputTokens = usage.input + usage.cacheRead + usage.cacheWrite;
      const overflow = isContextOverflow(event.message, config.contextWindow, httpFailure?.status);
      const succeeded = event.message.stopReason !== 'error' && event.message.stopReason !== 'aborted' && !overflow;
      if (succeeded) {
        if (requestEstimate !== undefined && requestEstimate >= CALIBRATION.minEstimate && Number.isFinite(inputTokens) && inputTokens > 0) {
          taskCalibration = Math.max(taskCalibration, Math.min(CALIBRATION.max, inputTokens / requestEstimate));
        }
        // Update live in-process cache telemetry ONLY from verified succeeded answers with known input > 0.
        if (Number.isFinite(inputTokens) && inputTokens > 0) {
          const readRatio = Math.max(0, Math.min(1, event.message.usage.cacheRead / inputTokens));
          const prev = liveCacheTelemetry;
          const prevCount = prev && !prev.modelOrRouteChanged ? Math.min(4, prev.knownSamples) : 0;
          const prevAvg = prevCount > 0 && typeof prev?.avgCacheReadRatio === "number" ? prev.avgCacheReadRatio : 0;
          const knownSamples = prevCount + 1;
          liveCacheTelemetry = {
            model: config.model,
            connectionId: prev?.connectionId,
            knownSamples,
            cacheHitSamples: (prev && !prev.modelOrRouteChanged ? Math.min(4, prev.cacheHitSamples) : 0) + (event.message.usage.cacheRead > 0 ? 1 : 0),
            avgCacheReadRatio: (prevAvg * prevCount + readRatio) / knownSamples,
            lastCacheReadTokens: event.message.usage.cacheRead,
            lastInputTokens: inputTokens,
            lastAnswerAt: Date.now(),
            modelOrRouteChanged: false,
          };
        }
      }
      send({
        type: "snapshot",
        invokeId: activeInvoke,
        inputTokens,
        estimatedTokens: requestEstimate,
        cacheRead: event.message.usage.cacheRead,
        cacheWrite: event.message.usage.cacheWrite,
        outputTokens: event.message.usage.output,
        firstValidTextMs: answerFirstValidTextMs,
        contextPrepMs: lastContextPrepMs,
        emptyHeartbeatCount: answerEmptyHeartbeats,
        modelStatus: event.message.stopReason === "error" || overflow ? "failed" : event.message.stopReason === "aborted" ? "cancelled" : "succeeded",
      });
      activeInvoke = undefined;
    }
  });

  let overflowRetried = false;
  try {
    for (;;) {
      await session.agent.continue();
      const last = manager.buildSessionContext().messages.at(-1);
      if (last?.role === "assistant" && last.stopReason === "stop") {
        const result = last.content.filter((p) => p.type === "text").map((p) => p.text).join("\n");
        const inputs = manager.getBranch().filter((e) => e.type === "custom_message" && e.customType === "nex.input").map((e) => (e as { details?: { inputId?: string } }).details?.inputId).filter((x): x is string => typeof x === "string");

        await rpc({
          type: "done",
          entries: snapshot(),
          inputs,
          text: result,
          progressLength: finalStart,
          contextEstimate: lastContextEstimate,
          contextWindow: config.contextWindow,
          ...(lastPreparedDeferredReason ? { preparedDeferredReason: lastPreparedDeferredReason } : {}),
        });
        break;
      }
      const overflow = !requestFailure && last?.role === "assistant" && isContextOverflow(last, config.contextWindow, httpFailure?.status);
      if (overflow && !overflowRetried && !stopped && streamedLength === finalStart) {
        const failedEntry = manager.getBranch().findLast((entry) => entry.type === "message" && entry.message === last)
          ?? manager.getBranch().findLast((entry) => entry.type === "message" && entry.message.role === "assistant" && entry.message.stopReason !== "stop");
        if (failedEntry) {
          overflowRetried = true;
          if (requestEstimate !== undefined && requestEstimate > 0) {
            taskCalibration = Math.max(taskCalibration, config.contextWindow / requestEstimate);
          }
          manager.appendContextEdit(failedEntry.id, null);
          await rpc({ type: "snapshot", entries: snapshot() });
          session.agent.state.messages = manager.buildSessionProjection().messages;
          retryLocalOnly = true;
          continue;
        }
      }
      if (overflow) throw new ModelFailure("context_overflow");
      if (last?.role === "assistant" && last.stopReason === "length") throw new ModelFailure("truncated");
      throw new ModelFailure(reason(requestFailure ?? new Error(last?.role === "assistant" ? last.errorMessage : ""), httpFailure?.status));
    }
  } catch (error) { throw requestFailure ?? error; }
  finally { globalThis.fetch = originalFetch; session.dispose(); }
}
