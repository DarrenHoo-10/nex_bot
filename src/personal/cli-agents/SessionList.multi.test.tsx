// @vitest-environment happy-dom
// SessionList 进行中 section with an attention snapshot present, the row
// menu's owner actions, and peek / pin entry points (row menu + Spacebar).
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
const activeTitles = () => [...container.querySelectorAll(".na-active .cli-row-title")].map((el) => el.textContent);
const treeTitles = () => [...container.querySelectorAll(".cli-device .cli-row-title")].map((el) => el.textContent);

async function search(value: string) {
  if (!container.querySelector(".na-search input")) await click(container.querySelector('[aria-label="搜索会话"]'));
  const input = container.querySelector<HTMLInputElement>(".na-search input")!;
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(input, value);
    input.dispatchEvent(new Event("input", { bubbles: true }));
  });
}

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

describe("进行中 with an attention snapshot", () => {
  it("lists only running and waiting sessions, newest first, with no phase filters or owner marks", async () => {
    const owner = { botId: "owner", name: "阿青", origin: "linked" } as const;
    const failed = row("a", "失败会话", { lastActivityAt: recent - 1 });
    const done = row("b", "新结果", { lastActivityAt: recent - 2 });
    const running = row("c", "运行中", { state: "running", lastActivityAt: recent - 3 });
    const waiting = row("d", "等回复", { state: "waiting", lastActivityAt: recent - 4 });
    const attention = snapshotOf(view(failed, "error", { owner }), view(done, "done"), view(running, "working", { owner }), view(waiting, "needs_you"));
    const orders: CliSessionKey[][] = [];
    await mount([failed, done, running, waiting], { attention, onVisibleOrder: (keys) => orders.push(keys) });
    expect(container.querySelector('.na-active[aria-label="进行中"]')).toBeTruthy();
    expect(activeTitles()).toEqual(["运行中", "等回复"]);
    expect(container.querySelector(".na-attention-filters, .na-read-all, .na-owner-avatar")).toBeNull();
    expect(container.querySelector('[aria-label="有新结果"]')).toBeNull();
    // keyboard switching walks the rows in display order: 进行中 first, then the tree
    expect(orders.at(-1)?.slice(0, 2)).toEqual([running.key, waiting.key]);
    expect(treeTitles()).toEqual(expect.arrayContaining(["失败会话", "新结果", "运行中", "等回复"]));
  });

  it("hides 进行中 while searching; the tree shows the hits", async () => {
    const login = row("a", "修复登录", { state: "running" });
    const other = row("b", "支付接口", { state: "running" });
    await mount([login, other], { attention: snapshotOf(view(login, "working"), view(other, "working")) });
    expect(activeTitles()).toEqual(["修复登录", "支付接口"]);
    await search("登录");
    expect(container.querySelector(".na-active")).toBeNull();
    expect(treeTitles()).toEqual(["修复登录"]);
  });

  it("keeps 更换负责 Bot and 取消派活 in the row menu", async () => {
    const owner = { botId: "owner", name: "阿青", origin: "linked" } as const;
    const s = row("a", "派活会话");
    const attention = snapshotOf(view(s, "dispatched", { owner, dispatch: { id: "d1", botId: owner.botId, title: "核对导航", status: "running", reworkCount: 0, doneWhen: [] } }));
    const onChangeOwner = vi.fn(), onCancelDispatch = vi.fn();
    await act(async () => {
      root.render(createElement(SessionList, {
        groups: groupSessions([device()], [s], true), selectedKey: null, attention, onSelect, onNew, reloadSessions: async () => {},
        bots: [{ id: owner.botId, name: owner.name }, { id: "other", name: "小林" }], onChangeOwner, onCancelDispatch,
      }));
    });
    await click(container.querySelector('[aria-label="派活会话的操作"]'));
    const items = [...document.body.querySelectorAll<HTMLButtonElement>('[role="menu"] [role="menuitem"]')].map((el) => el.textContent);
    expect(items).toContain("改由…负责");
    expect(items.some((text) => text?.includes("取消派活"))).toBe(true);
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
