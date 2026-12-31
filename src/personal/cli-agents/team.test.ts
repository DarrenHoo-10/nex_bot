// @vitest-environment happy-dom
// Collaboration UI behavior: SessionList hides failed collaborators while TeamPanel
// retains them with red failure reasons and peek/pin actions, and collaborator report/review
// cards render concise briefings instead of raw dumps.
import { act, createElement } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { CliEngine, CliFeature, CliModelCatalog, CliSessionKey } from "../../../shared/cli-agents";
import { device, session, userItem } from "./fixtures";
import { groupSessions } from "./session-model";
import { CliStream } from "./stream";
import {
  DEFAULT_TEAM_SETTINGS,
  activeWorkingWorkers,
  createTeamCardResolver,
  createTeamDispatchCursor,
  indexTeams,
  parseTeamCard,
  parseTeamRun,
  remoteWorkerDeviceLabel,
  resolveWorkerRetryOptions,
  resolveWorkerRetryTarget,
  teamDispatchCard,
  teamDispatchCutoffForBlock,
  teamSessionTitle,
  workerDeviceId,
  type CliTeamRunView,
  type CliTeamSettings,
  type CliTeamWorkerView,
} from "./team";
import type { CliAttentionView } from "./attention";

const fetchTeamSettings = vi.hoisted(() => vi.fn<() => Promise<CliTeamSettings>>());
const fetchItems = vi.hoisted(() => vi.fn<typeof import("./api").fetchItems>());
const fetchModels = vi.hoisted(() => vi.fn<(deviceId: string, engine: string, accountId?: string) => Promise<CliModelCatalog>>());
vi.mock("./api", async (original) => ({ ...(await original<typeof import("./api")>()), fetchTeamSettings, fetchModels, fetchItems }));
vi.mock("../AgentDesktop", () => ({
  RichText: ({ value }: { value: string }) => createElement("p", null, value),
}));

import { SessionList } from "./SessionList";
import { TeamMessageCard } from "./TeamMessageCard";
import { TeamPanel } from "./TeamPanel";
import { TranscriptView } from "./TranscriptView";

let root: Root;
let container: HTMLDivElement;

beforeEach(() => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  fetchTeamSettings.mockReset();
  fetchTeamSettings.mockResolvedValue({ ...DEFAULT_TEAM_SETTINGS });
  fetchModels.mockReset();
  fetchModels.mockResolvedValue({ models: [] });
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

describe("collaboration ownership across runs", () => {
  const previous: CliTeamRunView = {
    ...sampleRun("finished"), id: "old", title: "首场协作", finishedAt: 900,
    workers: [{ ...sampleRun().workers[2]!, runId: "old", id: "first", title: "第一项", summary: "首场简报" }],
  };
  const current: CliTeamRunView = {
    ...sampleRun(), title: "第二场协作",
    workers: [{ ...sampleRun().workers[2]!, status: "running", title: "第二项" }],
  };

  it.each(["active", "paused"] as const)("uses the %s binding in either order and deduplicates native keys", status => {
    const live = { ...current, status };
    for (const runs of [[previous, live], [live, previous]]) {
      const teams = indexTeams(runs);
      expect(teams.workerBySession.get(OK_KEY)).toMatchObject({ run: live, isActiveRun: true, worker: { title: "第二项" } });
      expect(teams.workerKeysByLead.get(LEAD_KEY)).toEqual([OK_KEY]);
      expect(teams.historyByLead.get(LEAD_KEY)).toEqual([previous]);
      expect(teamSessionTitle(teams, OK_KEY, "第一项")).toBe("第二项");
      expect(teamSessionTitle(teams, OK_KEY, "我的命名")).toBe("我的命名");
      expect(activeWorkingWorkers(teams.activeRunByLead.get(LEAD_KEY), new Map())).toEqual({ working: 1, waiting: 0 });
    }
  });

  it("keeps only the latest snapshot for each run and each member and rejects cross-run rows", () => {
    const worker = current.workers[0]!;
    const update = { ...current, updatedAt: current.updatedAt + 1, workers: [
      ...previous.workers, worker, { ...worker, status: "waiting" as const, updatedAt: worker.updatedAt + 1 },
    ] };
    const teams = indexTeams([update, previous, previous, current]);
    expect(teams.activeRunByLead.get(LEAD_KEY)?.workers).toHaveLength(1);
    expect(teams.historyByLead.get(LEAD_KEY)).toHaveLength(1);
    expect(activeWorkingWorkers(teams.activeRunByLead.get(LEAD_KEY), new Map())).toEqual({ working: 0, waiting: 1 });
  });

  it("does not let a late update reclaim a session before the old close event arrives", () => {
    const late = { ...previous, status: "active" as const, createdAt: 100, updatedAt: 9000, finishedAt: undefined };
    const teams = indexTeams([late, current]);
    expect(teams.workerBySession.get(OK_KEY)?.run.id).toBe(current.id);
    expect(teams.activeRunByLead.get(LEAD_KEY)?.id).toBe(current.id);
    expect(teams.workerKeysByLead.get(LEAD_KEY)).toEqual([OK_KEY]);
  });

  it("folds every finished run and never counts later native activity as work on a delivery", () => {
    const sessions = new Map([[OK_KEY, session({ key: OK_KEY, state: "running" })]]);
    const done = { ...current, status: "finished" as const, finishedAt: 2100 };
    const teams = indexTeams([done, previous]);
    expect(teams.workerBySession.get(OK_KEY)).toMatchObject({ run: done, isActiveRun: false, inPrimaryGroup: false });
    expect(teams.historyByLead.get(LEAD_KEY)).toEqual([done, previous]);
    expect(teams.workerKeysByLead.get(LEAD_KEY)).toEqual([OK_KEY]);
    expect(activeWorkingWorkers(teams.activeRunByLead.get(LEAD_KEY), sessions)).toEqual({ working: 0, waiting: 0 });
    expect(activeWorkingWorkers(sampleRun(), sessions)).toEqual({ working: 0, waiting: 0 });
  });

  it("keeps nine prior deliveries separate from six participants, including a sessionless start", () => {
    const old: CliTeamRunView = {
      ...previous,
      workers: Array.from({ length: 9 }, (_, i) => ({
        ...previous.workers[0]!, id: `old-${i}`, sessionKey: `d1:agy:work-${i}` as CliSessionKey,
        name: `agy-${i}`, summary: `交付 ${i}`,
      })),
    };
    const next: CliTeamRunView = {
      ...current,
      workers: old.workers.slice(0, 6).map((worker, i) => ({
        ...worker, id: `new-${i}`, runId: current.id, sessionKey: i === 0 ? null : worker.sessionKey,
        status: i === 0 ? "starting" : i === 1 ? "waiting" : "reported",
      })),
    };
    const teams = indexTeams([old, next]);
    const active = teams.activeRunByLead.get(LEAD_KEY);
    expect(active?.workers).toHaveLength(6);
    expect(activeWorkingWorkers(active, new Map())).toEqual({ working: 1, waiting: 1 });
    expect(teams.historyByLead.get(LEAD_KEY)?.[0]?.workers).toHaveLength(9);
    expect(teams.workerKeysByLead.get(LEAD_KEY)).toHaveLength(9);
  });

  it("keeps reused dispatches in their own turns and links only the current assignment", async () => {
    vi.stubGlobal("ResizeObserver", class { observe() {} disconnect() {} unobserve() {} });
    fetchItems.mockResolvedValueOnce({
      more: false,
      translationEnabled: false,
      items: [
        userItem("u1", 100, "第一次派发"),
        { id: "a1", kind: "assistant", ts: 800, text: "第一次结论", replyPhase: "final" },
        { id: "end", kind: "turn", phase: "ended", ts: 900 },
        userItem("u2", 1000, "第二次派发"),
        { id: "a2", kind: "assistant", ts: 1200, text: "第二次结论", replyPhase: "final" },
      ],
    });
    // Same worker id, short name and native key. The old dispatch lands at turn end,
    // the new one shares the exact timestamp of its prompt.
    const old = { ...previous, createdAt: 100, workers: [{ ...previous.workers[0]!, id: "w-ok", createdAt: 900 }] };
    const live = { ...current, workers: [{ ...current.workers[0]!, createdAt: 1000 }] };
    const onSelectSession = vi.fn();
    await act(async () => root.render(createElement(TranscriptView, {
      stream: new CliStream(), sessionKey: LEAD_KEY, engine: "claude", onSelectSession,
      teamRuns: indexTeams([live, old]).runsByLead.get(LEAD_KEY),
    })));
    const rows = [...container.querySelectorAll<HTMLElement>('[data-testid="cli-user"], [data-testid="cli-assistant"], [data-testid="cli-team-dispatch"]')];
    expect(rows.map(row => row.dataset.testid)).toEqual([
      "cli-user", "cli-team-dispatch", "cli-assistant",
      "cli-user", "cli-team-dispatch", "cli-assistant",
    ]);
    expect(rows[1]!.textContent).toContain("首场简报");
    expect(rows[1]!.querySelector(".na-team-status")?.textContent).toBe("已汇报");
    expect(rows[1]!.querySelector("button")).toBeNull();
    expect(rows[4]!.textContent).toContain("第二项");
    expect(rows[4]!.querySelector(".na-team-status")?.textContent).toBe("工作中");
    await act(async () => rows[4]!.querySelector<HTMLButtonElement>(".na-team-card-jump, button.na-assignment")!.click());
    expect(onSelectSession).toHaveBeenCalledExactlyOnceWith(OK_KEY);
  });

  it("keeps a historical report readable without linking ambiguous mail to the later session", async () => {
    const resolveSession = createTeamCardResolver([sampleRun(), previous]);
    const card = { kind: "report" as const, heading: "agy-3", sourceSessionKey: OK_KEY, brief: "首场简报" };
    expect(resolveSession(card)).toBeUndefined();
    expect(resolveSession({ ...card, sourceSessionKey: REV_KEY })).toBe(REV_KEY);
    await act(async () => root.render(createElement(TeamMessageCard, { card, resolveSession, onSelectSession: vi.fn() })));
    expect(container.textContent).toContain("首场简报");
    expect(container.querySelector(".na-team-card-jump")).toBeNull();
  });

  it.each(["active", "paused"] as const)("links only exact %s membership when two runs share a native key", async status => {
    const live = { ...current, status };
    const resolveSession = createTeamCardResolver([previous, live]);
    const onSelectSession = vi.fn();
    const report = (runId: string, workerId: string) => parseTeamCard(`<!-- nexagent-team:${JSON.stringify({
      kind: "report", heading: "agy-3", runId, workerId, sourceSessionKey: OK_KEY, brief: "工人简报",
    })} -->`)!;
    const currentCard = report(live.id, live.workers[0]!.id);
    expect(currentCard).toMatchObject({ runId: "team_1", workerId: "w-ok" });
    expect(resolveSession(teamDispatchCard(live.workers[0]!))).toBe(OK_KEY);
    expect(resolveSession(teamDispatchCard(previous.workers[0]!))).toBeUndefined();
    expect(resolveSession(report(previous.id, live.workers[0]!.id))).toBeUndefined();
    expect(resolveSession(report(live.id, previous.workers[0]!.id))).toBeUndefined();
    expect(resolveSession({ ...currentCard, sourceSessionKey: REV_KEY })).toBeUndefined();
    expect(createTeamCardResolver([previous])(currentCard)).toBeUndefined();
    await act(async () => root.render(createElement(TeamMessageCard, { card: currentCard, resolveSession, onSelectSession })));
    await act(async () => container.querySelector<HTMLButtonElement>(".na-team-card-jump")!.click());
    expect(onSelectSession).toHaveBeenCalledWith(OK_KEY);
    const oldCard = report(previous.id, previous.workers[0]!.id);
    await act(async () => root.render(createElement(TeamMessageCard, { card: oldCard, resolveSession, onSelectSession })));
    expect(container.textContent).toContain("工人简报");
    expect(container.querySelector(".na-team-card-jump")).toBeNull();
  });

  it("does not downgrade missing or malformed membership fields to a unique legacy key", () => {
    const resolveSession = createTeamCardResolver([current]);
    const task = (fields: Record<string, unknown>) => parseTeamCard(`<!-- nexagent-team:${JSON.stringify({
      kind: "task", heading: "任务", targetSessionKey: OK_KEY, ...fields,
    })} -->`)!;
    expect(resolveSession(task({}))).toBe(OK_KEY);
    expect(resolveSession(task({ runId: current.id, workerId: "w-ok" }))).toBe(OK_KEY);
    expect(resolveSession(task({ runId: previous.id, workerId: "w-ok" }))).toBeUndefined();
    expect(resolveSession(task({ runId: current.id }))).toBeUndefined();
    expect(resolveSession(task({ workerId: "w-ok" }))).toBeUndefined();
    expect(resolveSession(task({ runId: null, workerId: 12 }))).toBeUndefined();
    expect(resolveSession(task({ runId: current.id, workerId: " w-ok" }))).toBeUndefined();
    expect(resolveSession(task({ runId: current.id, workerId: "x".repeat(129) }))).toBeUndefined();
    expect(resolveSession(task({ runId: current.id, workerId: "w-ok", targetSessionKey: "malformed" }))).toBeUndefined();
  });
});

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
    await act(async () => container.querySelector<HTMLButtonElement>(".na-child-count")!.click());
    expect(onVisibleOrder).toHaveBeenCalledWith([lead.key, worker.key]);
    await draw(true, []);
    expect(onVisibleOrder).toHaveBeenCalledTimes(2);
    await draw(true, [{ ...waiting, key: FAIL_KEY, phase: "error", rank: 0 }]);
    expect(container.textContent).not.toContain("失败协作者");
    expect(onVisibleOrder).toHaveBeenCalledTimes(2);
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
      workers: [{ ...activeRun.workers[0]!, runId: "team_old_fail" }],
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
    const renderPermission = (detail: string) => act(async () => {
      root.render(createElement(TeamPanel, {
        runs: [parseTeamRun(run)!], selectedKey: LEAD_KEY, onOpenSession, onAnswer, onRetryWorker,
        permissionDetail: (key, id) => key === OK_KEY && id === "p1" ? detail : undefined,
        onPause: vi.fn(), onResume: vi.fn(), onCancel: vi.fn(), onStopWorker: vi.fn(),
      }));
    });
    await renderPermission("cat README.md");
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
    // AGY's raw Bash text is insufficient for approval. Only complete arguments enable allow.
    expect(button(2, "允许")).toBeUndefined();
    expect(button(2, "拒绝")).toBeDefined();
    await renderPermission(JSON.stringify({ command: "cat README.md" }));
    await act(async () => rows[2]!.querySelector<HTMLElement>("details summary")!.click());
    await act(async () => button(2, "允许")!.click());
    expect(onAnswer).toHaveBeenCalledWith(OK_KEY, "p1", "allow");
    await act(async () => button(2, "拒绝")!.click());
    expect(onAnswer).toHaveBeenCalledWith(OK_KEY, "p1", "deny");
    expect(button(0, "换引擎重试")).toBeDefined();
    await act(async () => button(0, "重试")!.click());
    expect(onRetryWorker).toHaveBeenCalledWith(run.id, "agy-1", undefined);
  });

  it("allows open, peek and pin only for current TeamPanel workers with a session", async () => {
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

    const historyRun = sampleRun("finished");
    historyRun.workers[3]!.summary = "当时报告";
    historyRun.workers[3]!.pendingRequest = { id: "later", kind: "permission", tool: "Bash", summary: "后来审批" };
    historyRun.workers[3]!.stats = { elapsedMs: 720_000 };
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
    expect(histItems[3]!.textContent).toContain("当时报告");
    expect(container.textContent).not.toContain("后来审批");
    expect(container.textContent).not.toContain("用时");
    expect(container.querySelector(".na-team-history-run button")).toBeNull();
    expect(onPeek).toHaveBeenCalledTimes(1);
    expect(onOpenSession).not.toHaveBeenCalled();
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

    await act(async () => container.querySelector<HTMLButtonElement>(".na-child-count")!.click());
    const text = container.textContent ?? "";
    // Active collaboration leads display the collaboration run title ("测试协作模式") on the main row.
    expect(text).toContain("测试协作模式");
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
    const resolveSession = createTeamCardResolver([sampleRun()]);
    await act(async () => {
      root.render(createElement(TeamMessageCard, { card: card!, onSelectSession: onSelect, resolveSession }));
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
      root.render(createElement(TeamMessageCard, { card: implCard!, onSelectSession: onSelect, resolveSession }));
    });

    const implRendered = container.textContent ?? "";
    expect(implRendered).toContain("修复触摸方向重复入队");
    expect(implRendered).toContain("+1 个文件");
    expect(implRendered).not.toContain("完整详细修改说明");
  });
});

describe("cross-device team panel display and retry target", () => {
  const flush = () => act(async () => { await Promise.resolve(); });
  const enginePicker = (row: Element) => row.querySelector<HTMLButtonElement>('[role="combobox"][aria-label="引擎"]');
  async function expectEngines(row: Element, expected: CliEngine[]) {
    const trigger = enginePicker(row)!;
    await act(async () => trigger.click());
    const list = document.getElementById(trigger.getAttribute("aria-controls")!)!;
    expect(list.getAttribute("role")).toBe("listbox");
    const options = [...list.querySelectorAll<HTMLElement>('[role="option"]')];
    expect(options.map(option => option.dataset.value)).toEqual(expected);
    expect(options.filter(option => option.getAttribute("aria-selected") === "true").map(option => option.dataset.value)).toEqual([expected[0]]);
    await act(async () => trigger.click());
  }
  const teamDevice = (
    id: string,
    name: string,
    options: {
      engines?: CliEngine[];
      features?: CliFeature[];
      terminalReady?: boolean;
      online?: boolean;
      cliAgents?: boolean;
    } = {},
  ) => device({
    id,
    name,
    online: options.online ?? true,
    cliAgents: options.cliAgents === false ? undefined : {
      version: 1,
      engines: options.engines ?? ["claude", "codex"],
      features: options.features ?? ["team", "permissions", "models"],
      terminal: { name: "herdr-core", version: "0.1.21", ready: options.terminalReady ?? true },
    },
  });

  it("resolves worker target device and live engine eligibility without guessing unknown devices", () => {
    const devA = teamDevice("d1", "办公室电脑", { engines: ["claude", "codex"] });
    const devB = teamDevice("d2", "Mac Air", { engines: ["codex", "agy"] });
    const devOffline = teamDevice("d3", "家里电脑", { online: false });
    const devNoCli = teamDevice("d4", "测试机", { cliAgents: false });
    const devNoPerm = teamDevice("d5", "旧版电脑", { engines: ["claude", "codex"], features: ["team", "models"] });
    const devNoTeam = teamDevice("d6", "无协作电脑", { engines: ["claude", "codex"], features: ["permissions", "models"] });
    const devTermDownMixed = teamDevice("d7", "终端未就绪混合", { engines: ["claude", "codex", "agy"], terminalReady: false });
    const devTermDownCliOnly = teamDevice("d8", "终端未就绪纯CLI", { engines: ["claude", "codex"], terminalReady: false });
    const byId = new Map(
      [devA, devB, devOffline, devNoCli, devNoPerm, devNoTeam, devTermDownMixed, devTermDownCliOnly].map((entry) => [entry.id, entry]),
    );
    const singleMap = new Map([[devA.id, devA]]);

    // sessionKey wins over deviceId for legacy-Core compatibility.
    expect(workerDeviceId({ sessionKey: "d2:codex:w1", deviceId: "d3" })).toBe("d2");
    expect(workerDeviceId({ sessionKey: null, deviceId: "d2" })).toBe("d2");
    expect(workerDeviceId({ sessionKey: null, deviceId: "   " })).toBeUndefined();

    // Remote device label only appears when worker targets a different device from lead.
    expect(remoteWorkerDeviceLabel({ sessionKey: "d2:codex:w1" }, LEAD_KEY, byId)).toBe("Mac Air");
    expect(remoteWorkerDeviceLabel({ sessionKey: null, deviceId: "d2" }, LEAD_KEY, byId)).toBe("Mac Air");
    expect(remoteWorkerDeviceLabel({ sessionKey: "d1:codex:w1" }, LEAD_KEY, byId)).toBeUndefined();
    expect(remoteWorkerDeviceLabel({ sessionKey: null }, LEAD_KEY, byId)).toBeUndefined();
    expect(remoteWorkerDeviceLabel({ sessionKey: "d9:codex:w1" }, LEAD_KEY, byId)).toBe("d9");

    // Target resolution checks real target device, team + permissions, and never guesses unknown devices (even single-device).
    expect(resolveWorkerRetryTarget({ sessionKey: "d2:codex:w1" }, byId)).toEqual({ deviceId: "d2", device: devB });
    expect(resolveWorkerRetryTarget({ sessionKey: null, deviceId: "d2" }, byId)).toEqual({ deviceId: "d2", device: devB });
    expect(resolveWorkerRetryTarget({ sessionKey: "d3:codex:w1" }, byId).blocker).toBe("电脑离线");
    expect(resolveWorkerRetryTarget({ sessionKey: "d9:codex:w1" }, singleMap).blocker).toBe("电脑离线");
    expect(resolveWorkerRetryTarget({ sessionKey: null, deviceId: "d4" }, byId).blocker).toBe("未开启 Agent 会话");
    expect(resolveWorkerRetryTarget({ sessionKey: null, deviceId: "d5" }, byId).blocker).toBe("电脑端版本过旧，升级后可用");
    expect(resolveWorkerRetryTarget({ sessionKey: null, deviceId: "d6" }, byId).blocker).toBe("电脑端版本过旧，升级后可用");
    expect(resolveWorkerRetryTarget({ sessionKey: null }, byId)).toEqual({ blocker: "目标电脑未知" });
    expect(resolveWorkerRetryTarget({ sessionKey: null }, singleMap)).toEqual({ blocker: "目标电脑未知" });

    // Terminal not ready excludes Claude/Codex while keeping AGY selectable.
    expect(resolveWorkerRetryOptions({ sessionKey: null, deviceId: "d7", engine: "codex" }, byId, ["claude", "codex", "agy"])).toEqual({
      deviceId: "d7",
      device: devTermDownMixed,
      engines: ["agy"],
    });
    expect(resolveWorkerRetryOptions({ sessionKey: null, deviceId: "d8", engine: "codex" }, byId, ["claude", "codex", "agy"])).toEqual({
      deviceId: "d8",
      device: devTermDownCliOnly,
      engines: [],
      blocker: "终端组件不可用",
    });
  });

  it("filters retry engines by real target capabilities (including terminal.ready) and queries target device models", async () => {
    const devA = teamDevice("d1", "办公室电脑", { engines: ["claude", "codex"] });
    const devB = teamDevice("d2", "Mac Air", { engines: ["codex", "agy"] });
    const devTermDown = teamDevice("d-term-down", "终端未就绪机", { engines: ["claude", "codex", "agy"], terminalReady: false });
    fetchTeamSettings.mockResolvedValue({
      ...DEFAULT_TEAM_SETTINGS,
      installedEngines: ["claude", "codex", "agy"],
      enabledEngines: ["claude", "codex", "agy"],
    });
    const run: CliTeamRunView = {
      id: "team_xdev",
      leadKey: "d1:codex:native-lead",
      title: "跨设备协作",
      status: "active",
      limit: 5,
      createdAt: 1000,
      updatedAt: 2000,
      workers: [
        {
          id: "w-remote-session",
          runId: "team_xdev",
          name: "codex-remote",
          engine: "codex",
          sessionKey: "d2:codex:w-remote",
          cwd: "/Users/me/repo",
          role: "实现",
          title: "远端中途失败",
          permissions: "full",
          status: "failed",
          createdAt: 1001,
          updatedAt: 1002,
        },
        {
          id: "w-remote-launch",
          runId: "team_xdev",
          name: "agy-remote",
          engine: "agy",
          deviceId: "d2",
          sessionKey: null,
          cwd: "/Users/me/repo",
          role: "审查",
          title: "远端启动失败",
          permissions: "readonly",
          status: "failed",
          createdAt: 1003,
          updatedAt: 1004,
        },
        {
          id: "w-term-down",
          runId: "team_xdev",
          name: "codex-term",
          engine: "codex",
          deviceId: "d-term-down",
          sessionKey: null,
          cwd: "/Users/me/repo",
          role: "实现",
          title: "终端未就绪远端工人",
          permissions: "full",
          status: "failed",
          createdAt: 1005,
          updatedAt: 1006,
        },
      ],
    };
    const onRetryWorker = vi.fn(async () => {});
    await act(async () => {
      root.render(createElement(TeamPanel, {
        runs: [run],
        selectedKey: run.leadKey,
        device: devA,
        devices: [devA, devB, devTermDown],
        onOpenSession: vi.fn(),
        onPause: vi.fn(async () => {}),
        onResume: vi.fn(async () => {}),
        onCancel: vi.fn(async () => {}),
        onStopWorker: vi.fn(async () => {}),
        onRetryWorker,
      }));
    });

    const rows = () => container.querySelectorAll(".na-team-worker-item");
    const switchBtn = (index: number) => Array.from(rows()[index]!.querySelectorAll("button")).find((el) => el.textContent === "换引擎重试")!;

    await act(async () => { switchBtn(0).click(); });
    await flush();

    await expectEngines(rows()[0]!, ["agy", "codex"]);
    expect(fetchModels).toHaveBeenCalled();
    expect(fetchModels.mock.calls.every(([deviceId]) => deviceId === "d2")).toBe(true);

    const confirm0 = Array.from(rows()[0]!.querySelectorAll("button")).find((el) => el.textContent === "确认重试")!;
    await act(async () => { confirm0.click(); });
    expect(onRetryWorker).toHaveBeenCalledWith("team_xdev", "codex-remote", { engine: "agy", model: "", effort: "" });

    // Launch-failed remote worker with deviceId and sessionKey: null also uses d2, never d1.
    fetchModels.mockClear();
    await act(async () => { switchBtn(1).click(); });
    await flush();

    await expectEngines(rows()[1]!, ["codex", "agy"]);
    expect(fetchModels).toHaveBeenCalled();
    expect(fetchModels.mock.calls.every(([deviceId]) => deviceId === "d2")).toBe(true);

    // Terminal not ready excludes Claude/Codex while keeping AGY available on the real target device.
    fetchModels.mockClear();
    await act(async () => { switchBtn(2).click(); });
    await flush();

    await expectEngines(rows()[2]!, ["agy"]);
    expect(fetchModels).toHaveBeenCalled();
    expect(fetchModels.mock.calls.every(([deviceId, engine]) => deviceId === "d-term-down" && engine === "agy")).toBe(true);
  });

  it("blocks retry picker for unavailable, outdated, terminal-blocked, and unknown legacy devices while keeping plain retry", async () => {
    const devA = teamDevice("d1", "办公室电脑", { engines: ["claude"] });
    const devOffline = teamDevice("d2", "Mac Air", { online: false });
    const devNoCli = teamDevice("d3", "Linux 主机", { cliAgents: false });
    const devNoPerm = teamDevice("d4", "旧版主机", { engines: ["claude", "codex"], features: ["team", "models"] });
    const devTermDown = teamDevice("d5", "终端未就绪机", { engines: ["claude", "codex"], terminalReady: false });
    fetchTeamSettings.mockResolvedValue({
      ...DEFAULT_TEAM_SETTINGS,
      installedEngines: ["claude", "codex", "agy"],
      enabledEngines: ["claude", "codex", "agy"],
    });
    const run: CliTeamRunView = {
      id: "team_block",
      leadKey: LEAD_KEY,
      title: "异常目标设备",
      status: "active",
      limit: 5,
      createdAt: 1000,
      updatedAt: 2000,
      workers: [
        {
          id: "w-off",
          runId: "team_block",
          name: "codex-off",
          engine: "codex",
          sessionKey: "d2:codex:w-off",
          cwd: "/repo",
          title: "离线设备工人",
          permissions: "full",
          status: "failed",
          createdAt: 1001,
          updatedAt: 1002,
        },
        {
          id: "w-nocli",
          runId: "team_block",
          name: "agy-nocli",
          engine: "agy",
          deviceId: "d3",
          sessionKey: null,
          cwd: "/repo",
          title: "未开启能力工人",
          permissions: "full",
          status: "failed",
          createdAt: 1003,
          updatedAt: 1004,
        },
        {
          id: "w-noperm",
          runId: "team_block",
          name: "codex-noperm",
          engine: "codex",
          deviceId: "d4",
          sessionKey: null,
          cwd: "/repo",
          title: "缺少权限能力工人",
          permissions: "full",
          status: "failed",
          createdAt: 1005,
          updatedAt: 1006,
        },
        {
          id: "w-term",
          runId: "team_block",
          name: "codex-term",
          engine: "codex",
          deviceId: "d5",
          sessionKey: null,
          cwd: "/repo",
          title: "终端未就绪工人",
          permissions: "full",
          status: "failed",
          createdAt: 1007,
          updatedAt: 1008,
        },
        {
          id: "w-legacy",
          runId: "team_block",
          name: "codex-legacy",
          engine: "codex",
          sessionKey: null,
          cwd: "/repo",
          title: "旧协议未知设备工人",
          permissions: "full",
          status: "failed",
          createdAt: 1009,
          updatedAt: 1010,
        },
      ],
    };
    const onRetryWorker = vi.fn(async () => {});

    await act(async () => {
      root.render(createElement(TeamPanel, {
        runs: [run],
        selectedKey: LEAD_KEY,
        device: devA,
        devices: [devA, devOffline, devNoCli, devNoPerm, devTermDown],
        onOpenSession: vi.fn(),
        onPause: vi.fn(async () => {}),
        onResume: vi.fn(async () => {}),
        onCancel: vi.fn(async () => {}),
        onStopWorker: vi.fn(async () => {}),
        onRetryWorker,
      }));
    });

    const rows = () => container.querySelectorAll(".na-team-worker-item");
    const rowButton = (index: number, label: string) => Array.from(rows()[index]!.querySelectorAll("button")).find((el) => el.textContent === label)!;

    await act(async () => { rowButton(0, "换引擎重试").click(); });
    await flush();
    expect(container.querySelector('[role="alert"]')?.textContent).toBe("电脑离线");
    expect(enginePicker(rows()[0]!)).toBeNull();

    await act(async () => { rowButton(1, "换引擎重试").click(); });
    await flush();
    expect(container.querySelector('[role="alert"]')?.textContent).toBe("未开启 Agent 会话");
    expect(enginePicker(rows()[1]!)).toBeNull();

    await act(async () => { rowButton(2, "换引擎重试").click(); });
    await flush();
    expect(container.querySelector('[role="alert"]')?.textContent).toBe("电脑端版本过旧，升级后可用");
    expect(enginePicker(rows()[2]!)).toBeNull();

    await act(async () => { rowButton(3, "换引擎重试").click(); });
    await flush();
    expect(container.querySelector('[role="alert"]')?.textContent).toBe("终端组件不可用");
    expect(enginePicker(rows()[3]!)).toBeNull();

    // Legacy worker without sessionKey/deviceId is blocked in picker without listing global engines,
    // even when only one device is visible, while plain "重试" still delegates to Core.
    fetchTeamSettings.mockClear();
    await act(async () => {
      root.render(createElement(TeamPanel, {
        runs: [run],
        selectedKey: LEAD_KEY,
        device: devA,
        devices: [devA],
        onOpenSession: vi.fn(),
        onPause: vi.fn(async () => {}),
        onResume: vi.fn(async () => {}),
        onCancel: vi.fn(async () => {}),
        onStopWorker: vi.fn(async () => {}),
        onRetryWorker,
      }));
    });
    await act(async () => { rowButton(4, "换引擎重试").click(); });
    await flush();
    expect(container.querySelector('[role="alert"]')?.textContent).toBe("目标电脑未知");
    expect(enginePicker(rows()[4]!)).toBeNull();
    expect(fetchTeamSettings).not.toHaveBeenCalled();
    expect(fetchModels).not.toHaveBeenCalled();

    await act(async () => { rowButton(4, "重试").click(); });
    expect(onRetryWorker).toHaveBeenCalledWith("team_block", "codex-legacy", undefined);
  });

  it("re-checks target availability during fetchTeamSettings and after RetryPicker opens, preventing stale submits and cross-engine choice leaks", async () => {
    const devLead = teamDevice("d-lead-live", "办公室电脑", { engines: ["claude", "codex"] });
    const devTargetOnline = teamDevice("d-live-target", "Mac Air", { engines: ["codex", "agy"] });
    const devTargetOther = teamDevice("d-live-other", "备用 Mac", { engines: ["claude", "agy"] });
    const makeRun = (workerDeviceIdValue = "d-live-target"): CliTeamRunView => ({
      id: "team_live_guard",
      leadKey: "d-lead-live:claude:lead",
      title: "实时状态变更",
      status: "active",
      limit: 5,
      createdAt: 1000,
      updatedAt: 2000,
      workers: [{
        id: "w-live",
        runId: "team_live_guard",
        name: "codex-live",
        engine: "agy",
        deviceId: workerDeviceIdValue,
        sessionKey: null,
        cwd: "/Users/me/repo",
        title: "远端工人",
        permissions: "full",
        status: "failed",
        createdAt: 1001,
        updatedAt: 1002,
      }],
    });
    const onRetryWorker = vi.fn(async () => {});
    const renderPanel = (currentDevices: ReturnType<typeof device>[], currentRun: CliTeamRunView = makeRun()) => act(async () => {
      root.render(createElement(TeamPanel, {
        runs: [currentRun],
        selectedKey: currentRun.leadKey,
        device: devLead,
        devices: currentDevices,
        onOpenSession: vi.fn(),
        onPause: vi.fn(async () => {}),
        onResume: vi.fn(async () => {}),
        onCancel: vi.fn(async () => {}),
        onStopWorker: vi.fn(async () => {}),
        onRetryWorker,
      }));
    });
    const row = () => container.querySelector(".na-team-worker-item")!;
    const button = (label: string) => Array.from(row().querySelectorAll("button")).find((el) => el.textContent === label)!;

    // 1. Target device goes offline while fetchTeamSettings is still in flight -> picker must not open.
    let resolveSettings!: (value: CliTeamSettings) => void;
    fetchTeamSettings.mockImplementationOnce(() => new Promise<CliTeamSettings>((resolve) => { resolveSettings = resolve; }));
    await renderPanel([devLead, devTargetOnline]);
    await act(async () => { button("换引擎重试").click(); });
    await renderPanel([devLead, teamDevice("d-live-target", "Mac Air", { engines: ["codex", "agy"], online: false })]);
    await act(async () => {
      resolveSettings({ ...DEFAULT_TEAM_SETTINGS, installedEngines: ["claude", "codex", "agy"], enabledEngines: ["claude", "codex", "agy"] });
      await Promise.resolve();
    });
    expect(container.querySelector('[role="alert"]')?.textContent).toBe("电脑离线");
    expect(enginePicker(row())).toBeNull();
    expect(fetchModels).not.toHaveBeenCalled();

    // 2. Open picker on d-live-target, select a codex model, then drop terminal.ready -> switches to agy with cleared choice.
    fetchTeamSettings.mockResolvedValue({
      ...DEFAULT_TEAM_SETTINGS,
      installedEngines: ["claude", "codex", "agy"],
      enabledEngines: ["claude", "codex", "agy"],
    });
    fetchModels.mockImplementation(async (deviceId, engine) => {
      if (deviceId === "d-live-target" && engine === "codex") {
        return { models: [{ id: "gpt-5.4", label: "GPT-5.4", efforts: ["high"] }] };
      }
      return { models: [] };
    });
    await renderPanel([devLead, devTargetOnline]);
    await act(async () => { button("换引擎重试").click(); });
    await flush();

    await expectEngines(row(), ["codex", "agy"]);

    // Pick GPT-5.4 on codex before capabilities downgrade.
    const modelTrigger = row().querySelector<HTMLButtonElement>('button[aria-label="模型设置"]')!;
    await act(async () => { modelTrigger.click(); });
    const gptOption = row().querySelector<HTMLButtonElement>('button[role="option"][title="gpt-5.4"]')!;
    await act(async () => { gptOption.click(); });

    // terminal.ready becomes false -> codex removed, agy stays, and codex's model choice is NOT carried into agy.
    fetchModels.mockClear();
    await renderPanel([devLead, teamDevice("d-live-target", "Mac Air", { engines: ["codex", "agy"], terminalReady: false })]);
    await expectEngines(row(), ["agy"]);
    expect(row().querySelector<HTMLButtonElement>('button[aria-label="模型设置"]')?.textContent).not.toContain("GPT-5.4");
    expect(fetchModels.mock.calls.every(([deviceId]) => deviceId === "d-live-target")).toBe(true);

    // 3. Target device goes offline / disappears / loses permissions / changes device while picker is open:
    // confirm is disabled, cancel stays clickable, and no model request is ever sent to devLead.
    fetchModels.mockClear();
    await renderPanel([devLead, teamDevice("d-live-target", "Mac Air", { engines: ["codex", "agy"], online: false })]);
    expect(row().querySelector('[role="alert"]')?.textContent).toBe("电脑离线");
    expect(enginePicker(row())).toBeNull();
    expect(button("确认重试").disabled).toBe(true);
    expect(button("取消").disabled).toBe(false);
    expect(fetchModels).not.toHaveBeenCalled();

    await renderPanel([devLead]);
    expect(row().querySelector('[role="alert"]')?.textContent).toBe("电脑离线");
    expect(button("确认重试").disabled).toBe(true);
    expect(fetchModels).not.toHaveBeenCalled();

    await renderPanel([devLead, teamDevice("d-live-target", "Mac Air", { engines: ["codex", "agy"], features: ["team", "models"] })]);
    expect(row().querySelector('[role="alert"]')?.textContent).toBe("电脑端版本过旧，升级后可用");
    expect(button("确认重试").disabled).toBe(true);
    expect(fetchModels).not.toHaveBeenCalled();

    await renderPanel([devLead, devTargetOnline, devTargetOther], makeRun("d-live-other"));
    expect(row().querySelector('[role="alert"]')?.textContent).toBe("目标电脑已变化");
    expect(button("确认重试").disabled).toBe(true);
    expect(fetchModels).not.toHaveBeenCalled();

    // Restoring original device with terminal.ready: false still submits clean agy choice without stale gpt-5.4.
    await renderPanel([devLead, teamDevice("d-live-target", "Mac Air", { engines: ["codex", "agy"], terminalReady: false })]);
    expect(button("确认重试").disabled).toBe(false);
    await act(async () => { button("确认重试").click(); });
    expect(onRetryWorker).toHaveBeenCalledWith("team_live_guard", "codex-live", { engine: "agy", model: "", effort: "" });

    // Reopen, trigger offline blocker, and verify Cancel cleanly dismisses the picker.
    await renderPanel([devLead, devTargetOnline]);
    await act(async () => { button("换引擎重试").click(); });
    await flush();
    await renderPanel([devLead, teamDevice("d-live-target", "Mac Air", { engines: ["codex", "agy"], online: false })]);
    expect(button("确认重试").disabled).toBe(true);
    await act(async () => { button("取消").click(); });
    expect(button("换引擎重试")).toBeDefined();
  });

  it("shows concise remote device names on active and historical workers without repeating same-device names", async () => {
    const devA = device({ id: "d1", name: "办公室电脑" });
    const devB = device({ id: "d2", name: "Mac Air" });
    const nativeLeadKey: CliSessionKey = "d1:codex:native-lead";
    const activeRun: CliTeamRunView = {
      id: "team_live",
      leadKey: nativeLeadKey,
      title: "原生主控协作",
      status: "active",
      limit: 5,
      createdAt: 2000,
      updatedAt: 2100,
      workers: [
        {
          id: "w-local",
          runId: "team_live",
          name: "agy-local",
          engine: "agy",
          sessionKey: "d1:agy:local-1",
          cwd: "/repo",
          title: "本机工人",
          permissions: "full",
          status: "running",
          createdAt: 2001,
          updatedAt: 2002,
        },
        {
          id: "w-remote",
          runId: "team_live",
          name: "codex-mac",
          engine: "codex",
          sessionKey: "d2:codex:remote-1",
          cwd: "/Users/me/repo",
          title: "远端工人",
          permissions: "readonly",
          status: "reported",
          createdAt: 2003,
          updatedAt: 2004,
        },
        {
          id: "w-remote-fail",
          runId: "team_live",
          name: "agy-mac",
          engine: "agy",
          deviceId: "d2",
          sessionKey: null,
          cwd: "/Users/me/repo",
          title: "远端启动失败",
          permissions: "full",
          status: "failed",
          createdAt: 2005,
          updatedAt: 2006,
        },
        {
          id: "w-legacy",
          runId: "team_live",
          name: "claude-legacy",
          engine: "claude",
          sessionKey: null,
          cwd: "/repo",
          title: "旧协议工人",
          permissions: "full",
          status: "failed",
          createdAt: 2007,
          updatedAt: 2008,
        },
      ],
    };
    const historyRun: CliTeamRunView = {
      id: "team_hist",
      leadKey: nativeLeadKey,
      title: "历史跨设备协作",
      status: "finished",
      limit: 5,
      createdAt: 1000,
      updatedAt: 1100,
      workers: [
        {
          id: "w-hist-remote",
          runId: "team_hist",
          name: "codex-hist",
          engine: "codex",
          sessionKey: "d2:codex:hist-1",
          cwd: "/Users/me/repo",
          title: "历史远端工人",
          permissions: "readonly",
          status: "reported",
          createdAt: 1001,
          updatedAt: 1002,
        },
      ],
    };

    await act(async () => {
      root.render(createElement(TeamPanel, {
        runs: [activeRun, historyRun],
        selectedKey: nativeLeadKey,
        device: devA,
        devices: [devA, devB],
        onOpenSession: vi.fn(),
        onPause: vi.fn(async () => {}),
        onResume: vi.fn(async () => {}),
        onCancel: vi.fn(async () => {}),
        onStopWorker: vi.fn(async () => {}),
      }));
    });

    const activeItems = container.querySelectorAll(".na-team-panel > .na-team-worker-list .na-team-worker-item");
    expect(activeItems).toHaveLength(4);
    expect(activeItems[0]!.querySelector(".na-team-worker-device")).toBeNull();
    expect(activeItems[1]!.querySelector(".na-team-worker-device")?.textContent).toBe("Mac Air");
    expect(activeItems[2]!.querySelector(".na-team-worker-device")?.textContent).toBe("Mac Air");
    expect(activeItems[3]!.querySelector(".na-team-worker-device")).toBeNull();

    const histItem = container.querySelector(".na-team-history-run .na-team-worker-item")!;
    expect(histItem.querySelector(".na-team-worker-device")?.textContent).toBe("Mac Air");
  });
});

describe("inline team dispatch transcript ordering", () => {
  const makeWorker = (id: string, name: string, createdAt: number, status: CliTeamWorkerView["status"] = "reported"): CliTeamWorkerView => ({
    id,
    runId: "run_1",
    name,
    engine: "agy",
    sessionKey: `d1:agy:${id}`,
    cwd: "/repo",
    role: "实现",
    title: `任务 ${name}`,
    permissions: "full",
    status,
    createdAt,
    updatedAt: createdAt + 100,
  });

  const orderRows = (
    turns: readonly {
      id: string;
      state: string;
      startedAt: number;
      endedAt?: number;
      conclusion?: string;
      blocks: readonly { id: string; kind: "user" | "assistant"; ts: number }[];
    }[],
    workers: readonly CliTeamWorkerView[],
    more = false,
  ) => {
    const firstBlockTs = turns.flatMap((t) => t.blocks).find((b) => b.ts > 0)?.ts ?? 0;
    const cursor = createTeamDispatchCursor(workers, firstBlockTs, more);
    const rows: string[] = [];
    for (const turn of turns) {
      const startTs = turn.blocks.find((b) => b.ts > 0)?.ts ?? turn.startedAt;
      if (startTs > 0) rows.push(...cursor.take(startTs, false).map((w) => `dispatch:${w.name}`));
      for (const block of turn.blocks) {
        const cutoff = teamDispatchCutoffForBlock(block, turn);
        if (cutoff) rows.push(...cursor.take(cutoff.ts, cutoff.inclusive).map((w) => `dispatch:${w.name}`));
        rows.push(`${block.kind}:${block.id}`);
      }
      if (!turn.conclusion && turn.endedAt) {
        rows.push(...cursor.take(turn.endedAt, true).map((w) => `dispatch:${w.name}`));
        rows.push(`delivery:${turn.id}`);
      }
    }
    rows.push(...cursor.take(undefined, true).map((w) => `dispatch:${w.name}`));
    return rows;
  };

  it("places workers dispatched during a single turn above the lead's final conclusion", () => {
    const rows = orderRows(
      [
        {
          id: "t1",
          state: "ended",
          startedAt: 1000,
          endedAt: 5050,
          conclusion: "a1",
          blocks: [
            { id: "u1", kind: "user", ts: 1000 },
            { id: "a1", kind: "assistant", ts: 5000 },
          ],
        },
        {
          id: "t2",
          state: "running",
          startedAt: 6000,
          blocks: [{ id: "u2", kind: "user", ts: 6000 }],
        },
      ],
      [
        makeWorker("w1", "agy-2", 2000),
        makeWorker("w2", "agy-3", 2500),
        makeWorker("w3", "codex-5", 3500),
        makeWorker("w4", "codex-6", 5020),
      ],
    );
    expect(rows).toEqual([
      "user:u1",
      "dispatch:agy-2",
      "dispatch:agy-3",
      "dispatch:codex-5",
      "dispatch:codex-6",
      "assistant:a1",
      "user:u2",
    ]);
  });

  it("keeps idle-time auto-review workers below the earlier turn's conclusion and above the next turn", () => {
    const rows = orderRows(
      [
        {
          id: "t1",
          state: "ended",
          startedAt: 1000,
          endedAt: 1500,
          conclusion: "a1",
          blocks: [
            { id: "u1", kind: "user", ts: 1000 },
            { id: "a1", kind: "assistant", ts: 1450 },
          ],
        },
        {
          id: "t2",
          state: "ended",
          startedAt: 4500,
          endedAt: 5000,
          conclusion: "a2",
          blocks: [
            { id: "u2", kind: "user", ts: 4500 },
            { id: "a2", kind: "assistant", ts: 4950 },
          ],
        },
      ],
      [
        makeWorker("w1", "agy-1", 1200),
        makeWorker("w2", "codex-1", 3000),
      ],
    );
    expect(rows).toEqual([
      "user:u1",
      "dispatch:agy-1",
      "assistant:a1",
      "dispatch:codex-1",
      "user:u2",
      "assistant:a2",
    ]);
  });

  it("keeps active workers visible at the tail of an in-progress turn without a conclusion", () => {
    const rows = orderRows(
      [
        {
          id: "t1",
          state: "running",
          startedAt: 1000,
          blocks: [{ id: "u1", kind: "user", ts: 1000 }],
        },
      ],
      [makeWorker("w1", "agy-1", 1000, "running")],
    );
    expect(rows).toEqual(["user:u1", "dispatch:agy-1"]);
  });

  it("filters out dispatches older than the loaded window when older pages exist", () => {
    const rows = orderRows(
      [
        {
          id: "t2",
          state: "ended",
          startedAt: 4000,
          endedAt: 5000,
          conclusion: "a2",
          blocks: [
            { id: "u2", kind: "user", ts: 4000 },
            { id: "a2", kind: "assistant", ts: 4900 },
          ],
        },
      ],
      [
        makeWorker("w-old", "agy-old", 2000),
        makeWorker("w-cur", "agy-cur", 4500),
      ],
      true,
    );
    expect(rows).toEqual(["user:u2", "dispatch:agy-cur", "assistant:a2"]);
  });
});
