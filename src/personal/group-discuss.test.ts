import { describe, expect, it } from "vitest";
import type { GroupDelivery, GroupMessage } from "../../shared/personal-groups";
import {
  cleanGroupPreview,
  defaultMemberAngle,
  diffAngles,
  firstSentence,
  handoffContent,
  memberAngle,
  resolveAnswerers,
  summaryActionState,
  thinkingState,
} from "./group-discuss";

function message(overrides: Partial<GroupMessage> & Pick<GroupMessage, "id" | "seq">): GroupMessage {
  return {
    rootId: "r1",
    senderId: null,
    author: "我",
    content: "测试",
    mentions: [],
    quoteId: null,
    route: "discuss",
    note: "",
    createdAt: 1000,
    files: [],
    ...overrides,
  };
}

function delivery(overrides: Partial<GroupDelivery> & Pick<GroupDelivery, "id" | "botId" | "stage" | "status">): GroupDelivery {
  return { rootId: "r1", messageId: "m1", detail: "", ...overrides };
}

describe("group discuss helpers", () => {
  it("extracts the first sentence for default angles and prefers saved group angles", () => {
    expect(firstSentence("关注实现成本和工期。第二句不要。")).toBe("关注实现成本和工期");
    expect(firstSentence("Look for user friction! Second sentence.")).toBe("Look for user friction");
    expect(firstSentence("第一行\n第二行")).toBe("第一行");
    expect(defaultMemberAngle({ id: "code", instructions: "评估可行性。给出工期。" })).toBe("评估可行性");
    expect(memberAngle("code", { code: "做不做得到，要多久" }, { id: "code", instructions: "评估可行性" })).toBe("做不做得到，要多久");
    expect(memberAngle("code", { code: "  " }, { id: "code", instructions: "评估可行性" })).toBe("评估可行性");
  });

  it("diffs only changed member angles and drops removed members", () => {
    expect(diffAngles({ a: "有没有依据", b: "替用户想" }, { a: "有没有依据", b: "替用户想" }, ["a", "b"])).toBeUndefined();
    expect(diffAngles({ a: "有没有依据", b: "替用户想" }, { a: "", b: "替用户想", c: "专挑毛病" }, ["a", "b", "c"])).toEqual({
      a: "",
      c: "专挑毛病",
    });
    expect(diffAngles({ a: "有没有依据" }, { a: "新角度", gone: "已移除" }, ["b"])).toBeUndefined();
  });

  it("resolves answerers across lead, discuss, @mentions, quotes, explicit picks, and old Core", () => {
    const base = { memberIds: ["work", "study", "code"], leadId: "work", canDiscuss: true };
    expect(resolveAnswerers({ ...base, target: "auto", written: [] })).toEqual({
      mode: "members",
      mentions: [],
      displayIds: ["work"],
    });
    expect(resolveAnswerers({ ...base, target: "all", written: [] })).toEqual({
      mode: "all",
      discuss: "opinion",
      mentions: [],
      displayIds: ["work", "study", "code"],
    });
    // Text @mentions in discuss mode ask only those members while keeping discuss: "opinion".
    expect(resolveAnswerers({ ...base, target: "all", written: ["study", "code"] })).toEqual({
      mode: "members",
      discuss: "opinion",
      mentions: ["study", "code"],
      displayIds: ["study", "code"],
    });
    // The lead only closes: named with others it stays silent, named alone it gets a plain question.
    expect(resolveAnswerers({ ...base, target: "all", written: ["work", "code"] })).toEqual({
      mode: "members",
      discuss: "opinion",
      mentions: ["code"],
      displayIds: ["code"],
    });
    expect(resolveAnswerers({ ...base, target: "all", written: ["work"] })).toEqual({
      mode: "members",
      mentions: ["work"],
      displayIds: ["work"],
    });
    // Old Core or canDiscuss=false falls back to lead and never emits discuss.
    expect(resolveAnswerers({ ...base, canDiscuss: false, target: "all", written: [] })).toEqual({
      mode: "members",
      mentions: [],
      displayIds: ["work"],
    });
    expect(resolveAnswerers({ ...base, canDiscuss: undefined, target: "all", written: [] })).toEqual({
      mode: "members",
      mentions: [],
      displayIds: ["work"],
    });
    // Quoting a member routes to that member automatically; explicitly picking lead overrides the quote.
    expect(resolveAnswerers({ ...base, target: "auto", written: [], quoteSenderId: "study" })).toEqual({
      mode: "members",
      mentions: [],
      displayIds: ["study"],
    });
    expect(resolveAnswerers({ ...base, target: "work", written: [], quoteSenderId: "study" })).toEqual({
      mode: "members",
      mentions: ["work"],
      displayIds: ["work"],
    });
    expect(resolveAnswerers({ ...base, target: "code", written: [] })).toEqual({
      mode: "members",
      mentions: ["code"],
      displayIds: ["code"],
    });
  });

  it("collapses working deliveries into one thinking or summarizing line and expands stuck states", () => {
    expect(thinkingState([
      delivery({ id: "d1", botId: "study", stage: "opinion", status: "running" }),
      delivery({ id: "d2", botId: "code", stage: "opinion", status: "queued" }),
      delivery({ id: "d3", botId: "work", stage: "summary", status: "waiting" }),
    ])).toEqual({ collapsible: true, summarizing: false, botIds: ["study", "code"] });

    expect(thinkingState([
      delivery({ id: "d3", botId: "work", stage: "summary", status: "running" }),
    ])).toEqual({ collapsible: true, summarizing: true, botIds: ["work"] });

    expect(thinkingState([
      delivery({ id: "d1", botId: "study", stage: "opinion", status: "paused" }),
      delivery({ id: "d3", botId: "work", stage: "summary", status: "waiting" }),
    ])).toEqual({ collapsible: false, summarizing: false, botIds: [] });

    expect(thinkingState([
      delivery({ id: "d3", botId: "work", stage: "summary", status: "waiting" }),
    ])).toEqual({ collapsible: false, summarizing: false, botIds: [] });
  });

  it("shows summary actions only on the latest active round and hides respond after round 2 or when canDiscuss is false", () => {
    const round1: GroupMessage[] = [
      message({ id: "m1", seq: 1, discuss: "opinion" }),
      message({ id: "m2", seq: 2, senderId: "study", author: "研究伙伴", part: "opinion" }),
      message({ id: "m3", seq: 3, senderId: "code", author: "代码搭档", part: "opinion" }),
      message({ id: "m4", seq: 4, senderId: "work", author: "工作助手", part: "summary" }),
    ];
    const deliveries1: GroupDelivery[] = [
      delivery({ id: "d1", botId: "study", stage: "opinion", status: "done" }),
      delivery({ id: "d2", botId: "code", stage: "opinion", status: "done" }),
      delivery({ id: "d3", botId: "work", stage: "summary", status: "done" }),
    ];
    const base = {
      messages: round1,
      deliveries: deliveries1,
      open: [],
      memberIds: ["work", "study", "code", "ux"],
      leadId: "work",
      archived: false,
      atLatest: true,
      canDiscuss: true,
    };

    expect(summaryActionState(base)).toEqual({
      summaryId: "m4",
      canRespond: true,
      handoffIds: ["study", "code", "ux", "work"],
    });
    // Keeps lead in the first 5 when more than 5 members exist.
    expect(summaryActionState({ ...base, memberIds: ["work", "b1", "b2", "b3", "b4", "b5", "b6", "b7"] })?.handoffIds).toEqual([
      "b1", "b2", "b3", "b4", "work", "b5", "b6", "b7",
    ]);
    // Hidden on archived, newer owner message, or active round.
    expect(summaryActionState({ ...base, archived: true })).toBeNull();
    expect(summaryActionState({ ...base, messages: [...round1, message({ id: "m5", seq: 5 })] })).toBeNull();
    expect(summaryActionState({ ...base, open: [delivery({ id: "d4", rootId: "r2", botId: "study", stage: "respond", status: "running" })] })).toBeNull();
    // canDiscuss !== true hides 再碰一轮 but keeps 交给.
    expect(summaryActionState({ ...base, canDiscuss: false })).toEqual({
      summaryId: "m4",
      canRespond: false,
      handoffIds: ["study", "code", "ux", "work"],
    });
    // Nobody but the new lead is left from the first round.
    expect(summaryActionState({ ...base, memberIds: ["study", "ux"], leadId: "study" })?.canRespond).toBe(false);
    // Round 2 summary has no 再碰一轮.
    const round2: GroupMessage[] = [
      ...round1,
      message({ id: "m5", seq: 5, rootId: "r2", quoteId: "m4", discuss: "respond", content: "再碰一轮" }),
      message({ id: "m6", seq: 6, rootId: "r2", senderId: "study", author: "研究伙伴", part: "respond" }),
      message({ id: "m7", seq: 7, rootId: "r2", senderId: "work", author: "工作助手", part: "summary" }),
    ];
    expect(summaryActionState({ ...base, messages: round2 })).toEqual({
      summaryId: "m7",
      canRespond: false,
      handoffIds: ["study", "code", "ux", "work"],
    });
  });

  it("formats handoff messages and cleans markdown from previews", () => {
    expect(handoffContent("代码搭档")).toBe("@代码搭档 就按这个做，做完告诉我");
    expect(cleanGroupPreview("**值得做，先出最小的一版**\n- 都同意：内容要短")).toBe("值得做，先出最小的一版 - 都同意：内容要短");
    expect(cleanGroupPreview("## 结论\n> 用 `group_send` 和 C# 都行")).toBe("结论 用 group_send 和 C# 都行");
  });
});
