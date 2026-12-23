import { secretRefsIn } from "../../shared/secrets.ts";
import type { CoreStore, Row } from "./store.ts";

/** Delegated tasks and background jobs inherit the channel of their initiating task. */
export function channelOrigin(store: CoreStore, taskId: string, lookup: (id: string) => Row | undefined) {
  const pending = [taskId], visited = new Set<string>();
  while (pending.length) {
    const current = pending.shift()!;
    if (!current || visited.has(current)) continue;
    visited.add(current);
    const source = lookup(current);
    if (source) return source;
    const link = store.get("SELECT parent_task_id,root_task_id FROM a2a_messages WHERE child_task_id=? LIMIT 1", current);
    const job = store.get("SELECT j.origin_task_id FROM agent_jobs j JOIN tasks t ON t.conversation_id=j.conversation_id WHERE t.id=? LIMIT 1", current);
    for (const ancestor of [link?.parent_task_id, link?.root_task_id, job?.origin_task_id]) {
      if (typeof ancestor === "string") pending.push(ancestor);
    }
  }
}

export interface NativeChannelContext {
  channel: "feishu" | "wecom" | "group";
  chatType: "group" | "p2p";
  chatId: string;
  chatName?: string;
  senderName?: string;
  senderId?: string;
  messageId?: string;
  threadId?: string;
  timestampMs?: number;
}

export interface ChannelContextKeys {
  taskId?: string | null;
  todoId?: string | null;
  jobConversationId?: string | null;
  attachmentIds?: readonly string[];
}

export interface ChannelContextSeed {
  taskId?: string | null;
  conversationId?: string | null;
  todoId?: string | null;
  attachmentIds?: readonly string[];
}

export interface ChannelContextCacheOptions {
  nowMs?: number;
  maxEntries?: number;
  ttlMs?: number;
}

export const CHANNEL_CONTEXT_MAX_ENTRIES = 512;
export const CHANNEL_CONTEXT_TTL_MS = 24 * 60 * 60_000;

interface CacheEntry {
  ctx: NativeChannelContext;
  expiresAt: number;
}

const CHANNEL_TIME_WINDOW_MS = 15 * 60_000;
const shanghaiParts = new Intl.DateTimeFormat("en-CA", {
  timeZone: "Asia/Shanghai",
  year: "numeric",
  month: "2-digit",
  day: "2-digit",
  hour: "2-digit",
  minute: "2-digit",
  hourCycle: "h23",
});

function formatShanghaiDateTime(ms: number): { date: string; time: string } {
  const parts = Object.fromEntries(shanghaiParts.formatToParts(new Date(ms)).map((part) => [part.type, part.value]));
  return {
    date: `${parts.year}-${parts.month}-${parts.day}`,
    time: `${parts.hour}:${parts.minute}`,
  };
}

function formatApproxTimeRange(timestampMs: number): string {
  const start = formatShanghaiDateTime(timestampMs - CHANNEL_TIME_WINDOW_MS);
  const end = formatShanghaiDateTime(timestampMs + CHANNEL_TIME_WINDOW_MS);
  return start.date === end.date
    ? `${start.date} ${start.time}–${end.time} CST`
    : `${start.date} ${start.time}–${end.date} ${end.time} CST`;
}

function cleanString(value: unknown, max = 160): string | undefined {
  if (typeof value !== "string") return undefined;
  const trimmed = value.replace(/\s+/g, " ").trim();
  return trimmed ? trimmed.slice(0, max) : undefined;
}

function sanitizeContext(ctx: NativeChannelContext): NativeChannelContext | undefined {
  const chatId = cleanString(ctx.chatId, 128);
  if (!chatId) return undefined;
  const chatName = cleanString(ctx.chatName, 80);
  const senderName = cleanString(ctx.senderName, 80);
  const senderId = cleanString(ctx.senderId, 128);
  const messageId = cleanString(ctx.messageId, 128);
  const threadId = cleanString(ctx.threadId, 128);
  const timestampMs = typeof ctx.timestampMs === "number" && Number.isFinite(ctx.timestampMs) && ctx.timestampMs > 0
    ? ctx.timestampMs
    : undefined;
  return {
    channel: ctx.channel,
    chatType: ctx.chatType,
    chatId,
    ...(chatName ? { chatName } : {}),
    ...(senderName ? { senderName } : {}),
    ...(senderId ? { senderId } : {}),
    ...(messageId ? { messageId } : {}),
    ...(threadId ? { threadId } : {}),
    ...(timestampMs !== undefined ? { timestampMs } : {}),
  };
}

// Per-store bounded LRU/TTL cache. Channel hints are a weak dependency: if an entry is evicted
// or Core restarts, callers simply omit the hint rather than querying historical DB rows.
const caches = new WeakMap<object, Map<string, CacheEntry>>();

function cacheFor(store: object, create: true): Map<string, CacheEntry>;
function cacheFor(store: object, create: false): Map<string, CacheEntry> | undefined;
function cacheFor(store: object, create: boolean): Map<string, CacheEntry> | undefined {
  let cache = caches.get(store);
  if (!cache && create) {
    cache = new Map();
    caches.set(store, cache);
  }
  return cache;
}

function pruneCache(cache: Map<string, CacheEntry>, nowMs: number, maxEntries: number) {
  if (cache.size <= maxEntries) return;
  for (const [key, entry] of cache) {
    if (entry.expiresAt <= nowMs) cache.delete(key);
  }
  while (cache.size > maxEntries) {
    const oldest = cache.keys().next().value;
    if (oldest === undefined) break;
    cache.delete(oldest);
  }
}

function collectWriteKeys(keys: ChannelContextKeys): string[] {
  const out: string[] = [];
  const taskId = cleanString(keys.taskId, 128);
  if (taskId) out.push(`task:${taskId}`);
  const todoId = cleanString(keys.todoId, 128);
  if (todoId) out.push(`todo:${todoId}`);
  const jobConvId = cleanString(keys.jobConversationId, 128);
  if (jobConvId) out.push(`job:${jobConvId}`);
  if (keys.attachmentIds) {
    for (const raw of keys.attachmentIds) {
      const attId = cleanString(raw, 128);
      if (attId) out.push(`att:${attId}`);
    }
  }
  return out;
}

function collectReadKeys(seed: ChannelContextSeed): string[] {
  const out: string[] = [];
  const taskId = cleanString(seed.taskId, 128);
  if (taskId) out.push(`task:${taskId}`);
  const todoId = cleanString(seed.todoId, 128);
  if (todoId) out.push(`todo:${todoId}`);
  const convId = cleanString(seed.conversationId, 128);
  if (convId) out.push(`job:${convId}`);
  if (seed.attachmentIds) {
    for (const raw of seed.attachmentIds) {
      const attId = cleanString(raw, 128);
      if (attId) out.push(`att:${attId}`);
    }
  }
  return out;
}

/** Records a compact native-channel pointer in the bounded in-memory cache when an inbound message arrives. */
export function rememberNativeChannelContext(
  store: object,
  keys: ChannelContextKeys,
  ctx: NativeChannelContext,
  options: ChannelContextCacheOptions = {},
): void {
  const sanitized = sanitizeContext(ctx);
  if (!sanitized) return;
  const writeKeys = collectWriteKeys(keys);
  if (!writeKeys.length) return;
  const nowMs = options.nowMs ?? Date.now();
  const maxEntries = Math.max(1, Math.trunc(options.maxEntries ?? CHANNEL_CONTEXT_MAX_ENTRIES));
  const ttlMs = Math.max(1, Math.trunc(options.ttlMs ?? CHANNEL_CONTEXT_TTL_MS));
  const expiresAt = nowMs + ttlMs;
  const cache = cacheFor(store, true);
  for (const key of writeKeys) {
    cache.delete(key);
    cache.set(key, { ctx: sanitized, expiresAt });
  }
  pruneCache(cache, nowMs, maxEntries);
}

/**
 * Looks up a cached native-channel pointer in O(1) memory with zero DB queries.
 * Returns undefined when the task/todo/job did not originate from a native channel or the weak cache entry expired/evicted.
 */
export function resolveNativeChannelContext(
  store: object,
  seed: ChannelContextSeed,
  nowMs = Date.now(),
): NativeChannelContext | undefined {
  const cache = cacheFor(store, false);
  if (!cache || cache.size === 0) return undefined;
  for (const key of collectReadKeys(seed)) {
    const entry = cache.get(key);
    if (!entry) continue;
    if (entry.expiresAt <= nowMs) {
      cache.delete(key);
      continue;
    }
    cache.delete(key);
    cache.set(key, entry);
    return entry.ctx;
  }
  return undefined;
}

/** Propagates an existing in-memory channel pointer across a task -> todo / job / A2A child boundary. */
export function propagateNativeChannelContext(
  store: object,
  from: ChannelContextSeed,
  to: ChannelContextKeys,
  options: ChannelContextCacheOptions = {},
): NativeChannelContext | undefined {
  const ctx = resolveNativeChannelContext(store, from, options.nowMs);
  if (!ctx) return undefined;
  rememberNativeChannelContext(store, to, ctx, options);
  return ctx;
}

/** Compact one-line native channel hint so an assistant or coding agent can fetch original context if needed. */
export function formatNativeChannelHint(ctx: NativeChannelContext): string {
  const channelLabel = ctx.channel === "feishu"
    ? (ctx.chatType === "group" ? "飞书群" : "飞书私聊")
    : ctx.channel === "wecom"
      ? (ctx.chatType === "group" ? "企业微信群" : "企业微信私聊")
      : "NexBot 群";
  const head = ctx.chatName ? `${channelLabel}「${ctx.chatName}」` : channelLabel;
  const idKey = ctx.channel === "group" ? "group_id" : "chat_id";
  const details: string[] = [`${idKey}: ${ctx.chatId}`];
  if (ctx.threadId) details.push(`thread_id: ${ctx.threadId}`);
  if (ctx.senderName && ctx.senderId && ctx.senderName !== ctx.senderId) {
    details.push(`发送人: ${ctx.senderName} (${ctx.senderId})`);
  } else if (ctx.senderName || ctx.senderId) {
    details.push(`发送人: ${ctx.senderName ?? ctx.senderId}`);
  }
  if (ctx.timestampMs !== undefined) details.push(`时间约 ${formatApproxTimeRange(ctx.timestampMs)}`);
  if (ctx.messageId) details.push(`message_id: ${ctx.messageId}`);
  return `来源通道：${head}（${details.join("，")}；如需原始上下文可按此信息查回）`;
}

/** Only the NexBot app may display or decide approvals involving a vault secret. */
export function appOnlyApproval(tool: unknown, args: unknown, snapshot: unknown) {
  try {
    const policy = JSON.parse(String(snapshot ?? "{}"));
    return String(tool).startsWith("secret.") || String(tool).startsWith("plan.") || policy.secretOriginMismatch === true || policy.rememberDisabled === true
      || String(args).includes("{{secret:") || secretRefsIn(JSON.parse(String(args))).length > 0;
  } catch { return true; }
}
