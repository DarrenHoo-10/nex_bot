import { SERVICE_BUSY } from "../../shared/public-errors.ts";
import { mkdirSync, writeFileSync } from "node:fs";
import path from "node:path";
import { randomUUID } from "node:crypto";
import { convertToLlm, createAgentSession, DefaultResourceLoader, defineTool, ModelRuntime, SessionManager, SettingsManager, type AgentSession, type FileEntry } from "@earendil-works/pi-coding-agent";
import type { HandoverContextReply, ModelPermit, PreparedHandoverBrief, RuntimeInput, WorkerConfig, WorkerEvent, WorkerReply } from "./contracts.ts";
import { compactionFailureReason, modelConnectionError } from "./model-errors.ts";
import { modelInputBudget } from "./model-limits.ts";
import { brokerDescription, brokerParameters } from "./broker-tool.ts";
import { Check, Errors } from "typebox/value";
import type { TSchema } from "typebox";
import { toolFields } from "./tool-fields.ts";
import { isImagePart, tokens } from './token-estimate.ts';
import { CALIBRATION } from './calibration.ts';
import {
  COLLAPSE_TOKENS,
  CONTEXT_OVERHEAD,
  calibrationTrusted,
  collapseCandidates,
  collapseToolResult,
  contextPressure,
  dropStaleSystemEntries,
  editedTargets,
  effectiveTokens,
  entryPage,
  entryText,
  episodeStart,
  foldBlocked,
  foldable,
  handoverKeepCut,
  historySource,
  hygieneScope,
  imageCandidates,
  imageMarkers,
  isTurnStart,
  rangeTarget,
  reductionLimits,
  systemMessage,
  systemPromptText,
  tailBudgetFor,
  tailCut,
  targetStart,
} from './context-tools.ts';
import {
  HANDOVER_BACKGROUND_TIMEOUT_MS,
  HANDOVER_FOREGROUND_EXTENDED_TIMEOUT_MS,
  HANDOVER_FOREGROUND_TIMEOUT_MS,
  HANDOVER_IDLE_TIMEOUT_MS,
  HANDOVER_PREPARE_NEW_TOKENS,
  HANDOVER_SWAP_LONG_GAP_MS,
  HANDOVER_SWAP_MIN_SAVING_TOKENS,
  HANDOVER_SWAP_SHORT_GAP_MS,
  formatHandoverRequest,
  handoverMinOutputReserve,
  handoverReasoning,
  unwrapCodeFence,
} from './handover-format.ts';
import { applyRequestPrompt } from './request-prompt.ts';
import { isContextOverflow, localContext, protectedResults } from './context-relief.ts';
import { openAiBase } from '../../shared/model-catalog.mjs';
import { publicFetch, PublicNetGuardError } from './net-guard.ts';
import { createBuiltinPiExtensions, isBridgedExtensionTool, resolveBridgedExtensionTool, type NexBotCoreToolBridge } from './pi-extensions/index.ts';

let session: AgentSession | undefined;
let extraToolDeclarations: Array<{ name: string; description: string; parameters: TSchema }> = [];
let activeTools: Array<{ name: string; description: string; parameters: TSchema }> = [];
let extensionPrompt = "";
const replies = new Map<string, { resolve: (value: unknown) => void; reject: (reason: Error) => void }>();
const projected = new Set<string>();
let activeInvoke: string | undefined;
// Estimate of the payload most recently sent; reported with its receipt so Core can calibrate.
let requestEstimate: number | undefined;
let purpose: "answer" | "compact" = "answer";
let config: WorkerConfig;
let manager: SessionManager;
// Effective calibration ratio for this worker; only moves upward conservatively from receipts or overflow.
let taskCalibration = 1;
let retryLocalOnly = false;
let started = false;
// Turn-start swap/new-topic check runs once at the first model boundary of a task.
let turnStartChecked = false;
// Set while a background maintenance run is running; a stop request aborts it.
let maintenance: AbortController | undefined;
// Set by a stop request or a disconnect: pending Core replies are rejected, which must not read as a failed summary.
let stopped = false;
type ActivatedHandover = { summary: string; checkpoint: string; episode?: string };
type WrittenHandover = {
  text: string;
  invokeId: string;
  notesSnapshot: Record<string, number>;
  gatheredAt: number;
  originalTokens: number;
  durationMs: number;
  inputTokens: number;
  outputTokens: number;
  cacheRead: number;
  cacheWrite: number;
};
type StreamHandoverFn = (params: {
  coveredEntries: FileEntry[];
  firstEntry: string;
  lastEntry: string;
  maintain: boolean;
  signal?: AbortSignal;
  collapseBeforeRetry?: () => Promise<void>;
}) => Promise<WrittenHandover>;
let streamHandover: StreamHandoverFn | undefined;
// Reduction targets Core is backing off from: skipped in the background; a foreground fold can retry once.
let retryable = new Set<string>();
// Remember failed targets across tool continuations, including the safe reason for the user.
const failedHere = new Map<string, string>();
let compressionOffline = false;
function recordFailure(target: string, error: unknown) {
  const reason = compactionFailureReason(error);
  failedHere.set(target, reason);
  // After a hard provider outage, don't spend the turn repeating the same outage per tool.
  if (/HTTP (?:429|5\d\d)|连接异常|服务超时/.test(reason)) compressionOffline = true;
}
function send(event: WorkerEvent) { process.send?.(event); }
function snapshot(): FileEntry[] {
  const header = manager.getHeader();
  if (!header) throw new Error("Session header missing");
  return [header, ...manager.getEntries()];
}
function rpc(event: WorkerEvent): Promise<unknown> {
  return new Promise((resolve, reject) => {
    const requestId = randomUUID();
    replies.set(requestId, { resolve, reject });
    send({ ...event, requestId });
  });
}
function project(input: RuntimeInput, steering: boolean) {
  if (projected.has(input.id)) return;
  projected.add(input.id);
  const entry = manager.getBranch().find((e) => e.type === "custom_message" && e.customType === "nex.input" && (e.details as { inputId?: string } | undefined)?.inputId === input.id);
  if (entry?.type === "custom_message") {
    if (entry.content !== input.text || (entry.details as { hash: string }).hash !== input.hash) throw new Error("Input identity conflict");
    return;
  }
  const details = { inputId: input.id, hash: input.hash, seq: input.seq };
  if (steering && session) session.agent.steer({ role: "custom", customType: "nex.input", content: input.text, display: false, details, timestamp: Date.now() });
  else manager.appendCustomMessageEntry("nex.input", input.text, false, details);
}
async function execute(
  providerId: string,
  entryId: string,
  args: Record<string, unknown>,
  toolName?: string,
  rawArgs?: Record<string, unknown>,
) {
  return rpc({
    type: "tool",
    providerId,
    entryId,
    ...(toolName ? { toolName } : {}),
    ...(rawArgs ? { rawArgs } : {}),
    args,
    entries: snapshot(),
    inputs: [...projected],
  });
}
function toolContent(result: unknown): Array<{ type: "text"; text: string } | { type: "image"; data: string; mimeType: string }> {
  const value = result && typeof result === "object" ? result as { images?: { type: "image"; data: string; mimeType: string }[] } : {};
  const { images, ...metadata } = value;
  return [{ type: "text", text: JSON.stringify(images ? metadata : result) }, ...(images ?? []).filter((image) => ["image/png", "image/jpeg", "image/webp"].includes(image.mimeType) && typeof image.data === "string").map((image) => ({ type: "image" as const, data: image.data, mimeType: image.mimeType }))];
}
function serializeExtensionResult(result: unknown, isError: boolean): Record<string, unknown> {
  if (result && typeof result === "object" && Array.isArray((result as { content?: unknown }).content)) {
    const parts = (result as { content: Array<{ type?: string; text?: string }> }).content;
    const text = parts.filter((part) => part?.type === "text" && typeof part.text === "string").map((part) => part.text!).join("\n").trim();
    const details = (result as { details?: unknown }).details;
    return {
      ...(text ? { [isError ? "error" : "text"]: text } : {}),
      ...(details !== undefined ? { details } : {}),
      ...(isError ? { isError: true } : {}),
    };
  }
  if (typeof result === "string") return isError ? { error: result, isError: true } : { text: result };
  if (result && typeof result === "object") return { ...(result as Record<string, unknown>), ...(isError ? { isError: true } : {}) };
  return { result: result ?? null, ...(isError ? { isError: true } : {}) };
}
function withExtensionPrompt(basePrompt: string): string {
  return extensionPrompt ? `${basePrompt}\n\n${extensionPrompt}` : basePrompt;
}
function entryTimestamp(all: readonly FileEntry[], entryId: string): number {
  const found = all.find((entry) => entry.type !== "session" && entry.id === entryId);
  const parsed = found && found.type !== "session" ? Date.parse(found.timestamp) : NaN;
  return Number.isFinite(parsed) ? parsed : Date.now();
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
    return [systemMessage(withExtensionPrompt(config.systemPrompt), extraToolDeclarations), ...input.filter(message => message.role !== 'system')];
  };
  messages = clean(messages);
  const overhead = CONTEXT_OVERHEAD;
  const extraToolTokens = tokens(extraToolDeclarations);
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
  const pageOversized = async () => {
    const fixed = overhead + promptTokens + tokens(brokerParameters) + tokens(brokerDescription) + extraToolTokens;
    const resultBudget = hard - effectiveTokens(fixed, limits) - 4096;
    let paged = false;
    for (const { sourceEntry, messages: projectedMessages } of manager.buildSessionProjection().entries) {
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
    const rebuilt = [systemMessage(withExtensionPrompt(config.systemPrompt), extraToolDeclarations), summaryMessage, ...keptMessages];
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
    const branch = manager.getBranch();
    const firstBranchIdx = branch.findIndex((entry) => entry.id === prepared.firstEntry);
    const lastBranchIdx = branch.findIndex((entry) => entry.id === prepared.lastEntry);
    const lastContextIdx = currentEntries.findIndex((entry) => entry.id === prepared.lastEntry);
    if (firstBranchIdx < 0 || lastBranchIdx < 0 || firstBranchIdx > lastBranchIdx || lastContextIdx < 0 || lastContextIdx >= current) {
      await discardPrepared();
      return undefined;
    }
    return prepared;
  };
  const activatePrepared = async (prepared: PreparedHandoverBrief, currentEntries: FileEntry[], keepIndex: number, isEpisodeBoundary: boolean): Promise<boolean> => {
    const keepEntry = currentEntries[keepIndex];
    if (!keepEntry) return false;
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
        entries: snapshot(),
        inputs: [...projected],
      }) as ActivatedHandover;
      if (cancelled()) throw new Error('压缩已取消');
      manager.appendCompaction(result.summary, keepEntry.id, count(), {
        checkpoint: result.checkpoint,
        sourceFirst: prepared.firstEntry,
        sourceLast: prepared.lastEntry,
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

  let folded = false;
  const writeAndActivateHandover = async (
    currentEntries: FileEntry[],
    coveredEnd: number,
    keepIndex: number,
    isEpisodeBoundary: boolean,
    respectBackoff: boolean,
  ): Promise<boolean> => {
    if (!streamHandover || compressionOffline) return false;
    const covered = currentEntries.slice(0, coveredEnd);
    const keepEntry = currentEntries[keepIndex];
    const proj = projectionOf();
    if (!keepEntry || !covered.length || !foldable(covered, proj)) return false;
    if (!maintain) {
      const foldingEntries = currentEntries.slice(0, keepIndex).filter(
        (entry) => entry.type !== 'compaction' && !(entry.type === 'message' && entry.message.role === 'system'),
      );
      const foldingCalibrated = tokens(foldingEntries.flatMap((entry) => proj.get(entry.id) ?? [])) * calibration;
      if (foldingCalibrated < HANDOVER_PREPARE_NEW_TOKENS) return false;
    }
    const all = snapshot();
    const lastEntry = covered.at(-1)!.id;
    const firstEntry = episodeStart(all, covered[0], lastEntry);
    const target = rangeTarget(firstEntry, lastEntry);
    const blockedSet = respectBackoff ? new Set([...retryable, ...failedHere.keys()]) : new Set(failedHere.keys());
    const source = historySource(covered, proj);
    if (blockedSet.has(target) || foldBlocked(source, blockedSet)) return false;
    const startedAt = entryTimestamp(all, firstEntry);
    const endedAt = entryTimestamp(all, lastEntry);
    try {
      const written = await streamHandover({
        coveredEntries: covered,
        firstEntry,
        lastEntry,
        maintain,
        signal,
        collapseBeforeRetry: async () => {
          await pageOversized();
          await collapseOlder();
          if (!maintain) await trimCurrentTurn();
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
        ...(result.episode ? { episode: result.episode } : {}),
      });
      config.preparedHandover = undefined;
      failedHere.delete(target);
      folded = true;
      await save();
      return true;
    } catch (error) {
      if (cancelled()) throw error;
      recordFailure(target, error);
      return false;
    }
  };

  const prepareHandoverBackground = async () => {
    if (!streamHandover) return;
    const currentEntries = manager.buildContextEntries();
    const proj = projectionOf();
    if (!currentEntries.length || !foldable(currentEntries, proj)) return;
    const all = snapshot();
    const lastEntry = currentEntries.at(-1)!.id;
    const firstEntry = episodeStart(all, currentEntries[0], lastEntry);
    const target = rangeTarget(firstEntry, lastEntry);
    const blockedSet = new Set([...retryable, ...failedHere.keys()]);
    const source = historySource(currentEntries, proj);
    if (blockedSet.has(target) || foldBlocked(source, blockedSet)) return;
    const startedAt = entryTimestamp(all, firstEntry);
    const endedAt = entryTimestamp(all, lastEntry);
    try {
      const written = await streamHandover({
        coveredEntries: currentEntries,
        firstEntry,
        lastEntry,
        maintain: true,
        signal,
      });
      if (cancelled()) throw new Error('压缩已取消');
      await rpc({
        type: 'compact',
        compactMode: 'prepare',
        firstEntry,
        lastEntry,
        startedAt,
        endedAt,
        gatheredAt: written.gatheredAt,
        originalTokens: written.originalTokens,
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
    } catch (error) {
      if (cancelled()) throw error;
      recordFailure(target, error);
    }
  };

  // Turn-start swap / explicit new topic (before the first model request of the task).
  if (!turnStartChecked && !maintain && !localOnly) {
    turnStartChecked = true;
    if (config.openingGap) {
      const opening = manager.getBranch().find(
        (entry) => entry.type === 'custom_message' && entry.customType === 'nex.input' && (entry.details as { inputId?: string } | undefined)?.inputId === config.openingGap!.inputId,
      );
      if (opening) {
        const entries = manager.buildContextEntries();
        const current = entries.findIndex((entry) => entry.id === opening.id);
        if (current > 0) {
          const tailBudget = tailBudgetFor(limits, promptTokens, extraToolTokens);
          if (config.openingGap.topic) {
            const prepared = await validatePrepared(entries, current);
            let swapped = false;
            if (prepared) {
              const keepIndex = handoverKeepCut(entries, { lastEntryId: prepared.lastEntry, tailBudget, projection: projectionOf(), protectedInputs: liveInputs, topicOnly: true });
              swapped = await activatePrepared(prepared, entries, keepIndex, true);
            }
            if (!swapped) {
              await guard(async () => { await writeAndActivateHandover(entries, current, current, true, false); });
            }
          } else if (config.openingGap.gapMs >= HANDOVER_SWAP_LONG_GAP_MS) {
            const prepared = await validatePrepared(entries, current);
            if (prepared) {
              const keepIndex = handoverKeepCut(entries, { lastEntryId: prepared.lastEntry, tailBudget, projection: projectionOf(), protectedInputs: liveInputs });
              await activatePrepared(prepared, entries, keepIndex, true);
            }
          } else if (config.openingGap.gapMs >= HANDOVER_SWAP_SHORT_GAP_MS) {
            const prepared = await validatePrepared(entries, current);
            if (prepared) {
              const keepIndex = handoverKeepCut(entries, { lastEntryId: prepared.lastEntry, tailBudget, projection: projectionOf(), protectedInputs: liveInputs });
              const beforeCal = count() * calibration;
              const afterCal = estimateAfterSwap(prepared.body, entries, keepIndex) * calibration;
              const savedCal = beforeCal - afterCal;
              if (savedCal > beforeCal * 0.5 && savedCal >= HANDOVER_SWAP_MIN_SAVING_TOKENS) {
                await activatePrepared(prepared, entries, keepIndex, true);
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
    if (config.maintainReason === 'prepare') {
      await guard(prepareHandoverBackground);
    } else if (aboveSoft()) {
      const entries = manager.buildContextEntries();
      const proj = projectionOf();
      const keepIndex = handoverKeepCut(entries, { tailBudget: tailBudgetFor(limits, promptTokens, extraToolTokens), projection: proj, maintain: true });
      if (keepIndex > 0 && foldable(entries.slice(0, keepIndex), proj)) {
        await guard(async () => { await writeAndActivateHandover(entries, entries.length, keepIndex, false, true); });
      }
      if (!folded) {
        if (aboveTarget()) await guard(pageOversized);
        if (aboveTarget()) await guard(() => collapseOlder());
      }
      await guard(markOldImages);
    }
  } else if (pressure === 'tidy') {
    const plan = olderCollapsePlan();
    if (plan.edits.length && plan.saving * calibration >= config.contextWindow * .05) {
      await guard(() => collapseOlder(plan));
      if (aboveTarget()) await guard(markOldImages);
    }
  } else if (pressure !== 'none') {
    const plan = olderCollapsePlan();
    const collapseEnough = plan.edits.length > 0 && contextPressure(count() - plan.saving, config.contextWindow, limits) === 'none';
    if (collapseEnough) {
      await guard(() => collapseOlder(plan));
    } else {
      const entries = manager.buildContextEntries();
      const current = liveTurnStart(entries, liveInputs);
      const tailBudget = tailBudgetFor(limits, promptTokens, extraToolTokens);
      let swapped = false;
      const prepared = await validatePrepared(entries, current);
      if (prepared) {
        const keepIndex = handoverKeepCut(entries, { lastEntryId: prepared.lastEntry, tailBudget, projection: projectionOf(), protectedInputs: liveInputs });
        const afterCal = estimateAfterSwap(prepared.body, entries, keepIndex) * calibration;
        if (afterCal < config.contextWindow * 0.60) {
          swapped = await activatePrepared(prepared, entries, keepIndex, false);
        }
      }
      if (!swapped && !folded && aboveTarget()) {
        const latestEntries = manager.buildContextEntries();
        const latestCurrent = liveTurnStart(latestEntries, liveInputs);
        const proj = projectionOf();
        const keepIndex = handoverKeepCut(latestEntries, { tailBudget, projection: proj, protectedInputs: liveInputs });
        if (keepIndex > 0 && foldable(latestEntries.slice(0, keepIndex), proj)) {
          await guard(async () => { await writeAndActivateHandover(latestEntries, latestCurrent, keepIndex, false, false); });
        }
      }
      if (aboveTarget()) await guard(pageOversized);
      if (aboveTarget()) await guard(() => collapseOlder());
      await guard(markOldImages);
      if (urgent && aboveTarget()) await guard(trimCurrentTurn);
    }
  }
  refresh();
  if (!maintain && urgent && (unfit() || level() >= config.contextWindow * .85 || (localOnly && count() >= beforeCount))) {
    const items = manager.buildSessionProjection().entries;
    const start = tailCut(items.map(item => item.sourceEntry), 0, undefined, liveInputs);
    const goal = trusted ? target / calibration : Math.min(target / calibration, ceiling * .8);
    refresh(localContext(items, start, Math.max(1, count() - goal)));
  }
  return { messages, count, level, unfit, calibration, trusted, hard: Math.min(hard, ceiling), ceiling, window: config.contextWindow };
}

async function main(value: WorkerConfig) {
  config = value;
  taskCalibration = reductionLimits(config).calibration;
  retryLocalOnly = false;
  turnStartChecked = false;
  retryable = new Set(config.blocked ?? []);
  const isMaintain = config.mode === "maintain";
  mkdirSync(config.dir, { recursive: true });
  const cwd = path.join(config.dir, "work"), agentDir = path.join(config.dir, "pi");
  mkdirSync(cwd, { recursive: true }); mkdirSync(agentDir, { recursive: true });
  writeFileSync(path.join(agentDir, "auth.json"), "{}", { mode: 0o600 });
  manager = SessionManager.inMemory(cwd, undefined, config.entries && dropStaleSystemEntries(config.entries));

  if (isMaintain && !config.entries?.length) {
    await rpc({ type: "done", inputs: [], text: "" });
    return;
  }

  if (!isMaintain) {
    if (!config.entries?.length) for (const item of config.history ?? []) manager.appendCustomMessageEntry('nex.history', JSON.stringify({ historical: true, ...item }), false);
    const settled = manager.getEntries().at(-1);
    if (settled?.type === "custom" && settled.customType === "nex.settled") {
      const data = settled.data as { inputs: string[]; text: string };
      if (config.inputs.every((input) => data.inputs.includes(input.id))) {
        await rpc({ type: "done", entries: snapshot(), inputs: data.inputs, text: data.text });
        process.disconnect?.(); return;
      }
    }
    // Replay only proposals lacking a result in their original source scope.
    const branch = manager.getBranch();
    for (let index = 0; index < branch.length; index++) {
      const source = branch[index];
      if (source.type !== "message" || source.message.role !== "assistant") continue;
      for (const part of source.message.content) {
        if (part.type !== "toolCall") continue;
        const later = branch.slice(index + 1);
        const next = later.findIndex((e) => e.type === "message" && e.message.role === "assistant" && e.message.content.some((p) => p.type === "toolCall" && p.id === part.id));
        const range = next < 0 ? later : later.slice(0, next);
        if (range.some((e) => e.type === "message" && e.message.role === "toolResult" && e.message.toolCallId === part.id)) continue;
        if (part.name === "broker") {
          const result = await execute(part.id, source.id, part.arguments);
          manager.appendMessage({ role: "toolResult", toolCallId: part.id, toolName: "broker", content: toolContent(result), isError: !!(result as { isError?: boolean; error?: string })?.isError || !!(result as { error?: string })?.error, timestamp: Date.now() });
        } else if (isBridgedExtensionTool(part.name)) {
          const mapped = resolveBridgedExtensionTool(part.name, part.arguments);
          if (!mapped) {
            manager.appendMessage({ role: "toolResult", toolCallId: part.id, toolName: part.name, content: [{ type: "text", text: JSON.stringify({ error: "上次运行恢复的插件工具参数无效" }) }], isError: true, timestamp: Date.now() });
          } else {
            const result = await execute(part.id, source.id, mapped, part.name, part.arguments);
            manager.appendMessage({ role: "toolResult", toolCallId: part.id, toolName: part.name, content: toolContent(result), isError: !!(result as { isError?: boolean; error?: string })?.isError || !!(result as { error?: string })?.error, timestamp: Date.now() });
          }
        } else {
          manager.appendMessage({
            role: "toolResult",
            toolCallId: part.id,
            toolName: part.name,
            content: [{ type: "text", text: JSON.stringify({ error: "上次运行在执行 Pi 插件工具时意外中断，执行结果未知，请确认后重试。" }) }],
            isError: true,
            timestamp: Date.now(),
          });
        }
      }
    }
    if (systemPromptText(manager.getBranch().findLast((e) => !!systemPromptText(e))) !== config.systemPrompt) manager.appendMessage({ role: "system", content: config.systemPrompt, timestamp: Date.now() });
    for (const input of config.inputs) project(input, false);
  }

  const runtime = await ModelRuntime.create({ authPath: path.join(agentDir, "auth.json"), modelsPath: null, allowModelNetwork: false, refreshOnCreate: false });
  const api = config.provider === "anthropic" ? "anthropic-messages" : "openai-completions";
  runtime.registerProvider("nex", { name: "NexBot API", apiKey: config.apiKey, baseUrl: config.provider === "anthropic" ? config.endpoint : openAiBase(config.endpoint), api,
    models: [{ id: config.model, name: config.model, api, reasoning: !!config.reasoning && config.reasoning !== "off",
      thinkingLevelMap: { xhigh: "xhigh", max: "max" }, input: config.imageInput === false ? ["text"] : ["text", "image"],
      cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 }, contextWindow: config.contextWindow, maxTokens: config.maxOutputTokens }] });
  const model = runtime.getModel("nex", config.model);
  if (!model) throw new Error("Model registration failed");
  const broker = defineTool({ name: "broker", label: "Core Broker", description: brokerDescription,
    parameters: brokerParameters,
    execute: async (providerId) => {
      if (isMaintain) throw new Error("维护运行不能调用工具");
      const source = manager.getBranch().findLast((entry) => entry.type === "message" && entry.message.role === "assistant" && entry.message.content.some((p) => p.type === "toolCall" && p.id === providerId && p.name === "broker"));
      if (!source || source.type !== "message" || source.message.role !== "assistant") throw new Error("Tool proposal source missing");
      const proposal = source.message.content.find((p) => p.type === "toolCall" && p.id === providerId && p.name === "broker");
      if (!proposal || proposal.type !== "toolCall") throw new Error("Tool proposal source missing");
      const args = proposal.arguments;
      if (!Check(toolFields, args)) {
        const fields = [...Errors(toolFields, args)].slice(0, 5).map((error) => `${error.instancePath || "/"} ${error.message}`).join("; ");
        throw new Error(`工具参数类型无效：${fields}；请用 tool.search 查询用法`);
      }
      const result = await execute(providerId, source.id, args);
      return { content: toolContent(result), details: { source: "core" }, isError: !!(result as { isError?: boolean; error?: string })?.isError || !!(result as { error?: string })?.error };
    } });
  const coreBridge: NexBotCoreToolBridge = {
    async executeCoreAction({ providerId, toolName, validateArgs }) {
      if (isMaintain) throw new Error("维护运行不能调用工具");
      const source = manager.getBranch().findLast((entry) => entry.type === "message" && entry.message.role === "assistant" && entry.message.content.some((p) => p.type === "toolCall" && p.id === providerId && p.name === toolName));
      if (!source || source.type !== "message" || source.message.role !== "assistant") throw new Error("Tool proposal source missing");
      const proposal = source.message.content.find((p) => p.type === "toolCall" && p.id === providerId && p.name === toolName);
      if (!proposal || proposal.type !== "toolCall") throw new Error("Tool proposal source missing");
      const rawArgs = proposal.arguments;
      validateArgs?.(rawArgs);
      const coreArgs = resolveBridgedExtensionTool(toolName, rawArgs);
      if (!coreArgs) throw new Error(`${toolName} 工具参数无效`);
      const result = await execute(providerId, source.id, coreArgs, toolName, rawArgs);
      return {
        content: toolContent(result),
        details: { source: "core", extensionTool: toolName },
        isError: !!(result as { isError?: boolean; error?: string })?.isError || !!(result as { error?: string })?.error,
      };
    },
  };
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
    extensionFactories: config.brokerOnly ? [] : createBuiltinPiExtensions(coreBridge),
    additionalExtensionPaths: config.extensionPaths ?? [],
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
    customTools: [broker],
    thinkingLevel: config.reasoning ?? "off",
  })).session;
  await session.bindExtensions({ mode: "rpc", onError: () => {} });
  const activeNames = session.getActiveToolNames();
  if (activeNames.includes("broker") && activeNames[0] !== "broker") {
    session.setActiveToolsByName(["broker", ...activeNames.filter((name) => name !== "broker")]);
  }
  const refreshExtensionState = () => {
    const active = new Set(session!.getActiveToolNames());
    const allActive = session!.getAllTools().filter((tool) => active.has(tool.name));
    activeTools = [
      ...allActive.filter((tool) => tool.name === "broker"),
      ...allActive.filter((tool) => tool.name !== "broker"),
    ].map((tool) => ({ name: tool.name, description: tool.description, parameters: tool.parameters }));
    const extraTools = allActive.filter((tool) => tool.name !== "broker");
    extraToolDeclarations = extraTools.map((tool) => ({ name: tool.name, description: tool.description, parameters: tool.parameters }));
    const toolLines: string[] = [];
    const guidelines = new Set<string>();
    for (const tool of extraTools) {
      const def = session!.getToolDefinition(tool.name);
      const snippet = (def?.promptSnippet ?? tool.description.split(/\r?\n/)[0] ?? "").trim();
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

  const extendedBudget = config.reasoning === "max" ? 32768 : config.reasoning === "xhigh" ? 24576 : undefined;
  const originalFetch = globalThis.fetch, endpoint = new URL(config.endpoint);
  let httpFailure: { status: number; address: string } | undefined;
  let requestFailure: Error | undefined;
  let onCompactActivity: (() => void) | undefined;
  globalThis.fetch = async (input, init) => {
    activeInvoke = undefined;
    requestEstimate = undefined;
    httpFailure = undefined;
    requestFailure = undefined;
    const url = new URL(typeof input === "string" ? input : input instanceof URL ? input.href : input.url);
    let sending = false;
    try {
      if (url.origin !== endpoint.origin || url.username || url.password || !url.pathname.startsWith(endpoint.pathname.replace(/\/$/, "") + "/")) throw new Error("Blocked model network destination");
      const permit = await rpc({ type: "request", entries: isMaintain ? undefined : snapshot(), inputs: [...projected], purpose }) as ModelPermit;
      activeInvoke = permit.invokeId;
      if (typeof init?.body !== "string") throw new Error("Unsupported model request body");
      const payload = JSON.parse(init.body);
      refreshExtensionState();
      config.systemPrompt = permit.systemPrompt;
      if (purpose === 'answer') config.volatilePrompt = permit.volatilePrompt;
      applyRequestPrompt(config.provider, payload, {
        volatilePrompt: purpose === 'answer' ? permit.volatilePrompt : '',
        systemPrompt: withExtensionPrompt(permit.systemPrompt),
      });
      const estimated = tokens(payload);
      requestEstimate = estimated;
      const limits = reductionLimits({ ...config, calibration: taskCalibration });
      const used = Math.ceil(effectiveTokens(estimated, limits));
      const available = Math.floor(config.contextWindow - used - 256);
      const outputKey = config.provider !== 'anthropic' && payload.max_completion_tokens !== undefined ? 'max_completion_tokens' : 'max_tokens';
      const requested = Number(payload[outputKey] ?? config.maxOutputTokens);
      if (available < 256 || (purpose === 'compact' && used >= limits.ceiling)) {
        throw new Error('当前请求超出上下文窗口，原文已保留');
      }
      payload[outputKey] = Math.min(requested, available);
      const body = JSON.stringify(payload);
      sending = true;
      const compactTotalMs = isMaintain
        ? (config.handoverTotalTimeoutMs ?? HANDOVER_BACKGROUND_TIMEOUT_MS)
        : Math.max(
            config.handoverTotalTimeoutMs ?? HANDOVER_FOREGROUND_TIMEOUT_MS,
            config.handoverExtendedTimeoutMs ?? HANDOVER_FOREGROUND_EXTENDED_TIMEOUT_MS,
          );
      const fetchSignal = purpose === 'compact'
        ? (init?.signal ?? AbortSignal.timeout(compactTotalMs))
        : (init?.signal ? AbortSignal.any([init.signal, AbortSignal.timeout(180_000)]) : AbortSignal.timeout(180_000));
      const requestInit: RequestInit = { ...init, body, redirect: "error", signal: fetchSignal };
      const response = config.restrictPrivateNetwork
        ? await publicFetch(input, requestInit, {
            allowHttp: false,
            ...(config.allowedPrivateModelHosts?.length ? { allowPrivateHosts: config.allowedPrivateModelHosts } : {}),
          })
        : await originalFetch(input, requestInit);
      if (!response.ok) httpFailure = { status: response.status, address: url.origin + url.pathname };
      if (purpose === 'compact' && response.ok && response.body && onCompactActivity) {
        const notify = onCompactActivity;
        notify();
        const reader = response.body.getReader();
        const passthrough = new ReadableStream<Uint8Array>({
          async pull(controller) {
            try {
              const { done, value } = await reader.read();
              if (done) {
                controller.close();
                return;
              }
              if (value && value.byteLength > 0) notify();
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

  // Streaming handover generation via the conversation's own chat model (same serializer, system prompt,
  // tool declarations, and reasoning effort as chat so prompt cache hits whenever warm).
  streamHandover = async ({ coveredEntries, firstEntry, lastEntry, maintain, signal, collapseBeforeRetry }) => {
    const cancelled = () => stopped || !!signal?.aborted;
    const coveredIdList = coveredEntries.map((entry) => entry.id);
    const ctx = await rpc({
      type: "handover_context",
      coveredIds: coveredIdList,
      entries: maintain ? undefined : snapshot(),
      inputs: [...projected],
    }) as HandoverContextReply;
    const coveredIds = new Set(coveredIdList);
    const userInstruction = formatHandoverRequest({
      workingNote: ctx.workingNote,
      jobReports: ctx.jobReports,
      entryIndex: ctx.entryIndex,
    });
    const limits = reductionLimits({ ...config, calibration: taskCalibration });
    const minReserve = handoverMinOutputReserve(config.contextWindow, config.maxOutputTokens);
    const getCoveredItems = () => manager.buildSessionProjection().entries.filter((item) => coveredIds.has(item.sourceEntry.id));
    const buildLlmMessages = (prefixMessages: readonly { role: string }[]) =>
      convertToLlm([
        ...prefixMessages.filter((message) => message.role !== "system"),
        { role: "user", content: userInstruction, timestamp: Date.now() },
      ] as never);
    const fitOf = (llmMessages: ReturnType<typeof convertToLlm>) => {
      const raw = tokens([systemMessage(withExtensionPrompt(config.systemPrompt), extraToolDeclarations), ...llmMessages]) + CONTEXT_OVERHEAD;
      const used = Math.ceil(effectiveTokens(raw, limits));
      const available = Math.floor(config.contextWindow - used - 256);
      return {
        used,
        available,
        fitsFull: used < limits.ceiling && available >= minReserve,
        fitsAny: used < limits.ceiling && available >= 256,
      };
    };

    let coveredItems = getCoveredItems();
    const originalTokens = tokens(coveredItems.flatMap((item) => item.messages).filter((message) => message.role !== "system"));
    let llmMessages = buildLlmMessages(coveredItems.flatMap((item) => item.messages));
    let fit = fitOf(llmMessages);

    // Overflow Step 1: collapse tool results locally (in-place when allowed, otherwise in memory only).
    if (!fit.fitsFull) {
      if (collapseBeforeRetry) {
        await collapseBeforeRetry();
        coveredItems = getCoveredItems();
        llmMessages = buildLlmMessages(coveredItems.flatMap((item) => item.messages));
        fit = fitOf(llmMessages);
      }
      if (!fit.fitsFull) {
        const marker = imageMarkers(coveredItems);
        const collapsedMessages = coveredItems.flatMap((item) => {
          const message = item.messages[0];
          if (item.sourceEntry.type === "message" && message?.role === "toolResult") {
            const replacement = collapseToolResult(item.sourceEntry.id, message, marker(message.toolCallId));
            if (replacement) return [{ ...message, content: replacement }];
          }
          return item.messages;
        });
        llmMessages = buildLlmMessages(collapsedMessages);
        fit = fitOf(llmMessages);
      }
    }

    // Overflow Step 2: drop earlier tool contents / responses with localContext in memory only (no batching).
    if (!fit.fitsFull) {
      const excessForOutput = Math.ceil((fit.used + minReserve + 256 - config.contextWindow) / limits.calibration);
      const excessForCeiling = Math.ceil((fit.used - limits.ceiling + 512) / limits.calibration);
      const toFree = Math.max(1, excessForOutput, excessForCeiling);
      const reduced = localContext(coveredItems, coveredItems.length, toFree);
      llmMessages = buildLlmMessages(reduced);
      fit = fitOf(llmMessages);
    }

    if (!fit.fitsAny) {
      const err = new Error("待整理对话超出模型窗口，无法生成交接说明");
      if (!cancelled()) {
        try { await rpc({ type: "compact", compactMode: "record_failure", firstEntry, lastEntry, text: err.message }); } catch { /* best-effort */ }
      }
      throw err;
    }

    const maxTokens = Math.min(config.maxOutputTokens, fit.available);
    const idleTimeoutMs = config.handoverIdleTimeoutMs ?? HANDOVER_IDLE_TIMEOUT_MS;
    const totalTimeoutMs = config.handoverTotalTimeoutMs ?? (maintain ? HANDOVER_BACKGROUND_TIMEOUT_MS : HANDOVER_FOREGROUND_TIMEOUT_MS);
    const extendedTimeoutMs = maintain
      ? totalTimeoutMs
      : Math.max(totalTimeoutMs, config.handoverExtendedTimeoutMs ?? HANDOVER_FOREGROUND_EXTENDED_TIMEOUT_MS);
    const timeoutController = new AbortController();
    let idleTimer: NodeJS.Timeout | undefined;
    let totalTimer: NodeJS.Timeout | undefined;
    let timeoutReason: string | undefined;
    let hasBodyText = false;
    const armIdle = () => {
      if (timeoutController.signal.aborted) return;
      clearTimeout(idleTimer);
      idleTimer = setTimeout(() => {
        timeoutReason = `交接说明超过 ${Math.max(1, Math.round(idleTimeoutMs / 1000))} 秒无新内容`;
        timeoutController.abort(new Error(timeoutReason));
      }, idleTimeoutMs);
      idleTimer.unref?.();
    };
    totalTimer = setTimeout(() => {
      if (!maintain && hasBodyText && extendedTimeoutMs > totalTimeoutMs) {
        totalTimer = setTimeout(() => {
          timeoutReason = `交接说明超过总时限（${Math.max(1, Math.round(extendedTimeoutMs / 1000))} 秒）`;
          timeoutController.abort(new Error(timeoutReason));
        }, extendedTimeoutMs - totalTimeoutMs);
        totalTimer.unref?.();
        return;
      }
      timeoutReason = `交接说明超过总时限（${Math.max(1, Math.round(totalTimeoutMs / 1000))} 秒）`;
      timeoutController.abort(new Error(timeoutReason));
    }, totalTimeoutMs);
    totalTimer.unref?.();
    const combinedSignal = signal ? AbortSignal.any([signal, timeoutController.signal]) : timeoutController.signal;

    const reasoning = handoverReasoning(config.provider, config.reasoning, maintain);
    purpose = "compact";
    activeInvoke = undefined;
    const startedMs = Date.now();
    let receipt: WorkerEvent = { type: "snapshot", purpose: "compact", modelStatus: "failed", inputTokens: 0, outputTokens: 0 };
    try {
      onCompactActivity = armIdle;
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
          ...(config.provider === "anthropic" && {
            cacheRetention: "long" as const,
            ...(extendedBudget && { thinkingBudgets: { high: extendedBudget } }),
          }),
        },
      );
      for await (const ev of stream) {
        // Idle timeout is reset on every raw HTTP chunk in fetch; track body text arrival for foreground 3m -> 5m extension.
        if (ev.type === "text_delta" && ev.delta.trim().length > 0) {
          hasBodyText = true;
        }
      }
      const result = await stream.result();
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
      const rawText = unwrapCodeFence(result.content.flatMap((part) => part.type === "text" ? [part.text] : []).join(""));
      if (!rawText) throw new Error("交接说明为空");
      if (!/^##\s+\S/m.test(rawText)) throw new Error("交接说明缺少分节标题");
      if (originalTokens > 0 && tokens(rawText) >= originalTokens) throw new Error("交接说明比原文更长");
      receipt.modelStatus = "succeeded";
      return {
        text: rawText,
        invokeId: activeInvoke,
        notesSnapshot: ctx.notesSnapshot,
        gatheredAt: ctx.gatheredAt,
        originalTokens,
        durationMs,
        inputTokens,
        outputTokens,
        cacheRead,
        cacheWrite,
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
          text: failure.message,
        });
      } catch { /* best-effort failure recording */ }
      throw failure;
    } finally {
      onCompactActivity = undefined;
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
      await reduceContext(maintenance.signal, true);
      await rpc({
        type: "done",
        entries: config.maintainReason === "prepare" ? undefined : snapshot(),
        inputs: [],
        text: "",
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
    const state = await reduceContext(signal, false, localOnly);
    if (state.unfit()) {
      const wan = (value: number) => `${(value / 10_000).toFixed(1)} 万`;
      const detail = state.trusted || state.level() >= state.hard ? `约 ${wan(state.level())} Token，上限 ${wan(state.hard)}` : `约 ${wan(state.count())} Token，已到模型窗口 ${wan(state.window)}的九成`;
      const live = new Set(manager.buildContextEntries().map(entry => entry.id));
      const failure = [...failedHere].findLast(([target]) => live.has(targetStart(target)));
      if (failure) {
        const reason = failure[1] ? `（${failure[1]}）` : '';
        throw new Error(`上下文自动压缩失败${reason}，预估输入仍超限（${detail}）。原文已保留，请稍后重试。`);
      }
      throw new Error(`资料太多，超过了模型一次能读的量（${detail}）。原文已保留，可分段读取或换用窗口更大的模型。`);
    }
    return transform ? transform(state.messages, signal) : state.messages;
  };
  if (config.provider === "anthropic") {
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
        const text = startsParagraph ? "\n\n" + delta : delta;
        send({ type: "delta", text });
        streamedLength += text.length;
        startsParagraph = false;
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
      }
      send({ type: "snapshot", invokeId: activeInvoke, inputTokens, estimatedTokens: requestEstimate, cacheRead: event.message.usage.cacheRead, cacheWrite: event.message.usage.cacheWrite, outputTokens: event.message.usage.output, modelStatus: event.message.stopReason === "error" || overflow ? "failed" : event.message.stopReason === "aborted" ? "cancelled" : "succeeded" });
    }
    if (event.type === "tool_execution_start" && !event.parentToolCallId && event.toolName !== "broker" && !isBridgedExtensionTool(event.toolName)) {
      const source = manager.getBranch().findLast((entry) => entry.type === "message" && entry.message.role === "assistant" && entry.message.content.some((p) => p.type === "toolCall" && p.id === event.toolCallId));
      send({
        type: "extension_tool",
        phase: "start",
        providerId: event.toolCallId,
        entryId: source?.type === "message" ? source.id : undefined,
        toolName: event.toolName,
        args: event.args && typeof event.args === "object" && !Array.isArray(event.args) ? event.args as Record<string, unknown> : {},
      });
    }
    if (event.type === "tool_execution_end" && !event.parentToolCallId && event.toolName !== "broker" && !isBridgedExtensionTool(event.toolName)) {
      send({
        type: "extension_tool",
        phase: "end",
        providerId: event.toolCallId,
        toolName: event.toolName,
        result: serializeExtensionResult(event.result, event.isError),
        isError: event.isError,
      });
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
        manager.appendCustomEntry("nex.settled", { inputs, text: result });
        await rpc({ type: "done", entries: snapshot(), inputs, text: result, progressLength: finalStart });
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
      if (httpFailure?.status === 503 || httpFailure?.status === 529) throw new Error(SERVICE_BUSY);
      if (httpFailure?.status === 504) throw new Error(`模型服务返回 504。请求地址：${httpFailure.address}`);
      if (httpFailure && httpFailure.status >= 500) throw new Error(`模型服务连接失败（HTTP ${httpFailure.status}）。请求地址：${httpFailure.address}`);
      const detail = last?.role === "assistant" ? last.errorMessage ?? "Model did not finish" : "Model did not finish";
      if (httpFailure?.status === 404) throw new Error(`模型服务返回 404。请求地址：${httpFailure.address}。请检查 API 基础地址（OpenAI 兼容地址通常包含 /v1）、API 协议和模型 ID。`);
      if (overflow) throw new Error("内容超出模型上下文长度，原文已保留，请缩短内容或换用窗口更大的模型。");
      throw requestFailure ?? new Error(detail);
    }
  } catch (error) { throw requestFailure ?? error; }
  finally { globalThis.fetch = originalFetch; session.dispose(); }
}
process.on("message", (message: WorkerReply) => {
  if (message.type === "start" && message.config && !started) {
    started = true;
    void main(message.config).catch((error: unknown) => {
      const detail = error instanceof Error ? error.message : String(error);
      send({ type: "error", error: config?.apiKey ? detail.split(config.apiKey).join("[redacted]") : detail });
    }).finally(() => process.disconnect?.());
  }
  if (message.type === "reply" && message.requestId) {
    const pending = replies.get(message.requestId); replies.delete(message.requestId);
    if (message.error) pending?.reject(new Error(message.error)); else pending?.resolve(message.result);
  }
  if (message.type === "steer" && message.input) project(message.input, true);
  if (message.type === "stop") { stopped = true; session?.agent.abort(); maintenance?.abort(); for (const p of replies.values()) p.reject(new Error("Cancelled")); }
});
process.once("disconnect", () => { stopped = true; session?.agent.abort(); maintenance?.abort(); for (const p of replies.values()) p.reject(new Error("Core disconnected")); process.exit(0); });
