import { describe, expect, it } from "vitest";
import type { CliItem } from "../../../shared/cli-agents";
import { formatWorkDuration } from "../components/MoreContent";
import { assistantItem, toolItem, userItem } from "./fixtures";
import { applyTranscriptDelta, applyTranscriptSnapshot, findPendingInsertIndex, guidePreview, guideTail, guideTimeline, trackGuideStream, hasNewAgentItem, conversationTurns, groupItems, replyTails, mergeItems, oldestId, prependItems, resetItems, settlePending, shouldLoadEarlierTurns, toolSummary, userTurns } from "./transcript";

const ids = (items: readonly CliItem[]) => items.map((item) => item.id);
const thinking = (id: string, ts: number): CliItem => ({ kind: "thinking", id, ts, text: "想一想" });

describe("mergeItems", () => {
  it("replaces an item with the same id in place", () => {
    const done = toolItem("t1", 2, "ok");
    const merged = mergeItems([userItem("u1", 1), toolItem("t1", 2, "running"), assistantItem("a1", 3)], [done]);
    expect(ids(merged)).toEqual(["u1", "t1", "a1"]);
    expect(merged[1]).toBe(done);
  });

  it("puts a new item after the last one that is not newer", () => {
    expect(ids(mergeItems([userItem("u1", 1), assistantItem("a1", 5)], [toolItem("t1", 3)]))).toEqual(["u1", "t1", "a1"]);
  });

  it("keeps the CLI record order for live guidance with an older timestamp", () => {
    const reply = assistantItem("reply", 5);
    const guide = userItem("guide", 3);
    const live = mergeItems([reply], [guide], false, true);
    expect(ids(live)).toEqual(["reply", "guide"]);
    expect(resetItems(live, [reply, guide]).items).toEqual(live);
  });

  it("appends newer items at the end", () => {
    expect(ids(mergeItems([userItem("u1", 1)], [assistantItem("a1", 2), assistantItem("a2", 3)]))).toEqual(["u1", "a1", "a2"]);
  });

  it("keeps ids unique when the same id arrives twice in one push", () => {
    const merged = mergeItems([], [userItem("u1", 1, "a"), userItem("u1", 1, "b")]);
    expect(merged).toHaveLength(1);
    expect(merged[0]).toMatchObject({ text: "b" });
  });

  it("swaps the list on reset and drops repeats", () => {
    expect(ids(mergeItems([userItem("old", 1)], [userItem("u1", 2), userItem("u1", 2)], true))).toEqual(["u1"]);
  });

  it("does not change its input", () => {
    const existing = [userItem("u1", 1)];
    mergeItems(existing, [assistantItem("a1", 2)]);
    expect(existing).toHaveLength(1);
  });
});

describe("resetItems", () => {
  it("keeps the earlier pages the reader loaded when the newest page is sent again", () => {
    const shown = [userItem("u1", 1), assistantItem("a1", 2), userItem("u2", 3), toolItem("t1", 4, "running")];
    const { items, kept } = resetItems(shown, [userItem("u2", 3), toolItem("t1", 4, "ok"), assistantItem("a2", 5)]);
    expect(ids(items)).toEqual(["u1", "a1", "u2", "t1", "a2"]);
    expect(items[3]).toMatchObject({ status: "ok" });
    expect(kept).toBe(true);
  });

  it("drops what the page no longer has after its first item (a rewind)", () => {
    const { items } = resetItems([userItem("u1", 1), userItem("u2", 2), assistantItem("gone", 3)], [userItem("u2", 2), assistantItem("a2", 4)]);
    expect(ids(items)).toEqual(["u1", "u2", "a2"]);
  });

  it("replaces everything when the page shares nothing with the list", () => {
    expect(resetItems([userItem("old", 1)], [userItem("u1", 2)])).toEqual({ items: [userItem("u1", 2)], kept: false });
    expect(resetItems([userItem("old", 1)], [])).toEqual({ items: [], kept: false });
  });

  it("refuses to drop newer user turns when a stale mid-history reset page arrives", () => {
    const t0 = 1_796_826_000_000;
    const shown = [
      userItem("u0", t0, "旧消息"),
      assistantItem("a0", t0 + 10_000, "旧回复"),
      toolItem("t1", t0 + 60_000, "running"),
      userItem("u2", t0 + 300_000, "后来发的新消息"),
      assistantItem("a2", t0 + 320_000, "新回复"),
    ];
    const stalePage = [toolItem("t1", t0 + 60_000, "ok")];
    const { items, kept } = resetItems(shown, stalePage);
    expect(kept).toBe(true);
    expect(ids(items)).toEqual(["u0", "a0", "t1", "u2", "a2"]);
    expect(items[2]).toMatchObject({ id: "t1", status: "ok" });
  });
});

describe("pending send placement and settling", () => {
  it("ignores older prepended history or rewritten older ids when locating or settling a newly sent message", () => {
    const t0 = 1_796_820_000_000;
    const known = new Set(["u1", "a1"]);
    const withOlderPrepended = [
      userItem("u0", t0 - 60_000, "更早的消息"),
      assistantItem("a0", t0 - 50_000, "更早的回复"),
      userItem("u1", t0, "上一条"),
      assistantItem("a1", t0 + 5_000, "上一条回复"),
    ];
    expect(findPendingInsertIndex(withOlderPrepended, known, t0 + 30_000)).toBe(-1);
    expect(hasNewAgentItem(withOlderPrepended, known)).toBe(false);
    expect(settlePending([{ text: "更早的消息", known }], withOlderPrepended)).toHaveLength(1);

    // The terminal lost a line break: still the same message, not a second bubble.
    expect(settlePending([{ text: "第一行\n第二行", known }], [...withOlderPrepended, userItem("u9", t0 + 31_000, "第一行第二行")])).toHaveLength(0);

    const withRewrittenOlder = [
      userItem("u1", t0, "上一条"),
      assistantItem("a1", t0 + 5_000, "上一条回复"),
      userItem("agy:10", t0 + 10_000, "历史重编"),
    ];
    expect(findPendingInsertIndex(withRewrittenOlder, known, t0 + 30_000)).toBe(-1);

    const withNewReply = [...withOlderPrepended, assistantItem("a2", t0 + 31_000, "正在处理")];
    expect(findPendingInsertIndex(withNewReply, known, t0 + 30_000)).toBe(4);
    expect(hasNewAgentItem(withNewReply, known)).toBe(true);
  });
});

describe("guideTimeline", () => {
  it("keeps the full provisional text through an echo, a tool preview and the final answer", () => {
    const turnId = "t";
    const info = { state: "running" as const, startedAt: 1, hasDetails: false, revision: "1", provisionalId: "a" };
    const user = { ...userItem("u", 1), turnId, turnInfo: info };
    const text = "正在查。\n第一行\n第二行\n第三行\n最后一行";
    const reply = { ...assistantItem("a", 2, text), turnId };
    const guide = { id: "1", text: "查日志", at: 10, known: new Set(["u", "a"]), tail: guideTail([user, reply], "1", 10, []) };
    const echo = { ...userItem("echo", 11, guide.text), turnId };
    const working = { ...user, turnInfo: { ...info, hasDetails: true, provisionalId: undefined, preview: text.slice(0, 6) } };
    const live = conversationTurns(guideTimeline([working, echo], [guide]), true)[0];
    expect(live.blocks.map(block => block.id)).toEqual(["u", "a", "echo"]);
    expect(live.blocks[1]).toMatchObject({ item: { text } });
    expect(live.conclusion).toBeUndefined();
    expect(guidePreview(live, [guide])).toBeUndefined();
    const growing = trackGuideStream([guide], [user, { kind: "assistant", id: "a", turnId, ts: 12, text: text + "继续查。" }]);
    const continued = conversationTurns(guideTimeline([working, echo], growing), true)[0];
    expect(continued.blocks.map(b => b.id)).toEqual(["u", "a", "echo", "after-guide:1"]);
    expect(continued.blocks[3]).toMatchObject({ item: { text: "继续查。" } });
    expect(continued.conclusion).toBeUndefined();
    const ended = { ...user, turnInfo: { ...info, state: "ended" as const, provisionalId: undefined, hasDetails: true } };
    const final = { kind: "assistant" as const, id: "final", ts: 30, text: "查完了", turnId, replyPhase: "final" as const };
    const done = conversationTurns(guideTimeline([ended, echo, final], [guide]), false)[0];
    expect(done.blocks.map(block => block.id)).toEqual(["u", "a", "echo", "final"]);
    expect(done.conclusion).toBe("final");
    expect(ids(guideTimeline([ended, echo, { ...final, text }], [guide]))).toEqual(["u", "echo", "final"]);
  });

  it("uses the click boundary across clock skew, normalized echoes and older pages", () => {
    const text = "引用「原句」\n注释：检查";
    const user = userItem("u", 7);
    const reply = assistantItem("a", 8, "先检查");
    const guide = { id: "q", text, at: 100, known: new Set(["u", "a"]), tail: guideTail([user, reply], "q", 100, []) };
    const echo = userItem("echo", 6, `<pasted_content id="ab12">\r\n${text.replace("\n", "\r\n")}\r\n</pasted_content>`);
    const older = userItem("old", 1, text);
    const next = assistantItem("next", 9, "继续处理");
    expect(ids(guideTimeline([older, user, echo, reply, next], [guide]))).toEqual(["old", "u", "a", "echo", "next"]);
    const tracked = trackGuideStream([guide], [user, assistantItem("a", 8, "先检查再处理"), echo]);
    expect(ids(guideTimeline([user, echo], tracked))).toEqual(["u", "a", "echo", "after-guide:q"]);
  });

  it("splits a removed reply at successive guides without repeating its prefix", () => {
    const tail = { kind: "assistant" as const, id: "a", text: "第一段", ts: 2 };
    const first = { id: "1", text: "先查日志", at: 10, known: new Set(["a"]), tail };
    const second = { ...first, id: "2", text: "再看代码", at: 20, tail: { ...tail, text: "第一段第二段" } };
    const final = { ...assistantItem("final", 30), replyPhase: "final" as const };
    const rows = guideTimeline([toolItem("op", 25), final], [first, second]);
    const turn = conversationTurns(rows, false)[0];
    expect(turn.blocks.map(b => "item" in b && b.item.text)).toEqual(["第一段", first.text, "第二段", second.text, "好的"]);
    expect(turn.legacyDetails?.map(item => item.id)).toEqual(["op"]);
  });

  it("captures only the current visible preview or live legacy segment", () => {
    const turnInfo = { state: "running" as const, startedAt: 3, hasDetails: true, revision: "1", preview: "正在查看文件" };
    const items = [assistantItem("old", 1), { ...userItem("u", 3), turnId: "t", turnInfo }];
    const tail = guideTail(items, "1", 4, []);
    const guide = { id: "1", text: "换个文件", at: 4, known: new Set(ids(items)), tail };
    expect(ids(guideTimeline(items, [guide]))).toEqual(["old", "u", "guide-preview:1", "guide:1"]);
    expect(guideTail(items, "2", 5, [guide])).toBeUndefined();
    const commentary: CliItem = { kind: "assistant", id: "a", ts: 4, text: "过程", replyPhase: "commentary" };
    expect(guideTail([userItem("u", 3), commentary], "1", 5, [])).toMatchObject({ id: "a", text: "过程", replyPhase: undefined });
    // A raw comment hidden by a projected turn must not be copied into a guide.
    const projected = { ...items[1], turnInfo: { ...turnInfo, preview: "" } };
    expect(guideTail([projected, { ...commentary, turnId: "t" }], "1", 5, [])).toBeUndefined();
  });

  it("preserves the earlier segment when a resumed stream replaces text under the same ID", () => {
    const user = userItem("u", 1, "检查");
    const tail = { kind: "assistant" as const, id: "a", ts: 2, text: "最初的回答" };
    const guide = { id: "1", at: 30, known: new Set(["u", "a"]), text: "换个方向", tail };
    const live = [user, { ...tail, text: "调整后的回答" }];
    const tracked = trackGuideStream([guide], live);
    for (const items of [live, [user]]) {
      const rows = guideTimeline(items, tracked);
      expect(rows.map(item => "text" in item && item.text)).toEqual(["检查", "最初的回答", "换个方向", "调整后的回答"]);
    }
  });

  it("keeps the text already shown above the click and subsequent streamed text below it", () => {
    const tail = { kind: "assistant" as const, id: "a", text: "正在查。", ts: 10 };
    const guide = { id: "1", text: "先查日志", at: 20, known: new Set(["a"]), tail };
    const updated = { ...tail, text: "正在查。找到原因了。", ts: 30 };
    const rows = guideTimeline([updated, userItem("echo", 50, guide.text)], [guide]);
    expect(rows.map(row => [row.kind, row.ts, "text" in row && row.text])).toEqual([
      ["assistant", 10, "正在查。"], ["user", 20, guide.text], ["assistant", 30, "找到原因了。"],
    ]);
  });
});

describe("userTurns", () => {
  it("only extends the bounded prefetch when there is no visible prompt", () => {
    const tail = [
      userItem("cmd", 1, "<command-name>/model</command-name>"),
      userItem("result", 2, "<local-command-stdout>ok</local-command-stdout>"),
      userItem("interrupt", 3, "[Request interrupted by user]"),
      toolItem("t", 4),
    ];
    const prompt = userItem("u", 0);
    expect(userTurns(tail)).toBe(0);
    expect(shouldLoadEarlierTurns([prompt, ...tail], 5)).toBe(true);
    expect(shouldLoadEarlierTurns([prompt, ...tail], 6)).toBe(false);
    expect(shouldLoadEarlierTurns(tail, 6)).toBe(true);
    expect(shouldLoadEarlierTurns([prompt, ...tail], 6, new Set(["u"]))).toBe(true);
    expect(shouldLoadEarlierTurns(tail, 23)).toBe(true);
    expect(shouldLoadEarlierTurns(tail, 24)).toBe(false);
    expect(shouldLoadEarlierTurns([], 0)).toBe(false);
  });

  it("counts user messages", () => {
    expect(userTurns([userItem("u1", 1), assistantItem("a1", 2), toolItem("t1", 3), userItem("u2", 4)])).toBe(2);
  });
});

describe("prependItems", () => {
  it("puts an older page in front and prefers what is already shown", () => {
    const merged = prependItems([userItem("u2", 2, "shown")], [userItem("u1", 1), userItem("u2", 2, "page copy")]);
    expect(ids(merged)).toEqual(["u1", "u2"]);
    expect(merged[1]).toMatchObject({ text: "shown" });
  });
});

describe("groupItems", () => {
  it("shows one compaction notice across adjacent source records and preserves later compactions", () => {
    const compact = (id: string) => ({ kind: "notice" as const, id, ts: 1, level: "info" as const, text: "上下文已压缩" });
    const rows = conversationTurns([compact("boundary"), { kind: "turn", id: "marker", ts: 1, phase: "started" }, compact("summary"), userItem("next", 2), compact("later")], false).flatMap(turn => turn.blocks);
    expect(rows.map(row => row.id)).toEqual(["boundary", "next", "later"]);
  });
  it("leaves out command bookkeeping and words a model failure plainly", () => {
    const blocks = groupItems([
      userItem("c1", 1, "<command-name>/model</command-name>\n<command-args>sonnet</command-args>"),
      userItem("c2", 2, "<local-command-stdout>Set model to Sonnet 5.5</local-command-stdout>"),
      userItem("u1", 3, "帮我做一个贪吃蛇"),
      { kind: "notice", id: "e1", ts: 4, level: "error", text: "API Error: Request rejected (429) · Qoder: usage limit reached: the account's credits are used up (0 / 0 credits)" },
      { kind: "notice", id: "e2", ts: 5, level: "error", text: "电脑离线" },
    ]);
    expect(blocks.map((block) => block.id)).toEqual(["u1", "e1", "e2"]);
    expect(blocks[1]).toEqual({ kind: "notice", id: "e1", level: "error", text: "模型调用失败：模型服务的额度已用完", failure: true });
    expect(blocks[2]).toMatchObject({ text: "电脑离线" });
    expect(blocks[2]).not.toHaveProperty("failure");
  });

  it("hides task notices and legacy queued notifications, but renders user-pasted XML", () => {
    const text = "<task-notification><task-id>task-1</task-id><output-file>/private/task.log</output-file><status>completed</status><summary>private output</summary></task-notification>";
    const runtimeSubagent = "<task-notification>\n<task-id>ab1e65b3c50f512f8</task-id>\n<tool-use-id>toolu_01LySzsZLx2y73GdRpGRSote</tool-use-id>\n<output-file>C:\\temp\\ab1e65b3c50f512f8.output</output-file>\n<status>completed</status>\n<summary>Agent finished</summary>\n<result>report</result>\n</task-notification>";
    const blocks = groupItems([
      toolItem("t1", 1),
      { kind: "notice", id: "event", ts: 2, text: "", level: "info", taskEnd: { id: "task-1", state: "completed" } },
      { kind: "notice", id: "old-notice", ts: 3, text, level: "info" },
      { kind: "user", id: "old-queued", ts: 4, text, queued: true },
      { kind: "user", id: "cached-runtime", ts: 4.5, text: runtimeSubagent },
      toolItem("t2", 5),
      { kind: "user", id: "input", ts: 6, text },
      { kind: "user", id: "queued-input", ts: 7, text, queued: true, queuedByUser: true },
    ]);
    expect(blocks.map(block => block.id)).toEqual(["t1", "input", "queued-input"]);
    expect(blocks[0]).toMatchObject({ kind: "activity", items: [{ id: "t1" }, { id: "t2" }] });
  });

  it("folds cached queued agent and cross-session peer messages into progress activity without splitting turns", () => {
    const agentXml = '<agent-message from="a857eeb3b739a78b5">\nRELEASE GATE PASSED.\n</agent-message>';
    const crossXml = '<cross-session-message from="uds:\\\\.\\pipe\\LOCAL\\cc-msg-abc" from-name="nex-bot-fa" from-mode="bypass">\nCoordination update\n</cross-session-message>';
    const items: CliItem[] = [
      userItem("u1", 1000, "发版验证"),
      toolItem("t1", 2000),
      { kind: "user", id: "q-agent", ts: 3000, text: agentXml, queued: true, queuedByUser: true },
      toolItem("t2", 4000),
      { kind: "user", id: "q-cross", ts: 5000, text: crossXml, queued: true, queuedByUser: true },
      assistantItem("a1", 8000, "全部通过"),
      userItem("u2", 9000, "what is <agent-message> used for?"),
    ];
    expect(userTurns(items)).toBe(2);
    const turns = conversationTurns(items, false);
    expect(turns.flatMap(turn => turn.blocks.map(block => block.kind))).toEqual(["user", "assistant", "user"]);
    expect(turns[0].legacyDetails).toMatchObject([
      { id: "t1" },
      { id: "q-agent", kind: "tool", name: "AgentMessage", input: "子 Agent a857eeb3", status: "ok", output: "RELEASE GATE PASSED." },
      { id: "t2" },
      { id: "q-cross", kind: "tool", name: "AgentMessage", input: "会话 nex-bot-fa", status: "ok", output: "Coordination update" },
    ]);
  });

  it("merges adjacent tool and thinking items into one activity block", () => {
    const blocks = groupItems([userItem("u1", 1), thinking("k1", 2), toolItem("t1", 3), assistantItem("a1", 4), toolItem("t2", 5)]);
    expect(blocks.map((block) => block.kind)).toEqual(["user", "activity", "assistant", "activity"]);
    expect(blocks[1]).toMatchObject({ kind: "activity", items: [{ id: "k1" }, { id: "t1" }] });
  });

  it("shows an interrupted turn as a notice and hides the other turn markers", () => {
    const blocks = groupItems([
      { kind: "turn", id: "n1", ts: 1, phase: "started" },
      assistantItem("a1", 2),
      { kind: "turn", id: "n2", ts: 3, phase: "aborted" },
      { kind: "turn", id: "n3", ts: 4, phase: "ended" },
    ]);
    expect(blocks.map((block) => block.kind)).toEqual(["assistant", "notice"]);
    expect(blocks[1]).toMatchObject({ text: "已中断" });
  });

  it("keeps notices with their level", () => {
    expect(groupItems([{ kind: "notice", id: "x", ts: 1, level: "error", text: "出错了" }])[0]).toMatchObject({ kind: "notice", level: "error", text: "出错了" });
  });

  it("folds consecutive identical error notices and hides recovered errors into details", () => {
    const folded = groupItems([
      userItem("u1", 1, "查一下"),
      { kind: "notice", id: "e1", ts: 2, level: "error", text: "Connection error." },
      { kind: "notice", id: "e2", ts: 3, level: "error", text: "ECONNRESET: Connection error." },
      { kind: "notice", id: "e3", ts: 4, level: "error", text: "任务未能完成，请稍后再试。" },
      { kind: "notice", id: "e4", ts: 5, level: "error", text: "任务未能完成，请稍后再试。" },
    ]);
    expect(folded).toEqual([
      { kind: "user", id: "u1", item: userItem("u1", 1, "查一下") },
      { kind: "notice", id: "e1", level: "error", text: "模型调用失败：连接不上模型服务（×2）", failure: true },
      { kind: "notice", id: "e3", level: "error", text: "任务未能完成，请稍后再试。（×2）" },
    ]);

    const legacy = conversationTurns([
      userItem("u1", 1, "优化性能"),
      { kind: "notice", id: "e1", ts: 2, level: "error", text: "任务未能完成，请稍后再试。" },
      { kind: "notice", id: "e2", ts: 3, level: "error", text: "任务未能完成，请稍后再试。" },
      toolItem("t1", 4),
      assistantItem("a1", 5, "已完成优化"),
    ], false);
    expect(legacy[0].blocks.map((block) => block.id)).toEqual(["u1", "a1"]);
    expect(legacy[0].legacyDetails?.map((item) => item.id)).toEqual(["e1", "e2", "t1"]);

    const oldCoreEnded = conversationTurns([
      { ...userItem("u1", 1, "优化性能"), turnId: "t1", turnInfo: { state: "ended", startedAt: 1, endedAt: 1000, hasDetails: true, revision: "r1" } },
      { kind: "notice", id: "e1", ts: 2, level: "error", text: "任务未能完成，请稍后再试。", turnId: "t1" },
      { kind: "notice", id: "e2", ts: 3, level: "error", text: "任务未能完成，请稍后再试。", turnId: "t1" },
    ], false);
    expect(oldCoreEnded[0].blocks.map((block) => block.id)).toEqual(["u1"]);
  });
});

describe("conversation projection", () => {
  const info = { state: "running" as const, startedAt: 100, hasDetails: true, revision: "r1" };
  const turnId = "raw:1";
  const user = { ...userItem("u1", 100), turnId, turnInfo: info, seq: 4 };
  const provisional = { ...assistantItem("draft", 200), turnId, seq: 5 };

  it("uses turn anchors for history and never prefetches raw pages for this view", () => {
    expect(oldestId([user])).toBe(turnId);
    expect(shouldLoadEarlierTurns([user], 0)).toBe(false);
    const [turn] = conversationTurns([user, { ...userItem("steer", 150), turnId }, provisional], true);
    expect(turn.blocks.map(block => block.id)).toEqual(["u1", "steer", "draft"]);
    expect(turn.info).toBe(info);
    expect(turn.legacyDetails).toBeUndefined();
  });

  it("keeps one enriched compact notice after a projected final without a command bubble", () => {
    const notice = { kind: "notice" as const, level: "info" as const, ts: 202, text: "上下文已压缩" };
    const summary = "上下文已压缩 · 527K → 38K";
    const turns = conversationTurns([
      user,
      { kind: "assistant", id: "reply", text: "完成", ts: 200, replyPhase: "final", turnId },
      { ...notice, id: "boundary", turnId },
      { ...userItem("command", 203, "/compact 保留接口"), turnId: "next", turnInfo: info },
      { ...notice, id: "summary", turnId: "next", text: summary },
      { ...notice, id: "repeat", turnId: "next" },
    ], false);
    expect(turns[0].conclusion).toBe("reply");
    const blocks = turns.flatMap(turn => turn.blocks);
    expect(blocks.map(block => block.id)).toEqual(["u1", "reply", "boundary"]);
    expect(blocks.at(-1)).toMatchObject({ kind: "notice", text: summary });
  });

  it("updates metadata in place and retracts a provisional answer even on a shorter reset", () => {
    const initial = { epoch: 1, view: "conversation" as const, items: [user, provisional], more: false };
    const updated = { ...user, turnInfo: { ...info, preview: "发现问题", revision: "r2" } };
    const delta = applyTranscriptDelta(initial, { items: [updated], removeIds: [provisional.id] });
    expect(delta.items).toEqual([updated]);
    expect(applyTranscriptSnapshot(initial, { ...initial, items: [updated] })).toEqual(delta);
    const ended = { ...user, turnInfo: { ...info, state: "ended" as const, endedAt: 250 } };
    expect(applyTranscriptDelta(initial, { items: [ended] }).items).toEqual([ended, provisional]);
  });

  it("reconciles whole turns while preserving previous pages and newer live prompts", () => {
    const first = { ...user, turnId: "raw:0", id: "first", seq: 1 };
    const latest = { ...user, turnId: "raw:2", id: "last", seq: 6 };
    const current = { epoch: 1, view: "conversation" as const, items: [first, user, provisional, latest], more: false };
    const replacement = { ...user, id: "changed-first-visible-id", seq: 3 };
    const reset = { epoch: 1, view: "conversation" as const, items: [replacement], more: true };
    expect(applyTranscriptSnapshot(current, reset)).toEqual({ ...current, items: [first, replacement, latest] });
    expect(applyTranscriptSnapshot(current, { ...reset, epoch: 2 })).toEqual({ ...reset, epoch: 2 });
  });

  it("keeps each interruption visible once, even for a placeholder-only turn", () => {
    const aborted = { ...info, state: "aborted" as const };
    const [turn] = conversationTurns([{ ...user, turnInfo: aborted }, { id: "stop", ts: 200, kind: "notice", level: "info", text: "已中断", turnId }], false);
    expect(turn.blocks.map(block => block.id)).toEqual(["u1", "stop"]);
    const [empty] = conversationTurns([{ id: "stop", ts: 200, kind: "turn", phase: "aborted", turnId, turnInfo: aborted }], false);
    expect(empty.blocks).toHaveLength(1);
  });
});

describe("small helpers", () => {
  it("cuts a tool input to its first line", () => {
    expect(toolSummary("ls -la\nsecond")).toBe("ls -la");
    expect(toolSummary("x".repeat(200), 10)).toBe(`${"x".repeat(9)}…`);
  });

  it("names the oldest loaded id", () => {
    expect(oldestId([userItem("u1", 1), userItem("u2", 2)])).toBe("u1");
    expect(oldestId([])).toBeUndefined();
  });
});

describe("replyTails", () => {
  it("marks only the last assistant block of each reply", () => {
    const blocks = groupItems([
      userItem("u1", 1, "做个贪吃蛇"),
      assistantItem("a1", 2, "先看一下目录"),
      toolItem("t1", 3),
      assistantItem("a2", 4, "做好了"),
      userItem("u2", 5, "再加个计分"),
      assistantItem("a3", 6, "正在改"),
    ]);
    expect([...replyTails(blocks)]).toEqual(["a2", "a3"]);
  });
});

describe("turn duration", () => {
  it("records elapsed time on a legacy turn without adding a progress row", () => {
    const start = 1_700_000_000_000;
    const [turn] = conversationTurns([
      userItem("u1", start, "帮我排查"),
      toolItem("t1", start + 5_000, "ok"),
      assistantItem("a1", start + 4 * 60_000, "已定位原因"),
    ], false);
    expect(turn.blocks.map(block => block.id)).toEqual(["u1", "a1"]);
    expect(turn.conclusion).toBe("a1");
    expect(formatWorkDuration(turn.info.endedAt! - turn.info.startedAt)).toBe("用时 4分钟");
    expect(formatWorkDuration(500)).toBeUndefined();
    expect(formatWorkDuration(12_000)).toBe("用时 12秒");
    expect(formatWorkDuration(90 * 60_000)).toBe("用时 1小时30分钟");
  });
});

describe("canonical (epoch, seq, removeIds) reducers", () => {
  const seqUser = (id: string, ts: number, seq: number, text = id): CliItem => ({ kind: "user", id, ts, seq, text });
  const seqAssistant = (id: string, ts: number, seq: number, text = id): CliItem => ({ kind: "assistant", id, ts, seq, text });

  it("applies atomic removeIds and seq-ordered upserts regardless of timestamps, and drops stale epochs", () => {
    const s0 = {
      epoch: 2,
      more: true,
      items: [seqUser("u1", 5000, 1000), seqUser("live-u2", 6000, 1500), seqAssistant("live-a2", 6100, 1501)],
    };

    // Stale epoch is ignored completely
    const stale = applyTranscriptDelta(s0, { epoch: 1, items: [seqUser("stale", 9999, 9000)] });
    expect(stale).toBe(s0);

    // Atomic convergence removes live-u2/live-a2 and inserts persisted u2/a2 in seq order even with earlier ts
    const s1 = applyTranscriptDelta(s0, {
      epoch: 2,
      removeIds: ["live-u2", "live-a2"],
      items: [seqUser("p-u2", 1000, 2000), seqAssistant("p-a2", 1100, 3000)],
    });
    expect(ids(s1.items)).toEqual(["u1", "p-u2", "p-a2"]);
    expect(s1.epoch).toBe(2);

    // Out-of-order backfill by seq slots cleanly between p-u2 (2000) and p-a2 (3000)
    const s2 = applyTranscriptDelta(s1, { epoch: 2, items: [seqAssistant("mid", 9999, 2500)] });
    expect(ids(s2.items)).toEqual(["u1", "p-u2", "mid", "p-a2"]);
  });

  it("reconciles overlapping same-epoch snapshots preserving older pages and newer live deltas, and replaces cleanly on gap or higher epoch", () => {
    const s0 = {
      epoch: 1,
      more: false,
      items: [
        seqUser("u1", 10, 1000),
        seqAssistant("a1", 20, 2000),
        seqUser("u2", 30, 3000),
        seqAssistant("a2", 40, 4000, "old"),
        seqUser("live-u3", 50, 4500),
      ],
    };

    // Same-epoch overlap covering [3000..4000]: keeps older (< 3000), updates [3000..4000], keeps newer live (> 4000) and preserves more=false
    const merged = applyTranscriptSnapshot(s0, {
      epoch: 1,
      more: true,
      items: [seqUser("u2", 30, 3000), seqAssistant("a2", 40, 4000, "fresh")],
    });
    expect(ids(merged.items)).toEqual(["u1", "a1", "u2", "a2", "live-u3"]);
    expect(merged.items[3]).toMatchObject({ text: "fresh" });
    expect(merged.more).toBe(false);

    // Strictly older stale snapshot (maxP < minE) is ignored
    const currentTail = { epoch: 1, more: true, items: [seqUser("u10", 100, 10_000), seqAssistant("a10", 110, 11_000)] };
    expect(applyTranscriptSnapshot(currentTail, { epoch: 1, more: false, items: [seqUser("u1", 10, 1000)] })).toBe(currentTail);

    // Disjoint newer window (maxE < minP) replaces cleanly so there is no silent middle gap
    const gapped = applyTranscriptSnapshot(s0, {
      epoch: 1,
      more: true,
      items: [seqUser("u20", 200, 20_000), seqAssistant("a20", 210, 21_000)],
    });
    expect(ids(gapped.items)).toEqual(["u20", "a20"]);
    expect(gapped.more).toBe(true);

    // Strictly higher epoch triggers full rewind replace
    const rewound = applyTranscriptSnapshot(s0, {
      epoch: 2,
      more: false,
      items: [seqUser("u1", 10, 1000)],
    });
    expect(rewound.epoch).toBe(2);
    expect(ids(rewound.items)).toEqual(["u1"]);
    expect(rewound.more).toBe(false);
  });

  it("ignores incomplete empty snapshots on reconnect while allowing higher-epoch resets", () => {
    const info = { state: "ended" as const, startedAt: 10, endedAt: 20, hasDetails: false, revision: "r1" };
    const projected = {
      epoch: 2,
      view: "conversation" as const,
      more: false,
      items: [
        { ...seqUser("u1", 10, 1000), turnId: "t1", turnInfo: info },
        { ...seqAssistant("a1", 20, 2000), turnId: "t1" },
      ],
    };

    // Empty projected snapshot at same epoch or unknown epoch (0) must not wipe visible items.
    expect(applyTranscriptSnapshot(projected, { epoch: 2, view: "conversation", more: false, items: [] })).toBe(projected);
    expect(applyTranscriptSnapshot(projected, { epoch: 0, view: "conversation", more: false, items: [] })).toBe(projected);
    // Empty non-projected snapshot at same epoch must not wipe projected conversation either.
    expect(applyTranscriptSnapshot(projected, { epoch: 2, more: false, items: [] })).toBe(projected);
    // Strictly higher epoch empty snapshot is an authoritative rewind/reset and replaces cleanly.
    expect(applyTranscriptSnapshot(projected, { epoch: 3, view: "conversation", more: false, items: [] })).toEqual({
      epoch: 3,
      view: "conversation",
      more: false,
      items: [],
    });

    // Empty snapshot at epoch 0 on raw transcript also refuses to clear existing items.
    const raw = { epoch: 0, more: false, items: [seqUser("u1", 10, 1000)] };
    expect(applyTranscriptSnapshot(raw, { epoch: 0, more: false, items: [] })).toBe(raw);
    expect(applyTranscriptSnapshot(raw, { epoch: 1, more: false, items: [] })).toBe(raw);

    // Delayed strictly-older projected snapshot must not drop newer live turns.
    const newer = {
      ...projected,
      items: [...projected.items, { ...seqUser("u2", 30, 3000), turnId: "t2", turnInfo: info }],
    };
    const delayedOlder = {
      epoch: 2,
      view: "conversation" as const,
      more: true,
      items: [{ ...seqUser("u0", 1, 500), turnId: "t0", turnInfo: info }],
    };
    expect(applyTranscriptSnapshot(newer, delayedOlder)).toBe(newer);
  });
});
