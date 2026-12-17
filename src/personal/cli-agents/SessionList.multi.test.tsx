// @vitest-environment happy-dom
// SessionList 进行中 section with an attention snapshot present, the row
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

const ranks = { error: 0, needs_you: 10, decide: 11, done: 20, working: 30, dispatched: 31, reviewing: 32, idle: 40 } as const;
function view(s: ReturnType<typeof session>, phase: CliAttentionView["phase"], extra: Partial<CliAttentionView> = {}): CliAttentionView {
  return { key: s.key, phase, rank: ranks[phase], since: 100, counted: ranks[phase] < 20, ...extra };
}
function snapshotOf(...views: CliAttentionView[]): AttentionSnapshot {
  return {
    byKey: new Map(views.map((entry) => [entry.key, entry])),
    needsYou: views.filter((entry) => entry.counted).length,
    unread: views.filter((entry) => entry.phase === "done").length,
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
  options: Partial<Pick<SessionListProps, "attention" | "selectedKey" | "onSelect" | "onVisibleOrder" | "onPeek" | "onPin" | "canSpacePeek">> = {},
) {
  await act(async () => {
    root.render(createElement(SessionList, {
      groups: groupSessions([device()], sessions, true),
      selectedKey: options.selectedKey ?? null,
      attention: options.attention,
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
    expect(container.querySelector('[aria-label="有新结果"]')).toBeNull();
    expect(treeTitles()).toEqual(["失败会话", "新结果", "运行中", "等回复"]);
    expect(orders.at(-1)).toEqual([failed.key, done.key, running.key, waiting.key]);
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
