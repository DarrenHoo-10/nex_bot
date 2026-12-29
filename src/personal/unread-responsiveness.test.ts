import { describe, expect, it, vi } from "vitest";
import type { RecordRow, State } from "./api";
import type { FinanceTopic } from "./FinanceTopics";
import {
  applyBotLastMessagePreview,
  applyOptimisticReadToBots,
  applyOptimisticReadToTopics,
  buildOutgoingPreviewText,
  canMarkChatRead,
  createOptimisticReadEntry,
  createRefreshCoalescer,
  extractLatestPreviewFromHistory,
  maxHistorySeq,
  reconcileOptimisticReadsOnState,
  reconcileOptimisticReadsOnTopics,
  revertBotLastMessagePreview,
  shouldClearHistoryTargetOnScrollToBottom,
  shouldRefreshOnForeground,
  type OptimisticReadEntry,
} from "./unread-responsiveness";

function makeState(bots: RecordRow[], overrides: Partial<State> = {}): State {
  return {
    sync: { coreId: "core-1", bootId: "boot-1", cursor: 10, revision: 1, privacyEpoch: 1 },
    bots,
    conversations: [],
    approvals: [],
    memories: [],
    delegations: [],
    devices: [],
    tasks: [],
    onlineDevices: [],
    routines: [],
    occurrences: [],
    journal: [],
    dataDir: "",
    address: "",
    lanEnabled: false,
    node: { status: "", origin: "", root: "", exec: false, connected: false, unknownCalls: [] },
    ...overrides,
  };
}

function makeTopic(overrides: Partial<FinanceTopic> = {}): FinanceTopic {
  return {
    conversationId: "topic-1",
    title: "测试话题",
    audience: "private",
    sourceContext: { channel: "nexbot" },
    last_activity_at: 1000,
    message_count: 3,
    read_seq: 10,
    unread_count: 2,
    activeTask: null,
    ...overrides,
  };
}

describe("optimistic markRead state updates", () => {
  it("immediately clears main unread while preserving topic unread and advancing read_seq", () => {
    const bots: RecordRow[] = [
      { id: "bot-1", name: "助手", read_seq: 5, unread_count: 4, topic_unread_count: 1 },
    ];
    const history: RecordRow[] = [
      { id: "m5", seq: 5, role: "assistant", content: "旧消息" },
      { id: "m6", seq: 6, role: "assistant", content: "未读 1" },
      { id: "m7", seq: 7, role: "assistant", content: "未读 2" },
      { id: "m8", seq: 8, role: "assistant", content: "未读 3" },
    ];
    const entry = createOptimisticReadEntry({
      key: "bot-1",
      botId: "bot-1",
      through: maxHistorySeq(history),
      history,
      bots,
      nowMs: 1000,
    });
    const { bots: updated, satisfied } = applyOptimisticReadToBots(bots, entry, { history });
    expect(satisfied).toBe(false);
    expect(updated[0]?.read_seq).toBe(8);
    expect(updated[0]?.unread_count).toBe(1);
    expect(updated[0]?.topic_unread_count).toBe(1);
  });

  it("deducts only messages up to through when newer server messages already exist", () => {
    const bots: RecordRow[] = [
      { id: "bot-1", name: "助手", read_seq: 5, unread_count: 3, topic_unread_count: 0 },
    ];
    const history: RecordRow[] = [
      { id: "m6", seq: 6, role: "user", content: "用户消息不计未读" },
      { id: "m7", seq: 7, role: "assistant", content: "已读到的回复" },
    ];
    const entry = createOptimisticReadEntry({
      key: "bot-1",
      botId: "bot-1",
      through: 7,
      history,
      bots,
      knownServerSeq: 9,
      nowMs: 1000,
    });
    const { bots: updated } = applyOptimisticReadToBots(bots, entry, { history, knownServerSeq: 9 });
    expect(updated[0]?.read_seq).toBe(7);
    expect(updated[0]?.unread_count).toBe(2);
  });

  it("clears topic unread and deducts bot topic_unread_count and total unread_count for private topics", () => {
    const bots: RecordRow[] = [
      { id: "bot-1", name: "助手", read_seq: 5, unread_count: 3, topic_unread_count: 2 },
    ];
    const topics = [makeTopic({ conversationId: "topic-1", read_seq: 10, unread_count: 2 })];
    const history: RecordRow[] = [
      { id: "tm-11", seq: 11, role: "assistant", content: "话题 1" },
      { id: "tm-12", seq: 12, role: "assistant", content: "话题 2" },
    ];
    const entry = createOptimisticReadEntry({
      key: JSON.stringify(["bot-1", "topic-1"]),
      botId: "bot-1",
      conversationId: "topic-1",
      through: 12,
      history,
      bots,
      topics,
      baselineCursor: 10,
      nowMs: 1000,
    });
    const topicResult = applyOptimisticReadToTopics(topics, entry, history);
    expect(topicResult.topics[0]?.read_seq).toBe(12);
    expect(topicResult.topics[0]?.unread_count).toBe(0);

    const botResult = applyOptimisticReadToBots(bots, entry);
    expect(botResult.bots[0]?.topic_unread_count).toBe(0);
    expect(botResult.bots[0]?.unread_count).toBe(1);
  });

  it("does not deduct bot unread counts when reading an external group topic", () => {
    const bots: RecordRow[] = [
      { id: "bot-1", name: "助手", read_seq: 5, unread_count: 2, topic_unread_count: 1 },
    ];
    const topics = [
      makeTopic({
        conversationId: "feishu-group-1",
        audience: "public",
        sourceContext: { channel: "feishu", chatType: "group" },
        read_seq: 1,
        unread_count: 3,
      }),
    ];
    const entry = createOptimisticReadEntry({
      key: JSON.stringify(["bot-1", "feishu-group-1"]),
      botId: "bot-1",
      conversationId: "feishu-group-1",
      through: 4,
      history: [{ id: "g4", seq: 4, role: "assistant", content: "群消息" }],
      bots,
      topics,
      nowMs: 1000,
    });
    expect(entry.isExternalGroup).toBe(true);
    expect(entry.clearedTopicUnread).toBe(0);
    const botResult = applyOptimisticReadToBots(bots, entry);
    expect(botResult.bots).toBe(bots);
  });

  it("reconciles in-flight /api/state snapshots without flicker and prunes once server read_seq catches up", () => {
    const entries = new Map<string, OptimisticReadEntry>();
    const entry = createOptimisticReadEntry({
      key: "bot-1",
      botId: "bot-1",
      through: 8,
      history: [{ id: "m8", seq: 8, role: "assistant", content: "回复" }],
      bots: [{ id: "bot-1", name: "助手", read_seq: 5, unread_count: 2, topic_unread_count: 0 }],
      nowMs: 1000,
    });
    entries.set(entry.key, entry);

    // Stale snapshot returned before agents/read finished committing on Core.
    const staleState = makeState([{ id: "bot-1", name: "助手", read_seq: 5, unread_count: 2, topic_unread_count: 0 }]);
    const reconciledStale = reconcileOptimisticReadsOnState(staleState, entries, { nowMs: 1100, activeBotId: "bot-1" });
    expect(reconciledStale.bots[0]?.unread_count).toBe(0);
    expect(reconciledStale.bots[0]?.read_seq).toBe(8);
    expect(entries.has("bot-1")).toBe(true);

    // Authoritative snapshot after agents/read committed and a brand-new unread message (seq 9) arrived.
    const freshState = makeState([{ id: "bot-1", name: "助手", read_seq: 8, unread_count: 1, topic_unread_count: 0 }]);
    const reconciledFresh = reconcileOptimisticReadsOnState(freshState, entries, { nowMs: 1200, activeBotId: "bot-1" });
    expect(reconciledFresh.bots[0]?.unread_count).toBe(1);
    expect(reconciledFresh.bots[0]?.read_seq).toBe(8);
    expect(entries.size).toBe(0);
  });

  it("reconciles topic lists and restores authoritative counts when optimistic read is dropped on failure", () => {
    const entries = new Map<string, OptimisticReadEntry>();
    const key = JSON.stringify(["bot-1", "topic-1"]);
    const topics = [makeTopic({ conversationId: "topic-1", read_seq: 10, unread_count: 2 })];
    entries.set(key, createOptimisticReadEntry({
      key,
      botId: "bot-1",
      conversationId: "topic-1",
      through: 12,
      history: [{ id: "tm-12", seq: 12, role: "assistant", content: "话题回复" }],
      bots: [{ id: "bot-1", name: "助手", read_seq: 5, unread_count: 2, topic_unread_count: 2 }],
      topics,
      baselineCursor: 10,
      nowMs: 1000,
    }));

    const optimisticTopics = reconcileOptimisticReadsOnTopics(topics, entries, "bot-1", { nowMs: 1050, activeConversationId: "topic-1" });
    expect(optimisticTopics[0]?.unread_count).toBe(0);
    expect(entries.has(key)).toBe(true);

    // Simulates api("agents/read") rejection deleting the entry so the next /api/state restores server counts.
    entries.delete(key);
    const serverState = makeState([{ id: "bot-1", name: "助手", read_seq: 5, unread_count: 2, topic_unread_count: 2 }]);
    const restored = reconcileOptimisticReadsOnState(serverState, entries, { nowMs: 1200 });
    expect(restored.bots[0]?.unread_count).toBe(2);
    expect(restored.bots[0]?.topic_unread_count).toBe(2);
  });
});

describe("window focus, visibility, and historyTarget gates", () => {
  it("gates markRead on focus, visibility, chatInView, and historyTarget", () => {
    expect(canMarkChatRead({
      currentBotId: "bot-1",
      through: 9,
      lastReadSeq: 5,
      chatInView: true,
      documentFocused: false,
      visibilityState: "visible",
    })).toBe(false);

    expect(canMarkChatRead({
      currentBotId: "bot-1",
      through: 9,
      lastReadSeq: 5,
      chatInView: true,
      documentFocused: true,
      visibilityState: "visible",
    })).toBe(true);

    expect(canMarkChatRead({
      currentBotId: "bot-1",
      through: 9,
      lastReadSeq: 5,
      historyTargetBotId: "bot-1",
      chatInView: true,
      documentFocused: true,
      visibilityState: "visible",
    })).toBe(false);

    expect(canMarkChatRead({
      currentBotId: "bot-1",
      through: 9,
      lastReadSeq: 5,
      historyTargetBotId: "other-bot",
      chatInView: true,
      documentFocused: true,
      visibilityState: "visible",
    })).toBe(true);
  });

  it("clears historyTarget when scrolled back to bottom of a latest-tail window", () => {
    expect(shouldClearHistoryTargetOnScrollToBottom({
      historyTarget: { botId: "bot-1", id: "m-hit" },
      currentBotId: "bot-1",
      scrolledTargetId: "",
      atLatestTail: true,
    })).toBe(false);

    expect(shouldClearHistoryTargetOnScrollToBottom({
      historyTarget: { botId: "bot-1", id: "m-hit" },
      currentBotId: "bot-1",
      scrolledTargetId: "m-hit",
      atLatestTail: false,
    })).toBe(false);

    expect(shouldClearHistoryTargetOnScrollToBottom({
      historyTarget: { botId: "bot-1", id: "m-hit" },
      currentBotId: "bot-1",
      scrolledTargetId: "m-hit",
      atLatestTail: true,
    })).toBe(true);
  });

  it("refreshes immediately on foreground only when state may be stale or stream is not open", () => {
    expect(shouldRefreshOnForeground({ stale: false, hasUnfinishedReply: false, streamDirty: false, eventSourceReadyState: 1 })).toBe(false);
    expect(shouldRefreshOnForeground({ stale: true, hasUnfinishedReply: false, streamDirty: false, eventSourceReadyState: 1 })).toBe(true);
    expect(shouldRefreshOnForeground({ stale: false, hasUnfinishedReply: true, streamDirty: false, eventSourceReadyState: 1 })).toBe(true);
    expect(shouldRefreshOnForeground({ stale: false, hasUnfinishedReply: false, streamDirty: true, eventSourceReadyState: 1 })).toBe(true);
    expect(shouldRefreshOnForeground({ stale: false, hasUnfinishedReply: false, streamDirty: false, eventSourceReadyState: 2 })).toBe(true);
  });
});

describe("sidebar last_message preview sync", () => {
  it("builds outgoing previews for text and media-only messages and rolls back on send failure", () => {
    expect(buildOutgoingPreviewText("你好世界")).toBe("你好世界");
    expect(buildOutgoingPreviewText("", ["image"])).toBe("图片");
    expect(buildOutgoingPreviewText("", ["video"])).toBe("视频");

    const initialBots: RecordRow[] = [
      { id: "bot-1", name: "助手", last_message: "上一条消息", last_message_kind: "message", last_message_at: 1000 },
    ];
    const applied = applyBotLastMessagePreview(initialBots, "bot-1", {
      content: "刚刚发送的新消息",
      kind: "message",
      createdAt: 2000,
    });
    expect(applied.bots[0]?.last_message).toBe("刚刚发送的新消息");
    expect(applied.bots[0]?.last_message_at).toBe(2000);
    expect(applied.previous).toBeDefined();

    // Reverts cleanly when send fails before any newer server message arrives.
    const reverted = revertBotLastMessagePreview(applied.bots, "bot-1", 2000, "刚刚发送的新消息", applied.previous!);
    expect(reverted[0]?.last_message).toBe("上一条消息");
    expect(reverted[0]?.last_message_at).toBe(1000);

    // Does not overwrite if a newer server preview already landed.
    const newerBots: RecordRow[] = [
      { id: "bot-1", name: "助手", last_message: "服务端更新的消息", last_message_kind: "message", last_message_at: 3000 },
    ];
    const kept = revertBotLastMessagePreview(newerBots, "bot-1", 2000, "刚刚发送的新消息", applied.previous!);
    expect(kept).toBe(newerBots);
  });

  it("extracts latest eligible history preview and only replaces sidebar preview when strictly newer", () => {
    const history: RecordRow[] = [
      { id: "m1", seq: 1, role: "assistant", kind: "message", content: "真正的新回复", created_at: 2500 },
      { id: "m2", seq: 2, role: "user", kind: "message", content: "隐藏提交", source_key: "secret-submit:1", created_at: 2600 },
    ];
    const extracted = extractLatestPreviewFromHistory(history);
    expect(extracted).toEqual({
      content: "真正的新回复",
      kind: "message",
      createdAt: 2500,
      isKnowledgeReminder: 0,
    });

    // Does not overwrite a newer private topic preview (created_at 5000 > 2500).
    const newerTopicBots: RecordRow[] = [
      { id: "bot-1", name: "助手", last_message: "其他话题更新消息", last_message_kind: "message", last_message_at: 5000 },
    ];
    const untouched = applyBotLastMessagePreview(newerTopicBots, "bot-1", extracted!, { onlyIfNewer: true });
    expect(untouched.bots).toBe(newerTopicBots);

    // Updates immediately when history message is strictly newer than /api/state's bot row.
    const olderBots: RecordRow[] = [
      { id: "bot-1", name: "助手", last_message: "旧消息", last_message_kind: "message", last_message_at: 2000 },
    ];
    const synced = applyBotLastMessagePreview(olderBots, "bot-1", extracted!, { onlyIfNewer: true });
    expect(synced.bots[0]?.last_message).toBe("真正的新回复");
    expect(synced.bots[0]?.last_message_at).toBe(2500);
  });
});

describe("leading-edge + trailing-edge refresh coalescer", () => {
  it("fires immediately on the first change after idle and coalesces bursts within 180ms", () => {
    vi.useFakeTimers();
    try {
      let nowMs = 1000;
      const onFire = vi.fn();
      const coalescer = createRefreshCoalescer({
        coalesceMs: 180,
        now: () => nowMs,
        onFire,
      });

      // First frame after idle fires immediately (0ms wait).
      coalescer.request();
      expect(onFire).toHaveBeenCalledTimes(1);
      expect(coalescer.isPending()).toBe(false);

      // Burst 40ms and 80ms later coalesces into a single trailing fire at 180ms.
      nowMs = 1040;
      coalescer.request();
      expect(onFire).toHaveBeenCalledTimes(1);
      expect(coalescer.isPending()).toBe(true);

      nowMs = 1080;
      coalescer.request();
      expect(onFire).toHaveBeenCalledTimes(1);

      nowMs = 1179;
      vi.advanceTimersByTime(139);
      expect(onFire).toHaveBeenCalledTimes(1);

      nowMs = 1180;
      vi.advanceTimersByTime(1);
      expect(onFire).toHaveBeenCalledTimes(2);
      expect(coalescer.isPending()).toBe(false);

      // Another quiet gap (>= 180ms) fires immediately again.
      nowMs = 1400;
      coalescer.request();
      expect(onFire).toHaveBeenCalledTimes(3);
    } finally {
      vi.useRealTimers();
    }
  });

  it("cancels pending trailing timers when an immediate foreground refresh is requested", () => {
    vi.useFakeTimers();
    try {
      let nowMs = 500;
      const onFire = vi.fn();
      const coalescer = createRefreshCoalescer({
        coalesceMs: 180,
        now: () => nowMs,
        onFire,
      });

      coalescer.noteStarted();
      nowMs = 550;
      coalescer.request();
      expect(onFire).toHaveBeenCalledTimes(0);
      expect(coalescer.isPending()).toBe(true);

      // Foreground focus/visibility triggers immediate refresh without waiting for the remaining 130ms.
      nowMs = 570;
      coalescer.request({ immediate: true });
      expect(onFire).toHaveBeenCalledTimes(1);
      expect(coalescer.isPending()).toBe(false);

      vi.advanceTimersByTime(300);
      expect(onFire).toHaveBeenCalledTimes(1);
    } finally {
      vi.useRealTimers();
    }
  });
});
