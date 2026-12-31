// @vitest-environment happy-dom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { CliSessionKey } from "../../../shared/cli-agents";
import type { CliBoard, CliBoardWaitingItem } from "../../../shared/cli-board";
import { answerRequest, cancelDispatch, CliApiError, fetchBoard } from "./api";
import { BOARD_SNOOZE_MS, BOARD_WAITING_SNOOZE_KEY, snoozeWaitingItem } from "./board";
import { permissionRequest, session } from "./fixtures";
import type { CliStream, StreamEvent } from "./stream";
import { TaskBoard, type TaskBoardProps } from "./TaskBoard";
import WaitingSheet from "./WaitingSheet";
import { useWaitingQueue, WAITING_SNOOZE_EVENT } from "./use-waiting-queue";

vi.mock("./api", async (original) => {
  const actual = await original<typeof import("./api")>();
  return {
    ...actual,
    fetchBoard: vi.fn(),
    cancelDispatch: vi.fn().mockResolvedValue({ ok: true, cancelled: true }),
    answerRequest: vi.fn().mockResolvedValue({ outcome: "ok" }),
  };
});

class FakeStream {
  private listeners = new Set<(event: StreamEvent) => void>();

  on(listener: (event: StreamEvent) => void): () => void {
    this.listeners.add(listener);
    return () => this.listeners.delete(listener);
  }

  emit(event: StreamEvent): void {
    for (const listener of Array.from(this.listeners)) listener(event);
  }
}

const LEAD_KEY: CliSessionKey = "dev1:claude:lead";
const DISP_KEY: CliSessionKey = "dev1:codex:disp";
const WORKER_KEY: CliSessionKey = "dev1:agy:worker-1";
const ENDED_KEY: CliSessionKey = "dev1:claude:done";

const NOW = 10_000_000;

function sampleBoard(): CliBoard {
  return {
    at: NOW,
    dispatches: [
      {
        id: "d-need",
        botId: "bot-1",
        botName: "小助手",
        sessionKey: DISP_KEY,
        title: "修复登录鉴权",
        status: "needs_user",
        reworkCount: 1,
        doneWhen: ["补齐回归测试", "确认无破坏性变更"],
        checks: [
          { item: "git:clean", ok: true, detail: "" },
          { item: "file:out", ok: false, detail: "文件不存在" },
        ],
        question: "是否允许同时修改回调地址？",
        teamRunId: "run-active",
        createdAt: NOW - 15 * 60_000,
        updatedAt: NOW - 5 * 60_000,
      },
      {
        id: "d-run",
        botId: "bot-2",
        botName: "研发 Bot",
        sessionKey: LEAD_KEY,
        title: "接入任务页",
        status: "running",
        reworkCount: 0,
        doneWhen: [],
        checks: [],
        createdAt: NOW - 30_000,
        updatedAt: NOW - 30_000,
      },
      {
        id: "d-acc",
        botId: "bot-1",
        botName: "小助手",
        sessionKey: ENDED_KEY,
        title: "整理发布记录",
        status: "completed",
        reworkCount: 0,
        doneWhen: ["同步更新 README", "git:clean"],
        checks: [{ item: "git:clean", ok: true, detail: "" }],
        teamRunId: "run-ended",
        createdAt: NOW - 3 * 3_600_000,
        updatedAt: NOW - 2 * 3_600_000,
      },
    ],
    runs: [
      {
        id: "run-active",
        leadKey: LEAD_KEY,
        title: "任务总览联调",
        status: "active",
        createdAt: NOW - 10 * 60_000,
        updatedAt: NOW - 2 * 60_000,
        tasks: [
          {
            id: "t-1",
            title: "实现后端接口",
            role: "后端",
            status: "succeeded",
            workerName: "codex-1",
            sessionKey: WORKER_KEY,
            after: [],
            note: "已返回完整列表",
            rounds: 2,
            updatedAt: NOW - 4 * 60_000,
          },
          {
            id: "t-2",
            title: "编写前端页面",
            role: "前端",
            status: "waiting",
            sessionKey: null,
            after: ["t-1", "t-5"],
            rounds: 0,
            updatedAt: NOW - 3 * 60_000,
          },
          {
            id: "t-5",
            title: "补充契约类型",
            role: "架构",
            status: "ready",
            sessionKey: null,
            after: [],
            rounds: 0,
            updatedAt: NOW - 3 * 60_000,
          },
          {
            id: "t-6",
            title: "联调组件样式",
            role: "前端",
            status: "running",
            workerName: "claude-2",
            sessionKey: WORKER_KEY,
            after: [],
            rounds: 1,
            updatedAt: NOW - 2 * 60_000,
          },
          {
            id: "t-3",
            title: "跑端到端验证",
            role: "测试",
            status: "failed",
            workerName: "agy-2",
            sessionKey: null,
            after: [],
            note: "端口被占用导致启动失败",
            rounds: 1,
            updatedAt: NOW - 2 * 60_000,
          },
          {
            id: "t-4",
            title: "上线验收",
            role: "审查",
            status: "blocked",
            sessionKey: null,
            after: ["t-3"],
            note: "前置任务「跑端到端验证」失败",
            rounds: 0,
            updatedAt: NOW - 60_000,
          },
          {
            id: "t-7",
            title: "旧版兼容清理",
            role: "维护",
            status: "cancelled",
            sessionKey: null,
            after: [],
            rounds: 0,
            updatedAt: NOW - 50_000,
          },
        ],
      },
      {
        id: "run-ended",
        leadKey: ENDED_KEY,
        title: "历史协作归档",
        status: "finished",
        summary: "已完成前后端联调并通过静态检查。",
        createdAt: NOW - 4 * 3_600_000,
        updatedAt: NOW - 2 * 3_600_000,
        finishedAt: NOW - 2 * 3_600_000,
        tasks: [
          {
            id: "t-e1",
            title: "核对文档",
            role: "文档",
            status: "succeeded",
            workerName: "claude-1",
            sessionKey: ENDED_KEY,
            after: [],
            rounds: 1,
            updatedAt: NOW - 2 * 3_600_000,
          },
        ],
      },
    ],
  };
}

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
  localStorage.clear();
  Object.defineProperty(document, "visibilityState", { configurable: true, value: "visible" });
  vi.useRealTimers();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  vi.resetAllMocks();
});

async function renderBoard(overrides: Partial<TaskBoardProps> = {}) {
  const fakeStream = new FakeStream();
  const titles: Record<CliSessionKey, string> = {
    [LEAD_KEY]: "主控会话",
    [DISP_KEY]: "鉴权修复会话",
    [WORKER_KEY]: "后端工人会话",
    [ENDED_KEY]: "归档会话",
  };
  const props: TaskBoardProps = {
    stream: fakeStream as unknown as CliStream,
    sessions: [
      session({ key: LEAD_KEY, title: "主控会话", online: true }),
      session({ key: DISP_KEY, title: "鉴权修复会话", online: true }),
      session({ key: WORKER_KEY, title: "后端工人会话", online: true }),
      session({ key: ENDED_KEY, title: "归档会话", online: false }),
    ],
    titleOf: (key) => titles[key] ?? "",
    onSelect: vi.fn(),
    onPeek: vi.fn(),
    onPin: vi.fn(),
    onBack: vi.fn(),
    settings: <span data-testid="supervision-slot">自动处理</span>,
    ...overrides,
  };
  await act(async () => {
    root.render(<TaskBoard {...props} />);
  });
  return { fakeStream, props };
}

describe("TaskBoard", () => {
  function phoneViewport() {
    const media = window.matchMedia.bind(window);
    vi.spyOn(window, "matchMedia").mockImplementation(query => media(query === "(max-width: 720px)" ? "(min-width: 0px)" : query));
  }

  it.each(["phone", "desktop"])("filters task failures on %s including tooltips and deferred items", async layout => {
    const phone = layout === "phone";
    if (phone) phoneViewport();
    const board = sampleBoard();
    const raw = '{"error":{"type":"service_unavailable_error","message":"private upstream detail"}}';
    const safe = "模型服务暂时繁忙，请稍后再试。";
    board.waiting = [{
      id: "error:lead", kind: "error", sessionKey: LEAD_KEY, sessionTitle: "主控", text: raw, since: NOW,
    }];
    board.runs[0]!.tasks.find(task => task.status === "failed")!.note = raw;
    vi.mocked(fetchBoard).mockResolvedValue(board);
    await renderBoard();
    const waiting = container.querySelector<HTMLElement>(phone ? ".tb-waiting-compact-line" : ".tb-waiting-text")!;
    expect(waiting.textContent).toBe(phone ? `出错了：${safe}` : safe);
    expect(waiting.title).toBe(phone ? "" : safe);
    if (phone) await act(async () => container.querySelector<HTMLButtonElement>(".tb-run-card .tb-row-main")!.click());
    const note = container.querySelector<HTMLElement>('.tb-task-row[data-status="failed"] .tb-task-error')!;
    expect(note.textContent).toBe(safe);
    expect(note.title).toBe(safe);
    if (phone) {
      // The phone board consumes snoozes from the shared waiting sheet.
      localStorage.setItem(BOARD_WAITING_SNOOZE_KEY, JSON.stringify(snoozeWaitingItem({}, board.waiting[0], Date.now())));
      await act(async () => { window.dispatchEvent(new Event(WAITING_SNOOZE_EVENT)); });
      expect(container.querySelector(".tb-waiting-compact-row")).toBeNull();
      expect(container.querySelector(".tb-later")?.textContent).toContain(safe);
    }
    expect(container.innerHTML).not.toContain("private upstream detail");
  });

  it("opens a phone request in the shared sheet and only allows a live, disclosed approval", async () => {
    phoneViewport();
    vi.useFakeTimers({ toFake: ["Date", "setTimeout", "clearTimeout"] });
    const item: CliBoardWaitingItem = {
      id: "request:p1", sessionKey: LEAD_KEY, sessionTitle: "主控", kind: "request",
      requestId: "p1", requestKind: "permission", tool: "Bash", text: "读取文件", since: NOW,
    };
    const waiting = [item];
    vi.mocked(fetchBoard).mockResolvedValue({ at: NOW, dispatches: [], runs: [], waiting });
    const stream = new FakeStream() as unknown as CliStream;
    const onSelect = vi.fn();
    const request = permissionRequest({ key: LEAD_KEY, id: "p1", createdAt: NOW, summary: "读取文件", detail: '{"command":"cat README.md"}' });
    function PhoneBoard({ current }: { current: typeof request }) {
      const queue = useWaitingQueue({
        enabled: true, serverReady: true, account: "fixture", scope: "fixture", agentSection: true, showingAgent: true,
        liveAgentFeed: { synced: true, closed: [], scope: "fixture", boardWaiting: waiting, requests: [current], sessions: [], devices: [] },
        cliAgents: { waiting: 1, running: 0 }, approvals: [], bots: [],
      });
      return <>
        <TaskBoard stream={stream} sessions={[]} titleOf={() => "主控"} onSelect={onSelect}
          requestFor={() => current} onOpenWaitingItem={(row, opener) => queue.openBoardItem(row, current, opener)} />
        <WaitingSheet queue={queue} dark={false} bots={[]} onOpenCliSession={onSelect} onOpenBot={vi.fn()} onReloadBotState={vi.fn()} />
      </>;
    }
    await act(async () => root.render(<PhoneBoard current={request} />));
    const open = () => act(async () => container.querySelector<HTMLButtonElement>(".tb-waiting-compact-row")!.click());
    const allow = () => [...container.querySelectorAll("button")].find(b => b.textContent === "允许一次") ?? null;
    expect(allow()).toBeNull();
    await open();
    expect(onSelect).not.toHaveBeenCalled();
    expect(container.querySelector('[role="dialog"] .na-sheet-code')?.textContent).toBe("cat README.md");
    expect(allow()?.getAttribute("aria-disabled")).toBe("true");
    await act(async () => { await vi.advanceTimersByTimeAsync(500); });
    expect(allow()!.hasAttribute("aria-disabled")).toBe(false);
    await act(async () => container.querySelector<HTMLElement>(".na-request-modal-overlay")!.click());
    expect(allow()).toBeNull();
    await act(async () => root.render(<PhoneBoard current={{ ...request, summary: "", detail: " " }} />));
    await open();
    expect(allow()).toBeNull();
    await act(async () => [...container.querySelectorAll("button")].find(b => b.textContent === "打开会话")!.click());
    expect(onSelect).toHaveBeenCalledWith(LEAD_KEY);
    expect(answerRequest).not.toHaveBeenCalled();
  });

  it("keeps phone decisions actionable and allows cancelling from dispatch details without acceptance", async () => {
    phoneViewport();
    const board = sampleBoard();
    board.waiting = [{
      id: "decide:d-need", dispatchId: "d-need", sessionKey: DISP_KEY, sessionTitle: "鉴权",
      kind: "decide", text: "是否允许同时修改回调地址？", since: NOW,
    }];
    vi.mocked(fetchBoard).mockResolvedValue(board);
    const onOpenWaitingItem = vi.fn();
    const { props } = await renderBoard({ onOpenWaitingItem });
    const decision = container.querySelector<HTMLButtonElement>(".tb-waiting-compact-row")!;
    expect(decision.textContent).toContain(board.waiting[0].text);
    await act(async () => decision.click());
    expect(onOpenWaitingItem).toHaveBeenCalledWith(board.waiting[0], decision);
    const row = container.querySelector('.tb-dispatch-item[data-status="needs_user"]')!;
    expect(row.textContent).toContain("鉴权修复会话");
    expect(row.textContent).toContain(board.waiting[0].text);
    expect(container.querySelectorAll('[data-status="needs_user"].tb-dispatch-item')).toHaveLength(1);
    expect(container.querySelector('section[aria-label="派活"] small')?.textContent).toBe("2");
    await act(async () => row.querySelector<HTMLButtonElement>(".tb-row-main")!.click());
    expect(props.onSelect).not.toHaveBeenCalled();
    expect(row.querySelectorAll(".tb-criteria li")).toHaveLength(2);
    expect(row.textContent).toContain("文件不存在");
    expect(row.textContent).not.toContain("算完成");
    await act(async () => [...row.querySelectorAll("button")].find(b => b.textContent === "取消派活")!.click());
    expect(container.querySelector("dialog")?.textContent).toContain("取消派活「修复登录鉴权」？");
    expect(cancelDispatch).not.toHaveBeenCalled();
  });

  it("keeps an explicitly linked run with its phone decision across snooze and restore", async () => {
    phoneViewport();
    const board = sampleBoard();
    board.runs[0].dispatchId = "d-need";
    board.runs[0].leadKey = DISP_KEY;
    board.waiting = [{
      id: "decide:d-need", dispatchId: "d-need", sessionKey: DISP_KEY, sessionTitle: "鉴权",
      kind: "decide", text: "需要修改回调吗？", since: NOW,
    }];
    localStorage.setItem(BOARD_WAITING_SNOOZE_KEY, JSON.stringify(snoozeWaitingItem({}, board.waiting[0], Date.now())));
    vi.mocked(fetchBoard).mockResolvedValue(board);
    await renderBoard();
    const row = () => container.querySelector('.tb-dispatch-item[data-status="needs_user"]');
    expect(row()?.textContent).toContain("已完成 1/7");
    expect(container.querySelector(".tb-run-card")).toBeNull();
    await act(async () => row()!.querySelector<HTMLButtonElement>(".tb-row-main")!.click());
    expect(row()!.querySelectorAll(".tb-task-row")).toHaveLength(7);
    expect(container.querySelector(".tb-waiting-compact-row")).toBeNull();
    await act(async () => container.querySelector<HTMLButtonElement>(".tb-later button")!.click());
    expect(container.querySelector(".tb-waiting-compact-row")?.textContent).toContain(board.waiting[0].text);
    expect(row()?.textContent).toContain("已完成 1/7");
    expect(container.querySelector(".tb-later")).toBeNull();
  });

  it("keeps phone collaboration progress visible when collapsed and opens worker sessions from the steps", async () => {
    phoneViewport();
    vi.mocked(fetchBoard).mockResolvedValue(sampleBoard());
    const { props } = await renderBoard();
    const card = container.querySelector(".tb-run-card")!;
    const toggle = card.querySelector<HTMLButtonElement>(".tb-row-main")!;
    expect(toggle.textContent).toContain("已完成 1/7");
    expect(toggle.textContent).toContain("跑端到端验证");
    expect(card.querySelector(".tb-task-list")).toBeNull();
    await act(async () => toggle.click());
    expect(card.querySelectorAll(".tb-task-row")).toHaveLength(7);
    expect(card.querySelector(".tb-task-byline .tb-task-worker")?.textContent).toBe("codex-1 · 后端");
    expect(card.querySelector(".tb-task-row[data-status=blocked] .tb-task-byline")?.textContent).toContain("阻塞");
    await act(async () => card.querySelector<HTMLButtonElement>("button.tb-task-main")!.click());
    expect(props.onSelect).toHaveBeenCalledWith(WORKER_KEY);
    await act(async () => toggle.click());
    expect(toggle.getAttribute("aria-expanded")).toBe("false");
    await act(async () => container.querySelector<HTMLButtonElement>('[aria-label="刷新任务"]')!.click());
    expect(fetchBoard).toHaveBeenCalledTimes(2);
  });

  it("renders active and ended sections, statuses, dependencies, notes, criteria and summaries", async () => {
    vi.mocked(fetchBoard).mockResolvedValueOnce(sampleBoard());
    await renderBoard();

    expect(container.querySelector(".tb-title h2")?.textContent).toBe("任务");
    expect(container.querySelector(".tb-title small")).toBeNull();
    expect(container.querySelector('[data-testid="supervision-slot"]')?.textContent).toBe("自动处理");

    // Active dispatches
    const dispatchItems = container.querySelectorAll(".tb-dispatch-item");
    expect(dispatchItems).toHaveLength(2);
    expect(dispatchItems[0]!.querySelector(".tb-dot")?.getAttribute("data-status")).toBe("needs_user");
    expect(dispatchItems[0]!.textContent).toContain("修复登录鉴权");
    expect(dispatchItems[0]!.textContent).toContain("小助手");
    expect(dispatchItems[0]!.textContent).toContain("鉴权修复会话");
    expect(dispatchItems[0]!.textContent).toContain("续派 1 次");
    expect(dispatchItems[0]!.textContent).toContain("5 分钟前");
    expect(dispatchItems[0]!.querySelector(".tb-dispatch-question")?.textContent).toBe("是否允许同时修改回调地址？");

    // No follow-up count for an initial dispatch.
    expect(dispatchItems[1]!.querySelector(".tb-dot")?.getAttribute("data-status")).toBe("running");
    expect(dispatchItems[1]!.textContent).not.toContain("续派");
    expect(dispatchItems[1]!.querySelector(".tb-expand-btn")).toBeNull();

    // Expand doneWhen criteria on first dispatch
    expect(container.querySelector(".tb-criteria")).toBeNull();
    const expandBtn = dispatchItems[0]!.querySelector<HTMLButtonElement>(".tb-expand-btn")!;
    await act(async () => expandBtn.click());
    expect(expandBtn.getAttribute("aria-expanded")).toBe("true");
    const criteria = [...container.querySelectorAll(".tb-criteria li")].map((li) => li.textContent);
    expect(criteria).toEqual(["补齐回归测试", "确认无破坏性变更"]);
    expect(container.querySelector('.tb-criteria .tb-check[data-checked="1"]')).toBeNull();

    // Active collaboration run card
    const runCards = container.querySelectorAll(".tb-run-card");
    expect(runCards).toHaveLength(1);
    expect(runCards[0]!.querySelector(".tb-run-title")?.textContent).toBe("任务总览联调");
    expect(runCards[0]!.querySelector(".tb-run-status")?.textContent).toBe("进行中");
    expect(runCards[0]!.querySelector(".tb-run-lead")?.textContent).toBe("主控会话");
    expect(runCards[0]!.querySelector(".tb-run-origin")?.textContent).toBe("来自 小助手 派活「修复登录鉴权」");

    const taskRows = runCards[0]!.querySelectorAll(".tb-task-row");
    expect(taskRows).toHaveLength(7);
    expect(Array.from(taskRows, (row) => row.querySelector(".tb-task-icon")?.getAttribute("data-status"))).toEqual([
      "succeeded",
      "waiting",
      "ready",
      "running",
      "failed",
      "blocked",
      "cancelled",
    ]);
    expect(taskRows[0]!.querySelector(".tb-task-worker")?.textContent).toBe("codex-1");
    expect(taskRows[1]!.querySelector(".tb-task-worker")?.textContent).toBe("前端");
    expect(taskRows[1]!.querySelector(".tb-task-wait")?.textContent).toBe("等 实现后端接口、补充契约类型");
    expect(taskRows[4]!.querySelector(".tb-task-error")?.textContent).toBe("端口被占用导致启动失败");
    expect(taskRows[5]!.querySelector(".tb-task-error")?.textContent).toBe("前置任务「跑端到端验证」失败");
    expect(runCards[0]!.querySelector(".tb-run-summary")).toBeNull();

    // Switch to "已结束" tab
    const endedTab = [...container.querySelectorAll<HTMLButtonElement>('[role="tab"]')].find((b) => b.textContent === "已结束")!;
    await act(async () => endedTab.click());
    expect(endedTab.getAttribute("aria-selected")).toBe("true");

    const endedDispatches = container.querySelectorAll(".tb-dispatch-item");
    expect(endedDispatches).toHaveLength(1);
    expect(endedDispatches[0]!.querySelector(".tb-dot")?.getAttribute("data-status")).toBe("completed");
    expect(endedDispatches[0]!.textContent).toContain("已完成");
    expect(endedDispatches[0]!.querySelector('[aria-label="取消派活"]')).toBeNull();
    // A returned turn alone does not verify every criterion.
    await act(async () => endedDispatches[0]!.querySelector<HTMLButtonElement>(".tb-expand-btn")!.click());
    expect([...endedDispatches[0]!.querySelectorAll(".tb-check")].map(el => el.getAttribute("data-checked"))).toEqual([null, "1"]);

    const endedCards = container.querySelectorAll(".tb-run-card");
    expect(endedCards).toHaveLength(1);
    expect(endedCards[0]!.querySelector(".tb-run-status")?.textContent).toBe("已结束");
    expect(endedCards[0]!.querySelector(".tb-run-origin")?.textContent).toBe("来自 小助手 派活「整理发布记录」");
    expect(endedCards[0]!.querySelector(".tb-run-summary")?.textContent).toBe("已完成前后端联调并通过静态检查。");
  });

  it("renders empty states for active and ended tabs", async () => {
    vi.mocked(fetchBoard).mockResolvedValueOnce({ at: NOW, dispatches: [], runs: [] });
    await renderBoard();

    expect(container.querySelector(".tb-title small")).toBeNull();
    expect(container.querySelector(".tb-state")?.textContent).toBe("没有进行中的任务");

    const endedTab = [...container.querySelectorAll<HTMLButtonElement>('[role="tab"]')].find((b) => b.textContent === "已结束")!;
    await act(async () => endedTab.click());
    expect(container.querySelector(".tb-state")?.textContent).toBe("24 小时内没有结束的任务");
  });

  it("invokes click callbacks and keeps tasks without sessionKey non-clickable", async () => {
    vi.mocked(fetchBoard).mockResolvedValueOnce(sampleBoard());
    const onSelect = vi.fn();
    const onPeek = vi.fn();
    const onPin = vi.fn();
    const onBack = vi.fn();
    await renderBoard({ onSelect, onPeek, onPin, onBack });

    // Back button
    await act(async () => container.querySelector<HTMLButtonElement>(".tb-back")!.click());
    expect(onBack).toHaveBeenCalledTimes(1);

    // Dispatch row main click, peek, pin
    const firstDispatch = container.querySelectorAll(".tb-dispatch-item")[0]!;
    await act(async () => firstDispatch.querySelector<HTMLButtonElement>(".tb-row-main")!.click());
    expect(onSelect).toHaveBeenLastCalledWith(DISP_KEY);

    const peekBtn = firstDispatch.querySelector<HTMLButtonElement>('[aria-label="速览"]')!;
    await act(async () => peekBtn.click());
    expect(onPeek).toHaveBeenLastCalledWith(DISP_KEY, peekBtn);

    const pinBtn = firstDispatch.querySelector<HTMLButtonElement>('[aria-label="在右侧打开"]')!;
    await act(async () => pinBtn.click());
    expect(onPin).toHaveBeenLastCalledWith(DISP_KEY);
    expect(onSelect).toHaveBeenCalledTimes(1);

    // Run card lead click
    await act(async () => container.querySelector<HTMLButtonElement>(".tb-run-lead")!.click());
    expect(onSelect).toHaveBeenLastCalledWith(LEAD_KEY);

    // Task WITH sessionKey: clickable + peek + pin
    const taskRows = container.querySelectorAll(".tb-task-row");
    await act(async () => taskRows[0]!.querySelector<HTMLButtonElement>(".tb-task-main")!.click());
    expect(onSelect).toHaveBeenLastCalledWith(WORKER_KEY);
    const taskPeek = taskRows[0]!.querySelector<HTMLButtonElement>('[aria-label="速览"]')!;
    await act(async () => taskPeek.click());
    expect(onPeek).toHaveBeenLastCalledWith(WORKER_KEY, taskPeek);
    await act(async () => taskRows[0]!.querySelector<HTMLButtonElement>('[aria-label="在右侧打开"]')!.click());
    expect(onPin).toHaveBeenLastCalledWith(WORKER_KEY);

    // Task WITHOUT sessionKey: not a button, no peek/pin buttons
    expect(taskRows[1]!.querySelector("button.tb-task-main")).toBeNull();
    expect(taskRows[1]!.querySelector('[aria-label="速览"]')).toBeNull();
    expect(taskRows[1]!.querySelector('[aria-label="在右侧打开"]')).toBeNull();

    // Without onPin prop, no pin button renders anywhere
    vi.mocked(fetchBoard).mockResolvedValueOnce(sampleBoard());
    await renderBoard({ onPin: undefined });
    expect(container.querySelector('[aria-label="在右侧打开"]')).toBeNull();
  });

  it("shows error and retry on initial failure and on subsequent refresh failure", async () => {
    vi.mocked(fetchBoard)
      .mockRejectedValueOnce(new CliApiError("服务暂不可用", undefined, 503))
      .mockResolvedValueOnce(sampleBoard())
      .mockRejectedValueOnce(new CliApiError("刷新超时", undefined, 504));

    const { fakeStream } = await renderBoard();
    expect(container.querySelector(".tb-state.is-error")?.textContent).toContain("服务暂不可用");

    // Click retry -> recovers
    await act(async () => container.querySelector<HTMLButtonElement>(".tb-state button")!.click());
    expect(container.querySelector(".tb-dispatch-item")).not.toBeNull();

    // Subsequent stream-triggered refresh fails -> keeps board and shows banner with retry
    vi.useFakeTimers();
    fakeStream.emit({ type: "message", message: { type: "attention", sessions: [], needsYou: 0, unread: 0 } });
    await act(async () => { await vi.advanceTimersByTimeAsync(1_600); });
    expect(container.querySelector(".tb-banner > span")?.textContent).toBe("服务响应超时，请稍后重试");
    expect(container.querySelector(".tb-banner button")?.textContent).toBe("重试");
    expect(container.querySelector(".tb-dispatch-item")).not.toBeNull();
  });

  it("keeps checks and cancellation while waiting for a decision, with failed dispatches in history", async () => {
    const board = sampleBoard();
    board.dispatches[2].status = "failed";
    vi.mocked(fetchBoard).mockResolvedValueOnce(board);
    await renderBoard();
    const [question, running] = container.querySelectorAll(".tb-dispatch-item");
    expect([...question!.querySelectorAll(".tb-task-sub")].map((el) => el.textContent)).toEqual(["✓ git:clean", "✗ file:out · 文件不存在"]);
    expect(container.textContent).not.toContain("算完成");
    expect(question!.querySelector('[aria-label="取消派活"]')).not.toBeNull();
    expect(running!.querySelector('[aria-label="取消派活"]')).not.toBeNull();
    await act(async () => [...container.querySelectorAll<HTMLButtonElement>('[role="tab"]')].find(b => b.textContent === "已结束")!.click());
    expect(container.querySelector('.tb-dispatch-item[data-status="failed"]')?.textContent).toContain("失败");
    expect(container.querySelector('[aria-label="取消派活"]')).toBeNull();
  });

  it("cancels an open dispatch from the board after confirmation (#2)", async () => {
    vi.mocked(fetchBoard)
      .mockResolvedValueOnce(sampleBoard())
      .mockResolvedValueOnce({ at: NOW + 1000, dispatches: [], runs: [] });
    vi.mocked(cancelDispatch).mockClear();
    await renderBoard();

    const firstDispatch = container.querySelectorAll(".tb-dispatch-item")[0]!;
    const cancelBtn = firstDispatch.querySelector<HTMLButtonElement>('[aria-label="取消派活"]')!;
    await act(async () => cancelBtn.click());
    const dialog = container.querySelector("dialog")!;
    expect(dialog.textContent).toContain("取消派活「修复登录鉴权」？");
    expect(cancelDispatch).not.toHaveBeenCalled();

    const confirmBtn = [...dialog.querySelectorAll<HTMLButtonElement>("button")].find((b) => b.textContent === "确认")!;
    await act(async () => confirmBtn.click());
    expect(cancelDispatch).toHaveBeenCalledWith({ id: "d-need" });
    expect(fetchBoard).toHaveBeenCalledTimes(2);
  });

  it("ignores unrelated attention updates, debounces/throttles dispatch and team updates, polls every 15s while visible, and aborts on unmount (#7)", async () => {
    vi.useFakeTimers();
    const signals: AbortSignal[] = [];
    vi.mocked(fetchBoard).mockImplementation(async (signal) => {
      if (signal) signals.push(signal);
      return sampleBoard();
    });

    const { fakeStream } = await renderBoard();
    expect(fetchBoard).toHaveBeenCalledTimes(1);

    // Unrelated stream messages and attention snapshots with identical open dispatches do not reload
    fakeStream.emit({ type: "message", message: { type: "summary", waiting: 0, running: 1 } });
    fakeStream.emit({
      type: "message",
      message: {
        type: "attention",
        needsYou: 1,
        unread: 1,
        sessions: [
          { key: DISP_KEY, phase: "decide", rank: 11, counted: true, since: 1, dispatch: { id: "d-need", botId: "bot-1", title: "修复登录鉴权", status: "needs_user", reworkCount: 1, question: "是否允许同时修改回调地址？", doneWhen: [] } },
          { key: LEAD_KEY, phase: "dispatched", rank: 31, counted: false, since: 1, dispatch: { id: "d-run", botId: "bot-2", title: "接入任务页", status: "running", reworkCount: 0, doneWhen: [] } },
          { key: WORKER_KEY, phase: "done", rank: 20, counted: false, since: 2 },
        ],
      },
    });
    await act(async () => { await vi.advanceTimersByTimeAsync(2_000); });
    expect(fetchBoard).toHaveBeenCalledTimes(1);

    // Rapid burst of dispatch-changing attention + cli.team collapses into one reload 500ms after the last event
    fakeStream.emit({ type: "message", message: { type: "attention", sessions: [], needsYou: 0, unread: 0 } });
    await act(async () => { await vi.advanceTimersByTimeAsync(300); });
    expect(fetchBoard).toHaveBeenCalledTimes(1);

    fakeStream.emit({ type: "message", message: { type: "cli.team", runs: [] } });
    await act(async () => { await vi.advanceTimersByTimeAsync(300); });
    expect(fetchBoard).toHaveBeenCalledTimes(1);

    await act(async () => { await vi.advanceTimersByTimeAsync(200); });
    expect(fetchBoard).toHaveBeenCalledTimes(2);

    // Visible 15s periodic refresh
    await act(async () => { await vi.advanceTimersByTimeAsync(15_000); });
    expect(fetchBoard).toHaveBeenCalledTimes(3);

    // Pause polling while document is hidden
    Object.defineProperty(document, "visibilityState", { configurable: true, value: "hidden" });
    document.dispatchEvent(new Event("visibilitychange"));
    await act(async () => { await vi.advanceTimersByTimeAsync(30_000); });
    expect(fetchBoard).toHaveBeenCalledTimes(3);

    // Returning to visible triggers catch-up reload
    Object.defineProperty(document, "visibilityState", { configurable: true, value: "visible" });
    await act(async () => {
      document.dispatchEvent(new Event("visibilitychange"));
      await Promise.resolve();
    });
    expect(fetchBoard).toHaveBeenCalledTimes(4);

    // Pending request is aborted on unmount
    let pendingSignal: AbortSignal | undefined;
    vi.mocked(fetchBoard).mockImplementationOnce((signal) => {
      pendingSignal = signal;
      return new Promise(() => {});
    });
    // A dispatch change compared with the previous attention message (not with the board) reloads.
    fakeStream.emit({ type: "message", message: { type: "attention", needsYou: 0, unread: 0, sessions: [
      { key: LEAD_KEY, phase: "dispatched", rank: 31, counted: false, since: 3, dispatch: { id: "d-new", botId: "bot-2", title: "新派活", status: "running", reworkCount: 0, doneWhen: [] } },
    ] } });
    await act(async () => { await vi.advanceTimersByTimeAsync(1_600); });
    expect(pendingSignal?.aborted).toBe(false);

    await act(async () => root.unmount());
    expect(pendingSignal?.aborted).toBe(true);
  });

  it("shows 全部暂停 / 恢复 text button on the right of the header and triggers onTogglePause", async () => {
    vi.mocked(fetchBoard).mockResolvedValue(sampleBoard());
    const onTogglePause = vi.fn();
    const { props } = await renderBoard({ paused: false, onTogglePause });

    const pauseBtn = container.querySelector<HTMLButtonElement>(".tb-head .tb-pause-btn");
    expect(pauseBtn).not.toBeNull();
    expect(pauseBtn!.textContent?.trim()).toBe("全部暂停");
    await act(async () => { pauseBtn!.click(); });
    expect(onTogglePause).toHaveBeenCalledWith(true);

    await act(async () => {
      root.render(<TaskBoard {...props} paused={true} onTogglePause={onTogglePause} />);
    });
    const resumeBtn = container.querySelector<HTMLButtonElement>(".tb-head .tb-pause-btn");
    expect(resumeBtn!.textContent?.trim()).toBe("恢复");
    await act(async () => { resumeBtn!.click(); });
    expect(onTogglePause).toHaveBeenCalledWith(false);
  });

  it("shows the full message before enabling approval for only that waiting item", async () => {
    const request = permissionRequest({
      key: LEAD_KEY, tool: "nexbot:message:confirm", summary: "发给乙", always: true, createdAt: NOW,
      detail: "甲 (wb-a) → 乙 (wb-b)\n\n正文".padEnd(4000, "字"),
    });
    vi.mocked(fetchBoard).mockResolvedValue({ at: NOW, dispatches: [], runs: [], waiting: [{
      id: "request:" + request.id, sessionKey: LEAD_KEY, sessionTitle: "甲", kind: "request",
      requestId: request.id, requestKind: "permission", tool: request.tool, text: request.summary, since: NOW,
    }] });
    const onAnswerRequest = vi.fn().mockResolvedValue({ outcome: "ok" });
    await renderBoard({ requestFor: () => request, onAnswerRequest });
    const row = container.querySelector(".tb-waiting-item")!;
    expect(row.textContent).toContain("发送会话消息");
    expect(row.textContent).toContain(request.summary);
    expect(row.textContent).not.toContain("同意发送");
    await act(async () => row.querySelector<HTMLButtonElement>(".tb-expand-btn")!.click());
    expect(row.querySelector(".na-message-confirm-text")?.textContent).toBe(request.detail);
    const choices = [...row.querySelectorAll<HTMLButtonElement>(".tb-waiting-btn:not([data-tone=muted])")];
    expect(choices.map(b => b.textContent)).toEqual(["同意发送", "拒绝"]);
    await act(async () => choices[0]!.click());
    expect(onAnswerRequest).toHaveBeenCalledExactlyOnceWith(LEAD_KEY, request.id, "allow", undefined);
  });

  it("opens the original session when approval details cannot be verified", async () => {
    vi.mocked(fetchBoard).mockResolvedValue({ at: NOW, dispatches: [], runs: [], waiting: [{
      id: "request:no-detail", sessionKey: LEAD_KEY, sessionTitle: "主控", kind: "request",
      requestId: "no-detail", requestKind: "permission", text: "删除知识库", since: NOW,
    }] });
    const onSelect = vi.fn();
    await renderBoard({ onSelect });
    const row = container.querySelector(".tb-waiting-item")!;
    expect(row.textContent).not.toContain("允许");
    await act(async () => [...row.querySelectorAll("button")].find(b => b.textContent === "打开会话")!.click());
    expect(onSelect).toHaveBeenCalledWith(LEAD_KEY);
  });

  it("renders waiting section at the top with inline actions, expand/collapse, row click and peek", async () => {
    const waiting: CliBoardWaitingItem[] = [
      {
        id: "request:req-perm",
        sessionKey: LEAD_KEY,
        sessionTitle: "主控会话",
        kind: "request",
        requestId: "req-perm",
        requestKind: "permission",
        tool: "Bash",
        text: "Bash：git push origin main --dry-run",
        since: NOW - 60_000,
      },
      {
        id: "request:req-single",
        sessionKey: DISP_KEY,
        sessionTitle: "鉴权修复会话",
        kind: "request",
        requestId: "req-single",
        requestKind: "question",
        tool: "AskUserQuestion",
        question: "选择目标环境？",
        options: ["灰度", "生产"],
        singleChoice: true,
        text: "选择目标环境？",
        since: NOW - 120_000,
      },
      {
        id: "request:req-multi",
        sessionKey: WORKER_KEY,
        sessionTitle: "后端工人会话",
        kind: "request",
        requestId: "req-multi",
        requestKind: "question",
        tool: "AskUserQuestion",
        question: "选择多项？",
        options: ["A", "B"],
        text: "选择多项？",
        since: NOW - 180_000,
      },
      {
        id: "decide:d-need",
        sessionKey: DISP_KEY,
        sessionTitle: "鉴权修复会话",
        kind: "decide",
        dispatchId: "d-need",
        text: "是否允许同时修改回调地址？",
        since: NOW - 240_000,
      },
      {
        id: "error:err-1",
        sessionKey: WORKER_KEY,
        sessionTitle: "后端工人会话",
        kind: "error",
        text: "rate limit exceeded",
        since: NOW - 300_000,
      },
    ];
    vi.mocked(fetchBoard)
      .mockResolvedValueOnce({ at: NOW, dispatches: [], runs: [], waiting })
      .mockResolvedValueOnce({ at: NOW + 500, dispatches: [], runs: [], waiting: waiting.filter((w) => w.id !== "request:req-single") })
      .mockResolvedValue({ at: NOW + 1_000, dispatches: [], runs: [], waiting: waiting.slice(2) });

    const onSelect = vi.fn();
    const onPeek = vi.fn();
    const onAnswerRequest = vi.fn().mockResolvedValue({ outcome: "ok" });
    const req = permissionRequest({
      key: LEAD_KEY, id: "req-perm", createdAt: NOW - 60_000, summary: "审核完整命令",
      detail: '{"command":"git push origin main --dry-run"}',
    });
    await renderBoard({ onSelect, onPeek, onAnswerRequest, requestFor: (key, id) => key === req.key && id === req.id ? req : undefined });

    // Waiting section renders even when dispatches and runs are empty
    const section = container.querySelector('section[aria-label="等你处理"]');
    expect(section).not.toBeNull();
    expect(container.querySelector(".tb-state")).toBeNull();
    const rows = section!.querySelectorAll(".tb-waiting-item");
    expect(rows).toHaveLength(5);

    expect(rows[0]!.textContent).not.toContain("允许");
    // Expand verbatim text on first row
    const firstText = rows[0]!.querySelector(".tb-waiting-text")!;
    expect(firstText.getAttribute("data-expanded")).toBeNull();
    await act(async () => rows[0]!.querySelector<HTMLButtonElement>(".tb-expand-btn")!.click());
    expect(firstText.getAttribute("data-expanded")).toBe("1");
    expect(rows[0]!.textContent).toContain("审核完整命令");

    // Click row main -> onSelect; click peek -> onPeek
    await act(async () => rows[0]!.querySelector<HTMLButtonElement>(".tb-row-main")!.click());
    expect(onSelect).toHaveBeenLastCalledWith(LEAD_KEY);
    const peekBtn = rows[0]!.querySelector<HTMLButtonElement>('[aria-label="速览"]')!;
    await act(async () => peekBtn.click());
    expect(onPeek).toHaveBeenLastCalledWith(LEAD_KEY, peekBtn);

    // Multi-question -> 「去回复」; decide -> 「去回复」; error -> 「打开」
    const multiBtn = [...rows[2]!.querySelectorAll<HTMLButtonElement>(".tb-waiting-btn")].find((b) => b.textContent === "去回复")!;
    await act(async () => multiBtn.click());
    expect(onSelect).toHaveBeenLastCalledWith(WORKER_KEY);

    const decideBtn = [...rows[3]!.querySelectorAll<HTMLButtonElement>(".tb-waiting-btn")].find((b) => b.textContent === "去回复")!;
    await act(async () => decideBtn.click());
    expect(onSelect).toHaveBeenLastCalledWith(DISP_KEY);

    const errBtn = [...rows[4]!.querySelectorAll<HTMLButtonElement>(".tb-waiting-btn")].find((b) => b.textContent === "打开")!;
    await act(async () => errBtn.click());
    expect(onSelect).toHaveBeenLastCalledWith(WORKER_KEY);

    // Single-choice question -> clicking option answers inline with exact question key
    const optBtn = [...rows[1]!.querySelectorAll<HTMLButtonElement>(".tb-waiting-btn")].find((b) => b.textContent === "灰度")!;
    await act(async () => optBtn.click());
    expect(onAnswerRequest).toHaveBeenCalledWith(DISP_KEY, "req-single", "allow", { "选择目标环境？": "灰度" });

    // Permission request -> 「允许」 calls onAnswerRequest
    const livePermRow = container.querySelectorAll(".tb-waiting-item")[0]!;
    const allowBtn = [...livePermRow.querySelectorAll<HTMLButtonElement>(".tb-waiting-btn")].find((b) => b.textContent === "允许")!;
    await act(async () => allowBtn.click());
    expect(onAnswerRequest).toHaveBeenCalledWith(LEAD_KEY, "req-perm", "allow", undefined);
  });

  it("snoozes waiting items for 1 hour per account and reappears when content changes or snooze expires", async () => {
    vi.useFakeTimers();
    vi.setSystemTime(NOW);
    const permItem: CliBoardWaitingItem = {
      id: "request:req-s1",
      sessionKey: LEAD_KEY,
      sessionTitle: "主控会话",
      kind: "request",
      requestId: "req-s1",
      requestKind: "permission",
      tool: "Bash",
      text: "Bash：npm test",
      since: NOW - 10_000,
    };
    const changedItem: CliBoardWaitingItem = {
      ...permItem,
      id: "request:req-s2",
      requestId: "req-s2",
      text: "Bash：npm run deploy",
      since: NOW + 5_000,
    };

    vi.mocked(fetchBoard)
      .mockResolvedValueOnce({ at: NOW, dispatches: [], runs: [], waiting: [permItem] })
      .mockResolvedValueOnce({ at: NOW + 5_000, dispatches: [], runs: [], waiting: [changedItem] })
      .mockResolvedValue({ at: NOW + BOARD_SNOOZE_MS + 1_000, dispatches: [], runs: [], waiting: [permItem] });

    const { fakeStream } = await renderBoard({ storageScope: "core-a" });
    expect(container.querySelectorAll(".tb-waiting-item")).toHaveLength(1);

    // Click 「稍后」 -> section hides because it is now empty, persisted under account scope
    const snoozeBtn = [...container.querySelectorAll<HTMLButtonElement>(".tb-waiting-btn")].find((b) => b.textContent === "稍后")!;
    await act(async () => snoozeBtn.click());
    expect(container.querySelector('section[aria-label="等你处理"]')).toBeNull();
    expect(localStorage.getItem(`${BOARD_WAITING_SNOOZE_KEY}:core-a`)).toContain("request:req-s1");
    expect(localStorage.getItem(`${BOARD_WAITING_SNOOZE_KEY}:core-b`)).toBeNull();

    // New request push triggers debounced reload -> new request id reappears immediately
    fakeStream.emit({
      type: "message",
      message: {
        type: "requests",
        key: LEAD_KEY,
        requests: [{ id: "req-s2", key: LEAD_KEY, kind: "permission", tool: "Bash", summary: "npm run deploy", createdAt: NOW + 5_000, expiresAt: NOW + 60_000 }],
      },
    });
    await act(async () => { await vi.advanceTimersByTimeAsync(1_600); });
    expect(container.querySelectorAll(".tb-waiting-item")).toHaveLength(1);
    expect(container.querySelector(".tb-waiting-text")?.textContent).toBe("Bash：npm run deploy");

    // Advance system clock past 1 hour and trigger one periodic poll -> original snoozed item reappears
    vi.setSystemTime(NOW + BOARD_SNOOZE_MS + 1_000);
    await act(async () => { await vi.advanceTimersByTimeAsync(15_000); });
    expect(container.querySelectorAll(".tb-waiting-item")).toHaveLength(1);
    expect(container.querySelector(".tb-waiting-text")?.textContent).toBe("Bash：npm test");
  });

  it("refreshes board on requests/request.resolved and attention error changes, and reports answerRequest errors", async () => {
    vi.useFakeTimers();
    const permItem: CliBoardWaitingItem = {
      id: "request:req-err",
      sessionKey: LEAD_KEY,
      sessionTitle: "主控会话",
      kind: "request",
      requestId: "req-err",
      requestKind: "permission",
      tool: "Bash",
      text: "Bash：rm -rf tmp",
      since: NOW - 1_000,
    };
    vi.mocked(fetchBoard).mockResolvedValue({ at: NOW, dispatches: [], runs: [], waiting: [permItem] });
    vi.mocked(answerRequest).mockRejectedValueOnce(new CliApiError("gone", "not_found", 404));

    const { fakeStream } = await renderBoard({ permissionDetail: () => "rm -rf tmp" });
    expect(fetchBoard).toHaveBeenCalledTimes(1);

    // Fallback answerRequest error surfaces concise message and triggers reload
    await act(async () => container.querySelector<HTMLButtonElement>(".tb-expand-btn")!.click());
    const denyBtn = [...container.querySelectorAll<HTMLButtonElement>(".tb-waiting-btn")].find((b) => b.textContent === "拒绝")!;
    await act(async () => denyBtn.click());
    expect(answerRequest).toHaveBeenCalledWith("req-err", "deny", undefined);
    expect(container.querySelector(".tb-waiting-error")?.textContent).toBe("请求已处理或已过期");
    expect(fetchBoard).toHaveBeenCalledTimes(2);

    // request.resolved triggers debounced reload
    fakeStream.emit({ type: "message", message: { type: "request.resolved", key: LEAD_KEY, id: "req-err", by: "terminal" } });
    await act(async () => { await vi.advanceTimersByTimeAsync(1_600); });
    expect(fetchBoard).toHaveBeenCalledTimes(3);

    // attention entering error phase triggers debounced reload
    fakeStream.emit({
      type: "message",
      message: {
        type: "attention",
        needsYou: 1,
        unread: 0,
        sessions: [{ key: WORKER_KEY, phase: "error", rank: 0, counted: true, since: NOW + 10_000, error: "boom" }],
      },
    });
    await act(async () => { await vi.advanceTimersByTimeAsync(1_600); });
    expect(fetchBoard).toHaveBeenCalledTimes(4);
  });

  it("preserves visible collaboration progress on disconnect, aborts stale reads, and reloads immediately on reconnect", async () => {
    vi.useFakeTimers();
    let staleSignal: AbortSignal | undefined;
    let resolveStale!: (board: CliBoard) => void;
    const recoveredBoard: CliBoard = {
      at: NOW + 5_000,
      dispatches: sampleBoard().dispatches,
      runs: [
        {
          id: "run-recovered",
          leadKey: LEAD_KEY,
          title: "重连后最新协作",
          status: "active",
          createdAt: NOW + 1_000,
          updatedAt: NOW + 5_000,
          tasks: [],
        },
      ],
    };
    vi.mocked(fetchBoard)
      .mockResolvedValueOnce(sampleBoard())
      .mockImplementationOnce((signal) => {
        staleSignal = signal;
        return new Promise<CliBoard>((resolve) => { resolveStale = resolve; });
      })
      .mockResolvedValueOnce(recoveredBoard);

    const { fakeStream } = await renderBoard();
    expect(fetchBoard).toHaveBeenCalledTimes(1);
    expect(container.querySelector(".tb-run-title")?.textContent).toBe("任务总览联调");

    // Start an in-flight refresh before Core restarts.
    fakeStream.emit({ type: "message", message: { type: "cli.team", runs: [] } });
    await act(async () => { await vi.advanceTimersByTimeAsync(1_600); });
    expect(fetchBoard).toHaveBeenCalledTimes(2);
    expect(staleSignal?.aborted).toBe(false);

    // Transient disconnect aborts the pre-disconnect read without wiping the visible board.
    await act(async () => {
      fakeStream.emit({ type: "status", status: "reconnecting" });
    });
    expect(staleSignal?.aborted).toBe(true);
    expect(container.querySelector(".tb-run-title")?.textContent).toBe("任务总览联调");
    expect(container.querySelectorAll(".tb-dispatch-item")).toHaveLength(2);

    // A late empty resolution from the aborted pre-disconnect request must not overwrite the screen.
    await act(async () => {
      resolveStale({ at: NOW + 100, dispatches: [], runs: [] });
      await Promise.resolve();
    });
    expect(container.querySelector(".tb-run-title")?.textContent).toBe("任务总览联调");

    // Reconnect immediately triggers a fresh authoritative board load without waiting for the 15s poll.
    await act(async () => {
      fakeStream.emit({ type: "status", status: "open" });
      await Promise.resolve();
    });
    expect(fetchBoard).toHaveBeenCalledTimes(3);
    expect(container.querySelector(".tb-run-title")?.textContent).toBe("重连后最新协作");
  });
});
