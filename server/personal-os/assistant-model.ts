import { CoreStore, id, now } from './store.ts';
import { toAnthropic, fromAnthropic } from './anthropic-messages.ts';

import { dayStart, shanghaiDate } from '../../shared/cli-timeline.ts';
import { tokens } from './token-estimate.ts';
import { openAiBase } from '../../shared/model-catalog.mjs';
export { tokens } from './token-estimate.ts';
export function jsonObject(value: string): Record<string, unknown> {
  const result = JSON.parse(value.trim().replace(/^```(?:json)?\s*/i, '').replace(/\s*```$/, ''));
  if (!result || Array.isArray(result) || typeof result !== 'object') throw new Error('模型未返回有效结构');
  return result;
}
/** Hard cap on the tokens one assistant's background memory work may use per day, whatever its setting says. */
export const MEMORY_DAILY_TOKENS = 500_000;
export const MEMORY_BUDGET_EXHAUSTED = '今日记忆维护预算已用完';
/** The budget enforced for a saved setting: "0 = unlimited" and anything above the hard cap both mean the cap. */
export const effectiveDailyBudget = (setting: number) => setting > 0 ? Math.min(setting, MEMORY_DAILY_TOKENS) : MEMORY_DAILY_TOKENS;
/** Tokens (actual when known, else reserved) a day of background context maintenance may use per conversation. */
export const MAINTAIN_DAILY_TOKENS = 500_000;
const spent = "COALESCE(SUM(CASE WHEN input_tokens IS NOT NULL AND output_tokens IS NOT NULL THEN input_tokens+output_tokens ELSE reserved_tokens END),0)";
/** Usage purposes excluded from both per-assistant memory budgets and workspace memory panel totals. */
export const SHARED_NON_MEMORY_PURPOSES = ['maintain', 'cli-session-summary', 'cli-next-step'] as const;
/** Daily per-assistant memory budget also excludes retrieval calls (which have their own separate cap). */
const MEMORY_BUDGET_EXCLUDED_SQL = [...SHARED_NON_MEMORY_PURPOSES, 'embed', 'rerank'].map((purpose) => `'${purpose}'`).join(',');
/** Workspace memory settings panel preserves existing embed/rerank accounting while excluding compact & shared non-memory purposes. */
export const MEMORY_SUMMARY_EXCLUDED_PURPOSES = ['compact', ...SHARED_NON_MEMORY_PURPOSES] as const;
export const MEMORY_SUMMARY_EXCLUDED_SQL = MEMORY_SUMMARY_EXCLUDED_PURPOSES.map((purpose) => `'${purpose}'`).join(',');
/** Tokens an assistant's background memory work has used since local midnight (what its daily budget is counted against). */
export function memoryUsage(store: CoreStore, botId: string): number {
  const start = new Date(); start.setHours(0, 0, 0, 0);
  return Number(store.get(`SELECT ${spent} n FROM assistant_usage WHERE bot_id=? AND task_id IS NULL AND purpose NOT IN (${MEMORY_BUDGET_EXCLUDED_SQL}) AND created_at>=?`, botId, start.getTime())!.n);
}
export function checkSummaryBudget(store: CoreStore, reserve: number) {
  const usage = store.get(`SELECT count(*) calls, ${spent} n FROM assistant_usage
    WHERE purpose='cli-session-summary' AND created_at>=?`, dayStart(shanghaiDate(now())))!;
  if (Number(usage.calls) >= 600 || Number(usage.n) + reserve > 400_000) throw new BudgetSpent('今日会话摘要预算已用完');
}
export const NEXT_STEP_DAILY_CALLS = 600;
export const NEXT_STEP_DAILY_TOKENS = 400_000;
export function checkNextStepBudget(store: CoreStore, reserve: number) {
  const since = dayStart(shanghaiDate(now()));
  const workspaceUsage = store.get(`SELECT count(*) calls, ${spent} n FROM cli_next_step_usage WHERE created_at>=?`, since)!;
  const legacyUsage = store.get(`SELECT count(*) calls, ${spent} n FROM assistant_usage WHERE purpose='cli-next-step' AND created_at>=?`, since)!;
  const calls = Number(workspaceUsage.calls) + Number(legacyUsage.calls);
  const used = Number(workspaceUsage.n) + Number(legacyUsage.n);
  if (calls >= NEXT_STEP_DAILY_CALLS || used + reserve > NEXT_STEP_DAILY_TOKENS) throw new BudgetSpent('今日下一步指令提示预算已用完');
}
/** Maintenance tokens one conversation has used since local midnight. */
export function maintainUsage(store: CoreStore, conversationId: string): number {
  const start = new Date(); start.setHours(0, 0, 0, 0);
  return Number(store.get(`SELECT ${spent} n FROM assistant_usage WHERE conversation_id=? AND purpose='maintain' AND created_at>=?`, conversationId, start.getTime())!.n);
}
/** The model stopped at its output cap (`finish_reason=length`); `partial` is what it wrote. Callers that can use a partial text ask for it with `allowTruncated`. */
export class TruncatedOutput extends Error {
  constructor(readonly partial: string) { super('模型整理未完整结束，原文已保留'); }
}
/** The daily allowance of background work is spent: no fault of the target being summarized. */
export class BudgetSpent extends Error {}
/** The backup memory model: where a memory or tidy-up call goes once more when its own model fails. */
export interface FallbackModel { connectionId?: string; model: string }
type CompletionArgs = {
  taskId?: string;
  conversationId?: string;
  connectionId?: string;
  model?: string;
  fallback?: FallbackModel;
  chatFallback?: FallbackModel;
  instruction: string;
  content: string;
  maxOutput?: number;
  signal?: AbortSignal;
  dailyBudget?: number;
  maintainBudget?: number;
  lowReasoningEffort?: boolean;
  timeoutMs?: number;
} & (
  | { purpose: 'cli-next-step'; botId?: string }
  | { purpose: string; botId: string }
);
const MAX_PARAM_CACHE = 500;
const PARAM_CACHE_TTL_MS = 6 * 60 * 60 * 1000;
const MAX_ERROR_BODY_BYTES = 4096;
const unsupportedLowReasoning = new Map<string, number>();
const completionTokenPreference = new Map<string, { useCompletionTokens: boolean; expiresAt: number }>();

function paramCacheKey(workspace: string, model: { provider: string; endpoint: string; model: string }): string {
  return `${workspace}\0${model.provider}\0${model.endpoint}\0${model.model}`;
}
function isCachedUnsupportedReasoning(workspace: string, model: { provider: string; endpoint: string; model: string }): boolean {
  const key = paramCacheKey(workspace, model);
  const expiresAt = unsupportedLowReasoning.get(key);
  if (expiresAt === undefined) return false;
  if (expiresAt <= now()) {
    unsupportedLowReasoning.delete(key);
    return false;
  }
  return true;
}
function rememberUnsupportedLowReasoning(workspace: string, model: { provider: string; endpoint: string; model: string }): void {
  const key = paramCacheKey(workspace, model);
  unsupportedLowReasoning.delete(key);
  if (unsupportedLowReasoning.size >= MAX_PARAM_CACHE) {
    const oldest = unsupportedLowReasoning.keys().next().value;
    if (oldest !== undefined) unsupportedLowReasoning.delete(oldest);
  }
  unsupportedLowReasoning.set(key, now() + PARAM_CACHE_TTL_MS);
}
function cachedCompletionTokenPreference(workspace: string, model: { provider: string; endpoint: string; model: string }): boolean | undefined {
  const key = paramCacheKey(workspace, model);
  const entry = completionTokenPreference.get(key);
  if (!entry) return undefined;
  if (entry.expiresAt <= now()) {
    completionTokenPreference.delete(key);
    return undefined;
  }
  return entry.useCompletionTokens;
}
function rememberCompletionTokenPreference(workspace: string, model: { provider: string; endpoint: string; model: string }, useCompletionTokens: boolean): void {
  const key = paramCacheKey(workspace, model);
  completionTokenPreference.delete(key);
  if (completionTokenPreference.size >= MAX_PARAM_CACHE) {
    const oldest = completionTokenPreference.keys().next().value;
    if (oldest !== undefined) completionTokenPreference.delete(oldest);
  }
  completionTokenPreference.set(key, { useCompletionTokens, expiresAt: now() + PARAM_CACHE_TTL_MS });
}
function prefersMaxCompletionTokens(workspace: string, model: { provider: string; endpoint: string; model: string }): boolean {
  if (model.provider === 'anthropic') return false;
  const cached = cachedCompletionTokenPreference(workspace, model);
  if (cached !== undefined) return cached;
  return /(?:^|[/])o(?:1|3|4)(?:[-.]|$)/i.test(model.model);
}
function supportsConfirmedLowReasoning(workspace: string, model: { provider: string; endpoint: string; model: string }): boolean {
  if (isCachedUnsupportedReasoning(workspace, model)) return false;
  if (/(?:^|[/])MiniMax-M3\.1-Flash$/i.test(model.model)) return true;
  if (model.provider === 'anthropic') {
    return /(?:^|[/])claude-(?:3-7|sonnet-4|opus-4|haiku-4|4)/i.test(model.model);
  }
  return /(?:^|[/])(?:o1|o3|o4|gpt-5|gpt-6)(?:[-.]|$)/i.test(model.model);
}
async function readBoundedErrorText(response: Response): Promise<string> {
  if (!response.body) return '';
  const reader = response.body.getReader();
  const decoder = new TextDecoder();
  let text = '';
  let bytes = 0;
  try {
    while (bytes < MAX_ERROR_BODY_BYTES) {
      const { done, value } = await reader.read();
      if (done || !value) break;
      const slice = value.byteLength + bytes > MAX_ERROR_BODY_BYTES
        ? value.subarray(0, MAX_ERROR_BODY_BYTES - bytes)
        : value;
      bytes += slice.byteLength;
      text += decoder.decode(slice, { stream: true });
      if (bytes >= MAX_ERROR_BODY_BYTES) break;
    }
    text += decoder.decode();
  } catch {
    // Ignore read errors on error body.
  } finally {
    await reader.cancel().catch(() => {});
  }
  return text;
}
const NON_PARAM_ERROR_RE = /context_length|context length|maximum context|too many tokens|model_not_found|model does not exist|invalid_api_key|incorrect api key|authentication|unauthorized|rate_limit|insufficient_quota|quota/i;
const PARAM_REJECT_HINT_RE = /unsupported|unrecognized|unknown|not allowed|not supported|extra_forbidden|extra inputs are not permitted|invalid_request|invalid parameter|does not support/i;
function isReasoningParamRejected(errorText: string, provider: string): boolean {
  if (!errorText || NON_PARAM_ERROR_RE.test(errorText)) return false;
  if (provider === 'anthropic') {
    if (/output_config/i.test(errorText)) return true;
    return /\beffort\b/i.test(errorText) && PARAM_REJECT_HINT_RE.test(errorText);
  }
  if (/reasoning_effort/i.test(errorText)) return true;
  return /\breasoning\b/i.test(errorText) && PARAM_REJECT_HINT_RE.test(errorText);
}
function isMaxTokensRejected(errorText: string): boolean {
  if (!errorText || NON_PARAM_ERROR_RE.test(errorText)) return false;
  return /\bmax_tokens\b/i.test(errorText) && (/max_completion_tokens/i.test(errorText) || PARAM_REJECT_HINT_RE.test(errorText));
}
function isMaxCompletionTokensRejected(errorText: string): boolean {
  if (!errorText || NON_PARAM_ERROR_RE.test(errorText)) return false;
  return /\bmax_completion_tokens\b/i.test(errorText) && (/\bmax_tokens\b/i.test(errorText) || PARAM_REJECT_HINT_RE.test(errorText));
}
export async function assistantCompletion(store: CoreStore, args: CompletionArgs & { allowTruncated: true }): Promise<{ text: string; truncated: boolean }>;
export async function assistantCompletion(store: CoreStore, args: CompletionArgs & { allowTruncated?: false }): Promise<string>;
export async function assistantCompletion(store: CoreStore, args: CompletionArgs & { allowTruncated?: boolean }): Promise<string | { text: string; truncated: boolean }> {
  // Only context compression may use the conversation model as a last resort.
  // Keep the configured backup first and account for each distinct attempt.
  const choices = [{ connectionId: args.connectionId, model: args.model, label: '' }];
  const compact = args.purpose === 'compact' || args.purpose === 'maintain';
  for (const [label, option] of [['备用模型', args.fallback], ['对话模型', compact ? args.chatFallback : undefined]] as const) {
    const model = option?.model.trim();
    if (model) choices.push({ connectionId: option?.connectionId ?? args.connectionId, model, label });
  }
  let failure: unknown;
  for (const [index, choice] of choices.entries()) {
    if (choices.slice(0, index).some(previous => sameModel(store, args.botId, previous, choice))) continue;
    args.signal?.throwIfAborted();
    try {
      return await completeWith(store, args, choice);
    } catch (error) {
      // A paid partial answer is handled by the caller's split/retry policy.
      if (error instanceof BudgetSpent || error instanceof TruncatedOutput || args.signal?.aborted) throw error;
      failure = index === 0 ? error : new Error(`${errorText(failure)}；${choice.label} ${choice.model}：${errorText(error)}`, { cause: error });
    }
  }
  throw failure;
}
const errorText = (error: unknown) => error instanceof Error ? error.message : String(error);
/** Whether two choices name the same connection and model (unresolvable ones count as different). */
function sameModel(store: CoreStore, botId: string | undefined, a: { connectionId?: string; model?: string }, b: { connectionId?: string; model?: string }) {
  try {
    const first = store.modelConfig(botId, a), second = store.modelConfig(botId, b);
    return first.connectionId === second.connectionId && first.model === second.model;
  } catch { return false; }
}
async function completeWith(store: CoreStore, args: CompletionArgs & { allowTruncated?: boolean }, use: { connectionId?: string; model?: string }): Promise<string | { text: string; truncated: boolean }> {
  // Memory and tidy-up name their provider and model; without them the assistant's chat model (or workspace default) is used.
  const workspaceUsage = args.purpose === 'cli-next-step' && !args.botId;
  const model = store.modelConfig(args.botId, use);
  const limits = store.modelLimitSettings(model);
  const maximum = Math.min(args.maxOutput ?? 4096, limits.maxOutputTokens, Math.floor(limits.contextWindow / 4));
  const reserved = tokens(args.instruction + args.content) + 128 + maximum;
  if (reserved > limits.contextWindow - 256) throw new Error('待整理内容超出模型窗口，请选择更大窗口的模型');
  const start = new Date(); start.setHours(0, 0, 0, 0);
  const invoice = id();
  store.transaction(() => {
    // Memory work (task_id IS NULL) is budgeted per assistant per day; background context maintenance has no task
    // either but has its own per-conversation cap, so it neither consumes nor is blocked by the memory budget.
    // Embedding and rerank calls (retrieval.ts) are tracked in the same table but have their own, separate cap.
    if (!workspaceUsage && args.botId) {
      const used = Number(store.get(`SELECT ${spent} n FROM assistant_usage WHERE bot_id=? AND task_id IS NULL AND purpose NOT IN (${MEMORY_BUDGET_EXCLUDED_SQL}) AND created_at>=?`, args.botId, start.getTime())!.n);
      if (args.dailyBudget !== undefined && used + reserved > effectiveDailyBudget(args.dailyBudget)) throw new BudgetSpent(MEMORY_BUDGET_EXHAUSTED);
    }
    if (args.maintainBudget !== undefined && maintainUsage(store, args.conversationId ?? '') + reserved > args.maintainBudget) throw new BudgetSpent('今日后台整理预算已用完');
    if (args.purpose === 'cli-session-summary') checkSummaryBudget(store, reserved);
    if (args.purpose === 'cli-next-step') checkNextStepBudget(store, reserved);
    if (workspaceUsage) {
      store.insert('cli_next_step_usage', { id: invoice, purpose: args.purpose, model: model.model, status: 'running', reserved_tokens: reserved, created_at: now() });
    } else {
      store.insert('assistant_usage', { id: invoice, bot_id: args.botId!, task_id: args.taskId ?? null, conversation_id: args.conversationId ?? null, purpose: args.purpose, model: model.model, status: 'running', reserved_tokens: reserved, created_at: now() });
    }
  });
  const usageTable = workspaceUsage ? 'cli_next_step_usage' : 'assistant_usage';
  try {
    const requestSignal = AbortSignal.any([AbortSignal.timeout(args.timeoutMs ?? 90000), ...(args.signal ? [args.signal] : [])]);
    const url = (model.provider === 'anthropic' ? model.endpoint.replace(/\/$/, '') : openAiBase(model.endpoint)) +
      (model.provider === 'anthropic'
        ? (new URL(model.endpoint).pathname.replace(/\/$/, '').endsWith('/v1') ? '/messages' : '/v1/messages')
        : '/chat/completions');
    const headers: Record<string, string> = model.provider === 'anthropic'
      ? { 'Content-Type': 'application/json', 'x-api-key': model.apiKey, 'anthropic-version': '2023-06-01' }
      : { 'Content-Type': 'application/json', Authorization: `Bearer ${model.apiKey}` };
    const buildPayload = (withLowEffort: boolean, useCompletionTokens: boolean): Record<string, unknown> => {
      const base: Record<string, unknown> = {
        model: model.model,
        messages: [{ role: 'system', content: args.instruction }, { role: 'user', content: args.content }],
        ...(model.provider !== 'anthropic' && useCompletionTokens ? { max_completion_tokens: maximum } : { max_tokens: maximum }),
        stream: false,
        ...(withLowEffort && model.provider !== 'anthropic' ? { reasoning_effort: 'low' } : {}),
      };
      if (model.provider === 'anthropic') {
        const anthropicPayload = toAnthropic(base);
        if (withLowEffort) anthropicPayload.output_config = { effort: 'low' };
        return anthropicPayload;
      }
      return base;
    };
    let withLowEffort = Boolean(args.lowReasoningEffort && supportsConfirmedLowReasoning(store.workspace, model));
    let useCompletionTokens = prefersMaxCompletionTokens(store.workspace, model);
    let payload = buildPayload(withLowEffort, useCompletionTokens);
    let response = await fetch(url, { method: 'POST', headers, body: JSON.stringify(payload), redirect: 'error', signal: requestSignal });
    const tried = new Set<string>([`${withLowEffort ? 1 : 0}:${useCompletionTokens ? 1 : 0}`]);
    for (let retries = 0; retries < 2 && (response.status === 400 || response.status === 422); retries++) {
      const errorBody = await readBoundedErrorText(response);
      let nextLowEffort = withLowEffort;
      let nextCompletionTokens = useCompletionTokens;
      if (withLowEffort && isReasoningParamRejected(errorBody, model.provider)) {
        rememberUnsupportedLowReasoning(store.workspace, model);
        nextLowEffort = false;
      }
      if (model.provider !== 'anthropic') {
        if (!useCompletionTokens && isMaxTokensRejected(errorBody)) {
          rememberCompletionTokenPreference(store.workspace, model, true);
          nextCompletionTokens = true;
        } else if (useCompletionTokens && isMaxCompletionTokensRejected(errorBody)) {
          rememberCompletionTokenPreference(store.workspace, model, false);
          nextCompletionTokens = false;
        }
      }
      const nextKey = `${nextLowEffort ? 1 : 0}:${nextCompletionTokens ? 1 : 0}`;
      if (tried.has(nextKey)) {
        throw new Error(`模型服务返回 ${response.status}`);
      }
      tried.add(nextKey);
      withLowEffort = nextLowEffort;
      useCompletionTokens = nextCompletionTokens;
      requestSignal.throwIfAborted();
      payload = buildPayload(withLowEffort, useCompletionTokens);
      response = await fetch(url, { method: 'POST', headers, body: JSON.stringify(payload), redirect: 'error', signal: requestSignal });
    }
    if (!response.ok) { await response.body?.cancel(); throw new Error(`模型服务返回 ${response.status}`); }
    const body = await response.text(); if (body.length > 2_000_000) throw new Error('模型响应过大');
    const raw = JSON.parse(body);
    const value = model.provider === 'anthropic' ? fromAnthropic(raw, payload) : raw;
    const usage = raw.usage;
    const number = (n: unknown) => Number.isSafeInteger(n) && Number(n) >= 0 ? Number(n) : null;
    const cacheRead = number(model.provider === 'anthropic' ? usage?.cache_read_input_tokens : usage?.prompt_tokens_details?.cached_tokens);
    const cacheWrite = number(model.provider === 'anthropic' ? usage?.cache_creation_input_tokens : usage?.prompt_tokens_details?.cache_creation_tokens);
    const baseInput = number(model.provider === 'anthropic' ? usage?.input_tokens : usage?.prompt_tokens);
    const totalInput = baseInput === null ? null : baseInput + (model.provider === 'anthropic' ? (cacheRead ?? 0) + (cacheWrite ?? 0) : 0);
    store.run(`UPDATE ${usageTable} SET status='succeeded',input_tokens=?,output_tokens=?,cache_read=?,cache_write=?,finished_at=? WHERE id=?`, totalInput, number(model.provider === 'anthropic' ? usage?.output_tokens : usage?.completion_tokens), cacheRead, cacheWrite, now(), invoice);
    const choice = (value.choices as Array<{ finish_reason: string; message: { content: string } }> | undefined)?.[0];
    const written = choice?.message?.content;
    // A cut-off answer is still a paid, valid receipt; only callers that asked for it get the partial text.
    if (choice?.finish_reason === 'length' && written?.trim()) {
      if (args.allowTruncated) return { text: written, truncated: true };
      throw new TruncatedOutput(written);
    }
    if (choice?.finish_reason !== 'stop' || !written?.trim()) throw new Error('模型整理未完整结束，原文已保留');
    return args.allowTruncated ? { text: written, truncated: false } : written;
  } catch (error) {
    store.run(`UPDATE ${usageTable} SET status=CASE WHEN status='succeeded' THEN 'invalid' ELSE 'unknown' END,finished_at=? WHERE id=?`, now(), invoice);
    throw error;
  }
}
