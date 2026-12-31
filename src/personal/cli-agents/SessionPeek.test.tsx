// @vitest-environment happy-dom
// SessionPeek rendering, one-off item reading, dismissal/focus restoration,
// and CliAgentsWorkspace integration for desktop pin + peek.
import { act, createElement } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { CliItem } from "../../../shared/cli-agents";
import { CliApiError } from "./api";
import type { CliAttentionView } from "./attention";
import { assistantItem, device, permissionRequest, questionRequest, session, userItem } from "./fixtures";
import type { RequestRecord } from "./requests";
import { CliStream, type SocketLike } from "./stream";

const fixture = vi.hoisted(() => ({
  fetchSnapshot: vi.fn(),
  fetchTeams: vi.fn(async () => []),
  fetchTranslationEnabled: vi.fn(async () => false),
  fetchTranslationPolicy: vi.fn(async () => ({ enabled: false, auto: false })),
  fetchItems: vi.fn(),
  fetchQueue: vi.fn(),
  fetchGit: vi.fn(),
  fetchSummarySettings: vi.fn(),
  fetchNotes: vi.fn(),
  fetchStatsOverview: vi.fn(),
  fetchStatsQuotas: vi.fn(),
  answerRequest: vi.fn(),
}));

vi.mock("./api", async (importOriginal) => ({ ...(await importOriginal<typeof import("./api")>()), ...fixture }));
vi.mock("../AgentDesktop", () => ({ RichText: ({ value }: { value: string }) => createElement("p", null, value) }));

import { CliAgentsWorkspace } from "./CliAgentsWorkspace";
import { SessionPeek, extractPeekMessages, type SessionPeekProps } from "./SessionPeek";
import { PINNED_SESSIONS_KEY } from "./use-side-chats";

class FakeSocket implements SocketLike {
  binaryType = "blob";
  readyState = 0;
  onopen: SocketLike["onopen"] = null;
  onmessage: SocketLike["onmessage"] = null;
  onclose: SocketLike["onclose"] = null;
  onerror: SocketLike["onerror"] = null;
  sent: string[] = [];
  send(data: string | Uint8Array) { if (typeof data === "string") this.sent.push(data); }
  close() {}
  open() { this.readyState = 1; this.onopen?.({}); }
}

let root: Root;
let container: HTMLDivElement;
const flush = () => act(async () => { await new Promise((resolve) => setTimeout(resolve, 0)); });
const click = (element: Element | null) => act(async () => { (element as HTMLElement).click(); });

function stubViewport(width: number, height = 800) {
  vi.stubGlobal("innerWidth", width);
  vi.stubGlobal("innerHeight", height);
  vi.stubGlobal("matchMedia", (query: string) => {
    const min = /\(min-width:\s*(\d+)px\)/.exec(query);
    const max = /\(max-width:\s*(\d+)px\)/.exec(query);
    const matches = min ? width >= Number(min[1]) : max ? width <= Number(max[1]) : false;
    return {
      matches,
      media: query,
      addEventListener() {},
      removeEventListener() {},
      addListener() {},
      removeListener() {},
      dispatchEvent: () => false,
      onchange: null,
    } as unknown as MediaQueryList;
  });
}

beforeEach(() => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  vi.stubGlobal("ResizeObserver", class { observe() {} unobserve() {} disconnect() {} });
  HTMLElement.prototype.showPopover ??= function () {};
  HTMLElement.prototype.hidePopover ??= function () {};
  stubViewport(1280, 800);
  localStorage.clear();
  for (const fn of Object.values(fixture)) fn.mockReset();
  fixture.fetchItems.mockResolvedValue({ items: [], more: false });
  fixture.fetchTeams.mockResolvedValue([]);
  fixture.fetchTranslationEnabled.mockResolvedValue(false);
  fixture.fetchTranslationPolicy.mockResolvedValue({ enabled: false, auto: false });
  fixture.fetchQueue.mockResolvedValue({ workbenchId: "wb", sessionKey: "dev1:claude:s1", paused: false, entries: [] });
  fixture.fetchGit.mockResolvedValue({});
  fixture.fetchSummarySettings.mockResolvedValue({ available: false });
  fixture.fetchNotes.mockResolvedValue([]);
  fixture.fetchStatsOverview.mockResolvedValue(null);
  fixture.fetchStatsQuotas.mockResolvedValue(null);
  container = document.createElement("div");
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  document.body.querySelectorAll(".na-peek, .na-peek-backdrop, [role='menu'], [data-test-trigger]").forEach((el) => el.remove());
  vi.unstubAllGlobals();
});

describe("extractPeekMessages", () => {
  it("extracts latest non-team user line and latest final assistant reply", () => {
    const items: CliItem[] = [
      userItem("u1", 1, "第一问"),
      assistantItem("a1", 2, "第一答"),
      userItem("u2", 3, "第二问\n带换行"),
      userItem("u-team", 4, "<!-- nexagent-team:{\"kind\":\"task\",\"heading\":\"派发\"} -->"),
      { kind: "assistant", id: "a-c", ts: 5, text: "思考过程", replyPhase: "commentary" },
      { kind: "assistant", id: "a-f", ts: 6, text: "最终纯文本回复\n第二行", replyPhase: "final" },
      { kind: "assistant", id: "a-art", ts: 7, text: "artifact", replyPhase: "artifact" },
    ];
    expect(extractPeekMessages(items)).toEqual({
      lastUser: "第二问 带换行",
      lastReply: "最终纯文本回复\n第二行",
    });
  });
});

describe("SessionPeek component", () => {
  const s = session({ nativeId: "s1", title: "修复登录", state: "waiting" });
  const attention: CliAttentionView = {
    key: s.key,
    phase: "decide",
    rank: 11,
    counted: true,
    since: 100,
    dispatch: {
      id: "d1",
      botId: "b1",
      title: "重构鉴权流程",
      status: "needs_user",
      reworkCount: 1,
      question: "是否保留旧 cookie 兼容？",
      doneWhen: ["测试通过"],
    },
  };
  const requests: RequestRecord[] = [
    { view: permissionRequest({ id: "p1", key: s.key, tool: "Bash", summary: "pnpm test" }), closed: false },
    { view: questionRequest({ id: "q1", key: s.key }), closed: false },
  ];

  async function renderPeek(overrides: Partial<SessionPeekProps> = {}) {
    const trigger = document.createElement("button");
    trigger.dataset.testTrigger = "1";
    trigger.textContent = "触发器";
    trigger.getBoundingClientRect = () => new DOMRect(40, 120, 200, 32);
    document.body.append(trigger);
    trigger.focus();

    const onOpen = vi.fn();
    const onPin = vi.fn();
    const onClose = vi.fn();

    await act(async () => {
      root.render(createElement(SessionPeek, {
        session: s,
        title: "修复登录",
        anchor: trigger,
        attention,
        requests,
        now: Date.now(),
        teamCounts: { working: 2, waiting: 1 },
        bots: [{ id: "b1", name: "阿青" }],
        onOpen,
        onPin,
        onClose,
        ...overrides,
      }));
    });
    return { trigger, onOpen, onPin, onClose };
  }

  it("uses the done tone and the question label for asked", async () => {
    fixture.fetchItems.mockResolvedValue({ items: [], more: false });
    await renderPeek({ attention: { key: s.key, phase: "asked", rank: 15, counted: false, since: 100 }, requests: [] });
    expect(document.body.querySelector('.na-peek-chip[data-tone="done"]')?.textContent).toBe("在问你");
  });

  it("shows skeleton while loading, then renders all peek sections and footer actions", async () => {
    let resolveItems!: (value: { items: CliItem[]; more: boolean }) => void;
    fixture.fetchItems.mockImplementation(() => new Promise((resolve) => { resolveItems = resolve; }));

    const { onOpen, onPin, onClose } = await renderPeek();
    const peek = document.body.querySelector<HTMLElement>(".na-peek")!;
    expect(peek).not.toBeNull();
    expect(peek.dataset.layout).toBe("anchored");
    expect(peek.querySelector(".na-peek-skeleton")).not.toBeNull();
    expect(document.activeElement).toBe(peek);

    // Header, dispatch, pending requests, team progress render immediately.
    expect(peek.textContent).toContain("修复登录");
    expect(peek.textContent).toContain("待你决定");
    expect(peek.textContent).toContain("阿青");
    expect(peek.textContent).toContain("重构鉴权流程");
    expect(peek.textContent).toContain("续派 1 次");
    expect(peek.textContent).toContain("是否保留旧 cookie 兼容？");
    expect(peek.textContent).toContain("Bash pnpm test");
    expect(peek.textContent).toContain("用哪个框架？");
    expect(peek.textContent).toContain("2 个工作中 · 1 个等待");

    await act(async () => {
      resolveItems({
        items: [
          userItem("u1", 1, "请检查鉴权边界"),
          assistantItem("a1", 2, "已定位到 token 刷新竞态"),
        ],
        more: false,
      });
    });

    expect(peek.querySelector(".na-peek-skeleton")).toBeNull();
    expect(peek.querySelector(".na-peek-user")?.textContent).toBe("请检查鉴权边界");
    expect(peek.querySelector(".na-peek-reply")?.textContent).toBe("已定位到 token 刷新竞态");

    // Footer buttons trigger open / pin and close.
    const buttons = [...peek.querySelectorAll<HTMLButtonElement>(".na-peek-foot button")];
    expect(buttons.map((b) => b.textContent)).toEqual(["在右侧打开", "打开"]);
    await click(buttons[0]!);
    expect(onPin).toHaveBeenCalledWith(s.key);
    expect(onClose).toHaveBeenCalledTimes(1);

    await click(buttons[1]!);
    expect(onOpen).toHaveBeenCalledWith(s.key);
    expect(onClose).toHaveBeenCalledTimes(2);
  });

  it("shows a single-line error when fetching recent items fails", async () => {
    fixture.fetchItems.mockRejectedValueOnce(new CliApiError("电脑离线", "device_offline", 502));
    await renderPeek({ attention: undefined, requests: [], teamCounts: null });
    await flush();

    const peek = document.body.querySelector<HTMLElement>(".na-peek")!;
    expect(peek.querySelector(".na-peek-error")?.textContent).toBe("电脑离线");
  });

  it("closes on Escape, Space on dialog, and outside click, restoring focus to the trigger", async () => {
    const { trigger, onClose } = await renderPeek();
    const peek = document.body.querySelector<HTMLElement>(".na-peek")!;
    expect(document.activeElement).toBe(peek);

    // Escape closes and returns focus.
    await act(async () => {
      document.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true, cancelable: true }));
    });
    expect(onClose).toHaveBeenCalledTimes(1);
    expect(document.activeElement).toBe(trigger);

    // Re-focus peek, Space on panel closes and returns focus.
    peek.focus();
    await act(async () => {
      peek.dispatchEvent(new KeyboardEvent("keydown", { key: " ", bubbles: true, cancelable: true }));
    });
    expect(onClose).toHaveBeenCalledTimes(2);
    expect(document.activeElement).toBe(trigger);

    // Outside click on blank body closes and returns focus.
    peek.focus();
    await act(async () => {
      document.body.dispatchEvent(new PointerEvent("pointerdown", { bubbles: true }));
      document.body.click();
    });
    expect(onClose).toHaveBeenCalledTimes(3);
    expect(document.activeElement).toBe(trigger);
  });

  it("renders as a bottom sheet on narrow viewports (<=720px) without 在右侧打开", async () => {
    stubViewport(390, 844);
    await renderPeek({ onPin: undefined });
    const peek = document.body.querySelector<HTMLElement>(".na-peek")!;
    expect(peek.dataset.layout).toBe("sheet");
    expect(document.body.querySelector(".na-peek-backdrop")).not.toBeNull();
    const buttons = [...peek.querySelectorAll<HTMLButtonElement>(".na-peek-foot button")];
    expect(buttons.map((b) => b.textContent)).toEqual(["打开"]);
  });
});

describe("CliAgentsWorkspace multi-session pin and peek integration", () => {
  it("pins sessions to the right pane on desktop, hides active main tab, and toggles peek via Space", async () => {
    const recent = Date.now();
    const s1 = session({ nativeId: "s1", title: "主会话", projectName: "app", lastActivityAt: recent });
    const s2 = session({ nativeId: "s2", title: "右栏会话", projectName: "app", lastActivityAt: recent - 1_000 });
    fixture.fetchSnapshot.mockResolvedValue({ devices: [device()], sessions: [s1, s2], requests: [], workbench: [], teams: [] });
    fixture.fetchItems.mockResolvedValue({ items: [userItem("u1", 1, "检查日志"), assistantItem("a1", 2, "日志正常")], more: false });

    const socket = new FakeSocket();
    const stream = new CliStream({ url: "ws://test", createSocket: () => socket });
    localStorage.setItem("nexbot.cliSelected", s1.key);

    await act(async () => {
      root.render(createElement(CliAgentsWorkspace, {
        sidebar: createElement("div"),
        dark: false,
        collapsed: false,
        stream,
      }));
    });
    await flush();

    // Open row menu for s2 -> "在右侧打开".
    await click(container.querySelector('[aria-label="右栏会话的操作"]'));
    const pinBtn = [...document.body.querySelectorAll<HTMLButtonElement>('[role="menu"] [role="menuitem"]')]
      .find((el) => el.textContent === "在右侧打开")!;
    expect(pinBtn).toBeTruthy();
    await click(pinBtn);
    await flush();

    const tabs = [...container.querySelectorAll(".na-side [role=tab]")];
    expect(tabs.map((el) => el.textContent)).toEqual(["右栏会话"]);
    expect(container.querySelector('.na-side .na-chat-tab[data-pinned="1"]')).not.toBeNull();
    expect(container.querySelector(".na-side .cli-pane")).not.toBeNull();
    expect(JSON.parse(localStorage.getItem(PINNED_SESSIONS_KEY)!)).toEqual([s2.key]);

    // Selecting s2 in the main pane hides its pinned tab.
    await click(container.querySelector(`[data-session-key="${s2.key}"] .cli-row-main`));
    await flush();
    expect(container.querySelector(".na-side")).toBeNull();

    // Switching back to s1 brings the pinned tab back.
    await click(container.querySelector(`[data-session-key="${s1.key}"] .cli-row-main`));
    await flush();
    expect(container.querySelectorAll(".na-side [role=tab]").length).toBe(1);

    // Spacebar on focused s2 row opens SessionPeek without switching main session.
    const rowBtn = container.querySelector<HTMLButtonElement>(`[data-session-key="${s2.key}"] .cli-row-main`)!;
    rowBtn.focus();
    await act(async () => {
      rowBtn.dispatchEvent(new KeyboardEvent("keydown", { key: " ", bubbles: true, cancelable: true }));
    });
    await flush();
    const peek = document.body.querySelector<HTMLElement>(".na-peek")!;
    expect(peek).not.toBeNull();
    expect(peek.textContent).toContain("日志正常");
    expect(document.activeElement).toBe(peek);
    expect(container.querySelector(".cli-content .cli-pane-title strong")?.textContent).toBe("主会话");

    // Escape closes SessionPeek and returns focus to the triggering session row.
    await act(async () => {
      document.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true, cancelable: true }));
    });
    expect(document.body.querySelector(".na-peek")).toBeNull();
    expect(document.activeElement).toBe(rowBtn);

    // Closing the pinned tab unpins it.
    await click(container.querySelector('button[aria-label="取消固定：右栏会话"]'));
    expect(container.querySelector(".na-side")).toBeNull();
    expect(localStorage.getItem(PINNED_SESSIONS_KEY)).toBeNull();
  });

  it("hides 在右侧打开 and does not render persisted pins on narrow viewports (<1024px)", async () => {
    stubViewport(800, 800);
    const recent = Date.now();
    const s1 = session({ nativeId: "s1", title: "主会话", projectName: "app", lastActivityAt: recent });
    const s2 = session({ nativeId: "s2", title: "已固定会话", projectName: "app", lastActivityAt: recent - 1_000 });
    localStorage.setItem("nexbot.cliSelected", s1.key);
    localStorage.setItem(PINNED_SESSIONS_KEY, JSON.stringify([s2.key]));
    fixture.fetchSnapshot.mockResolvedValue({ devices: [device()], sessions: [s1, s2], requests: [], workbench: [], teams: [] });

    const socket = new FakeSocket();
    const stream = new CliStream({ url: "ws://test", createSocket: () => socket });
    await act(async () => {
      root.render(createElement(CliAgentsWorkspace, {
        sidebar: createElement("div"),
        dark: false,
        collapsed: false,
        stream,
      }));
    });
    await flush();

    expect(container.querySelector(".na-side")).toBeNull();
    await click(container.querySelector('[aria-label="已固定会话的操作"]'));
    const items = [...document.body.querySelectorAll<HTMLButtonElement>('[role="menu"] [role="menuitem"]')].map((el) => el.textContent);
    expect(items).toContain("速览");
    expect(items).not.toContain("在右侧打开");
    // Persisted pins stay untouched in localStorage for when the viewport widens.
    expect(JSON.parse(localStorage.getItem(PINNED_SESSIONS_KEY)!)).toEqual([s2.key]);
  });
});
