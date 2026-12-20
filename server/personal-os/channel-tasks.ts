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

type ReadableStore = {
  get(sql: string, ...params: unknown[]): Row | undefined;
};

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

function safeGet(store: ReadableStore, sql: string, ...params: unknown[]): Row | undefined {
  try {
    return store.get(sql, ...params);
  } catch {
    return undefined;
  }
}

function cleanString(value: unknown, max = 160): string | undefined {
  if (typeof value !== "string") return undefined;
  const trimmed = value.replace(/\s+/g, " ").trim();
  return trimmed ? trimmed.slice(0, max) : undefined;
}

function feishuContextFromRow(store: ReadableStore, row: Row): NativeChannelContext | undefined {
  const appId = cleanString(row.app_id, 128);
  const chatId = cleanString(row.chat_id, 128);
  if (!chatId) return undefined;
  const chatType: "group" | "p2p" = row.chat_type === "group" ? "group" : "p2p";
  const senderId = cleanString(row.sender_open_id, 128);
  const messageId = cleanString(row.message_id, 128);
  const threadId = cleanString(row.thread_id, 128);
  const timestampMs = Number.isFinite(Number(row.created_at)) && Number(row.created_at) > 0 ? Number(row.created_at) : undefined;
  const chatName = appId && chatType === "group"
    ? cleanString(safeGet(store, "SELECT name FROM feishu_group_settings WHERE app_id=? AND chat_id=?", appId, chatId)?.name, 80)
    : undefined;
  const historySender = appId && messageId
    ? cleanString(safeGet(store, "SELECT sender_name FROM feishu_chat_history WHERE app_id=? AND chat_id=? AND message_id=?", appId, chatId, messageId)?.sender_name, 80)
    : undefined;
  const cachedSender = !historySender && appId && senderId
    ? cleanString(safeGet(store, "SELECT name FROM feishu_users WHERE app_id=? AND open_id=?", appId, senderId)?.name, 80)
    : undefined;
  const senderName = historySender ?? cachedSender;
  return {
    channel: "feishu",
    chatType,
    chatId,
    ...(chatName ? { chatName } : {}),
    ...(senderName ? { senderName } : {}),
    ...(senderId ? { senderId } : {}),
    ...(messageId ? { messageId } : {}),
    ...(threadId ? { threadId } : {}),
    ...(timestampMs !== undefined ? { timestampMs } : {}),
  };
}

function contextFromTopic(store: ReadableStore, conversationId: string): NativeChannelContext | undefined {
  const topic = safeGet(store, "SELECT source_context, created_at FROM agent_topics WHERE conversation_id=?", conversationId);
  if (!topic || typeof topic.source_context !== "string") return undefined;
  let source: Record<string, unknown>;
  try {
    const parsed = JSON.parse(topic.source_context) as unknown;
    if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) return undefined;
    source = parsed as Record<string, unknown>;
  } catch {
    return undefined;
  }
  const channel = source.channel;
  const chatId = cleanString(source.chatId, 128);
  if (!chatId) return undefined;
  const createdAt = Number.isFinite(Number(topic.created_at)) && Number(topic.created_at) > 0 ? Number(topic.created_at) : undefined;
  if (channel === "feishu") {
    const appId = cleanString(source.appId, 128);
    const chatType: "group" | "p2p" = source.chatType === "group" ? "group" : "p2p";
    const senderId = cleanString(source.actorOpenId, 128);
    const chatName = cleanString(source.chatName, 80)
      ?? (appId && chatType === "group"
        ? cleanString(safeGet(store, "SELECT name FROM feishu_group_settings WHERE app_id=? AND chat_id=?", appId, chatId)?.name, 80)
        : undefined);
    const senderName = appId && senderId
      ? cleanString(safeGet(store, "SELECT name FROM feishu_users WHERE app_id=? AND open_id=?", appId, senderId)?.name, 80)
      : undefined;
    return {
      channel: "feishu",
      chatType,
      chatId,
      ...(chatName ? { chatName } : {}),
      ...(senderName ? { senderName } : {}),
      ...(senderId ? { senderId } : {}),
      ...(createdAt !== undefined ? { timestampMs: createdAt } : {}),
    };
  }
  if (channel === "wecom") {
    return {
      channel: "wecom",
      chatType: source.chatType === "group" ? "group" : "p2p",
      chatId,
      ...(createdAt !== undefined ? { timestampMs: createdAt } : {}),
    };
  }
  return undefined;
}

/**
 * Resolves a compact pointer back to the originating native channel (Feishu, WeCom, or NexBot native group)
 * by walking existing task, job, delegation, todo receipt, and topic records without mutating state.
 */
export function resolveNativeChannelContext(
  store: ReadableStore,
  seed: { taskId?: string | null; conversationId?: string | null; todoId?: string | null },
): NativeChannelContext | undefined {
  const taskQueue: string[] = [];
  const convQueue: string[] = [];
  const todoQueue: string[] = [];
  const seenTasks = new Set<string>();
  const seenConvs = new Set<string>();
  const seenTodos = new Set<string>();

  const pushTask = (value: unknown) => {
    const item = cleanString(value, 128);
    if (item && !seenTasks.has(item)) { seenTasks.add(item); taskQueue.push(item); }
  };
  const pushConv = (value: unknown) => {
    const item = cleanString(value, 128);
    if (item && !seenConvs.has(item)) { seenConvs.add(item); convQueue.push(item); }
  };
  const pushTodo = (value: unknown) => {
    const item = cleanString(value, 128);
    if (item && !seenTodos.has(item)) { seenTodos.add(item); todoQueue.push(item); }
  };

  pushTask(seed.taskId);
  pushConv(seed.conversationId);
  pushTodo(seed.todoId);

  let steps = 0;
  while ((taskQueue.length || todoQueue.length || convQueue.length) && steps < 32) {
    steps += 1;
    if (todoQueue.length) {
      const todoId = todoQueue.shift()!;
      const receipt = safeGet(
        store,
        `SELECT c.task_id, c.conversation_id FROM todo_tool_receipts r
         JOIN tool_calls c ON c.id = r.call_id
         WHERE r.todo_id = ?
         ORDER BY c.created_at ASC, c.rowid ASC LIMIT 1`,
        todoId,
      );
      if (receipt) {
        pushTask(receipt.task_id);
        pushConv(receipt.conversation_id);
      }
      const attOrigin = safeGet(
        store,
        `SELECT m.task_id, m.conversation_id FROM todo_attachments ta
         JOIN chat_attachments a ON a.id = ta.attachment_id
         JOIN agent_messages m ON m.id = a.message_id
         WHERE ta.todo_id = ?
         ORDER BY ta.sort_order ASC, ta.created_at ASC LIMIT 1`,
        todoId,
      );
      if (attOrigin) {
        pushTask(attOrigin.task_id);
        pushConv(attOrigin.conversation_id);
      }
      continue;
    }

    if (taskQueue.length) {
      const taskId = taskQueue.shift()!;
      const feishu = safeGet(
        store,
        "SELECT message_id, app_id, chat_id, chat_type, sender_open_id, thread_id, created_at FROM personal_feishu_messages WHERE task_id=? ORDER BY created_at DESC, rowid DESC LIMIT 1",
        taskId,
      );
      if (feishu) {
        const ctx = feishuContextFromRow(store, feishu);
        if (ctx) return ctx;
      }

      const wecom = safeGet(
        store,
        `SELECT o.chat_id, o.chat_type, o.sender_userid, m.message_id, m.created_at
         FROM personal_wecom_task_origins o
         LEFT JOIN personal_wecom_messages m ON m.task_id = o.task_id
         WHERE o.task_id = ?
         ORDER BY m.created_at DESC LIMIT 1`,
        taskId,
      );
      if (wecom && cleanString(wecom.chat_id, 128)) {
        const senderId = cleanString(wecom.sender_userid, 128);
        const messageId = cleanString(wecom.message_id, 128);
        const timestampMs = Number.isFinite(Number(wecom.created_at)) && Number(wecom.created_at) > 0 ? Number(wecom.created_at) : undefined;
        return {
          channel: "wecom",
          chatType: wecom.chat_type === "group" ? "group" : "p2p",
          chatId: cleanString(wecom.chat_id, 128)!,
          ...(senderId ? { senderId } : {}),
          ...(messageId ? { messageId } : {}),
          ...(timestampMs !== undefined ? { timestampMs } : {}),
        };
      }

      const group = safeGet(
        store,
        `SELECT o.group_id, o.root_id, g.name
         FROM group_task_origins o
         LEFT JOIN native_groups g ON g.id = o.group_id
         WHERE o.task_id = ? LIMIT 1`,
        taskId,
      );
      if (group && cleanString(group.group_id, 128)) {
        const groupId = cleanString(group.group_id, 128)!;
        const msg = safeGet(
          store,
          "SELECT id, author, sender_id, created_at FROM group_messages WHERE group_id=? AND root_id=? ORDER BY seq DESC LIMIT 1",
          groupId,
          group.root_id,
        );
        const chatName = cleanString(group.name, 80);
        const senderName = cleanString(msg?.author, 80);
        const senderId = cleanString(msg?.sender_id, 128);
        const messageId = cleanString(msg?.id, 128);
        const timestampMs = Number.isFinite(Number(msg?.created_at)) && Number(msg?.created_at) > 0 ? Number(msg?.created_at) : undefined;
        return {
          channel: "group",
          chatType: "group",
          chatId: groupId,
          ...(chatName ? { chatName } : {}),
          ...(senderName ? { senderName } : {}),
          ...(senderId ? { senderId } : {}),
          ...(messageId ? { messageId } : {}),
          ...(timestampMs !== undefined ? { timestampMs } : {}),
        };
      }

      const link = safeGet(store, "SELECT parent_task_id, root_task_id FROM a2a_messages WHERE child_task_id=? LIMIT 1", taskId);
      if (link) {
        pushTask(link.parent_task_id);
        pushTask(link.root_task_id);
      }
      const taskRow = safeGet(store, "SELECT conversation_id FROM tasks WHERE id=?", taskId);
      if (taskRow?.conversation_id) {
        pushConv(taskRow.conversation_id);
      }
      continue;
    }

    const conversationId = convQueue.shift()!;
    const job = safeGet(store, "SELECT origin_task_id, todo_id FROM agent_jobs WHERE conversation_id=? LIMIT 1", conversationId);
    if (job) {
      pushTask(job.origin_task_id);
      pushTodo(job.todo_id);
      if (taskQueue.length || todoQueue.length) continue;
    }

    const feishuConv = safeGet(
      store,
      "SELECT message_id, app_id, chat_id, chat_type, sender_open_id, thread_id, created_at FROM personal_feishu_messages WHERE conversation_id=? ORDER BY created_at DESC, rowid DESC LIMIT 1",
      conversationId,
    );
    if (feishuConv) {
      const ctx = feishuContextFromRow(store, feishuConv);
      if (ctx) return ctx;
    }

    const topicCtx = contextFromTopic(store, conversationId);
    if (topicCtx) return topicCtx;
  }

  return undefined;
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
