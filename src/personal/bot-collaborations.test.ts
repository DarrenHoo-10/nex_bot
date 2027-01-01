import { describe, expect, it } from "vitest";
import type { BotCollaboration, BotCollaborationMember, BotCollaborationStep } from "../../shared/bot-collaboration";
import type { CliRequestView, CliSessionKey } from "../../shared/cli-agents";
import {
  activeMemberName,
  answerCollaboration,
  buildRelayView,
  collaborationOpen,
  collaborationOutcomeParts,
  collaborationState,
  collaborationStatusLine,
  openCollaborations,
  currentStep,
  decisionConflictMessage,
  elapsed,
  formatCollaborationDuration,
  handoffStartingText,
  memberState,
  requestChoices,
  requestDetail,
  requestTitle,
  shouldShowRelay,
} from "./bot-collaborations";

const ask = (header: string, question: string, options: string[]) => ({
  id: "r", key: "d:claude:s", kind: "question", tool: "TerminalPrompt", summary: "", createdAt: 1, expiresAt: 2,
  questions: [{ header, question, options: options.map((label) => ({ label })), multiSelect: false }],
}) as unknown as CliRequestView;

const member = (overrides: Partial<BotCollaborationMember> = {}): BotCollaborationMember => ({
  name: "lead",
  lead: true,
  engine: "agy",
  role: "实现",
  sessionKey: "dev:agy:s1" as CliSessionKey,
  status: "running",
  activity: "正在实现接口限流",
  round: 1,
  ...overrides,
});

const step = (id: string, overrides: Partial<BotCollaborationStep> = {}): BotCollaborationStep => ({
  id,
  member: "lead",
  engine: "agy",
  kind: "work",
  state: "done",
  label: `步骤 ${id}`,
  startedAt: 1000,
  endedAt: 2000,
  ...overrides,
});

const collab = (overrides: Partial<BotCollaboration> = {}): BotCollaboration => ({
  id: "c1",
  botId: "bot-work",
  title: "登录接口限流",
  status: "running",
  lead: { type: "session", sessionKey: "dev:agy:s1" as CliSessionKey },
  members: [
    member({ name: "agy-1", lead: false, engine: "agy", status: "reported", activity: "改好了" }),
    member({ name: "codex-1", lead: false, engine: "codex", role: "审查", sessionKey: "dev:codex:s2" as CliSessionKey, status: "running", activity: "在重跑切换测试", round: 2, findings: 0 }),
  ],
  requests: [],
  question: null,
  changes: null,
  createdAt: 1_000,
  endedAt: null,
  ...overrides,
});

describe("answering in the card", () => {
  it("keeps session messages out of Bot collaboration decisions", async () => {
    const request: CliRequestView = {
      id: "r", key: "d:claude:s", kind: "permission", tool: "nexbot:message:confirm",
      summary: "发给乙", detail: "甲 → 乙\n你好", createdAt: 1, expiresAt: 2,
    };
    expect(requestChoices(request)).toBeUndefined();
    await expect(answerCollaboration(request, "allow")).rejects.toThrow("请打开来源会话确认发送");
  });

  it("never fills the button that backs out of a folder dialog", () => {
    const claude = ask("目录信任", "Trust this folder?\n/private/tmp/repo\nFiles here can run code without asking.", ["No, exit", "Yes, I trust this folder"]);
    expect(requestTitle(claude)).toBe("信任这个文件夹吗？");
    expect(requestDetail(claude)).toBe("/private/tmp/repo");
    expect(requestChoices(claude)?.map((choice) => [choice.label, choice.primary])).toEqual([["不信任", false], ["信任", true]]);
    expect(requestChoices(claude)?.[1].answers).toEqual({ [claude.questions![0].question]: "Yes, I trust this folder" });
    const codex = ask("目录信任", "Trust this folder?", ["Trust and continue", "Back to Agent Command Center"]);
    expect(requestChoices(codex)?.map((choice) => [choice.label, choice.primary])).toEqual([["信任", true], ["不信任", false]]);
  });
  it("keeps an Agent's own options as they are", () => {
    const own = ask("", "超限返回 429 还是排队？", ["直接返回 429", "短时排队"]);
    expect(requestTitle(own)).toBe("超限返回 429 还是排队？");
    expect(requestDetail(own)).toBeUndefined();
    expect(requestChoices(own)?.map((choice) => choice.primary)).toEqual([true, false]);
  });
});

describe("relay bar helpers", () => {
  it("shows relay whenever Core supplies steps (including 1 step) and falls back only when absent or empty", () => {
    expect(shouldShowRelay({ steps: undefined })).toBe(false);
    expect(shouldShowRelay({ steps: [] })).toBe(false);
    expect(shouldShowRelay({ steps: [step("1")] })).toBe(true);
    expect(shouldShowRelay({ steps: [step("1"), step("2")] })).toBe(true);
  });

  it("folds running relay to last 4 steps and expands all on demand", () => {
    const members = [
      member({ name: "m1", sessionKey: "dev:agy:1" as CliSessionKey }),
      member({ name: "m2", sessionKey: null }),
    ];
    const steps = Array.from({ length: 12 }, (_, idx) =>
      step(`s${idx + 1}`, {
        member: idx === 10 ? "m2" : "m1",
        parallel: idx === 9,
        state: idx === 11 ? "active" : "done",
      }),
    );

    const folded = buildRelayView(steps, members, { ended: false, expanded: false });
    expect(folded.hiddenCount).toBe(8);
    expect(folded.visible.map((v) => v.step.id)).toEqual(["s9", "s10", "s11", "s12"]);
    expect(folded.visible.map((v) => v.showArrowBefore)).toEqual([true, false, true, true]);
    expect(folded.visible.map((v) => v.clickable)).toEqual([true, true, false, true]);

    const expanded = buildRelayView(steps, members, { ended: false, expanded: true });
    expect(expanded.hiddenCount).toBe(0);
    expect(expanded.visible).toHaveLength(12);
    expect(expanded.visible[0].showArrowBefore).toBe(false);
    expect(expanded.visible[9].showArrowBefore).toBe(false);
  });

  it("folds ended relay to last 1 step", () => {
    const members = [member({ name: "m1" })];
    const steps = Array.from({ length: 6 }, (_, idx) => step(`s${idx + 1}`, { member: "m1" }));
    const ended = buildRelayView(steps, members, { ended: true, expanded: false });
    expect(ended.hiddenCount).toBe(5);
    expect(ended.visible.map((v) => v.step.id)).toEqual(["s6"]);
    expect(ended.visible[0].showArrowBefore).toBe(true);
  });
});

describe("duration and status line helpers", () => {
  it("formats duration in human words instead of mm:ss", () => {
    expect(formatCollaborationDuration(0, false)).toBe("刚开始");
    expect(formatCollaborationDuration(45_000, false)).toBe("刚开始");
    expect(formatCollaborationDuration(45_000, true)).toBe("不到 1 分钟");
    expect(formatCollaborationDuration(18 * 60_000, false)).toBe("18 分钟");
    expect(formatCollaborationDuration(60 * 60_000, false)).toBe("1 小时");
    expect(formatCollaborationDuration(80 * 60_000, true)).toBe("1 小时 20 分");
    expect(elapsed(18 * 60_000)).toBe("18 分钟");
  });

  it("builds one-line status prioritizing real activity over fixed review round text", () => {
    expect(collaborationStatusLine(collab({ next: "AGY 补压测" }))).toBe("Codex 在重跑切换测试 · 接下来 AGY 补压测");
    expect(collaborationStatusLine(collab())).toBe("Codex 在重跑切换测试");
    expect(collaborationStatusLine(collab({ status: "needs_user", question: "先放行吗？" }))).toBeNull();
    expect(collaborationStatusLine(collab({ status: "needs_user", question: "先放行吗？", answer: { text: "先放行", at: 2000, pending: true } }))).toBeNull();
    expect(collaborationStatusLine(collab({ status: "accepted", endedAt: 5000 }))).toBeNull();

    // Reviewing gate member uses real activity, or falls back to 进行中 when empty or identical to title.
    const reviewing = collab({
      title: "登录接口限流",
      members: [
        member({ name: "lead", engine: "claude", role: "把关", status: "running", activity: "盯进度" }),
        member({ name: "codex-1", lead: false, engine: "codex", role: "审查", phase: "reviewing", reviewRound: 2, status: "running", activity: "在重跑切换那段测试" }),
      ],
    });
    expect(currentStep(reviewing)).toBe("Codex 在重跑切换那段测试");
    expect(currentStep(collab({
      ...reviewing,
      members: [reviewing.members[0], { ...reviewing.members[1], activity: "登录接口限流" }],
    }))).toBe("Codex 进行中");
    expect(currentStep(collab({
      ...reviewing,
      members: [reviewing.members[0], { ...reviewing.members[1], activity: "" }],
    }))).toBe("Codex 进行中");
    // Adjudication lines stay unchanged.
    expect(currentStep(collab({
      ...reviewing,
      members: [reviewing.members[0], { ...reviewing.members[1], phase: "needs_decision", reviewIssues: [{ severity: "P1", issue: "竞态" }] }],
    }))).toBe("Claude 裁决剩下的问题");
    expect(currentStep(collab({
      ...reviewing,
      members: [reviewing.members[0], { ...reviewing.members[1], phase: "needs_decision", reviewIssues: [] }],
    }))).toBe("Claude 决定怎么审");
    // Single-member running falls back to 进行中 when activity matches title.
    expect(currentStep(collab({
      title: "修登录超时",
      members: [member({ name: "lead", engine: "claude", status: "running", activity: "修登录超时" })],
    }))).toBe("Claude 进行中");
  });

  it("maps collaboration states including answer.pending on running status and failure", () => {
    expect(collaborationState(collab({ status: "needs_user", question: "怎么办" }))).toEqual({ label: "等你定", tone: "wait" });
    expect(collaborationState(collab({ status: "needs_user", question: "怎么办", answer: { text: "先放行", at: 2000, pending: true } }))).toEqual({ label: "继续做", tone: "run" });
    expect(collaborationState(collab({ status: "running", answer: { text: "先放行", at: 2000, pending: true } }))).toEqual({ label: "继续做", tone: "run" });
    expect(collaborationState(collab({ status: "needs_user", question: "怎么办", answer: { text: "先放行", at: 2000, pending: false } }))).toEqual({ label: "等你定", tone: "wait" });
    expect(collaborationState(collab({ status: "accepted", endedAt: 5000 }))).toEqual({ label: "已完成", tone: "done" });
    expect(collaborationState(collab({ status: "failed", endedAt: 5000 }))).toEqual({ label: "失败", tone: "fail" });
    expect(collaborationState(collab({ status: "cancelled", endedAt: 5000 }))).toEqual({ label: "已取消", tone: "idle" });
    expect(memberState(member({ status: "waiting" }), false)).toEqual({ label: "等你定", tone: "wait" });
    expect(memberState(member({ status: "running" }), true)).toEqual({ label: "等你定", tone: "wait" });
  });

  it("treats returned turns as history even if a legacy response has no end time", () => {
    const returned = [
      collab({ status: "completed" }),
      collab({ status: "failed" }),
      collab({ status: "cancelled", steps: [step("1", { state: "failed" })] }),
      collab({ status: "accepted", resultReason: "error" }),
      collab({ status: "reviewing" }),
      collab({ status: "reviewing", members: [member({ status: "failed" })] }),
      collab({ status: "reviewing", members: [member({ status: "stopped" })] }),
      collab({ status: "reviewing", resultReason: "interrupted", members: [member({ status: "failed" })] }),
      collab({ status: "reviewing", steps: [step("1", { state: "failed" })] }),
    ];
    expect(returned.map(currentStep)).toEqual(["已完成", "失败", "已取消", "已完成", "已完成", "失败", "已取消", "已取消", "失败"]);
    expect(returned.some(collaborationOpen)).toBe(false);
    expect(returned.every(item => collaborationStatusLine(item) === null)).toBe(true);
    const internalReview = collab({ members: [member({ phase: "reviewing", reviewRound: 2 })] });
    expect(openCollaborations([...returned, internalReview])).toEqual([internalReview]);
    expect(collaborationState(internalReview)).toEqual({ label: "复查中", tone: "run" });
  });

  it("summarizes outcomes and prioritizes pending work in the selected chat", () => {
    const done = collab({
      status: "accepted",
      endedAt: 5000,
      changes: { files: 6, additions: 184, deletions: 32 },
      members: [member({ name: "codex-1", engine: "codex", round: 3, findings: 0 })],
    });
    expect(collaborationOutcomeParts(done)).toEqual({
      facts: ["6 个文件", "审了 3 轮"],
      additions: 184,
      deletions: 32,
      hasDiff: true,
      hasAny: true,
    });

    const a = collab({ id: "a", botId: "b1", createdAt: 100 });
    const b = collab({ id: "b", botId: "b1", status: "needs_user", question: "选哪个", createdAt: 50 });
    const g = collab({ id: "g", botId: "b1", group: { id: "g1", messageId: "m1" }, createdAt: 200 });
    expect(openCollaborations([a, b, g, done], "b1").map((item) => item.id)).toEqual(["b", "a"]);
    expect(activeMemberName(collab())).toBe("codex-1");
  });

  it("preserves specific server 409 decision wording and falls back when absent", () => {
    expect(decisionConflictMessage(Object.assign(new Error("问题已经更新，请看最新的"), { status: 409 }))).toBe("问题已经更新，请看最新的");
    expect(decisionConflictMessage(Object.assign(new Error("这段对话已经结束，请直接在对话里回复"), { status: 409 }))).toBe("这段对话已经结束，请直接在对话里回复");
    expect(decisionConflictMessage(Object.assign(new Error("请求失败，请稍后重试"), { status: 409 }))).toBe("已经答过了");
    expect(decisionConflictMessage(Object.assign(new Error(""), { status: 409 }))).toBe("已经答过了");
  });

  it("formats handoff starting text from activity or falls back to previous engine / launching", () => {
    const prevAgy = member({ name: "agy-1", lead: false, engine: "agy", status: "stopped", handedTo: "codex-2" });
    const taking = (overrides: Partial<BotCollaborationMember>) =>
      member({ name: "codex-2", lead: false, engine: "codex", status: "starting", takenFrom: "agy-1", ...overrides });

    // Core provided concrete activity
    expect(handoffStartingText(taking({ activity: "正在启动" }), [prevAgy], "登录接口限流")).toBe("正在启动");
    expect(handoffStartingText(taking({ activity: "等 AGY 停下后开始" }), [prevAgy], "登录接口限流")).toBe("等 AGY 停下后开始");

    // Placeholder / empty / title-duplicate activity falls back to previous member's engine
    expect(handoffStartingText(taking({ activity: "接手中" }), [prevAgy], "登录接口限流")).toBe("等 AGY 停下后开始");
    expect(handoffStartingText(taking({ activity: "" }), [prevAgy], "登录接口限流")).toBe("等 AGY 停下后开始");
    expect(handoffStartingText(taking({ activity: "登录接口限流" }), [prevAgy], "登录接口限流")).toBe("等 AGY 停下后开始");

    // Previous worker not found in members falls back to launching
    expect(handoffStartingText(taking({ activity: "接手中" }), [], "登录接口限流")).toBe("正在启动");
  });
});
