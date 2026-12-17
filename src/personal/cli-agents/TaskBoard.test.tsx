// @vitest-environment happy-dom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { CliSessionKey } from "../../../shared/cli-agents";
import type { CliBoard } from "../../../shared/cli-board";
import { acceptDispatch, cancelDispatch, CliApiError, fetchBoard } from "./api";
import { session } from "./fixtures";
import type { CliStream, StreamEvent } from "./stream";
import { TaskBoard, type TaskBoardProps } from "./TaskBoard";

vi.mock("./api", async (original) => {
  const actual = await original<typeof import("./api")>();
  return {
    ...actual,
    fetchBoard: vi.fn(),
    acceptDispatch: vi.fn().mockResolvedValue({ ok: true, accepted: true }),
    cancelDispatch: vi.fn().mockResolvedValue({ ok: true, cancelled: true }),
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
        status: "accepted",
        reworkCount: 0,
        doneWhen: ["同步更新 README"],
        checks: [],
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
    expect(dispatchItems[0]!.textContent).toContain("返工 1/2");
    expect(dispatchItems[0]!.textContent).toContain("5 分钟前");
    expect(dispatchItems[0]!.querySelector(".tb-dispatch-question")?.textContent).toBe("是否允许同时修改回调地址？");

    // Second dispatch has reworkCount === 0: should not show "返工"
    expect(dispatchItems[1]!.querySelector(".tb-dot")?.getAttribute("data-status")).toBe("running");
    expect(dispatchItems[1]!.textContent).not.toContain("返工");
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
    expect(endedDispatches[0]!.querySelector(".tb-dot")?.getAttribute("data-status")).toBe("accepted");
    // Accepted dispatch shows checked read-only criteria when expanded
    await act(async () => endedDispatches[0]!.querySelector<HTMLButtonElement>(".tb-expand-btn")!.click());
    expect(endedDispatches[0]!.querySelector('.tb-criteria .tb-check[data-checked="1"]')).not.toBeNull();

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
    expect(container.querySelector(".tb-banner")?.textContent).toContain("刷新超时");
    expect(container.querySelector(".tb-dispatch-item")).not.toBeNull();
  });

  it("shows checks and lets the owner accept only the dispatch awaiting a decision", async () => {
    vi.mocked(fetchBoard).mockResolvedValueOnce(sampleBoard()).mockResolvedValueOnce({ at: NOW + 1, dispatches: [], runs: [] });
    await renderBoard();
    const [question, running] = container.querySelectorAll(".tb-dispatch-item");
    expect([...question!.querySelectorAll(".tb-task-sub")].map((el) => el.textContent)).toEqual(["✓ git:clean", "✗ file:out · 文件不存在"]);
    expect(running!.textContent).not.toContain("算完成");
    const accept = [...question!.querySelectorAll("button")].find((b) => b.textContent === "算完成")!;
    await act(async () => accept.click());
    expect(acceptDispatch).toHaveBeenCalledWith("d-need");
    expect(fetchBoard).toHaveBeenCalledTimes(2);
  });

  it("cancels an open dispatch from the board after confirmation (#2)", async () => {
    vi.mocked(fetchBoard)
      .mockResolvedValueOnce(sampleBoard())
      .mockResolvedValueOnce({ at: NOW + 1000, dispatches: [], runs: [] });
    vi.mocked(cancelDispatch).mockClear();
    await renderBoard();

    const firstDispatch = container.querySelectorAll(".tb-dispatch-item")[0]!;
    const cancelBtn = [...firstDispatch.querySelectorAll("button")].find((b) => b.textContent === "取消这一单")!;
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
});
