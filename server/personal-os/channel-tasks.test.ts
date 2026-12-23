import { describe, expect, it } from "vitest";
import {
  formatNativeChannelHint,
  propagateNativeChannelContext,
  rememberNativeChannelContext,
  resolveNativeChannelContext,
  type NativeChannelContext,
} from "./channel-tasks.ts";

function sampleContext(overrides: Partial<NativeChannelContext> = {}): NativeChannelContext {
  return {
    channel: "feishu",
    chatType: "group",
    chatId: "oc_group_1",
    chatName: "问题反馈群",
    senderName: "张三",
    senderId: "ou_zhangsan",
    messageId: "om_msg_1",
    timestampMs: Date.UTC(2026, 11, 23, 2, 0, 0),
    ...overrides,
  };
}

describe("in-memory bounded NativeChannelContext cache", () => {
  it("propagates across task -> todo -> job without leaking into unrelated tasks in the same main conversation", () => {
    const store = {};
    const ctx = sampleContext();
    rememberNativeChannelContext(store, { taskId: "task_feishu_1", attachmentIds: ["att_1"] }, ctx, { nowMs: 1_000 });

    // Direct lookup hits
    expect(resolveNativeChannelContext(store, { taskId: "task_feishu_1" }, 1_001)).toEqual(ctx);
    // Unrelated task in the same shared main conversation misses (never falls back to main conversation)
    expect(resolveNativeChannelContext(store, { taskId: "task_app_2", conversationId: "main_conv" }, 1_001)).toBeUndefined();

    // Propagate task -> todo -> job conversation -> follow-up job task
    expect(propagateNativeChannelContext(store, { taskId: "task_feishu_1" }, { todoId: "todo_1" }, { nowMs: 1_002 })).toEqual(ctx);
    expect(
      propagateNativeChannelContext(store, { todoId: "todo_1" }, { jobConversationId: "job_conv_1", taskId: "job_task_1" }, { nowMs: 1_003 }),
    ).toEqual(ctx);
    expect(resolveNativeChannelContext(store, { conversationId: "job_conv_1" }, 1_004)).toEqual(ctx);
    expect(resolveNativeChannelContext(store, { taskId: "job_task_1" }, 1_004)).toEqual(ctx);

    // Attachment propagation works too
    expect(propagateNativeChannelContext(store, { attachmentIds: ["att_1"] }, { todoId: "todo_from_att" }, { nowMs: 1_005 })).toEqual(ctx);
    expect(resolveNativeChannelContext(store, { todoId: "todo_from_att" }, 1_006)).toEqual(ctx);

    const hint = formatNativeChannelHint(ctx);
    expect(hint).toContain("来源通道：飞书群「问题反馈群」");
    expect(hint).toContain("message_id: om_msg_1");
  });

  it("enforces maxEntries LRU eviction and TTL expiration as a weak cache", () => {
    const store = {};
    rememberNativeChannelContext(store, { taskId: "t1" }, sampleContext({ messageId: "om_1" }), { nowMs: 1_000, maxEntries: 2, ttlMs: 5_000 });
    rememberNativeChannelContext(store, { taskId: "t2" }, sampleContext({ messageId: "om_2" }), { nowMs: 1_001, maxEntries: 2, ttlMs: 5_000 });

    // Touch t1 so t2 becomes LRU
    expect(resolveNativeChannelContext(store, { taskId: "t1" }, 1_002)?.messageId).toBe("om_1");

    // Inserting t3 evicts t2 (LRU) while keeping t1 and t3
    rememberNativeChannelContext(store, { taskId: "t3" }, sampleContext({ messageId: "om_3" }), { nowMs: 1_003, maxEntries: 2, ttlMs: 5_000 });
    expect(resolveNativeChannelContext(store, { taskId: "t2" }, 1_004)).toBeUndefined();
    expect(resolveNativeChannelContext(store, { taskId: "t1" }, 1_004)?.messageId).toBe("om_1");
    expect(resolveNativeChannelContext(store, { taskId: "t3" }, 1_004)?.messageId).toBe("om_3");

    // After TTL expires, entries vanish cleanly
    expect(resolveNativeChannelContext(store, { taskId: "t1" }, 7_000)).toBeUndefined();
    expect(resolveNativeChannelContext(store, { taskId: "t3" }, 7_000)).toBeUndefined();
  });

  it("isolates entries per store instance", () => {
    const storeA = {};
    const storeB = {};
    rememberNativeChannelContext(storeA, { taskId: "t_shared" }, sampleContext(), { nowMs: 1_000 });
    expect(resolveNativeChannelContext(storeA, { taskId: "t_shared" }, 1_001)).toBeDefined();
    expect(resolveNativeChannelContext(storeB, { taskId: "t_shared" }, 1_001)).toBeUndefined();
  });
});
