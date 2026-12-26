import type { FileEntry } from '@earendil-works/pi-coding-agent';
import type { TSchema } from 'typebox';
import { isImagePart, tokens, withoutThinkingSignature } from './token-estimate.ts';
import { CALIBRATION } from './calibration.ts';
import { TARGET_SHARE, hardInputLimit, workingContextBudget } from './model-limits.ts';
import { brokerDeclaration, brokerDescription, brokerParameters } from './broker-tool.ts';
import { HANDOVER_PREPARE_NEW_TOKENS, HANDOVER_RETAINED_TURNS } from './handover-format.ts';

/** Text retrieval never turns image bytes back into a huge text token bill. */
export function entryText(entry: FileEntry): string {
  return JSON.stringify(entry, (_key, value) => isImagePart(value)
    ? { type: 'text', text: '[图片原文保留；查看图片请重新读取原附件或设备文件]' }
    : withoutThinkingSignature(value));
}

export function entryPage(id: string, content: string, offset = 0, limit = 12000) {
  if (!Number.isSafeInteger(offset) || offset < 0 || offset > content.length) throw new Error('原文分页 offset 超出范围');
  if (!Number.isSafeInteger(limit) || limit < 1 || limit > 100000) throw new Error('原文分页 limit 须为 1 至 100000');
  const end = Math.min(content.length, offset + limit);
  return { id, content: content.slice(offset, end), page: { offset, length: end - offset, totalChars: content.length, nextOffset: end < content.length ? end : null } };
}

type SystemEntry = Extract<FileEntry, { type: 'message' }>;
const isSystem = (entry: FileEntry): entry is SystemEntry => entry.type === 'message' && entry.message.role === 'system';
/** Core's own system messages carry the prompt text; the SDK's tool and section declarations have empty content. */
export const systemPromptText = (entry: FileEntry | undefined) => entry && isSystem(entry) && entry.message.role === 'system' && typeof entry.message.content === 'string' ? entry.message.content : '';

/**
 * Older projections hold a prompt-bearing system entry per worker start. They are
 * never sent (every request replaces the system message) and never read by
 * entry:<id>, so all but the newest prompt and the newest SDK declaration are
 * dropped. Entries that a compaction or edit still names stay. Children are
 * re-parented to the nearest kept ancestor; ids of every other entry are unchanged.
 */
export function dropStaleSystemEntries(entries: FileEntry[]): FileEntry[] {
  const keep = new Set<string>();
  for (const prompt of [true, false]) {
    const newest = entries.findLast((entry) => isSystem(entry) && !!systemPromptText(entry) === prompt);
    if (newest?.type !== 'session' && newest) keep.add(newest.id);
  }
  for (const entry of entries) {
    if (entry.type === 'compaction') {
      const details = entry.details as { sourceFirst?: string; sourceLast?: string } | undefined;
      for (const id of [entry.firstKeptEntryId, details?.sourceFirst, details?.sourceLast]) if (id) keep.add(id);
    } else if (entry.type === 'context_edit' || entry.type === 'label') keep.add(entry.targetId);
    else if (entry.type === 'branch_summary') keep.add(entry.fromId);
  }
  const dropped = new Map<string, string | null>();
  for (const entry of entries) if (isSystem(entry) && !keep.has(entry.id)) dropped.set(entry.id, entry.parentId);
  if (!dropped.size) return entries;
  const ancestor = (id: string | null): string | null => { while (id && dropped.has(id)) id = dropped.get(id)!; return id; };
  return entries.flatMap((entry) => entry.type !== 'session' && dropped.has(entry.id) ? [] : [entry.type !== 'session' && entry.parentId && dropped.has(entry.parentId) ? { ...entry, parentId: ancestor(entry.parentId) } : entry]);
}

// ---------------------------------------------------------------------------------------------
// Context reduction, shared by the worker (turn start and background maintenance) and by Core
// (deciding whether maintenance has work). Everything here is pure and free of Core state; the
// SDK-free projection below mirrors buildSessionProjection of the Pi SDK (pinned by a test), so
// Core never has to load the SDK to look at a stored projection.
// ---------------------------------------------------------------------------------------------

type Entry = Exclude<FileEntry, { type: 'session' }>;
export type ContextMessage = { role: string; content?: unknown; toolCallId?: string; isError?: boolean };
export interface ProjectedItem { sourceEntry: FileEntry; messages: ContextMessage[] }

/** A user turn begins at an input, a replayed user row of earlier history, or a user message. */
export const isTurnStart = (entry: FileEntry) => (entry.type === 'custom_message' && (entry.customType === 'nex.input' || entry.customType === 'nex.history' && String(entry.content).includes('"role":"user"'))) || (entry.type === 'message' && entry.message.role === 'user');
/** A reduction collapses tool results above this many text tokens (images excluded) locally, keeping head and tail previews. */
export const COLLAPSE_TOKENS = 2048;
const COLLAPSE_EDGE_CHARS = 500;
/** Fixed request overhead (tool framing, provider wrappers) added to every estimate. */
export const CONTEXT_OVERHEAD = 2500;
/** Idle wait before background handover preparation / maintenance runs (50 min, while Anthropic's 1h prompt cache is still warm). */
export const MAINTAIN_IDLE_MS = 50 * 60_000;
/** Failure-record key for a handover range (first source entry to last). */
export const rangeTarget = (first: string, last: string) => `range:${first}..${last}`;
/** Leading entry id of a failure-record key (still parses legacy `entry:` keys so prune drops them). */
export const targetStart = (target: string) => target.startsWith('entry:') ? target.slice(6) : target.startsWith('range:') ? target.slice(6).split('..')[0] : '';

/** The active branch: the chain of parents from the last entry. */
export function branchOf(entries: FileEntry[]): Entry[] {
  const body = entries.filter((entry): entry is Entry => entry.type !== 'session');
  const byId = new Map(body.map((entry) => [entry.id, entry]));
  const path: Entry[] = [], seen = new Set<string>();
  for (let current = body.at(-1); current && !seen.has(current.id); current = current.parentId ? byId.get(current.parentId) : undefined) { seen.add(current.id); path.push(current); }
  return path.reverse();
}

const isEpisodeContentEntry = (entry: Entry) =>
  entry.type === 'custom_message'
  || entry.type === 'branch_summary'
  || (entry.type === 'message' && entry.message.role !== 'system');

/**
 * The entry an episode really starts at, given the first entry of its context. A summary compaction
 * leads the context after a turn summary or a maintenance fold: the walk follows its sourceFirst back to
 * the original entry. A compaction that closed a previous episode (details.episode) ends the walk after
 * its covered `sourceLast` (falling back to `firstKeptEntryId` when nothing new follows `sourceLast`
 * within `throughId`), so consecutive archives never overlap even when recent turns are kept as tail.
 */
export function episodeStart(entries: FileEntry[], leading: FileEntry, throughId?: string): string {
  const branch = branchOf(entries);
  const byId = new Map(entries.flatMap((entry) => entry.type === 'session' ? [] : [[entry.id, entry] as const]));
  let current: FileEntry = leading;
  for (let step = 0; step < 64 && current.type === 'compaction'; step++) {
    const details = current.details as { sourceFirst?: string; sourceLast?: string; episode?: string } | undefined;
    if (details?.episode) {
      if (details.sourceLast) {
        const lastIdx = branch.findIndex((entry) => entry.id === details.sourceLast);
        const throughIdx = throughId ? branch.findIndex((entry) => entry.id === throughId) : branch.length - 1;
        const maxIdx = throughIdx >= 0 ? throughIdx : branch.length - 1;
        if (lastIdx >= 0) {
          for (let i = lastIdx + 1; i <= maxIdx; i++) {
            if (isEpisodeContentEntry(branch[i])) return branch[i].id;
          }
        }
      }
      return current.firstKeptEntryId;
    }
    const next = details?.sourceFirst ? byId.get(details.sourceFirst) : undefined;
    if (!next) break;
    current = next;
  }
  // The prompt's system messages precede the first input; they are no part of the episode.
  let index = entries.findIndex((entry) => entry.type !== 'session' && entry.id === current.id);
  while (index >= 0 && index < entries.length - 1 && isSystem(entries[index])) index++;
  return index < 0 ? current.id : (entries[index] as Entry).id;
}

/** The compaction-aware entries that make up the model context (SDK buildContextEntries). */
export function contextEntries(entries: FileEntry[]): Entry[] {
  const path = branchOf(entries);
  const compaction = path.findLast((entry) => entry.type === 'compaction');
  if (compaction?.type !== 'compaction') return path;
  const at = path.indexOf(compaction), result: Entry[] = [compaction];
  let kept = false;
  for (let index = 0; index < at; index++) {
    const entry = path[index];
    if (entry.id === compaction.firstKeptEntryId) kept = true;
    if (kept && !(entry.type === 'message' && entry.message.role === 'system')) result.push(entry);
  }
  return [...result, ...path.slice(at + 1)];
}

function entryMessages(entry: Entry): ContextMessage[] {
  const time = (value: string) => new Date(value).getTime();
  if (entry.type === 'message') {
    const message = entry.message as ContextMessage;
    if (message.content == null) return message.role === 'system' ? [{ ...message, content: '' }] : ['user', 'assistant', 'toolResult'].includes(message.role) ? [{ ...message, content: [] }] : [message];
    return [message];
  }
  if (entry.type === 'custom_message') return [{ role: 'custom', customType: entry.customType, content: entry.content ?? [], display: entry.display, details: entry.details, timestamp: time(entry.timestamp) } as ContextMessage];
  if (entry.type === 'branch_summary' && entry.summary) return [{ role: 'branchSummary', summary: entry.summary, fromId: entry.fromId, timestamp: time(entry.timestamp) } as ContextMessage];
  if (entry.type === 'compaction') {
    const summary = { role: 'compactionSummary', summary: entry.summary, tokensBefore: entry.tokensBefore, timestamp: time(entry.timestamp) } as ContextMessage;
    return entry.systemMessage ? [entry.systemMessage as ContextMessage, summary] : [summary];
  }
  return [];
}

/** Each context entry with the messages it contributes after context edits (SDK buildSessionProjection().entries). */
export function projectEntries(entries: FileEntry[]): ProjectedItem[] {
  const list = contextEntries(entries), edits = new Map<string, Extract<Entry, { type: 'context_edit' }>>();
  for (const entry of list) if (entry.type === 'context_edit') edits.set(entry.targetId, entry);
  return list.map((sourceEntry, index) => {
    const messages = sourceEntry.type === 'compaction' && index > 0 ? [] : entryMessages(sourceEntry), edit = edits.get(sourceEntry.id);
    if (!edit) return { sourceEntry, messages };
    const replacement = edit.replacement;
    return { sourceEntry, messages: replacement === null ? [] : messages.map((message) => !['user', 'assistant', 'toolResult', 'custom'].includes(message.role) ? message : { ...message, content: (message.role === 'assistant' || message.role === 'toolResult') && typeof replacement.content === 'string' ? [{ type: 'text', text: replacement.content }] : replacement.content }) };
  });
}

/** Ids of entries that already carry a context edit on this branch. */
export const editedTargets = (branch: Iterable<FileEntry>) => new Set([...branch].flatMap((entry) => entry.type === 'context_edit' ? [entry.targetId] : []));

/**
 * Entry ids older than the latest completed turn, i.e. the entries whose large tool results and images no
 * longer stay in context in full. At the start of a turn that is the turn before the new input; `next`
 * asks the same question for a turn that has not arrived yet (background maintenance), so the answer
 * is the one the next turn will see. Undefined when there is no earlier turn.
 */
export function hygieneScope(items: ProjectedItem[], next: boolean): Set<string> | undefined {
  const entries = items.map((item) => item.sourceEntry);
  const starts = entries.flatMap((entry, index) => isTurnStart(entry) ? [index] : []);
  // Inputs that arrived together after the last model output belong to the current turn.
  const lastOutput = entries.findLastIndex((entry) => entry.type === 'message' && (entry.message.role === 'assistant' || entry.message.role === 'toolResult'));
  const current = starts.find((index) => index > lastOutput) ?? (next ? entries.length : starts.at(-1));
  const previous = current === undefined ? undefined : starts.findLast((index) => index < current);
  return previous !== undefined && previous > 0 ? new Set(entries.slice(0, previous).map((entry) => entry.id)) : undefined;
}
const isHighSurrogate = (code: number) => code >= 0xd800 && code <= 0xdbff;
const isLowSurrogate = (code: number) => code >= 0xdc00 && code <= 0xdfff;

function sliceHead(text: string, limit: number): string {
  if (text.length <= limit) return text;
  let end = limit;
  if (end > 0 && isHighSurrogate(text.charCodeAt(end - 1)) && isLowSurrogate(text.charCodeAt(end))) end--;
  return text.slice(0, end);
}

function sliceTail(text: string, limit: number): string {
  if (text.length <= limit) return text;
  let start = text.length - limit;
  if (start > 0 && isHighSurrogate(text.charCodeAt(start - 1)) && isLowSurrogate(text.charCodeAt(start))) start++;
  return text.slice(start);
}

/** attachment.read results carry the attachment only in the call; other images have no durable id. */
export function imageMarkers(items: readonly ProjectedItem[]): (toolCallId: string | undefined) => string {
  const calls = new Map<string, Record<string, unknown>>();
  for (const item of items) {
    for (const message of item.messages) {
      if (message.role !== 'assistant' || !Array.isArray(message.content)) continue;
      for (const part of message.content) {
        if (!part || typeof part !== 'object') continue;
        const call = part as { type?: unknown; id?: unknown; arguments?: unknown };
        if (call.type === 'toolCall' && typeof call.id === 'string' && call.arguments && typeof call.arguments === 'object') {
          calls.set(call.id, call.arguments as Record<string, unknown>);
        }
      }
    }
  }
  return (toolCallId: string | undefined) => {
    const call = toolCallId ? calls.get(toolCallId) : undefined;
    const id = call?.action === 'attachment.read' ? call.attachmentId : undefined;
    return typeof id === 'string' && id ? `[图片 attachment:${id}]` : '[图片]';
  };
}

/**
 * Collapse a tool result locally into status, char count, ~500-char head/tail preview, image markers
 * and retrieval pointer without calling any model. Returns undefined if collapsing does not shrink it.
 */
export function collapseToolResult(
  entryId: string,
  message: Pick<ContextMessage, 'content' | 'isError'>,
  imageMarker = '[图片]',
): Array<{ type: 'text'; text: string }> | undefined {
  const parts = Array.isArray(message.content) ? message.content
    : typeof message.content === 'string' ? [{ type: 'text', text: message.content }] : [];
  const texts: string[] = [];
  let images = 0;
  for (const part of parts) {
    if (isImagePart(part)) { images++; continue; }
    if (part && typeof part === 'object' && (part as { type?: unknown }).type === 'text' && typeof (part as { text?: unknown }).text === 'string') {
      texts.push((part as { text: string }).text);
    } else if (part !== undefined && part !== null) {
      texts.push(typeof part === 'string' ? part : JSON.stringify(part));
    }
  }
  const raw = texts.join('\n');
  const status = message.isError ? '失败' : '已返回';
  const imageNote = images > 0 ? `，含 ${images === 1 ? imageMarker : `${imageMarker} ×${images}`}` : '';
  const body = raw.length > COLLAPSE_EDGE_CHARS * 2
    ? `开头：\n${sliceHead(raw, COLLAPSE_EDGE_CHARS)}\n……\n结尾：\n${sliceTail(raw, COLLAPSE_EDGE_CHARS)}`
    : raw;
  const text = [
    `工具结果已收起（${status}，原文共 ${raw.length} 字${imageNote}）。`,
    ...(body ? [body] : []),
    `需要全文用 memory.source(ref="entry:${entryId}") 分页读取，不要重新执行。`,
  ].join('\n');
  const content = [{ type: 'text' as const, text }];
  return tokens(content) < tokens(message.content) ? content : undefined;
}

const textTokens = (message: ContextMessage | undefined) => Array.isArray(message?.content) ? tokens(message.content.filter((part) => !isImagePart(part))) : 0;
/** Large unedited tool results of older turns that actually shrink when collapsed locally, largest first. */
export const collapseCandidates = <T extends ProjectedItem>(items: T[], older: Set<string>, edited: Set<string>): T[] => {
  const marker = imageMarkers(items);
  return items.filter((item) => {
    const message = item.messages[0];
    return older.has(item.sourceEntry.id)
      && item.sourceEntry.type === 'message'
      && message?.role === 'toolResult'
      && !edited.has(item.sourceEntry.id)
      && textTokens(message) > COLLAPSE_TOKENS
      && !!collapseToolResult(item.sourceEntry.id, message, marker(message.toolCallId));
  }).map((item) => ({ item, size: textTokens(item.messages[0]) })).sort((a, b) => b.size - a.size).map(({ item }) => item);
};
/** Messages of older turns that still hold image bytes. */
export const imageCandidates = <T extends ProjectedItem>(items: T[], older: Set<string>): T[] => items.filter((item) => {
  const message = item.messages[0];
  return older.has(item.sourceEntry.id) && !!message && ['user', 'toolResult', 'custom'].includes(message.role) && Array.isArray(message.content) && message.content.some((part) => isImagePart(part));
});

export interface ReductionLimits { hard: number; soft: number; target: number; ceiling: number; calibration: number; calibrationTrusted: boolean }
export type ContextPressure = 'none' | 'tidy' | 'fold' | 'urgent' | 'overflow';
/** Whether capacity checks may rely on the calibrated count instead of the raw 90% safety net. */
export const calibrationTrusted = (limits: Pick<ReductionLimits, 'calibration' | 'calibrationTrusted'>): boolean =>
  Boolean(limits.calibrationTrusted) && limits.calibration >= CALIBRATION.minTrustedRatio;
/** Effective input token count used by capacity checks (calibrated when trusted, otherwise at least raw). */
export const effectiveTokens = (raw: number, limits: Pick<ReductionLimits, 'calibration' | 'calibrationTrusted'>): number =>
  calibrationTrusted(limits) ? raw * limits.calibration : Math.max(raw, raw * limits.calibration);

/** Foreground uses the model window. The configurable idle threshold remains independent. */
export function contextPressure(raw: number, window: number, limits: ReductionLimits): ContextPressure {
  const estimate = raw * limits.calibration;
  const trusted = calibrationTrusted(limits);
  if ((!trusted && raw >= limits.ceiling) || estimate >= limits.hard || estimate >= limits.ceiling) return 'overflow';
  if (estimate >= window * .85) return 'urgent';
  if (estimate >= window * .75) return 'fold';
  if (estimate >= window * .60) return 'tidy';
  return 'none';
}

/**
 * The lines the reduction pipeline works against. hard is the hard limit H (hardInputLimit): a request above it does not
 * fit and is reduced in the turn. soft is the threshold S: above it (and idle for MAINTAIN_IDLE_MS) the
 * background reduces to target T = 0.4 × S. Foreground thresholds are defined by contextPressure.
 * The calibrated count is what S, T and H are compared with; when calibration is not yet trusted, the raw
 * count reaching 90% of the window acts as a safety net.
 */
export function reductionLimits(config: { contextWindow: number; maxOutputTokens: number; contextBudget?: number; calibration?: number; calibrationTrusted?: boolean }): ReductionLimits {
  const hard = hardInputLimit(config.contextWindow, config.maxOutputTokens), soft = workingContextBudget(config.contextBudget, hard, config.contextWindow);
  const calibration = Number.isFinite(config.calibration) && config.calibration! > 0 ? config.calibration! : 1;
  return { hard, soft, target: Math.floor(soft * TARGET_SHARE), ceiling: Math.floor(config.contextWindow * .9), calibration, calibrationTrusted: Boolean(config.calibrationTrusted) && calibration >= CALIBRATION.minTrustedRatio };
}
/** Tokens a history compaction may keep as full recent turns. */
export const tailBudgetFor = (limits: ReductionLimits, promptTokens: number, extraToolTokens = 0) => Math.max(0, Math.floor(limits.soft * .3) - CONTEXT_OVERHEAD - promptTokens - tokens(brokerParameters) - tokens(brokerDescription) - extraToolTokens - 4096);
/** The system message as it is counted: the prompt plus the broker and active Pi extension tool declarations. */
export const systemMessage = (prompt: string, extraTools: Array<{ name: string; description: string; parameters: TSchema }> = []) => ({ role: 'system' as const, content: prompt, toolsAdded: extraTools.length ? [...brokerDeclaration, ...extraTools] : brokerDeclaration, timestamp: Date.now() });

/** Index in the context entries from which full turns are kept; everything before it is folded into the turn summary. Cuts fall on turn starts only. */
export function tailCut(entries: FileEntry[], tailBudget: number, projection?: Map<string, ContextMessage[]>, protectedInputs?: ReadonlySet<string>): number {
  const starts = entries.flatMap((entry, index) => isTurnStart(entry) ? [index] : []);
  // All inputs accepted in this task, including steering during a tool call, belong to the live turn.
  const current = starts.find(index => {
    const entry = entries[index];
    return entry.type === 'custom_message' && protectedInputs?.has((entry.details as {inputId?: string} | undefined)?.inputId ?? '');
  }) ?? starts.at(-1) ?? 0;
  if (tailBudget <= 0) return current;
  let index = current, remaining = tailBudget, end = entries.length;
  for (const candidate of starts.filter(start => start <= current).reverse()) {
    const turn = entries.slice(candidate, end);
    remaining -= tokens(projection ? turn.flatMap(entry => projection.get(entry.id) ?? []) : turn);
    if (remaining < 0) break;
    index = candidate;
    end = candidate;
  }
  return index;
}

/**
 * First turn-start index in `entries` strictly after the handover's covered `lastEntryId`, snapped back to a turn start
 * so a cut never splits a tool call and its result. Returns `fallback` when nothing message-bearing follows `lastEntryId`.
 */
export function afterCoveredStart(entries: readonly FileEntry[], lastEntryId: string, fallback: number): number {
  const coveredIdx = entries.findIndex((entry) => entry.type !== 'session' && entry.id === lastEntryId);
  if (coveredIdx < 0 || coveredIdx >= entries.length - 1) return fallback;
  const starts = entries.flatMap((entry, index) => isTurnStart(entry) ? [index] : []);
  let firstUncovered = -1;
  for (let i = coveredIdx + 1; i < entries.length && i < fallback; i++) {
    const entry = entries[i];
    if (isTurnStart(entry) || (entry.type === 'message' && entry.message.role !== 'system')) {
      firstUncovered = i;
      break;
    }
  }
  if (firstUncovered < 0) return fallback;
  const snapped = starts.findLast((start) => start <= firstUncovered);
  return snapped !== undefined ? Math.min(snapped, fallback) : fallback;
}

/**
 * Index in `entries` from which recent turns are retained when activating a handover note:
 * - Always keeps everything after `lastEntryId` (never drops uncovered turns).
 * - Unless `topicOnly` is true (explicit "新话题"), also keeps the latest 2 complete turns (reduced via `tailCut` if
 *   they exceed `tailBudget`), taking whichever retained range is larger.
 * - Always lands on a turn start (never splits a tool call and its result).
 */
export function handoverKeepCut(
  entries: FileEntry[],
  options: {
    lastEntryId?: string;
    tailBudget: number;
    projection?: Map<string, ContextMessage[]>;
    protectedInputs?: ReadonlySet<string>;
    maintain?: boolean;
    topicOnly?: boolean;
  },
): number {
  const starts = entries.flatMap((entry, index) => isTurnStart(entry) ? [index] : []);
  const current = options.maintain
    ? entries.length
    : (starts.find((index) => {
        const entry = entries[index];
        return entry.type === 'custom_message' && options.protectedInputs?.has((entry.details as { inputId?: string } | undefined)?.inputId ?? '');
      }) ?? starts.at(-1) ?? entries.length);
  const afterStart = options.lastEntryId ? afterCoveredStart(entries, options.lastEntryId, current) : current;
  if (options.topicOnly) return afterStart;
  const completedStarts = starts.filter((start) => start < current);
  const recentTwoStart = completedStarts.length === 0
    ? current
    : completedStarts.length <= HANDOVER_RETAINED_TURNS
      ? completedStarts[0]
      : completedStarts[completedStarts.length - HANDOVER_RETAINED_TURNS];
  const budgetCut = tailCut(entries, options.tailBudget, options.projection, options.protectedInputs);
  const recentStart = Math.max(recentTwoStart, budgetCut);
  return Math.min(afterStart, recentStart);
}

/**
 * Calibrated token count of conversation entries added since the previous handover (either a prepared handover on the
 * active branch or the latest activated compaction's `sourceLast`). Entries kept as recent tail across an earlier
 * handover are not recounted.
 */
export function newTokensSinceLastHandover(
  entries: FileEntry[],
  preparedLastEntry: string | null | undefined,
  calibration = 1,
): { newTokens: number; firstEntry: string | null; lastEntry: string | null; hasContent: boolean } {
  const branch = branchOf(entries);
  const context = contextEntries(entries);
  if (!context.length) return { newTokens: 0, firstEntry: null, lastEntry: null, hasContent: false };
  const items = projectEntries(entries);
  const projection = new Map(items.map((item) => [item.sourceEntry.id, item.messages]));
  const branchIndex = new Map(branch.map((entry, index) => [entry.id, index]));

  let coveredIdx = -1;
  if (preparedLastEntry && branchIndex.has(preparedLastEntry)) {
    coveredIdx = branchIndex.get(preparedLastEntry)!;
  } else if (context[0]?.type === 'compaction') {
    const details = context[0].details as { sourceLast?: string } | undefined;
    if (details?.sourceLast && branchIndex.has(details.sourceLast)) {
      coveredIdx = branchIndex.get(details.sourceLast)!;
    } else if (branchIndex.has(context[0].id)) {
      coveredIdx = branchIndex.get(context[0].id)!;
    }
  }

  const fresh = context.filter((entry) => {
    if (entry.type === 'compaction') return false;
    if (entry.type === 'message' && entry.message.role === 'system') return false;
    const idx = branchIndex.get(entry.id);
    return idx !== undefined && idx > coveredIdx;
  });
  const rawFresh = tokens(fresh.flatMap((entry) => projection.get(entry.id) ?? []));
  const ratio = Number.isFinite(calibration) && calibration > 0 ? calibration : 1;
  const nonSystem = context.filter((entry) => !(entry.type === 'message' && entry.message.role === 'system'));
  const lastEntry = nonSystem.at(-1)?.id ?? null;
  return {
    newTokens: Math.round(rawFresh * ratio),
    firstEntry: nonSystem.length ? episodeStart(entries, context[0], lastEntry ?? undefined) : null,
    lastEntry,
    hasContent: foldable(context, projection),
  };
}
/** Whether the entries before the cut hold anything a turn summary would fold, besides a leading summary and system messages. */
export const foldable = (earlier: FileEntry[], projection: Map<string, ContextMessage[]>) => earlier.some((entry) => entry.type === 'custom_message' || (entry.type === 'message' && entry.message.role !== 'system' && (projection.get(entry.id)?.length ?? 0) > 0));

export interface SourceItem { ref: string; role: string; content: unknown }
/**
 * What the summarizer reads for a run of context entries: inputs, a leading summary and the projected
 * messages. It reads text; image bytes stay in the original entry. Shared by the worker (which folds it) and
 * Core (which needs the same first entry to tell whether a fold is in backoff).
 */
export function historySource(earlier: FileEntry[], projection: Map<string, ContextMessage[]>): SourceItem[] {
  // Once serialized for the summarizer, a signature would become ordinary prompt text.
  const textOnly = (content: unknown) => Array.isArray(content) ? content.map((part) => isImagePart(part) ? { type: 'text', text: '[图片]' } : withoutThinkingSignature(part)) : content;
  return earlier.flatMap<SourceItem>((entry, index) => {
    const ref = `entry:${entry.id}`;
    if (entry.type === 'custom_message') return [{ ref, role: 'user', content: textOnly(entry.content) }];
    if (entry.type === 'compaction' && index === 0) return [{ ref, role: 'summary', content: entry.summary }];
    if (entry.type === 'message' && entry.message.role !== 'system') return (projection.get(entry.id) ?? []).map((message) => ({ ref, role: message.role, content: 'content' in message ? textOnly(message.content) : JSON.stringify(message) }));
    return [];
  });
}
/** A fold is in backoff when any batch range of it (all start at the fold's first source entry) is blocked. */
export function foldBlocked(source: SourceItem[], blocked: Iterable<string>): boolean {
  const start = source[0]?.ref.slice(6);
  return !!start && [...blocked].some((target) => target.startsWith(`range:${start}..`));
}

export interface MaintenanceParams { contextWindow: number; maxOutputTokens: number; contextBudget?: number; calibration?: number; calibrationTrusted?: boolean; systemPrompt: string; volatilePrompt: string; /** Targets (range: keys) that are in backoff or given up on. */ blocked?: ReadonlySet<string>; /** Covered-through entry id of an existing prepared handover for this conversation, if any. */ preparedLastEntry?: string | null }
export interface MaintenanceVerdict { work: boolean; reason: 'budget' | 'prepare' | null; /** Calibrated token estimate of the next request, before its new input. */ estimate: number; /** The soft threshold S, which the calibrated estimate must exceed for 'budget'. */ trigger: number; /** Calibrated new tokens since the previous handover (prepared or activated). */ newTokens: number }
/**
 * Whether background maintenance of a stored projection has work:
 * 1. 'budget': calibrated context exceeds soft threshold S (or raw >= ceiling when untrusted) and either large older
 *    tool results can be collapsed locally or older turns can be folded into a handover immediately.
 * 2. 'prepare': not reducing for 'budget', but calibrated new content since the previous handover exceeds 8,000 tokens
 *    (so background writes and saves a prepared handover without touching the current projection).
 */
export function maintenanceWork(entries: FileEntry[] | undefined, params: MaintenanceParams): MaintenanceVerdict {
  const limits = reductionLimits(params), trigger = limits.soft;
  if (!entries?.length) return { work: false, reason: null, estimate: 0, trigger, newTokens: 0 };
  const items = projectEntries(entries), volatileTokens = tokens(params.volatilePrompt), promptTokens = tokens(params.systemPrompt) + volatileTokens;
  const count = tokens([systemMessage(params.systemPrompt), ...items.flatMap((item) => item.messages).filter((message) => message.role !== 'system')]) + CONTEXT_OVERHEAD + volatileTokens;
  const estimate = Math.round(count * limits.calibration);
  const fresh = newTokensSinceLastHandover(entries, params.preparedLastEntry, limits.calibration);
  const verdict = (reason: 'budget' | 'prepare' | null): MaintenanceVerdict => ({ work: reason !== null, reason, estimate, trigger, newTokens: fresh.newTokens });
  const trusted = calibrationTrusted(limits);
  const blocked = params.blocked ?? new Set<string>();
  const context = contextEntries(entries), projection = new Map(items.map((item) => [item.sourceEntry.id, item.messages]));
  const aboveSoft = count * limits.calibration > trigger || (!trusted && count >= limits.ceiling);
  if (aboveSoft) {
    const older = hygieneScope(items, true);
    if (older && collapseCandidates(items, older, editedTargets(branchOf(entries))).length) return verdict('budget');
    const keepIndex = handoverKeepCut(context, { tailBudget: tailBudgetFor(limits, promptTokens), projection, maintain: true });
    const earlier = context.slice(0, keepIndex);
    if (keepIndex > 0 && foldable(earlier, projection)) {
      const source = historySource(context, projection);
      const target = fresh.firstEntry && fresh.lastEntry ? rangeTarget(fresh.firstEntry, fresh.lastEntry) : '';
      if (source.length > 0 && !foldBlocked(source, blocked) && (!target || !blocked.has(target))) return verdict('budget');
    }
  }
  if (fresh.hasContent && fresh.newTokens > HANDOVER_PREPARE_NEW_TOKENS && fresh.firstEntry && fresh.lastEntry) {
    const target = rangeTarget(fresh.firstEntry, fresh.lastEntry);
    const source = historySource(context, projection);
    if (!blocked.has(target) && !foldBlocked(source, blocked)) return verdict('prepare');
  }
  return verdict(null);
}
