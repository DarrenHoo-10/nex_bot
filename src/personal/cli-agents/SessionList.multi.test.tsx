// @vitest-environment happy-dom
// SessionList statuses and search with an attention snapshot present, the row
// menu's 取消派活, and peek / pin entry points (row menu + Spacebar).
import { act, createElement } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { CliSessionKey } from "../../../shared/cli-agents";
import type { AttentionSnapshot, CliAttentionView } from "./attention";
import { device, session } from "./fixtures";
import { groupSessions } from "./session-model";
import { SessionList, type SessionListProps } from "./SessionList";

const searchSessions = vi.hoisted(() => vi.fn(async (_query: string, _signal?: AbortSignal): Promise<{ key: CliSessionKey; snippet: string }[]> => []));
vi.mock("./api", async (original) => ({ ...(await original<typeof import("./api")>()), searchSessions }));

const ranks = { error: 0, needs_you: 10, decide: 11, asked: 15, done: 20, working: 30, dispatched: 31, reviewing: 32, idle: 40 } as const;
function view(s: ReturnType<typeof session>, phase: CliAttentionView["phase"], extra: Partial<CliAttentionView> = {}): CliAttentionView {
  return { key: s.key, phase, rank: ranks[phase], since: 100, counted: ranks[phase] <= ranks.decide, ...extra };
}
function snapshotOf(...views: CliAttentionView[]): AttentionSnapshot {
  return {
    byKey: new Map(views.map((entry) => [entry.key, entry])),
    needsYou: views.filter((entry) => entry.counted).length,
    unread: views.filter((entry) => entry.phase === "done" || entry.phase === "asked").length,
  };
}

let root: Root;
let container: HTMLDivElement;
const onSelect = vi.fn();
const onNew = vi.fn();
const onPeek = vi.fn();
const onPin = vi.fn();

const recent = Date.now();
const row = (nativeId: string, title: string, extra: Parameters<typeof session>[0] = {}) =>
  session({ nativeId, title, lastActivityAt: recent, ...extra });

async function mount(
  sessions: ReturnType<typeof session>[],
  options: Partial<Pick<SessionListProps, "tasks" | "attention" | "selectedKey" | "onSelect" | "onVisibleOrder" | "onPeek" | "onPin" | "canSpacePeek">> = {},
) {
  await act(async () => {
    root.render(createElement(SessionList, {
      groups: groupSessions([device()], sessions, true),
      selectedKey: options.selectedKey ?? null,
      attention: options.attention,
      tasks: options.tasks,
      onSelect: options.onSelect ?? onSelect,
      onVisibleOrder: options.onVisibleOrder,
      onPeek: options.onPeek,
      onPin: options.onPin,
      canSpacePeek: options.canSpacePeek,
      onNew,
      reloadSessions: async () => {},
    }));
  });
}

const click = (element: Element | null) => act(async () => { (element as HTMLElement).click(); });
const treeTitles = () => [...container.querySelectorAll(".cli-device .cli-row-title")].map((el) => el.textContent);

beforeEach(() => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  localStorage.clear();
  localStorage.setItem("nexagent.timeSort", "0");
  onSelect.mockReset();
  onNew.mockReset();
  onPeek.mockReset();
  onPin.mockReset();
  searchSessions.mockReset();
  searchSessions.mockResolvedValue([]);
  container = document.createElement("div");
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  document.body.querySelectorAll('[role="menu"], .modal-backdrop').forEach((el) => el.remove());
  vi.unstubAllGlobals();
});

describe("the list with an attention snapshot", () => {
  it("keeps both phone task counts separate from their collapsible labels", async () => {
    const media = window.matchMedia.bind(window);
    const match = vi.spyOn(window, "matchMedia").mockImplementation(query =>
      media(query === "(max-width: 720px)" ? "(min-width: 0px)" : query));
    try {
      const item = row("task", "检查进度");
      const tasks = { count: 128, selected: false, open: vi.fn() };
      await mount([item], { tasks, attention: snapshotOf(view(item, "working")) });
      const count = () => container.querySelector(".na-nav-tools .na-tasks-count")!;
      expect(count().firstChild?.textContent).toBe("128");
      expect(count().textContent).toBe("128 项进行中");
      await mount([item], { tasks, attention: snapshotOf(view(item, "needs_you")) });
      expect(count().firstChild?.textContent).toBe("1");
      expect(count().textContent).toBe("1 待处理");
      await click(count());
      expect(tasks.open).toHaveBeenCalledOnce();
    } finally {
      match.mockRestore();
    }
  });

  it("has no 进行中 section, phase filters or Bot marks; keyboard order follows the tree", async () => {
    const failed = row("a", "失败会话", { lastActivityAt: recent - 1 });
    const done = row("b", "新结果", { lastActivityAt: recent - 2 });
    const running = row("c", "运行中", { state: "running", lastActivityAt: recent - 3 });
    const waiting = row("d", "等回复", { state: "waiting", lastActivityAt: recent - 4 });
    const attention = snapshotOf(view(failed, "error"), view(done, "done"), view(running, "working"), view(waiting, "needs_you"));
    const orders: CliSessionKey[][] = [];
    await mount([failed, done, running, waiting], { attention, onVisibleOrder: (keys) => orders.push(keys) });
    expect(container.querySelector(".na-active")).toBeNull();
    expect(container.textContent).not.toContain("进行中");
    expect(container.querySelector(".na-attention-filters, .na-read-all, .na-owner-avatar")).toBeNull();
    expect(container.querySelector('[aria-label="有新结果"]')).toBeTruthy();
    expect(treeTitles()).toEqual(["失败会话", "新结果", "运行中", "等回复"]);
    expect(orders.at(-1)).toEqual([failed.key, done.key, running.key, waiting.key]);
  });

  it("filters new results in place, keeps the selected result after it is seen, and restores the tree", async () => {
    const done = row("n", "测试完成", { lastActivityAt: recent - 1 });
    const asked = row("q", "确认输入", { lastActivityAt: recent - 2 });
    const decide = row("d", "架构方案", { lastActivityAt: recent - 3 });
    const rows = [done, asked, decide];
    const attention = snapshotOf(view(done, "done"), view(asked, "asked"), view(decide, "decide"));
    await mount(rows, { attention });
    expect(container.querySelector('[title="确认输入"] .cli-waiting-tag[data-tone="done"]')?.textContent).toBe("在问你");
    await click(container.querySelector('[aria-label="搜索会话"]'));
    const results = container.querySelector('[data-filter="done"]')!;
    expect(results.textContent).toBe("新结果2");
    await click(results);
    expect(treeTitles()).toEqual(["测试完成", "确认输入"]);
    expect(container.querySelector('.cli-row[draggable="true"]')).toBeNull();
    await mount(rows, { attention, selectedKey: asked.key });
    await mount(rows, { attention: snapshotOf(view(done, "done"), view(asked, "idle"), view(decide, "decide")), selectedKey: asked.key });
    expect(treeTitles()).toEqual(["测试完成", "确认输入"]);
    await click(results);
    expect(treeTitles()).toEqual(["测试完成", "确认输入", "架构方案"]);
  });

  it("combines dispatched and reviewing in search and clears the filter on Escape", async () => {
    const rows = [row("d", "派活中一"), row("r", "验收中二"), row("i", "日常对话")];
    await mount(rows, { attention: snapshotOf(view(rows[0], "dispatched"), view(rows[1], "reviewing"), view(rows[2], "idle")) });
    await click(container.querySelector('[aria-label="搜索会话"]'));
    const filters = container.querySelectorAll(".na-attention-filters button");
    expect(filters).toHaveLength(1);
    expect(filters[0].textContent).toBe("派活中2");
    await click(filters[0]);
    expect(treeTitles()).not.toContain("日常对话");
    await act(async () => { filters[0].dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true })); });
    expect(treeTitles()).toContain("日常对话");
  });

  it("offers only 取消派活 in the row menu, and only for an open dispatch", async () => {
    const s = row("a", "派活会话"), idle = row("b", "空闲会话");
    const attention = snapshotOf(view(s, "dispatched", { dispatch: { id: "d1", botId: "b1", title: "核对导航", status: "running", reworkCount: 0, doneWhen: [] } }), view(idle, "idle"));
    const onCancelDispatch = vi.fn();
    await act(async () => {
      root.render(createElement(SessionList, {
        groups: groupSessions([device()], [s, idle], true), selectedKey: null, attention, onSelect, onNew, reloadSessions: async () => {}, onCancelDispatch,
      }));
    });
    const items = () => [...document.body.querySelectorAll<HTMLButtonElement>('[role="menu"] [role="menuitem"]')];
    await click(container.querySelector('[aria-label="派活会话的操作"]'));
    expect(items().map((el) => el.textContent).filter((text) => text?.includes("负责") || text?.includes("关联"))).toEqual([]);
    await click(items().find((el) => el.textContent?.includes("取消派活"))!);
    expect(onCancelDispatch).toHaveBeenCalledWith(s.key, "核对导航");
    await click(container.querySelector('[aria-label="空闲会话的操作"]'));
    expect(items().some((el) => el.textContent?.includes("取消派活"))).toBe(false);
  });
});

describe("peek and pin entry points", () => {
  it("adds 速览 and 在右侧打开 to row menu when provided, and hides 在右侧打开 when onPin is absent", async () => {
    const s = row("a", "排障会话");
    await mount([s], { onPeek, onPin });

    await click(container.querySelector('[aria-label="排障会话的操作"]'));
    const menuItems = [...document.body.querySelectorAll<HTMLButtonElement>('[role="menu"] [role="menuitem"]')];
    expect(menuItems.map((el) => el.textContent)).toContain("速览");
    expect(menuItems.map((el) => el.textContent)).toContain("在右侧打开");

    await click(menuItems.find((el) => el.textContent === "速览")!);
    expect(onPeek).toHaveBeenCalledWith(s.key, container.querySelector('[aria-label="排障会话的操作"]'));

    await click(container.querySelector('[aria-label="排障会话的操作"]'));
    const pinItem = [...document.body.querySelectorAll<HTMLButtonElement>('[role="menu"] [role="menuitem"]')]
      .find((el) => el.textContent === "在右侧打开")!;
    await click(pinItem);
    expect(onPin).toHaveBeenCalledWith(s.key);

    // Narrow viewport (no onPin) hides 在右侧打开 while keeping 速览.
    await mount([s], { onPeek });
    await click(container.querySelector('[aria-label="排障会话的操作"]'));
    const narrowItems = [...document.body.querySelectorAll<HTMLButtonElement>('[role="menu"] [role="menuitem"]')];
    expect(narrowItems.map((el) => el.textContent)).toContain("速览");
    expect(narrowItems.map((el) => el.textContent)).not.toContain("在右侧打开");
  });

  it("opens peek on Spacebar for a focused desktop row without selecting it, and skips when disabled", async () => {
    const s = row("a", "排障会话");
    await mount([s], { onPeek, canSpacePeek: true });

    const btn = container.querySelector<HTMLButtonElement>(".cli-row-main")!;
    btn.focus();
    let prevented = false;
    await act(async () => {
      const event = new KeyboardEvent("keydown", { key: " ", bubbles: true, cancelable: true });
      btn.dispatchEvent(event);
      prevented = event.defaultPrevented;
    });
    expect(prevented).toBe(true);
    expect(onPeek).toHaveBeenCalledWith(s.key, btn);
    expect(onSelect).not.toHaveBeenCalled();

    onPeek.mockReset();
    await mount([s], { onPeek, canSpacePeek: false });
    const narrowBtn = container.querySelector<HTMLButtonElement>(".cli-row-main")!;
    narrowBtn.focus();
    await act(async () => {
      narrowBtn.dispatchEvent(new KeyboardEvent("keydown", { key: " ", bubbles: true, cancelable: true }));
    });
    expect(onPeek).not.toHaveBeenCalled();
  });
});

describe("hidden mobile directory deferral", () => {
  it("defers row rerenders while inactive and keeps a clicked filtered result held when returning", async () => {
    localStorage.setItem("nexagent.timeSort", "1");
    const first = row("a", "第一条", { lastActivityAt: recent - 1 });
    const second = row("b", "第二条", { lastActivityAt: recent - 2 });
    const attention = snapshotOf(view(first, "done"), view(second, "idle"));
    const renderList = (sessions: ReturnType<typeof session>[], active: boolean, nextAttention = attention, selectedKey: CliSessionKey | null = null) =>
      act(async () => {
        root.render(createElement(SessionList, {
          groups: groupSessions([device()], sessions, true),
          active,
          selectedKey,
          attention: nextAttention,
          onSelect,
          onNew,
          reloadSessions: async () => {},
        }));
      });

    await renderList([first, second], true);
    await click(container.querySelector('[aria-label="搜索会话"]'));
    await click(container.querySelector('[data-filter="done"]'));
    expect([...container.querySelectorAll(".cli-row-title")].map((el) => el.textContent)).toEqual(["第一条"]);

    // Click while active (records held filter row), then hide the directory behind the session pane.
    await click(container.querySelector(".cli-row-main"));
    expect(onSelect).toHaveBeenCalledWith(first.key);
    const added = row("c", "隐藏期间新增", { lastActivityAt: recent });
    await renderList([first, second, added], false, snapshotOf(view(first, "idle"), view(second, "idle"), view(added, "done")), first.key);
    expect([...container.querySelectorAll(".cli-row-title")].map((el) => el.textContent)).toEqual(["第一条"]);

    // Returning to active flushes updates and preserves the clicked session in the active filter.
    await renderList([first, second, added], true, snapshotOf(view(first, "idle"), view(second, "idle"), view(added, "done")), first.key);
    expect([...container.querySelectorAll(".cli-row-title")].map((el) => el.textContent)).toEqual(["隐藏期间新增", "第一条"]);
  });

  it("keeps a clicked completed row held when async content search resolves while hidden", async () => {
    vi.useFakeTimers();
    try {
      localStorage.setItem("nexagent.timeSort", "1");
      let resolveSearch!: (hits: { key: CliSessionKey; snippet: string }[]) => void;
      searchSessions.mockImplementationOnce(() => new Promise((resolve) => { resolveSearch = resolve; }));
      const first = row("a", "第一条", { lastActivityAt: recent - 1 });
      const other = row("b", "第一项", { lastActivityAt: recent - 2 });
      const renderList = (active: boolean, nextAttention: AttentionSnapshot, selectedKey: CliSessionKey | null) =>
        act(async () => {
          root.render(createElement(SessionList, {
            groups: groupSessions([device()], [first, other], true),
            active,
            selectedKey,
            attention: nextAttention,
            onSelect,
            onNew,
            reloadSessions: async () => {},
          }));
        });

      await renderList(true, snapshotOf(view(first, "done"), view(other, "idle")), null);
      await click(container.querySelector('[aria-label="搜索会话"]'));
      await click(container.querySelector('[data-filter="done"]'));
      const input = container.querySelector<HTMLInputElement>('input[aria-label="搜索会话"]')!;
      await act(async () => {
        Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(input, "第一");
        input.dispatchEvent(new Event("input", { bubbles: true }));
      });
      await act(async () => { await vi.advanceTimersByTimeAsync(300); });
      expect(searchSessions).toHaveBeenCalledTimes(1);
      expect([...container.querySelectorAll(".cli-row-title")].map((el) => el.textContent)).toEqual(["第一条"]);

      // Click the title-matched row before content search resolves, then hide the directory.
      await click(container.querySelector(".cli-row-main"));
      expect(onSelect).toHaveBeenCalledWith(first.key);
      const seen = snapshotOf(view(first, "idle"), view(other, "idle"));
      await renderList(false, seen, first.key);

      // Resolving content search while hidden triggers an internal render with stale selectedKey.
      await act(async () => {
        resolveSearch([{ key: other.key, snippet: "第一项正文" }]);
        await Promise.resolve();
      });

      await renderList(true, seen, first.key);
      expect([...container.querySelectorAll(".cli-row-title")].map((el) => el.textContent)).toEqual(["第一条"]);
    } finally {
      vi.useRealTimers();
    }
  });
});
