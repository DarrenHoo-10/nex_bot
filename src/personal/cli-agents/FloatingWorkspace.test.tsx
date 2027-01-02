// @vitest-environment happy-dom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import type { CliAttentionView, CliSessionView } from "../../../shared/cli-agents";
import { floatLayout } from "../../../electron/nex-client-float-layout.mjs";
import { session } from "./fixtures";
import type { FloatBridge, FloatEvent, FloatPreferences } from "./float-bridge";
import { FloatingWorkspace } from "./FloatingWorkspace";
import { FloatSettings } from "./FloatSettings";
import { EMPTY_STORE } from "./requests";

const fixture = vi.hoisted(() => ({
  sessions: [] as CliSessionView[], seen: vi.fn(), reload: vi.fn(), reconnect: vi.fn(),
  status: "open", attention: new Map<string, CliAttentionView>(), overview: vi.fn(), quotas: vi.fn(),
}));
vi.mock("./use-workbench", () => ({
  useSeen: fixture.seen,
  useWorkbench: () => ({
    sessions: fixture.sessions, tree: [], requests: { store: EMPTY_STORE, now: Date.now(), errors: new Map() },
    devices: [], teams: { index: { workerBySession: new Map() } }, loaded: true, status: fixture.status,
    reload: fixture.reload, attention: { byKey: fixture.attention },
  }),
}));
vi.mock("./api", async importOriginal => ({
  ...await importOriginal<typeof import("./api")>(), fetchStatsOverview: fixture.overview, fetchStatsQuotas: fixture.quotas,
  fetchItems: vi.fn(async () => ({ items: [] })),
}));
vi.mock("../components/BrandMark", () => ({ BrandMark: ({ agent }: { agent: boolean }) => <i data-agent={agent}/> }));
vi.mock("./stream", () => ({ CliStream: class { reconnectNow = fixture.reconnect; } }));
vi.mock("./SessionPane", () => ({
  SessionPane: ({ session, compact }: { session: CliSessionView; compact: boolean }) =>
    <div data-session={session.key} data-compact={compact}/>,
}));
vi.mock("./Composer", () => ({ transferComposerDraft: vi.fn() }));

const prefs: FloatPreferences = { enabled: true, snap: true, usage: true, scope: "local", period: "week", account: "", deviceId: "win" };
const first = session({ title: "搜索索引", state: "running" });
const second = session({ title: "整理日志", state: "running", nativeId: "log", engine: "codex" });
const waiting = session({ title: "本周周报", nativeId: "ask", state: "waiting" });
const done = session({ title: "导出结果", nativeId: "done" });
let host: HTMLDivElement, root: ReturnType<typeof createRoot>, receive: (event: FloatEvent) => void;
const bridge: FloatBridge = {
  listen(callback) { receive = callback; return () => {}; },
  layout(view) {
    const layout = floatLayout({ x: 0, y: 0, width: 1280, height: 800 }, { x: 1240, y: 630 }, { width: 408, height: 494 }, view);
    receive({ type: "layout", ...layout });
  },
  start: vi.fn(), move: vi.fn(), end: vi.fn(), main: vi.fn(), expired: vi.fn(),
};
const find = (selector: string) => host.querySelector<HTMLElement>(selector);
const click = (selector: string) => act(() => { find(selector)!.click(); });
const render = () => act(async () => { root.render(<FloatingWorkspace bridge={bridge}/>); });
async function mount(preferences = prefs) {
  await render();
  await act(async () => receive({ type: "init", preferences, toggle: true, voice: true, dark: false }));
}
function hover() {
  act(() => {
    find(".float-dock")!.dispatchEvent(new PointerEvent("pointerover", { bubbles: true }));
    vi.advanceTimersByTime(320);
  });
}

beforeEach(() => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout", "setInterval", "clearInterval"] });
  host = document.createElement("div");
  document.body.append(host);
  root = createRoot(host);
  fixture.sessions = [waiting, first, second, done, session({ nativeId: "branch", state: "running", forkOf: "s1" })];
  fixture.attention = new Map([[done.key, { key: done.key, phase: "done", since: 1200, rank: 20, counted: false }]]);
  fixture.status = "open";
  fixture.overview.mockResolvedValue({ configured: true, deviceId: "win", installationId: "local", summary: { totalTokens: 2_300_000 } });
  fixture.quotas.mockResolvedValue({ configured: true, devices: [{
    installationId: "local", deviceId: "win", osType: "windows", agents: [{
      harnessId: "codex", accountId: "account", status: "ready", observedAt: new Date().toISOString(),
      windows: [{ label: "week", windowMinutes: 10080, usedPercent: 32 }, { label: "5h", windowMinutes: 300, usedPercent: 100 }],
    }],
  }] });
});
afterEach(() => {
  act(() => root.unmount());
  host.remove();
  delete document.documentElement.dataset.dark;
  vi.useRealTimers();
  vi.unstubAllGlobals();
  vi.clearAllMocks();
});

it("waits for preferences and a live connection before showing counters or fetching statistics", async () => {
  fixture.status = "connecting";
  await render();
  expect(find(".float-ring")).toBeNull();
  expect(find(".float-badge")).toBeNull();
  expect(fixture.overview).not.toHaveBeenCalled();
  await act(async () => receive({ type: "init", preferences: prefs, toggle: true, voice: true, dark: false }));
  expect(find(".float-ring")?.dataset.tone).toBe("unknown");
  expect(fixture.quotas).not.toHaveBeenCalled();
  fixture.status = "open";
  await render();
  expect(find(".float-badge")?.textContent).toBe("2");
  expect(fixture.overview).toHaveBeenCalledOnce();
});

it("shows usage and live priorities on hover, keeps unread intact and opens the clicked session after a reorder", async () => {
  await mount();
  expect(find(".float-badge")?.textContent).toBe("2");
  expect(find('.float-dock [data-agent="true"]')).toBeTruthy();
  expect(find(".float-mark-dot")?.dataset.tone).toBe("waiting");
  expect(find(".float-hover")).toBeNull();
  expect(find(".float-ring")?.dataset.tone).toBe("normal");
  expect(fixture.overview.mock.calls[0][0]).toMatchObject({ range: "today", deviceId: "win" });
  hover();
  expect(find(".float-metrics")?.textContent).toContain("2.3M每周剩余68%5 小时剩余0%");
  expect(find(".float-row")?.textContent).toContain(waiting.title);
  expect(host.querySelectorAll(".float-running .float-row")).toHaveLength(2);
  expect(find(".float-results")?.textContent).toContain(done.title);
  expect(fixture.seen.mock.calls.every(([value]) => value === undefined)).toBe(true);
  fixture.sessions = [{ ...second, lastActivityAt: 5_000 }, first, done, waiting];
  await render();
  click('.float-row:has([title="整理日志"])');
  expect(find('[data-compact="true"]')?.dataset.session).toBe(second.key);
  click('[aria-label="返回主窗口"]');
  expect(bridge.main).toHaveBeenCalledWith(second.key);
  act(() => { window.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape" })); });
  expect(find(".float-dock")).toBeTruthy();
  click(".float-dock");
  expect(find(".float-list")).toBeTruthy();
  expect(find("[data-session]")).toBeNull();
  click('[data-group="unread"] .float-row');
  expect(fixture.seen).toHaveBeenLastCalledWith(expect.objectContaining({ key: done.key }));
});

it("remeasures a changed card before asking Electron to expand it again", async () => {
  let measured = 286;
  const layout = vi.spyOn(bridge, "layout");
  const rect = vi.spyOn(HTMLElement.prototype, "getBoundingClientRect").mockImplementation(() => new DOMRect(0, 0, 280, measured));
  try {
    await mount();
    hover();
    expect(layout).toHaveBeenLastCalledWith(expect.objectContaining({ cardHeight: 298 }));
    act(() => {
      find(".float-dock")!.dispatchEvent(new PointerEvent("pointerout", { bubbles: true }));
      vi.advanceTimersByTime(150);
    });
    expect(find(".float-hover")).toBeNull();
    fixture.sessions = [];
    measured = 58;
    await render();
    layout.mockClear();
    hover();
    expect(layout.mock.calls.map(([view]) => view.cardHeight)).toEqual([70]);
  } finally {
    rect.mockRestore();
    layout.mockRestore();
  }
});

it("updates the running count, marker, selected ring and theme, then suppresses stale data when disconnected", async () => {
  await mount();
  fixture.sessions = [{ ...waiting, state: "running" }, first, second, done];
  await render();
  expect(find(".float-badge")?.textContent).toBe("3");
  expect(find(".float-mark-dot")?.dataset.tone).toBe("unread");
  act(() => {
    receive({ type: "preferences", preferences: { ...prefs, period: "fiveHour" } });
    receive({ type: "theme", dark: true });
  });
  expect(find(".float-ring")?.dataset.tone).toBe("critical");
  expect(find(".float-stage")?.dataset.dark).toBe("1");
  fixture.status = "reconnecting";
  await render();
  expect(find(".float-ring")?.dataset.tone).toBe("unknown");
  expect(find(".float-badge")).toBeNull();
  expect(find(".float-mark-dot")?.dataset.tone).toBe("offline");
  hover();
  expect(find(".float-metrics")).toBeNull();
  expect(find(".float-row")).toBeNull();
  click(".float-empty button");
  expect(fixture.reconnect).toHaveBeenCalledOnce();
  expect(fixture.reload).toHaveBeenCalledOnce();
});

it("retains tasks without usage, handles 100+ rows and an empty directory, and suppresses the context menu", async () => {
  fixture.sessions = Array.from({ length: 101 }, (_, i) => session({ nativeId: String(i), state: "running" }));
  await mount({ ...prefs, usage: false });
  expect(find(".float-badge")?.textContent).toBe("99+");
  expect(find(".float-ring")).toBeNull();
  expect(find(".float-dock")?.dispatchEvent(new MouseEvent("contextmenu", { bubbles: true, cancelable: true }))).toBe(false);
  hover();
  expect(find(".float-running h2")?.textContent).toContain("101");
  expect(find(".float-metrics")).toBeNull();
  expect(fixture.quotas).not.toHaveBeenCalled();
  expect(fixture.overview).not.toHaveBeenCalled();
  fixture.sessions = [];
  await render();
  expect(find(".float-badge")).toBeNull();
  expect(find(".float-hover")?.textContent).toBe("暂无进行中的任务");
});

it("handles settings and tray updates without fetching a token overview in settings", async () => {
  let updateFromTray!: (value: FloatPreferences) => void;
  const update = vi.fn(async (patch: Partial<FloatPreferences>) => ({ ...prefs, ...patch }));
  await act(async () => root.render(<FloatSettings bridge={{
    read: async () => ({ ...prefs, enabled: false }), update,
    listen(callback) { updateFromTray = callback; return () => {}; },
  }}/>));
  expect(find('[aria-label="显示用量环"]')?.hasAttribute("disabled")).toBe(true);
  await act(async () => updateFromTray(prefs));
  await act(async () => { find('[aria-label="显示用量环"]')!.click(); });
  expect(update).toHaveBeenCalledWith({ usage: false });
  expect(host.textContent).not.toContain("额度账号");
  await act(async () => { find(".pref-row-link")!.click(); });
  expect(update).toHaveBeenCalledWith({ resetPosition: true });
  expect(fixture.overview).not.toHaveBeenCalled();
});
