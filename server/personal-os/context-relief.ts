import type { SessionManager } from '@earendil-works/pi-coding-agent';
import { isTurnStart, type SourceItem } from './context-tools.ts';
import { tokens } from './token-estimate.ts';

type Projection = ReturnType<SessionManager['buildSessionProjection']>['entries'];
type Message = Projection[number]['messages'][number];

/** Split an oversized item, including JSON escaping in the budget. Every piece points at its original. */
export function splitHistoryItems(source: SourceItem[], budget: number): SourceItem[] {
  return source.flatMap(item => {
    if (tokens(item) <= budget) return [item];
    const text = typeof item.content === 'string' ? item.content : JSON.stringify(item.content);
    const pieces: SourceItem[] = [];
    for (let offset = 0; offset < text.length;) {
      const part = (end: number) => ({ ...item, content: text.slice(offset, end), offset, totalChars: text.length });
      let low = offset, high = Math.min(text.length, offset + budget * 3);
      while (low < high) {
        const middle = Math.ceil((low + high) / 2);
        if (tokens(part(middle)) <= budget) low = middle;
        else high = middle - 1;
      }
      if (low < text.length && /[\uD800-\uDBFF]/u.test(text[low - 1])) low--;
      if (low <= offset) throw new Error('待整理内容超出模型窗口');
      pieces.push(part(low));
      offset = low;
    }
    return pieces;
  });
}

/** Keep the newest parallel calls and any explicitly retrieved originals of this task verbatim. */
export function protectedResults(items: Projection, current: number) {
  const protectedIds = new Set<string>();
  let latest = -1;
  for (let i = current; i < items.length; i++) {
    for (const msg of items[i].messages) if (msg.role === 'assistant') {
      for (const part of msg.content) if (part.type === 'toolCall') {
        latest = i;
        if (
          (part.arguments.action === 'memory.search' && String(part.arguments.query).startsWith('entry:')) ||
          (part.arguments.action === 'memory.source' && String(part.arguments.ref).startsWith('entry:'))
        ) protectedIds.add(part.id);
      }
    }
  }
  return (index: number, callId: string) => index >= current && (index >= latest || protectedIds.has(callId));
}

/**
 * Last resort for one request only. Never append these edits to the transcript or claim a summary succeeded.
 * The next worker and idle maintenance can still summarize the originals. Preserve all user inputs, the
 * working note (in the separate prompt), previous compaction and live proposals/results.
 */
export function localContext(items: Projection, current: number, toFree: number): Message[] {
  const keep = protectedResults(items, current);
  const rows = items.map(item => item.messages.slice());
  for (let index = 0; index < items.length && toFree > 0; index++) {
    const { sourceEntry } = items[index];
    const message = rows[index][0];
    if (message?.role !== 'toolResult' || keep(index, message.toolCallId)) continue;
    const text = `工具结果已临时收起（${message.isError ? '失败' : '已返回'}）。用 memory.source(ref="entry:${sourceEntry.id}") 分页读取原文，不要重新执行。`;
    const content = [{ type: 'text' as const, text }];
    const saving = tokens(message.content) - tokens(content);
    if (saving <= 0) continue;
    rows[index][0] = { ...message, content };
    toFree -= saving;
  }
  // Remove responses only in complete old turns, never break an assistant/tool pair.
  const starts = items.flatMap(({ sourceEntry }, i) => i < current && isTurnStart(sourceEntry) ? [i] : []);
  for (const [n, start] of starts.entries()) {
    if (toFree <= 0) break;
    const end = starts[n + 1] ?? current;
    const removed: number[] = [];
    const refs: string[] = [];
    let before = 0;
    for (let i = start; i < end; i++) {
      const message = rows[i][0];
      if (message?.role !== 'assistant' && message?.role !== 'toolResult') continue;
      removed.push(i);
      before += tokens(rows[i]);
      const status = message.role === 'toolResult' ? (message.isError ? '工具失败' : '工具已返回') : '助手';
      refs.push(`${status} entry:${items[i].sourceEntry.id}`);
    }
    if (!removed.length) continue;
    const pointer: Message = {
      role: 'custom', customType: 'nex.deferred', display: false, timestamp: 0,
      content: '以上为历史请求，回复已临时收起。先用 memory.source 查原文，不要重复执行。' + refs.join('，'),
    };
    const saving = before - tokens(pointer);
    if (saving <= 0) continue;
    for (const i of removed) rows[i] = [];
    rows[removed[0]] = [pointer];
    toFree -= saving;
  }
  return rows.flat();
}

const OVERFLOW_PATTERNS = [
  /prompt (?:is )?too long/i,
  /prompt exceeds max length/i,
  /request_too_large/i,
  /input is too long for requested model/i,
  /exceeds the context window/i,
  /exceeds (?:the )?(?:model'?s )?maximum context length/i,
  /input token count.*exceeds the maximum/i,
  /maximum prompt length is \d+/i,
  /reduce the length of the messages/i,
  /maximum context length is \d+ tokens/i,
  /exceeds (?:the )?maximum allowed input length/i,
  /input \(\d+ tokens\) is longer than the model'?s context length/i,
  /exceeds the limit of \d+/i,
  /exceeds the available context size/i,
  /greater than the context length/i,
  /context window exceeds limit/i,
  /context window exceeded/i,
  /exceeded model token limit/i,
  /too large for model with \d+ maximum context length/i,
  /prompt has [\d,]+ tokens?, but the configured context size is [\d,]+ tokens?/i,
  /model_context_window_exceeded/i,
  /prompt too long; exceeded (?:max )?context length/i,
  /range of input length should be/i,
  /context[_ ]length[_ ]exceeded/i,
  /too many tokens/i,
  /token limit exceeded/i,
];

const NON_OVERFLOW_PATTERNS = [
  /^(?:Throttling error|Service unavailable):/i,
  /rate[_ -]?limit/i,
  /too many requests/i,
  /insufficient[_ ](?:quota|balance|credits)/i,
  /billing[_ ]error/i,
  /credit balance is too low/i,
  /usage limit reached/i,
  /quota[_ ]exceeded/i,
];

export interface OverflowCheckMessage {
  stopReason?: string;
  errorMessage?: string;
  usage?: { input?: number; output?: number; cacheRead?: number };
}

/**
 * Detect provider context-overflow failures (aligned with @earendil-works/pi-ai utils/overflow,
 * which is not re-exported by @earendil-works/pi-coding-agent or directly listed in dependencies).
 * Rate limits, quota/billing errors, ordinary 400s, and completed responses return false.
 */
export function isContextOverflow(message: OverflowCheckMessage | undefined, contextWindow?: number, httpStatus?: number): boolean {
  if (!message) return false;
  if (httpStatus !== undefined && (httpStatus === 401 || httpStatus === 402 || httpStatus === 403 || httpStatus === 404 || httpStatus === 429 || httpStatus >= 500)) {
    return false;
  }
  if (message.stopReason === 'error' && message.errorMessage) {
    if (NON_OVERFLOW_PATTERNS.some((pattern) => pattern.test(message.errorMessage!))) return false;
    return OVERFLOW_PATTERNS.some((pattern) => pattern.test(message.errorMessage!));
  }
  if (contextWindow && message.stopReason === 'length' && (message.usage?.output ?? 0) === 0) {
    const inputTokens = (message.usage?.input ?? 0) + (message.usage?.cacheRead ?? 0);
    if (inputTokens >= contextWindow * 0.99) return true;
  }
  return false;
}
