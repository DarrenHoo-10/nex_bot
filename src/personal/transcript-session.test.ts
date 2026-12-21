import { describe, expect, it } from "vitest";
import { groupExternalTopics, externalGroupSummary, topicContextBarSubtitle, topicDisplayTitle, topicTimeline } from "./FinanceTopics";
import {
  SCROLL_TO_BOTTOM_THRESHOLD,
  filesFromClipboard,
  findUnreadJumpTarget,
  imageFilesFromClipboard,
  mediaFilesFromClipboard,
  optimisticOutgoing,
  shouldShowScrollToBottom,
  withPendingOptimistic,
  withoutCommittedStreaming,
} from "./transcript-session";

describe("transcript session", () => {
  it("keeps an optimistic send until the matching server row arrives", () => {
    const pending = optimisticOutgoing("client-1", "刚发出去", 10);
    const earlier = { id: "m1", role: "user", kind: "message", content: "更早的问题", created_at: 1, seq: 1, source_key: "older" };
    expect(withPendingOptimistic([earlier], [earlier, pending])).toEqual([earlier, pending]);
    const delivered = { id: "m2", role: "user", kind: "message", content: "刚发出去\n\n[附件](x)", created_at: 11, seq: 2, source_key: "agent-input:agent:client-1" };
    expect(withPendingOptimistic([earlier, delivered], [earlier, pending])).toEqual([earlier, delivered]);
  });

  it("keeps a second send of the same text", () => {
    const first = { id: "m1", role: "user", kind: "message", content: "好", created_at: 1, seq: 1, source_key: "agent-input:agent:client-1" };
    const again = optimisticOutgoing("client-2", "好", 2);
    expect(withPendingOptimistic([first], [first, again])).toEqual([first, again]);
  });

  it("drops a live reply once the same assistant text is committed", () => {
    const messages = [{ id: "a", role: "assistant", kind: "message", content: "完整回复", task_id: "t1", seq: 2 }];
    expect(withoutCommittedStreaming(messages, [
      { taskId: "t1", text: "完整回复" },
      { taskId: "t1", text: "完整回复，还有" },
      { taskId: "t2", text: "另一段" },
      { taskId: "t3", text: "" },
    ])).toEqual([{ taskId: "t1", text: "完整回复，还有" }, { taskId: "t2", text: "另一段" }]);
  });

  it("names a screenshot whose file metadata is empty and ignores text", () => {
    const blank = new File([Uint8Array.from([1, 2, 3])], "", { type: "" });
    const images = imageFilesFromClipboard({
      items: [{ kind: "file", type: "image/png", getAsFile: () => blank }],
      files: [],
    });
    expect(images.map((file) => [file.name, file.type, file.size])).toEqual([["截图.png", "image/png", 3]]);
    const text = imageFilesFromClipboard({
      items: [{ kind: "string", type: "text/plain", getAsFile: () => null }],
      files: [new File(["hello"], "note.txt", { type: "text/plain" })],
    });
    expect(text).toEqual([]);
    const untypedPng = new File([Uint8Array.from([137, 80, 78, 71])], "diagram.png", { type: "" });
    const untypedJpg = new File([Uint8Array.from([255, 216, 255])], "photo.jpg", { type: "" });
    const inferred = imageFilesFromClipboard({
      items: [{ kind: "file", type: "", getAsFile: () => untypedPng }],
      files: [untypedPng, untypedJpg],
    });
    expect(inferred.map((file) => [file.name, file.type, file.size])).toEqual([["diagram.png", "image/png", 4]]);
    const fromFiles = imageFilesFromClipboard({ items: [], files: [untypedJpg] });
    expect(fromFiles.map((file) => [file.name, file.type, file.size])).toEqual([["photo.jpg", "image/jpeg", 3]]);
    const mp4 = new File([Uint8Array.from([0, 0, 0, 24, 0x66, 0x74, 0x79, 0x70])], "demo.mp4", { type: "" });
    const media = mediaFilesFromClipboard({ items: [], files: [mp4, new File(["hi"], "a.txt", { type: "text/plain" })] });
    expect(media.map((file) => [file.name, file.type, file.size])).toEqual([["demo.mp4", "video/mp4", 8]]);
  });

  it("extracts images, videos, and arbitrary files from clipboard while skipping directories and text-only pastes", () => {
    const blankPng = new File([Uint8Array.from([1, 2, 3])], "", { type: "" });
    const pdf = new File([Uint8Array.from([37, 80, 68, 70])], "report.pdf", { type: "application/pdf" });
    const unnamedPdf = new File([Uint8Array.from([37, 80, 68, 70])], "", { type: "" });
    const unknown = new File([Uint8Array.from([9, 8])], "", { type: "" });
    const md = new File(["# hi"], "notes.md", { type: "" });
    const mixed = filesFromClipboard({
      items: [
        { kind: "string", type: "text/plain", getAsFile: () => null },
        { kind: "file", type: "image/png", getAsFile: () => blankPng },
        { kind: "file", type: "application/pdf", getAsFile: () => pdf },
        { kind: "file", type: "application/pdf", getAsFile: () => unnamedPdf },
        { kind: "file", type: "", getAsFile: () => unknown },
      ],
      files: [pdf],
    });
    expect(mixed.map((file) => [file.name, file.type, file.size])).toEqual([
      ["截图.png", "image/png", 3],
      ["report.pdf", "application/pdf", 4],
      ["粘贴的文件.pdf", "application/pdf", 4],
      ["粘贴的文件", "", 2],
    ]);

    const fromFiles = filesFromClipboard({ items: [], files: [pdf, md] });
    expect(fromFiles.map((file) => [file.name, file.type, file.size])).toEqual([
      ["report.pdf", "application/pdf", 4],
      ["notes.md", "", 4],
    ]);

    const dirOnly = filesFromClipboard({
      items: [{ kind: "file", type: "", getAsFile: () => unknown, webkitGetAsEntry: () => ({ isDirectory: true }) }],
      files: [unknown],
    });
    expect(dirOnly).toEqual([]);

    const textOnly = filesFromClipboard({
      items: [{ kind: "string", type: "text/plain", getAsFile: () => null }],
      files: [],
    });
    expect(textOnly).toEqual([]);
  });

  it("finds the earliest unread main message or unread topic card in timeline order", () => {
    const timeline = topicTimeline(
      [
        { id: "m1", seq: 1, role: "assistant", kind: "message", content: "已读消息", created_at: 10 },
        { id: "m2", seq: 2, role: "user", kind: "message", content: "我的消息", created_at: 20 },
        { id: "m3", seq: 3, role: "assistant", kind: "message", content: "导入记录", source_key: "stock-history:1", created_at: 25 },
        { id: "m4", seq: 4, role: "assistant", kind: "message", content: "最早未读回复", created_at: 40 },
        { id: "m5", seq: 5, role: "assistant", kind: "message", content: "较新未读回复", created_at: 60 },
      ],
      [
        {
          conversationId: "topic-read",
          title: "已读话题",
          audience: "private",
          sourceContext: {},
          last_activity_at: 15,
          message_count: 2,
          unread_count: 0,
          activeTask: null,
        },
        {
          conversationId: "topic-unread-early",
          title: "较早未读话题",
          audience: "private",
          sourceContext: { channel: "feishu", chatType: "p2p" },
          last_activity_at: 30,
          message_count: 3,
          messages: [{ id: "tm1", role: "assistant", content: "查到了。**NexBot macOS** 已修复" }],
          unread_count: 2,
          activeTask: null,
        },
      ],
    );

    // Topic preview strips Markdown syntax rather than leaking raw ** markers.
    const topicRow = timeline.find((row) => row.id === "topic-unread-early");
    expect(topicRow?.preview).toBe("查到了。NexBot macOS 已修复");

    // No unread -> stays at bottom.
    expect(findUnreadJumpTarget({ messages: timeline, readSeq: 1, mainUnreadCount: 0, topicUnreadCount: 0 })).toBeNull();

    // Only sub-conversation unread -> jumps to the corresponding topic card.
    expect(findUnreadJumpTarget({ messages: timeline, readSeq: 5, mainUnreadCount: 0, topicUnreadCount: 2 })).toEqual({
      kind: "topic",
      id: "topic-unread-early",
    });

    // Both main and topic unread -> picks whichever appears earliest in the timeline (topic at t=30 before m4 at t=40).
    expect(findUnreadJumpTarget({ messages: timeline, readSeq: 1, mainUnreadCount: 2, topicUnreadCount: 2 })).toEqual({
      kind: "topic",
      id: "topic-unread-early",
    });

    // Only main unread -> skips user & stock-history rows and lands on earliest unread assistant reply (m4).
    expect(findUnreadJumpTarget({ messages: timeline, readSeq: 1, mainUnreadCount: 2, topicUnreadCount: 0 })).toEqual({
      kind: "message",
      id: "m4",
    });
  });

  it("shows the scroll-to-bottom control based on scroll distance rather than message count", () => {
    expect(shouldShowScrollToBottom({ following: true, distanceFromBottom: 600, hasMessages: true })).toBe(false);
    expect(shouldShowScrollToBottom({ following: false, distanceFromBottom: SCROLL_TO_BOTTOM_THRESHOLD - 1, hasMessages: true })).toBe(false);
    expect(shouldShowScrollToBottom({ following: false, distanceFromBottom: SCROLL_TO_BOTTOM_THRESHOLD, hasMessages: true })).toBe(true);
    expect(shouldShowScrollToBottom({ following: false, distanceFromBottom: 600, hasMessages: false })).toBe(false);
    expect(shouldShowScrollToBottom({ following: true, distanceFromBottom: 0, hasMessages: true, focused: true })).toBe(true);
  });

  it("excludes external group chats from the main timeline and groups them by chat for the inspector", () => {
    const topics = [
      {
        conversationId: "priv-1",
        title: "私人分支",
        audience: "private" as const,
        sourceContext: { channel: "nexbot" },
        last_activity_at: 100,
        message_count: 2,
        unread_count: 1,
        activeTask: null,
      },
      {
        conversationId: "feishu-inline",
        title: "键盘收回去的bug还没修复",
        audience: "public" as const,
        sourceContext: { channel: "feishu", chatType: "group", chatId: "oc_feedback", chatName: "nex_bot问题反馈群", inline: true },
        last_activity_at: 300,
        message_count: 22,
        unread_count: 0,
        activeTask: null,
      },
      {
        conversationId: "feishu-mixed-inline",
        title: "值班主群对话",
        audience: "public" as const,
        sourceContext: { channel: "feishu", chatType: "group", chatId: "oc_oncall", chatName: "研发值班群", inline: true },
        last_activity_at: 200,
        message_count: 8,
        unread_count: 0,
        activeTask: null,
      },
      {
        conversationId: "feishu-mixed-thread",
        title: "数据库连接池告警",
        audience: "public" as const,
        sourceContext: { channel: "feishu", chatType: "group", chatId: "oc_oncall", chatName: "研发值班群" },
        last_activity_at: 400,
        message_count: 5,
        unread_count: 0,
        activeTask: null,
      },
      {
        conversationId: "wecom-group-a1",
        title: "企微订单异常",
        audience: "public" as const,
        sourceContext: { channel: "wecom", chatType: "group", chatId: "wr_alpha_001122" },
        last_activity_at: 260,
        message_count: 5,
        unread_count: 0,
        activeTask: null,
      },
      {
        conversationId: "wecom-group-a2",
        title: "企微退款核对",
        audience: "public" as const,
        sourceContext: { channel: "wecom", chatType: "group", chatId: "wr_alpha_001122" },
        last_activity_at: 240,
        message_count: 4,
        unread_count: 0,
        activeTask: null,
      },
      {
        conversationId: "wecom-group-b",
        title: "企微合作咨询",
        audience: "public" as const,
        sourceContext: { channel: "wecom", chatType: "group", chatId: "wr_beta_998877" },
        last_activity_at: 220,
        message_count: 3,
        unread_count: 0,
        activeTask: null,
      },
    ];
    const timeline = topicTimeline(
      [
        { id: "m1", seq: 1, role: "assistant", kind: "message", content: "私聊回复", created_at: 50 },
        { id: "gm1", seq: 2, role: "assistant", kind: "message", content: "群消息不应混入主对话", conversation_id: "feishu-inline", created_at: 300 },
      ],
      topics,
    );
    expect(timeline.map((row) => row.id)).toEqual(["m1", "priv-1"]);

    const groups = groupExternalTopics(topics);
    expect(groups.map((g) => g.name)).toEqual(["研发值班群", "nex_bot问题反馈群", "企业微信群 · 001122", "企业微信群 · 998877"]);
    expect(groups[0].topics.map((t) => t.conversationId)).toEqual(["feishu-mixed-inline", "feishu-mixed-thread"]);
    expect(externalGroupSummary(groups[0])).toBe("飞书 · 主群 + 1 个话题");
    expect(externalGroupSummary(groups[1])).toBe("飞书 · 22 条消息");
    expect(externalGroupSummary(groups[2])).toBe("企微 · 2 个话题");
    expect(externalGroupSummary(groups[3])).toBe("企微 · 3 条消息");
    expect(topicDisplayTitle(groups[1].topics[0], groups[1])).toBe("nex_bot问题反馈群");
    expect(topicContextBarSubtitle(groups[1].topics[0], groups[1])).toBe("回复到飞书群");
    expect(topicDisplayTitle(groups[0].topics[1], groups[0])).toBe("数据库连接池告警");
    expect(topicContextBarSubtitle(groups[0].topics[1], groups[0])).toBe("回复到飞书话题 · 研发值班群");
    // Multi-topic and unnamed WeCom groups preserve each topic's own title and show distinguishable group labels.
    expect(topicDisplayTitle(groups[2].topics[0], groups[2])).toBe("企微订单异常");
    expect(topicContextBarSubtitle(groups[2].topics[0], groups[2])).toBe("企业微信群 · 001122");
    expect(topicDisplayTitle(groups[3].topics[0], groups[3])).toBe("企微合作咨询");

    // Non-string chatName values from untrusted JSON must not throw TypeError.
    const malformed = {
      conversationId: "bad-name",
      title: "异常字段群",
      audience: "public" as const,
      sourceContext: { channel: "feishu", chatType: "group", chatId: "oc_bad_123456", chatName: 42 as unknown as string, inline: true },
      last_activity_at: 500,
      message_count: 1,
      unread_count: 0,
      activeTask: null,
    };
    const [badGroup] = groupExternalTopics([malformed]);
    expect(badGroup.name).toBe("飞书群 · 123456");
    expect(topicDisplayTitle(malformed, badGroup)).toBe("飞书群 · 123456");
    expect(topicContextBarSubtitle(malformed, badGroup)).toBe("回复到飞书群");
  });
});
