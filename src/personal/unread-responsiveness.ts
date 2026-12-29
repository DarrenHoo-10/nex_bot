import { str, type RecordRow, type State } from "./api";
import { isExternalGroupTopic, type FinanceTopic } from "./FinanceTopics";

export const DEFAULT_OPTIMISTIC_READ_TTL_MS = 15_000;
export const DEFAULT_REFRESH_COALESCE_MS = 180;

export interface OptimisticReadEntry {
  key: string;
  botId: string;
  conversationId?: string;
  through: number;
  /** Unread count optimistically deducted from a main conversation (used when newer unread messages arrive before read_seq catches up). */
  clearedMainUnread: number;
  /** Unread count optimistically deducted from a topic conversation. */
  clearedTopicUnread: number;
  /** External group topics are excluded from bot.unread_count and bot.topic_unread_count. */
  isExternalGroup: boolean;
  /** Workspace sync cursor at the moment the read was issued (used to reconcile topic reads). */
  baselineCursor?: number;
  /** Expected bot.topic_unread_count immediately after applying a topic read. */
  expectedBotTopicUnread?: number;
  recordedAt: number;
}

export interface BotPreviewSnapshot {
  last_message?: string | number | null;
  last_message_kind?: string | number | null;
  last_message_at?: string | number | null;
  last_message_is_knowledge_reminder?: string | number | null;
}

export interface BotPreviewUpdate {
  content: string;
  kind?: string;
  createdAt: number;
  isKnowledgeReminder?: number;
}

/** Highest positive sequence number in a transcript window, ignoring optimistic unsent rows. */
export function maxHistorySeq(history: readonly RecordRow[]): number {
  let max = 0;
  for (let i = history.length - 1; i >= 0; i--) {
    const seq = Number(history[i]?.seq ?? 0);
    if (Number.isFinite(seq) && seq > max) max = seq;
  }
  return max;
}

/** Counts non-user unread messages within `(readSeq, through]`, matching Core's unread rules. */
export function countUnreadMessagesInWindow(history: readonly RecordRow[], readSeq: number, through: number): number {
  let count = 0;
  for (const row of history) {
    const seq = Number(row.seq ?? 0);
    if (!Number.isFinite(seq) || seq <= readSeq || seq > through) continue;
    if (row.role === "user") continue;
    if (str(row.source_key).startsWith("stock-history:")) continue;
    count++;
  }
  return count;
}

/** Pure gate for whether a read receipt should be sent for the active chat view. */
export function canMarkChatRead(params: {
  currentBotId: string;
  through: number;
  lastReadSeq: number;
  historyTargetBotId?: string;
  chatInView: boolean;
  documentFocused: boolean;
  visibilityState: DocumentVisibilityState | string;
}): boolean {
  if (!params.currentBotId || params.through <= 0) return false;
  if (params.through <= params.lastReadSeq) return false;
  if (params.historyTargetBotId === params.currentBotId) return false;
  if (!params.chatInView) return false;
  if (params.visibilityState === "hidden") return false;
  return params.documentFocused;
}

/** Clears a search-jump history target once the user has viewed it and scrolled back to the latest tail. */
export function shouldClearHistoryTargetOnScrollToBottom(params: {
  historyTarget?: { botId: string; id: string };
  currentBotId: string;
  scrolledTargetId: string;
  atLatestTail: boolean;
}): boolean {
  const { historyTarget, currentBotId, scrolledTargetId, atLatestTail } = params;
  if (!historyTarget || historyTarget.botId !== currentBotId) return false;
  if (!atLatestTail) return false;
  return scrolledTargetId === historyTarget.id;
}

/** Foreground focus/visibility triggers an immediate refresh only when state may have drifted. */
export function shouldRefreshOnForeground(params: {
  stale: boolean;
  hasUnfinishedReply: boolean;
  streamDirty: boolean;
  eventSourceReadyState: number;
}): boolean {
  return params.stale || params.hasUnfinishedReply || params.streamDirty || params.eventSourceReadyState !== 1;
}

/** Builds an optimistic read record capturing how much unread count is being cleared right now. */
export function createOptimisticReadEntry(params: {
  key: string;
  botId: string;
  conversationId?: string;
  through: number;
  history: readonly RecordRow[];
  bots?: readonly RecordRow[];
  topics?: readonly FinanceTopic[];
  knownServerSeq?: number;
  baselineCursor?: number;
  nowMs?: number;
}): OptimisticReadEntry {
  const nowMs = params.nowMs ?? Date.now();
  const bot = params.bots?.find((entry) => str(entry.id) === params.botId);
  if (params.conversationId) {
    const topic = params.topics?.find((entry) => entry.conversationId === params.conversationId);
    const external = topic ? isExternalGroupTopic(topic) : false;
    const prevReadSeq = Math.max(0, Number(topic?.read_seq ?? 0));
    const prevTopicUnread = Math.max(0, Number(topic?.unread_count ?? 0));
    const clearedTopicUnread = params.knownServerSeq !== undefined && params.knownServerSeq > params.through
      ? Math.min(prevTopicUnread, countUnreadMessagesInWindow(params.history, prevReadSeq, params.through))
      : prevTopicUnread;
    const prevBotTopicUnread = Math.max(0, Number(bot?.topic_unread_count ?? 0));
    return {
      key: params.key,
      botId: params.botId,
      conversationId: params.conversationId,
      through: params.through,
      clearedMainUnread: 0,
      clearedTopicUnread: external ? 0 : clearedTopicUnread,
      isExternalGroup: external,
      baselineCursor: params.baselineCursor,
      expectedBotTopicUnread: external ? prevBotTopicUnread : Math.max(0, prevBotTopicUnread - clearedTopicUnread),
      recordedAt: nowMs,
    };
  }
  const prevReadSeq = Math.max(0, Number(bot?.read_seq ?? 0));
  const prevTotal = Math.max(0, Number(bot?.unread_count ?? 0));
  const prevTopicUnread = Math.max(0, Number(bot?.topic_unread_count ?? 0));
  const prevMainUnread = Math.max(0, prevTotal - prevTopicUnread);
  const clearedMainUnread = params.knownServerSeq !== undefined && params.knownServerSeq > params.through
    ? Math.min(prevMainUnread, countUnreadMessagesInWindow(params.history, prevReadSeq, params.through))
    : prevMainUnread;
  return {
    key: params.key,
    botId: params.botId,
    through: params.through,
    clearedMainUnread,
    clearedTopicUnread: 0,
    isExternalGroup: false,
    baselineCursor: params.baselineCursor,
    recordedAt: nowMs,
  };
}

/** Applies an optimistic topic read to a topic list; reports whether the server has already caught up. */
export function applyOptimisticReadToTopics(
  topics: readonly FinanceTopic[],
  entry: OptimisticReadEntry,
  history?: readonly RecordRow[],
  knownServerSeq?: number,
): { topics: FinanceTopic[]; satisfied: boolean } {
  if (!entry.conversationId) return { topics: topics as FinanceTopic[], satisfied: false };
  const index = topics.findIndex((item) => item.conversationId === entry.conversationId);
  if (index < 0) return { topics: topics as FinanceTopic[], satisfied: false };
  const target = topics[index];
  const prevReadSeq = Math.max(0, Number(target.read_seq ?? 0));
  if (prevReadSeq >= entry.through) return { topics: topics as FinanceTopic[], satisfied: true };
  const prevUnread = Math.max(0, Number(target.unread_count ?? 0));
  const cleared = knownServerSeq !== undefined && knownServerSeq > entry.through && history
    ? Math.min(prevUnread, countUnreadMessagesInWindow(history, prevReadSeq, entry.through))
    : prevUnread;
  const nextReadSeq = Math.max(prevReadSeq, entry.through);
  const nextUnread = Math.max(0, prevUnread - cleared);
  if (nextReadSeq === prevReadSeq && nextUnread === prevUnread) {
    return { topics: topics as FinanceTopic[], satisfied: false };
  }
  const nextTopics = topics.slice();
  nextTopics[index] = { ...target, read_seq: nextReadSeq, unread_count: nextUnread };
  return { topics: nextTopics, satisfied: false };
}

/** Applies an optimistic read (main chat or topic) to `state.bots`; reports whether server `read_seq` already caught up. */
export function applyOptimisticReadToBots(
  bots: readonly RecordRow[],
  entry: OptimisticReadEntry,
  options?: { history?: readonly RecordRow[]; knownServerSeq?: number },
): { bots: RecordRow[]; satisfied: boolean } {
  const index = bots.findIndex((item) => str(item.id) === entry.botId);
  if (index < 0) return { bots: bots as RecordRow[], satisfied: true };
  const target = bots[index];
  if (entry.conversationId) {
    if (entry.isExternalGroup || entry.clearedTopicUnread <= 0) {
      return { bots: bots as RecordRow[], satisfied: false };
    }
    const prevTopicUnread = Math.max(0, Number(target.topic_unread_count ?? 0));
    const prevTotal = Math.max(0, Number(target.unread_count ?? 0));
    const nextTopicUnread = Math.max(0, prevTopicUnread - entry.clearedTopicUnread);
    const deducted = prevTopicUnread - nextTopicUnread;
    const nextTotal = Math.max(nextTopicUnread, prevTotal - deducted);
    if (nextTopicUnread === prevTopicUnread && nextTotal === prevTotal) {
      return { bots: bots as RecordRow[], satisfied: false };
    }
    const nextBots = bots.slice();
    nextBots[index] = { ...target, topic_unread_count: nextTopicUnread, unread_count: nextTotal };
    return { bots: nextBots, satisfied: false };
  }
  const prevReadSeq = Math.max(0, Number(target.read_seq ?? 0));
  if (prevReadSeq >= entry.through) return { bots: bots as RecordRow[], satisfied: true };
  const prevTotal = Math.max(0, Number(target.unread_count ?? 0));
  const prevTopicUnread = Math.max(0, Number(target.topic_unread_count ?? 0));
  const prevMainUnread = Math.max(0, prevTotal - prevTopicUnread);
  const hasNewerUnread = options?.knownServerSeq !== undefined && options.knownServerSeq > entry.through;
  const clearedMain = hasNewerUnread
    ? (options?.history ? Math.min(prevMainUnread, countUnreadMessagesInWindow(options.history, prevReadSeq, entry.through)) : Math.min(prevMainUnread, entry.clearedMainUnread))
    : prevMainUnread;
  const nextReadSeq = Math.max(prevReadSeq, entry.through);
  const nextTotal = Math.max(prevTopicUnread, prevTotal - clearedMain);
  if (nextReadSeq === prevReadSeq && nextTotal === prevTotal) {
    return { bots: bots as RecordRow[], satisfied: false };
  }
  const nextBots = bots.slice();
  nextBots[index] = { ...target, read_seq: nextReadSeq, unread_count: nextTotal };
  return { bots: nextBots, satisfied: false };
}

/** Reconciles active optimistic topic reads against a server topic catalog, pruning entries the server confirmed or expired. */
export function reconcileOptimisticReadsOnTopics(
  topics: readonly FinanceTopic[],
  entries: Map<string, OptimisticReadEntry>,
  botId: string,
  options?: { nowMs?: number; ttlMs?: number; activeConversationId?: string; history?: readonly RecordRow[]; knownServerSeq?: number },
): FinanceTopic[] {
  const nowMs = options?.nowMs ?? Date.now();
  const ttlMs = options?.ttlMs ?? DEFAULT_OPTIMISTIC_READ_TTL_MS;
  let current = topics as FinanceTopic[];
  for (const [key, entry] of entries) {
    if (nowMs - entry.recordedAt > ttlMs) {
      entries.delete(key);
      continue;
    }
    if (!entry.conversationId || entry.botId !== botId) continue;
    const isActive = options?.activeConversationId === entry.conversationId;
    const result = applyOptimisticReadToTopics(
      current,
      entry,
      isActive ? options?.history : undefined,
      isActive ? options?.knownServerSeq : undefined,
    );
    if (result.satisfied) {
      entries.delete(key);
    } else {
      current = result.topics;
    }
  }
  return current;
}

/** Reconciles active optimistic reads against a fresh `/api/state` snapshot so red badges never flicker back while `agents/read` is in flight. */
export function reconcileOptimisticReadsOnState(
  next: State,
  entries: Map<string, OptimisticReadEntry>,
  options?: { nowMs?: number; ttlMs?: number; activeBotId?: string; activeConversationId?: string; history?: readonly RecordRow[] },
): State {
  if (!entries.size) return next;
  const nowMs = options?.nowMs ?? Date.now();
  const ttlMs = options?.ttlMs ?? DEFAULT_OPTIMISTIC_READ_TTL_MS;
  let bots = next.bots;
  for (const [key, entry] of entries) {
    if (nowMs - entry.recordedAt > ttlMs) {
      entries.delete(key);
      continue;
    }
    const bot = bots.find((item) => str(item.id) === entry.botId);
    if (!bot) {
      entries.delete(key);
      continue;
    }
    if (entry.conversationId) {
      const cursorAdvanced = entry.baselineCursor !== undefined && next.sync.cursor > entry.baselineCursor;
      const serverCaughtUp = entry.expectedBotTopicUnread !== undefined
        && Math.max(0, Number(bot.topic_unread_count ?? 0)) <= entry.expectedBotTopicUnread;
      if (cursorAdvanced && serverCaughtUp) {
        entries.delete(key);
        continue;
      }
      const result = applyOptimisticReadToBots(bots, entry);
      bots = result.bots;
      continue;
    }
    const isActiveMain = !options?.activeConversationId && options?.activeBotId === entry.botId;
    const result = applyOptimisticReadToBots(bots, entry, {
      history: isActiveMain ? options?.history : undefined,
      knownServerSeq: isActiveMain ? next.historySeq : undefined,
    });
    if (result.satisfied) {
      entries.delete(key);
    } else {
      bots = result.bots;
    }
  }
  return bots === next.bots ? next : { ...next, bots };
}

/** Builds a sidebar preview snippet for a user's outgoing message (matching Core's 180-char slice & media labels). */
export function buildOutgoingPreviewText(outgoingText: string, mediaKinds: readonly ("image" | "video")[] = []): string {
  const trimmed = outgoingText.trim();
  if (trimmed) return outgoingText.slice(0, 180);
  if (!mediaKinds.length) return "";
  return mediaKinds.every((kind) => kind === "video") ? "视频" : "图片";
}

/** Extracts the newest sidebar-eligible preview from a loaded transcript window. */
export function extractLatestPreviewFromHistory(history: readonly RecordRow[]): BotPreviewUpdate | undefined {
  for (let i = history.length - 1; i >= 0; i--) {
    const row = history[i];
    if (!row || row.kind === "finance-topic") continue;
    const sourceKey = str(row.source_key);
    if (
      sourceKey.startsWith("secret-submit:")
      || sourceKey.startsWith("secret-dismiss:")
      || sourceKey.startsWith("job-start:")
      || sourceKey.startsWith("cli-dispatch")
    ) continue;
    const direction = str(row.a2a_direction);
    if (direction === "sent" || direction === "returned" || direction === "received" || (direction === "replied" && row.role === "assistant")) continue;
    const content = str(row.content);
    if (!content.trim()) continue;
    const createdAt = Number(row.created_at ?? 0);
    return {
      content: content.slice(0, 180),
      kind: str(row.kind) || "message",
      createdAt: Number.isFinite(createdAt) ? createdAt : 0,
      isKnowledgeReminder: row.role === "system" && sourceKey.startsWith("knowledge-reminder:") && !row.task_id && !row.conversation_id ? 1 : 0,
    };
  }
  return undefined;
}

/** Immediately updates a bot's `last_message` / `last_message_at` in `state.bots`, optionally only when strictly newer. */
export function applyBotLastMessagePreview(
  bots: readonly RecordRow[],
  botId: string,
  preview: BotPreviewUpdate,
  options?: { onlyIfNewer?: boolean },
): { bots: RecordRow[]; previous?: BotPreviewSnapshot } {
  if (!botId || !preview.content) return { bots: bots as RecordRow[] };
  const index = bots.findIndex((item) => str(item.id) === botId);
  if (index < 0) return { bots: bots as RecordRow[] };
  const target = bots[index];
  const prevAt = Number(target.last_message_at ?? 0) || 0;
  if (options?.onlyIfNewer) {
    if (preview.createdAt <= 0) return { bots: bots as RecordRow[] };
    const hasExisting = Boolean(str(target.last_message)) || prevAt > 0;
    if (hasExisting && preview.createdAt <= prevAt) return { bots: bots as RecordRow[] };
  }
  const nextKind = preview.kind ?? "message";
  const nextReminder = preview.isKnowledgeReminder ?? 0;
  if (
    str(target.last_message) === preview.content
    && (str(target.last_message_kind) || "message") === nextKind
    && prevAt === preview.createdAt
    && Number(target.last_message_is_knowledge_reminder ?? 0) === nextReminder
  ) {
    return { bots: bots as RecordRow[] };
  }
  const previous: BotPreviewSnapshot = {
    last_message: target.last_message,
    last_message_kind: target.last_message_kind,
    last_message_at: target.last_message_at,
    last_message_is_knowledge_reminder: target.last_message_is_knowledge_reminder,
  };
  const nextBots = bots.slice();
  nextBots[index] = {
    ...target,
    last_message: preview.content,
    last_message_kind: nextKind,
    last_message_at: preview.createdAt,
    last_message_is_knowledge_reminder: nextReminder,
  };
  return { bots: nextBots, previous };
}

/** Rolls back an optimistic send preview only if no newer server preview has replaced it. */
export function revertBotLastMessagePreview(
  bots: readonly RecordRow[],
  botId: string,
  expectedCreatedAt: number,
  expectedContent: string,
  previous: BotPreviewSnapshot,
): RecordRow[] {
  const index = bots.findIndex((item) => str(item.id) === botId);
  if (index < 0) return bots as RecordRow[];
  const target = bots[index];
  if (Number(target.last_message_at ?? 0) !== expectedCreatedAt || str(target.last_message) !== expectedContent) {
    return bots as RecordRow[];
  }
  const nextBots = bots.slice();
  const restored: RecordRow = { ...target };
  if (previous.last_message === undefined) delete restored.last_message;
  else restored.last_message = previous.last_message;
  if (previous.last_message_kind === undefined) delete restored.last_message_kind;
  else restored.last_message_kind = previous.last_message_kind;
  if (previous.last_message_at === undefined) delete restored.last_message_at;
  else restored.last_message_at = previous.last_message_at;
  if (previous.last_message_is_knowledge_reminder === undefined) delete restored.last_message_is_knowledge_reminder;
  else restored.last_message_is_knowledge_reminder = previous.last_message_is_knowledge_reminder;
  nextBots[index] = restored;
  return nextBots;
}

export interface RefreshCoalescerOptions {
  coalesceMs?: number;
  now?: () => number;
  setTimer?: (fn: () => void, ms: number) => ReturnType<typeof setTimeout>;
  clearTimer?: (id: ReturnType<typeof setTimeout>) => void;
  onFire: () => void;
}

export interface RefreshCoalescer {
  /** Fires immediately when `immediate` is true or idle for >= `coalesceMs`; otherwise coalesces bursts on the trailing edge. */
  request(options?: { immediate?: boolean; running?: boolean }): void;
  /** Records that a refresh started externally (e.g. initial mount drain) and cancels any pending trailing timer. */
  noteStarted(): void;
  /** Cancels any pending trailing timer. */
  cancel(): void;
  /** Whether a trailing timer is currently waiting. */
  isPending(): boolean;
}

/** Leading-edge + trailing-edge coalescer: first frame after idle fires immediately (0 ms), rapid bursts coalesce within `coalesceMs`. */
export function createRefreshCoalescer(options: RefreshCoalescerOptions): RefreshCoalescer {
  const coalesceMs = options.coalesceMs ?? DEFAULT_REFRESH_COALESCE_MS;
  const now = options.now ?? (() => Date.now());
  const setTimer = options.setTimer ?? ((fn, ms) => setTimeout(fn, ms));
  const clearTimer = options.clearTimer ?? ((id) => clearTimeout(id));
  let timer: ReturnType<typeof setTimeout> | undefined;
  let lastFiredAt = -Infinity;

  const cancel = () => {
    if (timer !== undefined) {
      clearTimer(timer);
      timer = undefined;
    }
  };

  const fire = () => {
    cancel();
    lastFiredAt = now();
    options.onFire();
  };

  return {
    request(req) {
      const immediate = Boolean(req?.immediate);
      const running = Boolean(req?.running);
      if (running) {
        if (immediate) cancel();
        return;
      }
      const elapsed = now() - lastFiredAt;
      if (immediate || elapsed >= coalesceMs) {
        fire();
        return;
      }
      if (timer === undefined) {
        const delay = Math.max(0, coalesceMs - elapsed);
        timer = setTimer(() => {
          timer = undefined;
          lastFiredAt = now();
          options.onFire();
        }, delay);
      }
    },
    noteStarted() {
      cancel();
      lastFiredAt = now();
    },
    cancel,
    isPending() {
      return timer !== undefined;
    },
  };
}
