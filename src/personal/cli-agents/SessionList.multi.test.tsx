// @vitest-environment happy-dom
// SessionList attention status filters, keeping "需要关注" during search,
// and peek / pin entry points (row menu + Spacebar).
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
const filterButtons = () => [...container.querySelectorAll<HTMLButtonElement>(".na-attention-filter")];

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

describe("attention status filters", () => {
  it("orders asked between decide and done and includes it in 新结果", async () => {
    const done = row("n", "测试完成");
    const asked = row("q", "确认输入");
    const decide = row("d", "架构方案");
    const attention = snapshotOf(view(done, "done", { since: 300 }), view(asked, "asked"), view(decide, "decide"));
    await mount([done, asked, decide], { attention });
    expect(activeTitles()).toEqual(["架构方案", "确认输入", "测试完成"]);
    for (const scope of [".na-active", ".cli-device"]) {
      const btn = container.querySelector(`${scope} [title="确认输入"]`)!;
      expect(btn.querySelector('.cli-waiting-tag[data-tone="done"]')?.textContent).toBe("在问你");
      if (scope === ".na-active") expect(btn.getAttribute("aria-label")).toBe("确认输入 · alpha");
    }
    const results = filterButtons().find(btn => btn.dataset.filter === "done")!;
    expect(results.textContent).toBe("新结果2");
    await click(results);
    expect(activeTitles()).toEqual(["确认输入", "测试完成"]);
  });

  it("lists only non-zero filters (merging dispatched+reviewing), collapses projects when active, and clears on re-click or Escape", async () => {
    const err = row("e", "构建报错");
    const wait = row("w", "等你批准");
    const dec = row("d", "架构方案");
    const done = row("n", "测试完成");
    const disp = row("p", "派活中一");
    const rev = row("r", "验收中二");
    const work = row("k", "普通运行", { state: "running" });
    const idle = row("i", "日常对话");

    const attention = snapshotOf(
      view(err, "error"),
      view(wait, "needs_you"),
      view(dec, "decide"),
      view(done, "done"),
      view(disp, "dispatched"),
      view(rev, "reviewing"),
      view(work, "working"),
      view(idle, "idle"),
    );

    await mount([err, wait, dec, done, disp, rev, work, idle], { attention });

    expect(filterButtons().map((btn) => btn.textContent)).toEqual([
      "出错1",
      "等你处理1",
      "待你决定1",
      "新结果1",
      "派活中2",
    ]);
    expect(treeTitles().length).toBe(8);

    // Click "派活中" -> shows dispatched + reviewing only, collapses project tree.
    const dispatchBtn = filterButtons().find((btn) => btn.dataset.filter === "dispatched")!;
    await click(dispatchBtn);
    expect(dispatchBtn.getAttribute("aria-pressed")).toBe("true");
    expect(activeTitles()).toEqual(["派活中一", "验收中二"]);
    expect(container.querySelector(".cli-device")).toBeNull();

    // Re-click cancels filter and restores project tree.
    await click(dispatchBtn);
    expect(dispatchBtn.getAttribute("aria-pressed")).toBe("false");
    expect(activeTitles()).toHaveLength(7);
    expect(container.querySelector(".cli-device")).not.toBeNull();

    // Filter by "出错" then cancel via Escape.
    const errBtn = filterButtons().find((btn) => btn.dataset.filter === "error")!;
    await click(errBtn);
    expect(activeTitles()).toEqual(["构建报错"]);
    expect(container.querySelector(".cli-device")).toBeNull();

    // Escape outside the list (e.g. in an external composer textarea) must NOT clear the active filter (#18).
    const outsideInput = document.createElement("textarea");
    document.body.appendChild(outsideInput);
    outsideInput.focus();
    await act(async () => {
      outsideInput.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true }));
    });
    expect(activeTitles()).toEqual(["构建报错"]);
    outsideInput.remove();

    // Escape inside the list clears the filter and restores project tree.
    const listNav = container.querySelector<HTMLElement>(".cli-list")!;
    errBtn.focus();
    await act(async () => {
      listNav.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true }));
    });
    expect(activeTitles()).toHaveLength(7);
    expect(container.querySelector(".cli-device")).not.toBeNull();
  });

  it("keeps the selected done/error session anchored in place even after its phase flips to idle, both unfiltered and filtered (#15)", async () => {
    const a = row("a", "结果甲");
    const b = row("b", "结果乙");
    const c = row("c", "报错丙");
    let currentKey: CliSessionKey | null = null;
    let lastVisibleOrder: CliSessionKey[] = [];

    const renderWith = (attention: AttentionSnapshot, selectedKey: CliSessionKey | null) => {
      currentKey = selectedKey;
      return mount([a, b, c], {
        attention,
        selectedKey,
        onSelect: (k) => { currentKey = k; },
        onVisibleOrder: (keys) => { lastVisibleOrder = keys; },
      });
    };

    const initial = snapshotOf(view(c, "error", { since: 100 }), view(a, "done", { since: 200 }), view(b, "done", { since: 150 }));
    await renderWith(initial, null);
    expect(activeTitles()).toEqual(["报错丙", "结果甲", "结果乙"]);

    // Select "结果甲" (index 1); then simulate useSeen flipping it to idle.
    await renderWith(initial, a.key);
    const afterSeenA = snapshotOf(view(c, "error", { since: 100 }), view(b, "done", { since: 150 }));
    await renderWith(afterSeenA, a.key);
    // "结果甲" stays anchored at index 1 in 「需要关注」, so ⌥⌘↓ / Ctrl+Alt+↓ continues to "结果乙".
    expect(activeTitles()).toEqual(["报错丙", "结果甲", "结果乙"]);
    expect(lastVisibleOrder.slice(0, 3)).toEqual([c.key, a.key, b.key]);

    // Switching selection to "结果乙" releases "结果甲" from 「需要关注」.
    await renderWith(afterSeenA, b.key);
    expect(activeTitles()).toEqual(["报错丙", "结果乙"]);

    // Filter by "新结果" while "结果乙" is selected; even when "结果乙" becomes idle, it stays anchored until deselected.
    const doneBtn = filterButtons().find((btn) => btn.dataset.filter === "done")!;
    await click(doneBtn);
    expect(activeTitles()).toEqual(["结果乙"]);
    const allSeen = snapshotOf(view(c, "error", { since: 100 }));
    await renderWith(allSeen, b.key);
    expect(activeTitles()).toEqual(["结果乙"]);
    expect(currentKey).toBe(b.key);
  });

  it("hides zero-count pills, hides the whole row when all 5 counts are zero, and hides filters when section is folded", async () => {
    const work = row("k", "正在运行", { state: "running" });
    const wait = row("w", "待处理");

    // Only working -> all 5 filter counts are 0 -> entire filter row hidden.
    await mount([work], { attention: snapshotOf(view(work, "working")) });
    expect(container.querySelector(".na-attention-filters")).toBeNull();

    // Add one needs_you -> only that pill renders.
    await mount([work, wait], { attention: snapshotOf(view(work, "working"), view(wait, "needs_you")) });
    expect(filterButtons().map((btn) => btn.textContent)).toEqual(["等你处理1"]);

    // Activating filter then folding section hides filters and restores project tree.
    await click(filterButtons()[0]!);
    expect(container.querySelector(".cli-device")).toBeNull();
    await click(container.querySelector(".na-section-head"));
    expect(container.querySelector(".na-attention-filters")).toBeNull();
    expect(container.querySelector(".cli-device")).not.toBeNull();
  });

  it("auto-clears the active filter when its count drops to zero", async () => {
    const err = row("e", "报错会话");
    const work = row("k", "运行会话", { state: "running" });
    await mount([err, work], { attention: snapshotOf(view(err, "error"), view(work, "working")) });

    await click(filterButtons().find((btn) => btn.dataset.filter === "error")!);
    expect(activeTitles()).toEqual(["报错会话"]);
    expect(container.querySelector(".cli-device")).toBeNull();

    // Error resolves -> filter clears and project directory returns.
    await mount([err, work], { attention: snapshotOf(view(err, "idle"), view(work, "working")) });
    expect(container.querySelector(".na-attention-filters")).toBeNull();
    expect(activeTitles()).toEqual(["运行会话"]);
    expect(container.querySelector(".cli-device")).not.toBeNull();
  });
});

describe("search retains 需要关注", () => {
  it("keeps the attention section during search with only matching sessions (title and content hits)", async () => {
    vi.useFakeTimers();
    try {
      const loginWait = row("a", "修复登录", { cwd: String.raw`D:\work\alpha` });
      const payErr = row("b", "支付接口报错", { cwd: String.raw`D:\work\beta` });
      const idleLogin = row("c", "登录埋点", { cwd: String.raw`D:\work\alpha` });
      const attention = snapshotOf(
        view(loginWait, "needs_you"),
        view(payErr, "error"),
        view(idleLogin, "idle"),
      );

      await mount([loginWait, payErr, idleLogin], { attention });
      expect(activeTitles()).toEqual(["支付接口报错", "修复登录"]);

      // Search by title: only matching attention session stays in 需要关注.
      await search("登录");
      expect(activeTitles()).toEqual(["修复登录"]);
      expect(treeTitles()).toEqual(["修复登录", "登录埋点"]);

      // Search matching no attention session hides 需要关注 cleanly while tree still shows hits.
      await search("埋点");
      expect(container.querySelector(".na-active")).toBeNull();
      expect(treeTitles()).toEqual(["登录埋点"]);

      // Content search hit matches an attention session even when title does not contain query.
      searchSessions.mockResolvedValue([{ key: payErr.key, snippet: "…扫码回调超时…" }]);
      await search("扫码");
      await act(async () => { await vi.advanceTimersByTimeAsync(350); });
      expect(activeTitles()).toEqual(["支付接口报错"]);
      expect(container.querySelector(".na-active .na-snippet")?.textContent).toBe("…扫码回调超时…");
    } finally {
      vi.useRealTimers();
    }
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
