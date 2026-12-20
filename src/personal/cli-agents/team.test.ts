// @vitest-environment happy-dom
// Collaboration UI behavior: SessionList hides failed collaborators while TeamPanel
// retains them with red failure reasons and peek/pin actions, and collaborator report/review
// cards render concise briefings instead of raw dumps.
import { act, createElement } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { CliSessionKey } from "../../../shared/cli-agents";
import { device, session } from "./fixtures";
import { groupSessions } from "./session-model";
import { indexTeams, parseTeamCard, parseTeamRun, type CliTeamRunView } from "./team";
import type { CliAttentionView } from "./attention";

vi.mock("../AgentDesktop", () => ({
  RichText: ({ value }: { value: string }) => createElement("p", null, value),
}));

import { SessionList } from "./SessionList";
import { TeamMessageCard } from "./TeamMessageCard";
import { TeamPanel } from "./TeamPanel";

let root: Root;
let container: HTMLDivElement;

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

const LEAD_KEY: CliSessionKey = "d1:claude:lead-1";
const FAIL_KEY: CliSessionKey = "d1:agy:worker-fail";
const OK_KEY: CliSessionKey = "d1:agy:worker-ok";
const REV_KEY: CliSessionKey = "d1:codex:worker-rev";

function sampleRun(status: CliTeamRunView["status"] = "active"): CliTeamRunView {
  return {
    id: "team_1",
    leadKey: LEAD_KEY,
    title: "测试协作模式",
    status,
    limit: 5,
    createdAt: 1000,
    updatedAt: 2000,
    workers: [
      {
        id: "w-fail-1",
        runId: "team_1",
        name: "agy-1",
        engine: "agy",
        sessionKey: null,
        cwd: "/repo",
        role: "实现",
        title: "实现贪吃蛇（启动失败）",
        permissions: "ask",
        status: "failed",
        createdAt: 1001,
        updatedAt: 1002,
      },
      {
        id: "w-fail-2",
        runId: "team_1",
        name: "agy-2",
        engine: "agy",
        sessionKey: FAIL_KEY,
        cwd: "/repo",
        role: "实现",
        title: "实现贪吃蛇（中途失败）",
        permissions: "full",
        status: "failed",
        createdAt: 1003,
        updatedAt: 1004,
      },
      {
        id: "w-ok",
        runId: "team_1",
        name: "agy-3",
        engine: "agy",
        sessionKey: OK_KEY,
        cwd: "/repo",
        role: "实现",
        title: "实现贪吃蛇",
        permissions: "full",
        status: "reported",
        createdAt: 1005,
        updatedAt: 1006,
      },
      {
        id: "w-rev",
        runId: "team_1",
        name: "codex-1",
        engine: "codex",
        sessionKey: REV_KEY,
        cwd: "/repo",
        role: "代码审查",
        title: "审查贪吃蛇",
        permissions: "readonly",
        status: "reported",
        findingsCount: 3,
        createdAt: 1007,
        updatedAt: 1008,
      },
    ],
  };
}

describe("collaboration failed-worker hiding and concise briefings", () => {
  it("keeps failed collaborators hidden and publishes each visible order only once", async () => {
    const lead = session({ deviceId: "d1", key: LEAD_KEY, nativeId: "lead-1", title: "主控", lastActivityAt: Date.now() });
    const worker = session({ deviceId: "d1", key: OK_KEY, engine: "agy", nativeId: "worker-ok", title: "工人",
      state: "running", lastActivityAt: Date.now() });
    const onVisibleOrder = vi.fn();
    const draw = async (paused: boolean, views: CliAttentionView[]) => {
      const failed = session({ deviceId: "d1", key: FAIL_KEY, engine: "agy", nativeId: "worker-fail", title: "失败协作者" });
      const rows = [lead, paused ? { ...worker, state: "idle" as const } : worker, failed];
      await act(async () => root.render(createElement(SessionList, {
        groups: groupSessions([device({ id: "d1" })], rows, true),
        selectedKey: null,
        teams: indexTeams([sampleRun(paused ? "paused" : "active")]),
        attention: { byKey: new Map(views.map(view => [view.key, view])), needsYou: views.length, unread: 0 },
        pending: paused ? undefined : new Map([[lead.key, 2]]),
        onSelect: vi.fn(), onVisibleOrder, onNew: vi.fn(), reloadSessions: async () => {},
      })));
    };
    localStorage.setItem("nexagent.timeSort", "0");
    const waiting: CliAttentionView = { key: lead.key, phase: "needs_you", counted: true, rank: 10, since: 200 };
    await draw(false, [waiting]);
    expect(container.querySelector(".cli-device .cli-waiting-tag")?.textContent).toBe("等你处理 2");
    expect(onVisibleOrder).toHaveBeenCalledWith([lead.key, worker.key]);
    await draw(true, []);
    expect(onVisibleOrder).toHaveBeenCalledTimes(1);
    await draw(true, [{ ...waiting, key: FAIL_KEY, phase: "error", rank: 0 }]);
    expect(container.textContent).not.toContain("失败协作者");
    expect(onVisibleOrder).toHaveBeenCalledTimes(1);
  });

  it("shows failed collaborators in TeamPanel (active and history) with red status and reason while hiding unused ones", async () => {
    const activeRun: CliTeamRunView = {
      ...sampleRun("active"),
      workers: [
        ...sampleRun("active").workers,
        {
          id: "w-fail-summary",
          runId: "team_1",
          name: "agy-4",
          engine: "agy",
          sessionKey: null,
          cwd: "/repo",
          role: "实现",
          title: "实现贪吃蛇（明确原因）",
          permissions: "full",
          status: "failed",
          summary: "工作树创建失败：分支已存在",
          createdAt: 1009,
          updatedAt: 1010,
        },
        {
          id: "w-unused",
          runId: "team_1",
          name: "agy-unused",
          engine: "agy",
          sessionKey: null,
          cwd: "/repo",
          role: "实现",
          title: "未实际启动的工人",
          permissions: "full",
          status: "stopped",
          unused: true,
          createdAt: 1011,
          updatedAt: 1012,
        },
      ],
    };
    const failedOnlyHistory: CliTeamRunView = {
      id: "team_old_fail",
      leadKey: LEAD_KEY,
      title: "全部失败的历史协作",
      status: "cancelled",
      limit: 5,
      createdAt: 500,
      updatedAt: 600,
      workers: [activeRun.workers[0]!],
    };

    await act(async () => {
      root.render(createElement(TeamPanel, {
        runs: [activeRun, failedOnlyHistory],
        selectedKey: LEAD_KEY,
        onOpenSession: vi.fn(),
        onPause: vi.fn(async () => {}),
        onResume: vi.fn(async () => {}),
        onCancel: vi.fn(async () => {}),
        onStopWorker: vi.fn(async () => {}),
      }));
    });

    const text = container.textContent ?? "";
    // 5 non-unused workers in activeRun + 1 failed worker in history run
    expect(container.querySelectorAll(".na-team-worker-item")).toHaveLength(6);
    expect(text).toContain("agy-1");
    expect(text).toContain("agy-2");
    expect(text).toContain("agy-3");
    expect(text).toContain("codex-1");
    expect(text).toContain("agy-4");
    expect(text).not.toContain("agy-unused");
    expect(text).toContain("全部失败的历史协作");

    const activeItems = container.querySelectorAll(".na-team-panel > .na-team-worker-list .na-team-worker-item");
    expect(activeItems).toHaveLength(5);
    // Start failure (no sessionKey, no summary) -> "启动失败"
    expect(activeItems[0]!.querySelector('.na-team-status[data-tone="failed"]')?.textContent).toBe("失败");
    expect(activeItems[0]!.querySelector(".na-team-worker-reason")?.textContent).toBe("启动失败");
    // Mid-run failure (with sessionKey, no summary) -> "已失败"
    expect(activeItems[1]!.querySelector('.na-team-status[data-tone="failed"]')?.textContent).toBe("失败");
    expect(activeItems[1]!.querySelector(".na-team-worker-reason")?.textContent).toBe("已失败");
    // Failure with explicit summary -> uses summary
    expect(activeItems[4]!.querySelector('.na-team-status[data-tone="failed"]')?.textContent).toBe("失败");
    expect(activeItems[4]!.querySelector(".na-team-worker-reason")?.textContent).toBe("工作树创建失败：分支已存在");
    // Non-failed worker has no failure reason
    expect(activeItems[2]!.querySelector(".na-team-worker-reason")).toBeNull();
  });

  it("opens trust questions, answers permissions on the worker key and retries failed workers without a session", async () => {
    const run = sampleRun();
    run.workers[2]!.status = "waiting";
    run.workers[2]!.stats = { elapsedMs: 720_000, tokens: 38_000, changes: { files: 5, added: 120, removed: 30 } };
    run.workers[2]!.pendingRequest = { id: "p1", kind: "permission", tool: "Bash", summary: "读取项目文件" };
    run.workers[3]!.status = "waiting";
    run.workers[3]!.pendingRequest = { id: "q1", kind: "question", tool: "TerminalPrompt", summary: "Trust?", trust: true };
    const onOpenSession = vi.fn();
    const onAnswer = vi.fn(async () => {});
    const onRetryWorker = vi.fn(async () => {});
    await act(async () => {
      root.render(createElement(TeamPanel, {
        runs: [parseTeamRun(run)!], selectedKey: LEAD_KEY, onOpenSession, onAnswer, onRetryWorker,
        permissionDetail: (key, id) => key === OK_KEY && id === "p1" ? "cat README.md" : undefined,
        onPause: vi.fn(), onResume: vi.fn(), onCancel: vi.fn(), onStopWorker: vi.fn(),
      }));
    });
    const rows = container.querySelectorAll(".na-team-worker-item");
    const button = (index: number, label: string) => Array.from(rows[index]!.querySelectorAll("button")).find((el) => el.textContent === label);
    expect(rows[3]?.textContent).toContain("等你确认目录信任");
    expect(button(3, "允许")).toBeUndefined();
    await act(async () => button(3, "去处理")!.click());
    expect(onOpenSession).toHaveBeenCalledWith(REV_KEY);
    expect(rows[2]?.textContent).toContain("读取项目文件");
    expect(rows[2]?.textContent).toContain("用时 12 分 · 38K token · 未提交 5 文件 +120/-30");
    expect(rows[3]?.textContent).not.toContain("用时");
    expect(rows[2]?.querySelector("details")?.textContent).toContain("cat README.md");
    await act(async () => button(2, "允许")!.click());
    expect(onAnswer).toHaveBeenCalledWith(OK_KEY, "p1", "allow");
    await act(async () => button(2, "拒绝")!.click());
    expect(onAnswer).toHaveBeenCalledWith(OK_KEY, "p1", "deny");
    expect(button(0, "换引擎重试")).toBeDefined();
    await act(async () => button(0, "重试")!.click());
    expect(onRetryWorker).toHaveBeenCalledWith(run.id, "agy-1", undefined);
  });

  it("renders peek and pin buttons on TeamPanel workers only when worker has a session", async () => {
    const onOpenSession = vi.fn();
    const onPeek = vi.fn();
    const onPin = vi.fn();
    await act(async () => {
      root.render(createElement(TeamPanel, {
        runs: [sampleRun("active")],
        selectedKey: LEAD_KEY,
        onOpenSession,
        onPause: vi.fn(async () => {}),
        onResume: vi.fn(async () => {}),
        onCancel: vi.fn(async () => {}),
        onStopWorker: vi.fn(async () => {}),
        onPeek,
        onPin,
      }));
    });

    const items = container.querySelectorAll(".na-team-worker-item");
    expect(items).toHaveLength(4);
    // w-fail-1 has sessionKey: null -> no peek or pin buttons
    expect(items[0]!.querySelector('[aria-label="速览"]')).toBeNull();
    expect(items[0]!.querySelector('[aria-label="在右侧打开"]')).toBeNull();
    // w-fail-2 has FAIL_KEY -> has peek & pin buttons
    const failPeek = items[1]!.querySelector<HTMLButtonElement>('[aria-label="速览"]')!;
    const failPin = items[1]!.querySelector<HTMLButtonElement>('[aria-label="在右侧打开"]')!;
    expect(failPeek).not.toBeNull();
    expect(failPin).not.toBeNull();

    await act(async () => { failPeek.click(); });
    expect(onPeek).toHaveBeenCalledWith(FAIL_KEY, failPeek);
    await act(async () => { failPin.click(); });
    expect(onPin).toHaveBeenCalledWith(FAIL_KEY);
    expect(onOpenSession).not.toHaveBeenCalled();

    // w-ok has OK_KEY
    const okPin = items[2]!.querySelector<HTMLButtonElement>('[aria-label="在右侧打开"]')!;
    await act(async () => { okPin.click(); });
    expect(onPin).toHaveBeenLastCalledWith(OK_KEY);

    // History run workers also expose peek/pin when sessionKey exists
    const historyRun: CliTeamRunView = { ...sampleRun("finished"), id: "team_hist" };
    await act(async () => {
      root.render(createElement(TeamPanel, {
        runs: [historyRun],
        selectedKey: LEAD_KEY,
        onOpenSession,
        onPause: vi.fn(async () => {}),
        onResume: vi.fn(async () => {}),
        onCancel: vi.fn(async () => {}),
        onStopWorker: vi.fn(async () => {}),
        onPeek,
        onPin,
      }));
    });
    const histItems = container.querySelectorAll(".na-team-history-run .na-team-worker-item");
    expect(histItems).toHaveLength(4);
    expect(histItems[0]!.querySelector('[aria-label="速览"]')).toBeNull();
    const revPeek = histItems[3]!.querySelector<HTMLButtonElement>('[aria-label="速览"]')!;
    await act(async () => { revPeek.click(); });
    expect(onPeek).toHaveBeenLastCalledWith(REV_KEY, revPeek);
  });

  it("renders historical collaborations collapsed by default in TeamPanel", async () => {
    const finishedRun: CliTeamRunView = {
      ...sampleRun("finished"),
      summary: "交付完成摘要",
    };

    await act(async () => {
      root.render(createElement(TeamPanel, {
        runs: [finishedRun],
        selectedKey: LEAD_KEY,
        onOpenSession: vi.fn(),
        onPause: vi.fn(async () => {}),
        onResume: vi.fn(async () => {}),
        onCancel: vi.fn(async () => {}),
        onStopWorker: vi.fn(async () => {}),
      }));
    });

    const details = container.querySelector("details.na-team-history-run") as HTMLDetailsElement | null;
    expect(details).not.toBeNull();
    expect(details?.open).toBe(false);
    expect(details?.querySelector("summary")?.textContent).toContain("测试协作模式");
    expect(details?.querySelector("summary")?.textContent).toContain("4 人");
  });

  it("hides failed collaborator sessions from SessionList", async () => {
    const now = Date.now();
    const sessions = [
      session({ key: LEAD_KEY, engine: "claude", nativeId: "lead-1", title: "主控会话", lastActivityAt: now }),
      session({ key: FAIL_KEY, engine: "agy", nativeId: "worker-fail", title: "失败协作者", lastActivityAt: now - 1000 }),
      session({ key: OK_KEY, engine: "agy", nativeId: "worker-ok", title: "实现贪吃蛇", lastActivityAt: now - 500 }),
    ];
    const teams = indexTeams([sampleRun("active")]);

    await act(async () => {
      root.render(createElement(SessionList, {
        groups: groupSessions([device()], sessions, true),
        selectedKey: LEAD_KEY,
        teams,
        onSelect: vi.fn(),
        onNew: vi.fn(),
        reloadSessions: async () => {},
      }));
    });

    const text = container.textContent ?? "";
    expect(text).toContain("主控会话");
    expect(text).toContain("实现贪吃蛇");
    expect(text).not.toContain("失败协作者");
  });

  it("parses and renders review and implementer reports as concise briefings without raw protocol headers or essays", async () => {
    const rawReview = [
      `<!-- nexagent-team:${JSON.stringify({
        kind: "review",
        heading: "codex-1 · 代码审查",
        subtitle: "审查果园贪吃蛇",
        actorEngine: "codex",
        sourceSessionKey: REV_KEY,
        outcome: "succeeded",
      })} -->`,
      "[NexAgent team] From codex-1 · report · 审查果园贪吃蛇",
      "",
      "果园贪吃蛇独立代码审查",
      "交付结论：建议修复两项 P2 输入缺陷后再交付。另有一项 P3 可一并修复。",
      "",
      "1. [P2] 一次触摸可能重复入队，改变蛇的走位。长段落细节...",
      "2. [P2] 长按空格会反复暂停和恢复。长段落细节...",
      "3. [P3] 鼠标移出十字键再松开，会吞掉第一次后续键盘激活。",
      "",
      "验证范围",
      "• 静态检查内联 HTML、CSS 和 JavaScript",
      "",
      "如需跟进请运行 `nex send codex-1 --file <说明>`，全部完成后运行 `nex done --file <摘要>`。",
    ].join("\n");

    const card = parseTeamCard(rawReview);
    expect(card).not.toBeNull();
    expect(card!.findingCounts).toEqual([
      { severity: "p2", label: "P2", count: 2 },
      { severity: "p3", label: "P3", count: 1 },
    ]);
    expect(card!.brief).toContain("建议修复两项 P2 输入缺陷后再交付");
    expect(card!.brief).not.toContain("[NexAgent team]");
    expect(card!.brief).not.toContain("验证范围");
    expect(card!.brief).not.toContain("如需跟进");

    const onSelect = vi.fn();
    await act(async () => {
      root.render(createElement(TeamMessageCard, { card: card!, onSelectSession: onSelect }));
    });

    const rendered = container.textContent ?? "";
    expect(rendered).toContain("发现 3 个问题");
    expect(rendered).toContain("2 个 P2");
    expect(rendered).toContain("1 个 P3");
    expect(rendered).toContain("建议修复两项 P2 输入缺陷后再交付");
    expect(rendered).not.toContain("[NexAgent team]");
    expect(rendered).not.toContain("验证范围");
    expect(rendered).not.toContain("长段落细节");

    const jumpBtn = container.querySelector<HTMLButtonElement>(".na-team-card-jump");
    expect(jumpBtn).not.toBeNull();
    await act(async () => { jumpBtn!.click(); });
    expect(onSelect).toHaveBeenCalledWith(REV_KEY);

    // Implementer report with explicit brief & file list renders concise summary + capped files.
    const rawImpl = [
      `<!-- nexagent-team:${JSON.stringify({
        kind: "report",
        heading: "agy-3 · 实现",
        subtitle: "实现贪吃蛇",
        actorEngine: "agy",
        sourceSessionKey: OK_KEY,
        outcome: "succeeded",
        brief: "- 修复触摸方向重复入队\n- 修复长按空格反复暂停",
        files: ["a.ts", "b.ts", "c.ts", "d.ts", "e.ts"],
      })} -->`,
      "[NexAgent team] From agy-3 · report · 实现贪吃蛇",
      "",
      "完整详细修改说明不应直接铺满主会话卡片。",
    ].join("\n");

    const implCard = parseTeamCard(rawImpl);
    expect(implCard).not.toBeNull();
    expect(implCard!.brief).toContain("修复触摸方向重复入队");

    await act(async () => {
      root.render(createElement(TeamMessageCard, { card: implCard!, onSelectSession: onSelect }));
    });

    const implRendered = container.textContent ?? "";
    expect(implRendered).toContain("修复触摸方向重复入队");
    expect(implRendered).toContain("+1 个文件");
    expect(implRendered).not.toContain("完整详细修改说明");
  });
});
