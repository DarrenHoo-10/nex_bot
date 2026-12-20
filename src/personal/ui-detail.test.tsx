// @vitest-environment happy-dom
import { act, createElement } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { LiveTurnPlan, SettledTurnPlan, turnPlanTitle } from "./cli-agents/TurnPlan";
import type { ConversationTurn } from "./cli-agents/transcript";
import { MePage } from "./components/MePage";
import { NexBotPlan } from "./components/NexBotPlan";
import type { NexBotPlanView } from "./api";

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  container = document.createElement("div");
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.unstubAllGlobals();
});

describe("plan card titles (U4)", () => {
  const longTitle = "重构移动端输入框占位、计划卡省略号、审批弹窗遮罩与登录弹窗焦点环的一整套交互体验升级方案";

  it("keeps the full title text for both Bot and Agent plan cards", async () => {
    const botPlan: NexBotPlanView = {
      callId: "c1",
      taskId: "t1",
      botId: "bot-1",
      title: longTitle,
      status: "running",
      startedAt: Date.now() - 2_000,
      steps: [{ title: "第一步", state: "running" }],
    };
    const endedBotPlan: NexBotPlanView = {
      ...botPlan,
      callId: "c2",
      status: "done",
      endedAt: Date.now(),
      steps: [{ title: "第一步", state: "done" }],
    };
    const turn: ConversationTurn = {
      id: "turn-1",
      info: { state: "running", startedAt: Date.now() - 1_000, hasDetails: false, revision: "1" },
      blocks: [{ kind: "user", id: "u1", item: { kind: "user", id: "u1", ts: 1, text: `${longTitle}\n第二行说明` } }],
    };
    const agentTitle = turnPlanTitle(turn, "本轮任务");
    expect(agentTitle).toBe(longTitle);

    const cliPlan = { steps: [{ title: "检查样式", state: "running" as const }], agents: [], jobs: [] };

    await act(async () => {
      root.render(createElement("div", null,
        createElement(NexBotPlan, { plan: botPlan, onError: vi.fn() }),
        createElement(NexBotPlan, { plan: endedBotPlan, onError: vi.fn() }),
        createElement(LiveTurnPlan, { plan: cliPlan, title: agentTitle, startedAt: Date.now(), mark: null }),
        createElement(SettledTurnPlan, { plan: cliPlan, title: agentTitle, info: { state: "ended", startedAt: 1, endedAt: 2_000, hasDetails: false, revision: "1" }, mark: null }),
      ));
    });

    const headings = [...container.querySelectorAll<HTMLElement>(".plan-head > strong")];
    expect(headings).toHaveLength(3);
    for (const heading of headings) {
      expect(heading.textContent).toBe(longTitle);
    }

    const summary = container.querySelector<HTMLElement>(".plan-summary-text")!;
    expect(summary.textContent).toBe(longTitle);
    expect(summary.getAttribute("title")).toBeNull();
  });
});

describe("logout copy unification (U8)", () => {
  it("uses 退出登录 in the mobile Me page", async () => {
    await act(async () => {
      root.render(createElement(MePage, {
        userName: "测试用户",
        connected: true,
        theme: "system",
        onSettings: vi.fn(),
        onTheme: vi.fn(),
        onLogout: vi.fn(),
      }));
    });
    const dangerButton = container.querySelector<HTMLButtonElement>(".me-menu-danger")!;
    expect(dangerButton.textContent).toBe("退出登录");
    expect(container.textContent).not.toContain("退出当前账号");
  });
});
