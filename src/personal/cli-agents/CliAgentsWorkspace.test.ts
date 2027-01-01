// @vitest-environment happy-dom
import { act, createElement } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { encodeTermFrame, TERM_OUTPUT } from "../../../shared/cli-agent-frames";
import type { CliStatsQuotasResponse } from "../../../shared/cli-stats";
import { CliApiError, type CliQueue, type CliQueueEntry } from "./api";
import { authorizeLocalCache, clearLocalCache, localCacheScope, queueLocalCache, rememberSentPreview } from "../local-content-cache";
import { assistantItem, device, permissionRequest, questionRequest, session, toolItem, userItem } from "./fixtures";
import { CliStream, type SocketLike } from "./stream";
import type { CliAttentionDispatch, CliAttentionView } from "./attention";

const fixture = vi.hoisted(() => ({
  fetchSnapshot: vi.fn(),
  fetchBoard: vi.fn(),
  fetchTeams: vi.fn(async () => []),
  fetchTranslationEnabled: vi.fn(async () => false),
  fetchTranslationPolicy: vi.fn(async () => ({ enabled: false, auto: false })),
  fetchItems: vi.fn(),
  fetchTurnDetails: vi.fn(),
  fetchQueue: vi.fn(),
  compactSession: vi.fn(),
  fetchGit: vi.fn(),
  fetchSummarySettings: vi.fn(),
  fetchSessionSummary: vi.fn(),
  startSession: vi.fn(),
  continueSession: vi.fn(),
  materializeHandoff: vi.fn(),
  sendMessage: vi.fn(),
  answerRequest: vi.fn(),
  stopSession: vi.fn(),
  resumeQueue: vi.fn(),
  editQueued: vi.fn(),
  withdrawQueued: vi.fn(),
  steerQueued: vi.fn(),
  branchSession: vi.fn(),
  renameWorkbenchSession: vi.fn(),
  archiveWorkbenchSession: vi.fn(),
  deleteWorkbenchSession: vi.fn(),
  interruptSession: vi.fn(),
  hideSession: vi.fn(),
  fetchNotes: vi.fn(),
  createNote: vi.fn(),
  updateNote: vi.fn(),
  deleteNote: vi.fn(),
  fetchModels: vi.fn(),
  listDirs: vi.fn(),
  probeDevice: vi.fn(),
  fetchBranches: vi.fn(),
  saveNamedWorktree: vi.fn(),
  renameNamedWorktree: vi.fn(),
  deleteNamedWorktree: vi.fn(),
  uploadAttachment: vi.fn(),
  fetchStatsOverview: vi.fn(),
  fetchStatsQuotas: vi.fn(),
  setAutomationPause: vi.fn(),
}));

vi.mock("./api", async (importOriginal) => ({ ...(await importOriginal<typeof import("./api")>()), ...fixture }));
vi.mock("../AgentDesktop", () => ({ RichText: ({ value }: { value: string }) => createElement("p", null, value) }));
// Exercise the real browser stream and terminal lifecycle without loading a canvas.
vi.mock("./terminal-cjk", () => ({ BASE_TERMINAL_FONT_STACK: "monospace", cjkFontStack: () => null, terminalFontReady: () => {} }));
vi.mock("@xterm/xterm", () => ({
  Terminal: class {
    options = {};
    loadAddon() {}
    open() {}
    onData() {}
    onBinary() {}
    reset() {}
    resize() {}
    focus() {}
    write(_data: Uint8Array, done: () => void) { done(); }
    dispose() {}
  },
}));
vi.mock("@xterm/addon-fit", () => ({ FitAddon: class { proposeDimensions() { return { cols: 100, rows: 30 }; } fit() {} } }));
vi.mock("@xterm/addon-unicode-graphemes", () => ({ UnicodeGraphemesAddon: class {} }));
vi.mock("@xterm/addon-search", () => ({ SearchAddon: class {} }));
vi.mock("@xterm/addon-web-links", () => ({ WebLinksAddon: class {} }));
vi.mock("@xterm/addon-clipboard", () => ({ ClipboardAddon: class {} }));
vi.mock("@xterm/xterm/css/xterm.css", () => ({}));

import { CliAgentsWorkspace, type CliAgentsWorkspaceProps } from "./CliAgentsWorkspace";
import { WorkingRow } from "./TranscriptView";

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
  push(message: unknown) { this.onmessage?.({ data: JSON.stringify(message) }); }
  messages() { return this.sent.map((entry) => JSON.parse(entry)); }
}

let root: Root;
let container: HTMLDivElement;
let socket: FakeSocket;
let stream: CliStream;

const flush = () => act(async () => { await new Promise((resolve) => setTimeout(resolve, 0)); });
const typeText = (box: HTMLTextAreaElement, value: string) => act(async () => {
  Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value")!.set!.call(box, value);
  box.dispatchEvent(new Event("input", { bubbles: true }));
});
const text = () => container.textContent ?? "";
const click = (element: Element | null) => act(async () => { (element as HTMLElement).click(); });
const button = (label: string, scope: ParentNode = container) => [...scope.querySelectorAll("button")].find((entry) => entry.textContent?.trim() === label || entry.getAttribute("aria-label") === label) ?? null;
const transcript = () => container.querySelector<HTMLElement>("[data-testid=cli-transcript]")!;
const queueTray = () => container.querySelector<HTMLElement>("[data-testid=na-queue-tray]");
const queueRows = () => [...(queueTray()?.querySelectorAll<HTMLElement>(".na-queue-message") ?? [])];
const deliveredQueueRows = () => [...transcript().querySelectorAll<HTMLElement>(".na-queue-delivered")];
const queueEntry = (over: Partial<CliQueueEntry> = {}): CliQueueEntry => ({
  id: "q1", seq: 1, text: "稍后", status: "pending", version: 1, createdAt: 1, updatedAt: 1, ...over,
});
const snapshotQueue = (over: Partial<CliQueue> = {}): CliQueue => ({
  workbenchId: "wb", sessionKey: session().key, paused: false, entries: [queueEntry()], ...over,
});
/** Opens the model menu and picks the row whose name is `label` ("默认" for the CLI's default). */
async function pickModel(label: string, scope: ParentNode = container) {
  const trigger = scope.querySelector<HTMLButtonElement>('button[aria-label="模型设置"]')!;
  if (trigger.getAttribute("aria-expanded") !== "true") await click(trigger);
  const row = [...document.querySelectorAll<HTMLButtonElement>('.na-model-menu [role=option]')].find((entry) => entry.querySelector(".model-menu-name")?.textContent === label);
  expect(row, label).toBeTruthy();
  expect(row!.disabled).toBe(false);
  await click(row!);
}
async function pickEffort(label: string) {
  const trigger = container.querySelector<HTMLButtonElement>('button[aria-label="模型设置"]')!;
  if (trigger.getAttribute("aria-expanded") !== "true") await click(trigger);
  const button = [...document.querySelectorAll(".na-model-menu .model-menu-stops button")].find((entry) => entry.textContent === label);
  await click(button ?? null);
}

async function mount(rows: { devices: ReturnType<typeof device>[]; sessions: ReturnType<typeof session>[]; workbench?: unknown[] }, selected?: string, navigation?: Partial<Pick<CliAgentsWorkspaceProps, "sidebarList" | "onSwitchMode" | "directoryFooter" | "canViewTimeline" | "bots" | "onOpenBot">>) {
  fixture.fetchSnapshot.mockResolvedValue({ ...rows, teams: [] });
  if (selected) localStorage.setItem("nexbot.cliSelected", selected);
  await act(async () => {
    root.render(createElement(CliAgentsWorkspace, { sidebar: createElement("div", { "data-testid": "sidebar" }), dark: false, collapsed: false, onSwitchMode: () => {}, stream, ...navigation }));
  });
  await flush();
}

beforeEach(() => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  vi.stubGlobal("fetch", vi.fn().mockRejectedValue(new Error("Offline fixture")));
  vi.stubGlobal("ResizeObserver", class { observe() {} disconnect() {} unobserve() {} });
  HTMLElement.prototype.showPopover ??= function () {}; HTMLElement.prototype.hidePopover ??= function () {};
  localStorage.clear();
  localStorage.setItem("nexagent.timeSort", "0");
  sessionStorage.clear();
  fixture.fetchModels.mockReset();
  fixture.fetchModels.mockResolvedValue({ models: [] });
  fixture.fetchStatsOverview.mockReset();
  fixture.fetchStatsOverview.mockResolvedValue({ configured: false, period: "today", calendar: [], devices: [], availableAgents: [], availableModels: [] });
  fixture.fetchStatsQuotas.mockReset();
  fixture.fetchStatsQuotas.mockResolvedValue({ configured: false, devices: [] });
  for (const key of ["fetchSnapshot", "fetchItems", "fetchQueue", "compactSession", "fetchGit", "fetchBranches", "startSession", "continueSession", "sendMessage", "uploadAttachment", "stopSession", "resumeQueue", "editQueued", "withdrawQueued", "steerQueued", "branchSession", "renameWorkbenchSession", "archiveWorkbenchSession", "deleteWorkbenchSession", "interruptSession", "hideSession", "fetchNotes", "createNote", "updateNote", "deleteNote"] as const) fixture[key].mockReset();
  fixture.materializeHandoff.mockReset();
  fixture.answerRequest.mockReset().mockResolvedValue({ outcome: "ok" });
  fixture.fetchNotes.mockResolvedValue([]);
  fixture.fetchItems.mockResolvedValue({ items: [], more: false });
  fixture.fetchTurnDetails.mockReset().mockResolvedValue({ items: [], more: false });
  fixture.fetchQueue.mockResolvedValue({ workbenchId: "wb", sessionKey: "", paused: false, entries: [] });
  fixture.fetchSummarySettings.mockReset().mockResolvedValue({available:false});
  fixture.fetchSessionSummary.mockReset().mockResolvedValue({});
  fixture.fetchGit.mockRejectedValue(new Error("no git in this test"));
  fixture.fetchBranches.mockResolvedValue({ git: false, branches: [] });
  fixture.sendMessage.mockResolvedValue({});
  fixture.stopSession.mockResolvedValue({ outcome: "ok" });
  fixture.hideSession.mockResolvedValue({});
  fixture.setAutomationPause.mockReset();
  fixture.setAutomationPause.mockImplementation(async (paused: boolean) => ({ paused }));
  socket = new FakeSocket();
  stream = new CliStream({ url: "ws://test", createSocket: () => socket });
  container = document.createElement("div");
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.unstubAllGlobals();
});

it("pauses summary reads when disabled or unsupported and resumes on a settings change",async () => {
  await mount({ devices:[device()], sessions:[session()] },"dev1:claude:s1");
  await act(async () => socket.open());
  vi.useFakeTimers();
  try {
    await click(container.querySelector('button[aria-label="Git 工作区"]'));
    await act(async () => { await vi.advanceTimersByTimeAsync(61_000); });
    expect(fixture.fetchSummarySettings).toHaveBeenCalledTimes(1);
    expect(fixture.fetchSessionSummary).not.toHaveBeenCalled();
    fixture.fetchSummarySettings.mockResolvedValue({available:true});
    fixture.fetchSessionSummary.mockRejectedValue(new CliApiError("missing",undefined,404));
    await act(async () => socket.push({type:"list.delta",upserts:[],removes:[],summarySettingsChanged:true}));
    await act(async () => { await vi.advanceTimersByTimeAsync(61_000); });
    expect(fixture.fetchSessionSummary).toHaveBeenCalledTimes(1);
  } finally { vi.useRealTimers(); }
});

describe("Agent attention snapshots", () => {
  const dispatcher = { botId: "qing", name: "阿青" };
  const bots: CliAgentsWorkspaceProps["bots"] = [
    { id: "other", name: "小林" },
    { id: dispatcher.botId, name: dispatcher.name, bot: { id: dispatcher.botId, name: dispatcher.name } },
  ];
  const dispatch: CliAttentionDispatch = {
    id: "d1", botId: dispatcher.botId, title: "核对导航", status: "running", reworkCount: 0, doneWhen: ["能切换会话", "可用键盘"],
  };
  const recent = Date.now();
  const row = (title: string, order = 0) => session({ title, nativeId: "attention-" + order, lastActivityAt: recent - order });
  const ranks = { error: 0, needs_you: 10, decide: 11, asked: 15, done: 20, working: 30, dispatched: 31, completed: 40, failed: 40, cancelled: 40, idle: 40 };
  function view(s: ReturnType<typeof session>, phase: CliAttentionView["phase"], extra: Partial<CliAttentionView> = {}): CliAttentionView {
    return { key: s.key, phase, rank: ranks[phase], since: 100, counted: ranks[phase] <= ranks.decide, ...extra };
  }
  const push = (...sessions: CliAttentionView[]) => act(async () => socket.push({
    type: "attention", sessions, needsYou: sessions.filter(s => s.counted).length, unread: sessions.filter(s => s.phase === "done" || s.phase === "asked").length,
  }));
  const post = vi.fn(async (_url: RequestInfo | URL, _init?: RequestInit) => new Response('{"ok":true}'));
  const bodies = (path: string) => post.mock.calls.filter(([url, init]) => url === "/api/" + path && init?.method === "POST")
    .map(([, init]) => JSON.parse(String(init?.body)));
  beforeEach(() => {
    post.mockClear();
    vi.stubGlobal("fetch", post);
    vi.spyOn(document, "hasFocus").mockReturnValue(false);
    vi.spyOn(document, "visibilityState", "get").mockReturnValue("visible");
  });
  afterEach(() => { vi.restoreAllMocks(); });

  it("keeps attention on the original rows with no duplicate section or owner marks", async () => {
    const rows = ["故障", "待处理", "决策", "完成", "运行", "执行", "空闲", "续派", "旧单"].map(row);
    rows[4].state = "running";
    rows[1].state = "waiting";
    await mount({ devices: [device()], sessions: rows }, undefined, { bots });
    await act(async () => socket.open());
    await push(
      view(rows[0], "error"), view(rows[1], "needs_you"),
      view(rows[2], "decide", { dispatch: { ...dispatch, status: "needs_user", question: "继续吗？" } }),
      view(rows[3], "done"), view(rows[4], "working"), view(rows[5], "dispatched", { dispatch }),
      view(rows[6], "idle"), view(rows[7], "dispatched", { dispatch: { ...dispatch, reworkCount: 3 } }),
      view(rows[8], "completed"),
    );
    expect(container.querySelector(".na-active")).toBeNull();
    expect(text()).not.toContain("进行中");
    const item = (title: string) => [...container.querySelectorAll<HTMLElement>('.cli-device [data-session-key]')]
      .find((row) => row.querySelector('.cli-row-title')?.textContent === title)!;
    for (const [title, tone, label] of [
      ["故障", "failed", "出错"], ["待处理", "waiting", "等你处理"], ["决策", "waiting", "待你决定"],
      ["执行", "bot", "派活中"], ["续派", "bot", "续派 3 次"], ["旧单", "done", "已完成"],
    ]) expect(item(title).querySelector(`.cli-waiting-tag[data-tone="${tone}"]`)?.textContent).toBe(label);
    expect(item("运行").querySelector(".cli-waiting-tag")).toBeNull();
    expect(item("完成").querySelector('[aria-label="有新结果"]')).toBeTruthy();
    expect(container.querySelectorAll(".cli-device .cli-row")).toHaveLength(rows.length);
    await click(button("全部已读"));
    expect(bodies("cli-agents/seen")).toEqual([{ all: true }]);
    await push();
    expect(container.querySelector(".na-owner-avatar")).toBeNull();
    expect(container.querySelector('[aria-label="有新结果"]')).toBeNull();
    expect(container.querySelector('.cli-waiting-tag[data-tone="bot"]')).toBeNull();
    expect(button("全部已读")).toBeNull();
  });
  it("acknowledges visible results only while the session pane is focused", async () => {
    const s = row("结果");
    await mount({ devices: [device()], sessions: [s] }, s.key, { sidebarList: false });
    await act(async () => socket.open());
    const done = view(s, "done");
    vi.mocked(document.hasFocus).mockReturnValue(true);
    await push(done);
    expect(bodies("cli-agents/seen")).toEqual([]);
    vi.mocked(document.hasFocus).mockReturnValue(false);
    await click(container.querySelector(".cli-device .cli-row-main"));
    expect(bodies("cli-agents/seen")).toEqual([]);
    const visibility = vi.spyOn(document, "visibilityState", "get").mockReturnValue("hidden");
    vi.mocked(document.hasFocus).mockReturnValue(true);
    await act(async () => { window.dispatchEvent(new Event("focus")); });
    expect(bodies("cli-agents/seen")).toEqual([]);
    visibility.mockReturnValue("visible");
    await act(async () => { document.dispatchEvent(new Event("visibilitychange")); });
    await push(done);
    await act(async () => { window.dispatchEvent(new Event("focus")); });
    await click(button("返回会话列表"));
    await click(container.querySelector(".cli-device .cli-row-main"));
    expect(bodies("cli-agents/seen")).toEqual([{ key: s.key, source: "desktop-auto" }]);
    await push(view(s, "needs_you", { since: 200 }));
    await push(view(s, "error", { since: 300 }));
    expect(bodies("cli-agents/seen")).toEqual([
      { key: s.key, source: "desktop-auto" },
      { key: s.key, source: "desktop-auto" },
    ]);
    await push(view(s, "asked", { since: 400 }));
    await push(view(s, "asked", { since: 400 }));
    expect(bodies("cli-agents/seen")).toEqual([
      { key: s.key, source: "desktop-auto" },
      { key: s.key, source: "desktop-auto" },
      { key: s.key, source: "desktop-auto" },
    ]);
  });

  it("acknowledges a silent pending result only in a focused pane and shares its seen token", async () => {
    const s = row("前台会话");
    await mount({ devices: [device()], sessions: [s] }, s.key);
    await act(async () => socket.open());
    await push(view(s, "idle", { pendingResult: true }));
    expect(bodies("cli-agents/seen")).toEqual([]);
    vi.mocked(document.hasFocus).mockReturnValue(true);
    await act(async () => { window.dispatchEvent(new Event("focus")); });
    expect(bodies("cli-agents/seen")).toEqual([{ key: s.key, source: "desktop-auto" }]);
    await push(view(s, "error"));
    await push(view(s, "idle", { since: 200 }));
    expect(bodies("cli-agents/seen")).toEqual([{ key: s.key, source: "desktop-auto" }]);
  });

  it("ignores mobilePendingResult on desktop while acknowledging it with source=mobile on mobile surfaces", async () => {
    const s = row("跨端竞态");
    await mount({ devices: [device()], sessions: [s] }, s.key);
    await act(async () => socket.open());
    vi.mocked(document.hasFocus).mockReturnValue(true);
    await push(view(s, "idle", { since: 500, mobilePendingResult: true }));
    expect(bodies("cli-agents/seen")).toEqual([]);

    const uaSpy = vi.spyOn(navigator, "userAgent", "get").mockReturnValue("Mozilla/5.0 (iPhone; CPU iPhone OS 18_0 like Mac OS X)");
    try {
      await push(view(s, "idle", { since: 600, mobilePendingResult: true }));
      expect(bodies("cli-agents/seen")).toEqual([{ key: s.key, source: "mobile" }]);
    } finally {
      uaSpy.mockRestore();
    }
  });

  it("retries a failed seen on the next focus without an error banner", async () => {
    const s = row("重试");
    await mount({ devices: [device()], sessions: [s] }, s.key);
    await act(async () => socket.open());
    vi.mocked(document.hasFocus).mockReturnValue(true);
    post.mockRejectedValueOnce(new Error("offline"));
    await push(view(s, "done"));
    expect(container.querySelector(".cli-banner")).toBeNull();
    await act(async () => { window.dispatchEvent(new Event("focus")); });
    expect(bodies("cli-agents/seen")).toEqual([
      { key: s.key, source: "desktop-auto" },
      { key: s.key, source: "desktop-auto" },
    ]);
  });

  it("starts reporting the main draft only when the connected Core supports attention", async () => {
    const s = row("草稿", 20);
    await mount({ devices: [device()], sessions: [s] }, s.key);
    await act(async () => socket.open());
    const box = container.querySelector<HTMLTextAreaElement>(".cli-composer textarea")!;
    await typeText(box, "编辑中");
    expect(bodies("cli-agents/draft")).toEqual([]);
    await push();
    expect(bodies("cli-agents/draft")).toEqual([{ key: s.key, active: true }]);
    await typeText(box, "");
    expect(bodies("cli-agents/draft")).toEqual([{ key: s.key, active: true }, { key: s.key, active: false }]);
  });

  it("stops renewing forgotten drafts after 30s idle and immediately when hidden (#6)", async () => {
    const s = row("静置草稿", 21);
    await mount({ devices: [device()], sessions: [s] }, s.key);
    await act(async () => socket.open());
    await push();
    vi.useFakeTimers();
    try {
      const box = container.querySelector<HTMLTextAreaElement>(".cli-composer textarea")!;
      await typeText(box, "写了一半");
      expect(bodies("cli-agents/draft")).toEqual([{ key: s.key, active: true }]);

      // After 10s (still within 30s active window): renews once.
      await act(async () => { await vi.advanceTimersByTimeAsync(10_000); });
      expect(bodies("cli-agents/draft")).toEqual([{ key: s.key, active: true }, { key: s.key, active: true }]);

      // After 30s total with no further edits: sends active:false and stops renewing forever.
      await act(async () => { await vi.advanceTimersByTimeAsync(25_000); });
      const afterExpiry = bodies("cli-agents/draft");
      expect(afterExpiry.at(-1)).toEqual({ key: s.key, active: false });
      await act(async () => { await vi.advanceTimersByTimeAsync(30_000); });
      expect(bodies("cli-agents/draft")).toHaveLength(afterExpiry.length);

      // Typing again resumes reporting, and hiding the page stops it immediately.
      await typeText(box, "写了一半，继续");
      expect(bodies("cli-agents/draft").at(-1)).toEqual({ key: s.key, active: true });
      const vis = vi.spyOn(document, "visibilityState", "get").mockReturnValue("hidden");
      await act(async () => { document.dispatchEvent(new Event("visibilitychange")); });
      expect(bodies("cli-agents/draft").at(-1)).toEqual({ key: s.key, active: false });
      vis.mockRestore();
    } finally {
      vi.useRealTimers();
    }
  });

  it("resumes draft presence immediately on returning from hidden without waiting for the 10s throttle", async () => {
    const s = row("前后台草稿", 22);
    await mount({ devices: [device()], sessions: [s] }, s.key);
    await act(async () => socket.open());
    await push();
    vi.useFakeTimers();
    try {
      const box = container.querySelector<HTMLTextAreaElement>(".cli-composer textarea")!;
      await typeText(box, "切后台前输入");
      expect(bodies("cli-agents/draft")).toEqual([{ key: s.key, active: true }]);

      await act(async () => { await vi.advanceTimersByTimeAsync(2_000); });
      const vis = vi.spyOn(document, "visibilityState", "get").mockReturnValue("hidden");
      await act(async () => { document.dispatchEvent(new Event("visibilitychange")); });
      expect(bodies("cli-agents/draft")).toEqual([
        { key: s.key, active: true },
        { key: s.key, active: false },
      ]);

      // Returning visible 1s later (3s since initial report) reports active:true right away.
      await act(async () => { await vi.advanceTimersByTimeAsync(1_000); });
      vis.mockReturnValue("visible");
      await act(async () => { document.dispatchEvent(new Event("visibilitychange")); });
      expect(bodies("cli-agents/draft")).toEqual([
        { key: s.key, active: true },
        { key: s.key, active: false },
        { key: s.key, active: true },
      ]);
      await typeText(box, "");
    } finally {
      vi.useRealTimers();
    }
  });

  it("resumes draft presence immediately when typing within 1s after a 30s idle expiry", async () => {
    const s = row("过期续打草稿", 23);
    await mount({ devices: [device()], sessions: [s] }, s.key);
    await act(async () => socket.open());
    await push();
    vi.useFakeTimers();
    try {
      const box = container.querySelector<HTMLTextAreaElement>(".cli-composer textarea")!;
      await typeText(box, "第一句");
      expect(bodies("cli-agents/draft")).toEqual([{ key: s.key, active: true }]);

      // Edit at t=25s so renewal at t=50s sets next throttle at t=60s while active window ends at t=55s.
      await act(async () => { await vi.advanceTimersByTimeAsync(25_000); });
      await typeText(box, "第一句，补充");
      await act(async () => { await vi.advanceTimersByTimeAsync(30_000); });
      const afterExpiry = bodies("cli-agents/draft");
      expect(afterExpiry.at(-1)).toEqual({ key: s.key, active: false });

      // Retyping 1s later (t=56s, still before the old t=60s throttle) sends active:true immediately.
      await act(async () => { await vi.advanceTimersByTimeAsync(1_000); });
      await typeText(box, "第一句，补充，继续");
      const resumed = bodies("cli-agents/draft");
      expect(resumed).toHaveLength(afterExpiry.length + 1);
      expect(resumed.at(-1)).toEqual({ key: s.key, active: true });
      await typeText(box, "");
    } finally {
      vi.useRealTimers();
    }
  });

  it("reports draft presence when typing in the right-hand pinned session pane on wide screens", async () => {
    const main = row("主窗格会话", 24);
    const side = row("右侧固定会话", 25);
    const previousWidth = window.innerWidth;
    Object.defineProperty(window, "innerWidth", { value: 1280, configurable: true });
    try {
      expect(window.matchMedia("(min-width: 1024px)").matches).toBe(true);
      expect(window.matchMedia("(max-width: 720px)").matches).toBe(false);
      await mount({ devices: [device()], sessions: [main, side] }, main.key, { bots });
      await act(async () => socket.open());
      await push();

      const sideRow = container.querySelector(`[data-session-key="${side.key}"]`);
      expect(sideRow).toBeTruthy();
      await click(sideRow!.querySelector(".na-more"));
      const menu = document.querySelector('.na-menu[aria-label="会话操作"]')!;
      await click(button("在右侧打开", menu));

      const sideBox = container.querySelector<HTMLTextAreaElement>(".na-side .cli-composer textarea");
      expect(sideBox).toBeTruthy();
      await typeText(sideBox!, "在右侧固定窗格输入");
      expect(bodies("cli-agents/draft")).toEqual([{ key: side.key, active: true }]);

      await typeText(sideBox!, "");
      expect(bodies("cli-agents/draft")).toEqual([
        { key: side.key, active: true },
        { key: side.key, active: false },
      ]);
    } finally {
      Object.defineProperty(window, "innerWidth", { value: previousWidth, configurable: true });
    }
  });

  it("keeps default avatar color stable by creation order when the list order changes (#19)", async () => {
    const { defaultAppearance, firstCreatedBotId } = await import("../../../shared/personal-appearance");
    const first = { id: "bot-first", created_at: 1000 };
    const second = { id: "bot-second", created_at: 2000 };
    // Even when second is listed first, firstCreatedBotId still picks bot-first.
    const sorted = [second, first];
    const anchor = firstCreatedBotId(sorted);
    expect(anchor).toBe("bot-first");
    expect(defaultAppearance(first.id, anchor)).toEqual({ kind: "plush", id: "blue" });
    expect(defaultAppearance(second.id, anchor)).toEqual(defaultAppearance(second.id, first.id));
  });

  it("shows only an open dispatch: its Bot, criteria, the question and 取消派活", async () => {
    const s = row("决定"), onOpenBot = vi.fn();
    await mount({ devices: [device()], sessions: [s] }, s.key, { bots, onOpenBot });
    await act(async () => socket.open());
    await push(view(s, "idle"));
    expect(container.querySelector(".na-owner")).toBeNull();
    await push(view(s, "decide", { dispatch: { ...dispatch, status: "needs_user", question: "可以合并吗？" } }));
    const bar = container.querySelector(".cli-pane-head + .na-owner")!;
    expect(bar.textContent).toContain("核对导航");
    expect(bar.textContent).toContain("待你决定");
    expect(bar.textContent).toContain("可以合并吗？");
    expect(bar.textContent).not.toMatch(/负责|关联/);
    await click(button("阿青", bar));
    await click(button("去回复", bar));
    expect(onOpenBot.mock.calls).toEqual([[dispatcher.botId], [dispatcher.botId]]);
    const criteria = button("完成标准", bar)!;
    expect(criteria.getAttribute("aria-expanded")).toBe("false");
    await click(criteria);
    expect(criteria.getAttribute("aria-expanded")).toBe("true");
    expect([...bar.querySelectorAll("li")].map(item => item.textContent)).toEqual(dispatch.doneWhen);
    await click(button("取消派活", bar));
    expect(container.querySelector("dialog")?.textContent).toContain("取消派活「核对导航」？");
    expect(bodies("bots/dispatches/cancel")).toEqual([]);
    await push(view(s, "dispatched", { dispatch: { ...dispatch, id: "d2" } }));
    await click(button("确认", container.querySelector("dialog")!));
    expect(bodies("bots/dispatches/cancel")).toEqual([{ id: dispatch.id }]);
    await push(view(s, "idle"));
    expect(container.querySelector(".na-owner")).toBeNull();
  });

  it("cancels a dispatch from the row menu and offers nothing else about Bots", async () => {
    const s = row("派活");
    await mount({ devices: [device()], sessions: [s] }, s.key, { bots });
    await act(async () => socket.open());
    const menu = () => document.querySelector('.na-menu[aria-label="会话操作"]')!;
    await push(view(s, "dispatched", { dispatch }));
    await click(container.querySelector(".cli-device .na-more"));
    expect(menu().textContent).not.toMatch(/负责|关联/);
    post.mockResolvedValueOnce(new Response('{"error":"取消失败"}', { status: 400 }));
    await click(button("取消派活", menu()));
    await click(button("确认", container.querySelector("dialog")!));
    expect(bodies("bots/dispatches/cancel")).toEqual([{ id: dispatch.id }]);
    expect(container.querySelector(".cli-banner")?.textContent).toContain("取消失败");
  });

  it.each(["MacIntel", "Win32"])("cycles through distinct visible rows on %s, respecting folds and IME", async platform => {
    vi.spyOn(navigator, "platform", "get").mockReturnValue(platform);
    const [a,b,c,d] = ["甲","乙","丙","丁"].map(row);
    b.state = "waiting";
    c.state = "running";
    await mount({ devices: [device()], sessions: [a,b,c,d] }, b.key);
    await act(async () => socket.open());
    await push(view(b, "needs_you"), view(c, "working"));
    const selected = () => container.querySelector(".cli-pane-title strong")?.textContent;
    const press = (key: string, extra: KeyboardEventInit = {}, legacyIme = false) => act(async () => {
      const event = new KeyboardEvent("keydown", { key, altKey: true, metaKey: platform === "MacIntel", ctrlKey: platform !== "MacIntel",
        bubbles: true, cancelable: true, ...extra });
      if (legacyIme) Object.defineProperty(event, "keyCode", { value: 229 });
      window.dispatchEvent(event);
    });
    await press("ArrowDown", { isComposing: true });
    await press("ArrowDown", {}, true);
    await press("ArrowDown", { altKey: false });
    expect(selected()).toBe("乙");
    // the project tree order, newest first, wrapping at the ends
    await press("ArrowDown");
    expect(selected()).toBe("丙");
    await press("ArrowDown");
    expect(selected()).toBe("丁");
    await press("ArrowDown");
    expect(selected()).toBe("甲");
    await press("ArrowUp");
    expect(selected()).toBe("丁");
    // a folded project has no visible rows to step through
    await click(button("收起alpha"));
    await press("ArrowUp");
    expect(selected()).toBe("丁");
  });
});

describe("session list", () => {
  it("keeps one directory and restores stream-only messages immediately on a mode switch", async () => {
    const row = session();
    fixture.fetchTeams.mockClear();
    fixture.fetchItems.mockReturnValue(new Promise(() => {}));
    await mount({ devices: [device()], sessions: [row] }, row.key);
    await act(async () => {
      socket.open();
      socket.push({ type: "items", key: row.key, reset: true, items: [assistantItem("a", 1, "推送的正文")] });
    });
    const switchMode = (active: boolean) => act(async () => {
      root.render(createElement(CliAgentsWorkspace, { sidebar: null, dark: false, collapsed: false, onSwitchMode: () => {}, active, stream }));
    });
    await switchMode(false);
    expect(container.querySelector(".cli-app")).toBeNull();
    expect(stream.isOpen).toBe(true);
    await act(async () => socket.push({ type: "list.delta", upserts: [{ ...row, title: "后台改名" }], removes: [] }));
    await switchMode(true);
    expect(text()).toContain("后台改名");
    expect(text()).toContain("推送的正文");
    expect(fixture.fetchItems).toHaveBeenCalledTimes(1);
    expect(fixture.fetchSnapshot).toHaveBeenCalledTimes(1);
    expect(fixture.fetchTeams).not.toHaveBeenCalled();
    expect(socket.messages().filter(m => m.type === "sub.list")).toHaveLength(1);
    await act(async () => socket.push({ type: "items", key: row.key, reset: true, items: [assistantItem("a", 1, "最新正文")] }));
    expect(text()).toContain("最新正文");
    expect(text()).not.toContain("推送的正文");
    vi.useFakeTimers();
    try {
      await switchMode(false);
      await act(async () => { await vi.advanceTimersByTimeAsync(120_000); });
      expect(stream.status).toBe("closed");
      await switchMode(true);
      expect(text()).toContain("最新正文");
      expect(fixture.fetchSnapshot).toHaveBeenCalledTimes(1);
    } finally { vi.useRealTimers(); }
  });

  it("shows a scoped disk preview before the socket opens without merging it into the authoritative page", async () => {
    const row = session();
    authorizeLocalCache({ cursor: 1, coreId: "core", bootId: "boot", privacyEpoch: 3 }, "owner");
    const mark = "a".repeat(64) + ":old";
    queueLocalCache(localCacheScope(), `cli-tail:${row.key}`, { items: [userItem("old", 1, "磁盘预览")], marks: [mark] });
    try {
      await mount({ devices: [device()], sessions: [row] }, row.key);
      expect(text()).toContain("磁盘预览");
      expect(fixture.fetchItems).not.toHaveBeenCalled();
      await act(async () => socket.open());
      expect(socket.messages()).toContainEqual({ type: "sub.session", key: row.key, known: [mark], sync: 2, view: "conversation" });
      await act(async () => socket.push({ type: "items", key: row.key, reset: true, snapshot: [], items: [] }));
      expect(text()).not.toContain("磁盘预览");
      expect(text()).toContain("暂无记录");
    } finally { clearLocalCache(); }
  });

  it("does not replace a live directory with a slower HTTP snapshot", async () => {
    let finish!: (snapshot: unknown) => void;
    fixture.fetchSnapshot.mockReturnValueOnce(new Promise(resolve => { finish = resolve; }));
    const row = session({ title: "实时标题" });
    await mount({ devices: [device()], sessions: [] });
    await act(async () => {
      socket.open();
      socket.push({ type: "list", devices: [device()], sessions: [row] });
      finish({ devices: [device()], sessions: [{ ...row, title: "旧标题" }], workbench: [], requests: [], teams: [] });
    });
    expect(text()).toContain("实时标题");
    expect(text()).not.toContain("旧标题");
  });

  it("keeps directory controls in place while connecting, reading and receiving the first session", async () => {
    fixture.fetchSnapshot.mockReturnValueOnce(new Promise(() => {}));
    const row = session();
    await mount({ devices: [], sessions: [] }, row.key, { canViewTimeline: true });
    const main = container.querySelector(".cli-main")!;
    const list = container.querySelector(".cli-list")!;
    const create = list.querySelector(".na-new-session");
    expect(create).not.toBeNull();
    expect(list.firstElementChild).toBe(create);
    expect(create?.nextElementSibling?.classList.contains("na-timeline-entry")).toBe(true);
    expect(list.querySelector('[role="status"]')?.textContent).toBe("正在连接");
    expect(main.querySelector(":scope > header")).toBeNull();
    await act(async () => socket.open());
    expect(list.querySelector('[role="status"]')?.textContent).toBe("正在读取…");
    await act(async () => socket.push({ type: "list", devices: [device()], sessions: [row] }));
    expect(list.firstElementChild).toBe(create);
    expect(list.querySelector(".cli-empty")).toBeNull();
    expect(main.querySelector(".cli-pane-head")).not.toBeNull();
    expect(main.querySelector(":scope > header")).toBeNull();
  });

  it("keeps automatic reconnects out of the conversation header", async () => {
    await mount({ devices: [device()], sessions: [session()] }, "dev1:claude:s1", { sidebarList: false, onSwitchMode: () => {} });
    await act(async () => socket.open());
    const notice = () => container.querySelector(".cli-link-state");
    vi.useFakeTimers();
    try {
      await act(async () => {
        socket.onclose?.({ code: 1001 });
        window.dispatchEvent(new Event("online"));
      });
      await act(async () => { await vi.advanceTimersByTimeAsync(1_000); });
      expect(stream.status).toBe("reconnecting");
      expect(notice()).toBeNull();
      await act(async () => { await vi.advanceTimersByTimeAsync(3_000); });
      expect(stream.status).toBe("reconnecting");
      expect(notice()).toBeNull();
      await act(async () => socket.open());
      expect(stream.status).toBe("open");
      expect(notice()).toBeNull();
    } finally { vi.useRealTimers(); }
  });

  it("restores the ended board and its expanded run after rotating in a session", async () => {
    const media = window.matchMedia.bind(window);
    const match = vi.spyOn(window, "matchMedia");
    const lead = session({ title: "主会话" });
    const now = Date.now();
    fixture.fetchBoard.mockReset().mockResolvedValue({
      at: now, dispatches: [], runs: [{
        id: "ended", leadKey: lead.key, title: "联调", status: "finished",
        createdAt: now, updatedAt: now, finishedAt: now, tasks: [],
      }],
    });
    const resize = async (wide: boolean) => {
      match.mockImplementation(query => media(query === "(max-width: 720px)"
        ? (wide ? "(max-width: 0px)" : "(min-width: 0px)") : query));
      await mount({ devices: [device()], sessions: [lead] }, undefined, { sidebarList: wide });
    };
    try {
      await resize(false);
      await click(container.querySelector(".na-tasks-entry"));
      await click(button("已结束"));
      await click(container.querySelector(".tb-run-card .tb-row-main"));
      const scroll = container.querySelector(".tb-scroll");
      await click(container.querySelector(".tb-run-lead"));
      await resize(true);
      expect(container.querySelector(".task-board")?.hasAttribute("hidden")).toBe(true);
      await resize(false);
      expect(fixture.fetchBoard).toHaveBeenCalledTimes(1);
      await click(button("返回任务"));
      expect(container.querySelector(".tb-scroll")).toBe(scroll);
      expect(button("已结束")?.getAttribute("aria-selected")).toBe("true");
      expect(container.querySelector(".tb-run-card")?.getAttribute("data-expanded")).toBe("1");
    } finally {
      fixture.fetchBoard.mockReset();
      match.mockRestore();
    }
  });

  it("keeps parallel workers at one level and returns to the lead only for jumps from it", async () => {
    // In the project directory the subline shows team progress. Recent shows the project name.
    localStorage.setItem("nexagent.mobileTimeSort", "0");
    const media = window.matchMedia.bind(window);
    const match = vi.spyOn(window, "matchMedia").mockImplementation(query =>
      media(query === "(max-width: 720px)" ? "(min-width: 0px)" : query));
    try {
      const now = Date.now();
      const lead = session({ nativeId: "lead", title: "移动端更新", lastActivityAt: now });
      const workers = ["实现交互", "检查阅读顺序"].map((title, i) =>
        session({ nativeId: "member-" + i, engine: "codex", title, cwd: "/work/review-" + i, lastActivityAt: now - i }));
      await mount({ devices: [device()], sessions: [lead, ...workers] }, undefined, { sidebarList: false });
      await act(async () => socket.open());
      await act(async () => socket.push({ type: "cli.team", run: {
        id: "team", leadKey: lead.key, title: lead.title, status: "active", createdAt: now, updatedAt: now,
        workers: workers.map((row, i) => ({
          id: "w" + i, runId: "team", name: "codex-" + i, engine: row.engine, sessionKey: row.key,
          title: row.title, status: i ? "waiting" : "running", permissions: "readonly", createdAt: now + i, updatedAt: now + i,
        })),
      } }));
      const levels = () => [...container.querySelectorAll(".cli-list .cli-row")].map(row => row.getAttribute("data-level"));
      expect(levels()).toEqual(["0"]);
      await click(container.querySelector('.na-child-count[aria-expanded="false"]'));
      expect(levels()).toEqual(["0", "1", "1"]);
      await click(container.querySelector(".na-child-count"));
      expect(levels()).toEqual(["0"]);
      expect(container.querySelector(".na-child-count")?.getAttribute("aria-label")).toContain("有待处理");
      expect(container.querySelector(".na-row-bottom")?.textContent).toContain("1 项待处理");
      await click(container.querySelector(".na-child-count"));
      await click(container.querySelector(".cli-row[data-parent] .cli-row-main"));
      await flush();
      expect(container.querySelectorAll("button.na-assignment")).toHaveLength(2);
      await click(container.querySelectorAll("button.na-assignment")[1]);
      expect(container.querySelector(".na-worker-back")?.textContent).toContain(lead.title);
      await click(button("返回主会话"));
      expect(container.querySelector(".cli-pane-title")?.textContent).toContain(lead.title);
      await click(button("返回会话列表"));
      await click(container.querySelector(".cli-row[data-worker] .cli-row-main"));
      expect(button("返回主会话")).toBeNull();
      await click(button("返回会话列表"));
      expect(container.querySelector(".cli-app")?.getAttribute("data-mobile")).toBe("list");
    } finally {
      match.mockRestore();
    }
  });

  it("shows static mobile directory brand with bottom footer and reopens the directory from the new-session title without losing the draft", async () => {
    await mount({ devices: [device()], sessions: [session({ state: "idle" })] }, undefined, { sidebarList: false, directoryFooter: "底部导航" });
    await act(async () => socket.open());
    const app = container.querySelector(".cli-app")!;
    const brand = () => container.querySelector(".na-workspace-status .na-directory-brand");
    expect(brand()?.textContent).toBe("NexAgent");
    expect(container.querySelector(".na-workspace-status button")).toBeNull();
    expect(app.querySelector(".na-directory-footer")?.textContent).toBe("底部导航");

    await click(button("新建会话"));
    expect(app.getAttribute("data-mobile")).toBe("pane");
    expect(container.querySelector(".na-workspace-status")).toBeNull();
    expect(app.querySelector(".na-directory-footer")).toBeNull();
    const header = container.querySelector("[data-testid=cli-new-session] .cli-pane-head")!;
    const draft = container.querySelector<HTMLTextAreaElement>("[data-testid=cli-new-session] textarea")!;
    await act(async () => {
      Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value")!.set!.call(draft, "保留新会话草稿");
      draft.dispatchEvent(new Event("input", { bubbles: true }));
    });
    await click(header.querySelector('button[aria-label="打开会话目录"]'));
    expect(app.getAttribute("data-mobile")).toBe("list");
    expect(app.querySelector(".na-directory-footer")?.textContent).toBe("底部导航");
    expect(brand()?.textContent).toBe("NexAgent");
    expect(container.querySelector(".cli-side .na-new-session")?.textContent).toBe("新建会话");
    await click(button("新建会话"));
    expect(app.getAttribute("data-mobile")).toBe("pane");
    expect(container.querySelector("[data-testid=cli-new-session] textarea")).toBe(draft);
    expect(draft.value).toBe("保留新会话草稿");
  });

  it("groups sessions by computer and project, identifies each harness and surfaces actionable states", async () => {
    await mount({
      devices: [device({ id: "dev1", name: "办公室电脑" }), device({ id: "dev2", name: "笔记本", online: false })],
      sessions: [
        session({ nativeId: "1", cwd: "D:\\work\\alpha", title: "修复登录", state: "waiting" }),
        session({ nativeId: "2", engine: "codex", cwd: "D:\\work\\beta", title: "写测试", state: "running", lastActivityAt: 5_000 }),
        session({ deviceId: "dev2", nativeId: "3", cwd: "/home/me/app", title: "整理笔记", online: false }),
      ],
    });
    const devices = [...container.querySelectorAll(".cli-device")];
    expect([...container.querySelectorAll(".na-device-pills button span")].map((entry) => entry.textContent)).toEqual(["全部", "办公室电脑", "笔记本"]);
    expect([...devices[0].querySelectorAll(".na-engine")].map((entry) => entry.getAttribute("title"))).toEqual(["Codex · 运行中", "Claude Code · 等你处理"]);
    // live sessions stay in their projects; nothing is pinned above the computers
    expect(container.querySelector(".na-active")).toBeNull();
    expect([...devices[0].querySelectorAll(".na-folder strong")].map((entry) => entry.textContent)).toEqual(["beta", "alpha"]);
    expect(devices[0].querySelector(".na-project > .na-branch > .na-node .cli-row-title")?.textContent).toBe("写测试");
    expect(devices[0].querySelector("[data-group]")).toBeNull();
    const chips = [...container.querySelectorAll(".cli-device .cli-row .cli-chip")].map((entry) => entry.textContent);
    expect(chips).toEqual(["运行中", "等你处理", "电脑离线"]);
    expect(text()).toContain("选择一个会话");
  });

  it("says so when no computer is connected", async () => {
    await mount({ devices: [], sessions: [] });
    expect(text()).toContain("还没有电脑接入");
  });

  it("shows the Core error text when the first read fails", async () => {
    fixture.fetchSnapshot.mockRejectedValue(new CliApiError("raw", "device_offline", 502));
    await act(async () => { root.render(createElement(CliAgentsWorkspace, { sidebar: null, dark: false, collapsed: false, onSwitchMode: () => {}, stream })); });
    await flush();
    expect(container.querySelector("[role=alert]")?.textContent).toContain("电脑离线");
    fixture.fetchSnapshot.mockResolvedValue({ devices: [device()], sessions: [session()] });
    await click(button("重新加载"));
    await flush();
    expect(container.querySelector("[role=alert]")).toBeNull();
    expect(text()).toContain("修复登录");
  });

  it("applies pushed list and delta messages", async () => {
    await mount({ devices: [device()], sessions: [session({ title: "修复登录" })] });
    await act(async () => { socket.open(); });
    expect(socket.messages()).toContainEqual({ type: "sub.list" });
    await act(async () => {
      socket.push({ type: "list.delta", upserts: [session({ nativeId: "2", title: "新任务", state: "running" })], removes: [session().key] });
    });
    expect(text()).toContain("新任务");
    expect(text()).not.toContain("修复登录");
  });

  it("warns about workers, does nothing on cancel, then removes only the sessions confirmed by Core", async () => {
    const capable = device({ cliAgents: { ...device().cliAgents!, features: ["sessionManage"] } });
    const lead = session({ title: "主会话", lastActivityAt: Date.now() });
    const worker = session({ nativeId: "worker", title: "协作子会话", lastActivityAt: Date.now() });
    const other = session({ nativeId: "other", title: "独立会话", lastActivityAt: Date.now() });
    await mount({ devices: [capable], sessions: [lead, worker, other] }, worker.key);
    const open = async () => {
      await click(button("主会话的操作"));
      await click(button("删除会话", document));
      return document.querySelector(".na-dialog")!;
    };
    const dialog = await open();
    expect(dialog.textContent).toContain("通过协作创建的子会话");
    await click(button("关闭", dialog));
    expect(fixture.deleteWorkbenchSession).not.toHaveBeenCalled();
    expect(button("协作子会话的操作")).not.toBeNull();
    fixture.deleteWorkbenchSession.mockResolvedValue({ deletedKeys: [worker.key, lead.key] });
    fixture.fetchSnapshot.mockImplementation(() => new Promise(() => {}));
    await click(button("删除会话", await open()));
    await flush();
    expect(fixture.deleteWorkbenchSession).toHaveBeenCalledTimes(1);
    expect(button("主会话的操作")).toBeNull();
    expect(button("协作子会话的操作")).toBeNull();
    expect(button("独立会话的操作")).not.toBeNull();
  });

  it("dismisses deletion immediately, ignores stale list pushes and keeps a newly selected session", async () => {
    const capable = device({ cliAgents: { ...device().cliAgents!, features: ["sessionManage"] } });
    const first = session({ title: "待删除", lastActivityAt: Date.now() });
    const other = session({ nativeId: "other", title: "保留会话", lastActivityAt: Date.now() });
    let complete!: () => void;
    fixture.deleteWorkbenchSession.mockImplementation(() => new Promise(resolve => { complete = () => resolve({}); }));
    await mount({ devices: [capable], sessions: [first, other] }, first.key);
    await act(async () => { socket.open(); });
    await click(button("待删除的操作"));
    await click(button("删除会话", document));
    await click(button("删除会话", document.querySelector(".na-dialog")!));
    expect(document.querySelector(".na-dialog")).toBeNull();
    expect(button("待删除的操作")).toBeNull();
    await act(async () => { socket.push({ type: "list.delta", upserts: [first], removes: [] }); });
    expect(button("待删除的操作")).toBeNull();
    const next = () => [...container.querySelectorAll<HTMLElement>('[data-session-key]')]
      .find((entry) => entry.querySelector('.cli-row-title')?.textContent === "保留会话")?.querySelector('.cli-row-main') ?? null;
    await click(next());
    fixture.fetchSnapshot.mockResolvedValue({ devices: [capable], sessions: [other], teams: [] });
    await act(async () => { complete(); });
    expect(next()?.getAttribute("aria-current")).toBe("true");
    expect(fixture.deleteWorkbenchSession).toHaveBeenCalledTimes(1);
  });

  it("restores a rejected archive without closing another confirmation", async () => {
    const capable = device({ cliAgents: { ...device().cliAgents!, features: ["sessionManage"] } });
    const first = session({ title: "待归档", lastActivityAt: Date.now() });
    const other = session({ nativeId: "other", title: "另一条", lastActivityAt: Date.now() });
    let fail!: () => void;
    fixture.archiveWorkbenchSession.mockImplementation(() => new Promise((_, reject) => {
      fail = () => reject(new CliApiError("offline", "device_offline", 502));
    }));
    await mount({ devices: [capable], sessions: [first, other] });
    await click(button("待归档的操作"));
    await click(button("归档会话", document));
    await click(button("归档会话", document.querySelector(".na-dialog")!));
    expect(document.querySelector(".na-dialog")).toBeNull();
    expect(button("待归档的操作")).toBeNull();
    await click(button("另一条的操作"));
    await click(button("删除会话", document));
    await act(async () => { fail(); });
    expect(button("待归档的操作")).not.toBeNull();
    expect(container.querySelector("[role=alert]")?.textContent).toContain("电脑离线");
    expect(document.querySelector(".na-dialog")?.textContent).toContain("另一条");
    expect(fixture.deleteWorkbenchSession).not.toHaveBeenCalled();
  });

  it("archives a session that has no workbench row yet, by its key", async () => {
    fixture.archiveWorkbenchSession.mockResolvedValue({});
    const capable = device({ cliAgents: { ...device().cliAgents!, features: ["sessionManage"] } });
    await mount({ devices: [capable], sessions: [session()] });
    await click(container.querySelector(".na-more"));
    expect([...document.querySelectorAll(".na-menu button")].map((el) => el.textContent)).not.toContain("隐藏");
    await click([...document.querySelectorAll(".na-menu button")].find((el) => el.textContent === "归档会话") ?? null);
    await click([...document.querySelectorAll(".na-dialog button")].find((el) => el.textContent === "归档会话") ?? null);
    await flush();
    expect(fixture.archiveWorkbenchSession).toHaveBeenCalledWith({ key: "dev1:claude:s1" }, true);
    expect(document.querySelector(".na-dialog")).toBeNull();
  });

  it("restores and deletes natively archived sessions via the workbench archive/delete routes", async () => {
    fixture.archiveWorkbenchSession.mockResolvedValue({});
    fixture.deleteWorkbenchSession.mockResolvedValue({});
    const capable = device({ cliAgents: { ...device().cliAgents!, features: ["sessionManage"] } });
    await mount({ devices: [capable], sessions: [session(), session({ nativeId: "arch", title: "原生归档", archived: true })] });
    await click(button("已归档"));
    expect(text()).toContain("原生归档");
    await click(container.querySelector(".na-more"));
    await click([...document.querySelectorAll(".na-menu button")].find((el) => el.textContent === "恢复会话") ?? null);
    await flush();
    expect(fixture.archiveWorkbenchSession).toHaveBeenCalledWith({ key: "dev1:claude:arch" }, false);
    await click(button("已归档"));
    await click(container.querySelector(".na-more"));
    await click([...document.querySelectorAll(".na-menu button")].find((el) => el.textContent === "删除会话") ?? null);
    await click([...document.querySelectorAll(".na-dialog button")].find((el) => el.textContent === "删除会话") ?? null);
    await flush();
    expect(fixture.deleteWorkbenchSession).toHaveBeenCalledWith({ key: "dev1:claude:arch" });
  });

  it("lists older hidden sessions under 已归档 and restores them", async () => {
    await mount({ devices: [device()], sessions: [session(), session({ nativeId: "2", title: "旧任务", hidden: true })] });
    expect(text()).not.toContain("旧任务");
    await click(button("已归档"));
    expect(text()).toContain("旧任务");
    expect(text()).not.toContain("修复登录");
    await click(container.querySelector(".na-more"));
    await click([...document.querySelectorAll(".na-menu button")].find((el) => el.textContent === "恢复会话") ?? null);
    await flush();
    expect(fixture.hideSession).toHaveBeenCalledWith("dev1:claude:2", false);
    expect(fixture.archiveWorkbenchSession).not.toHaveBeenCalled();
  });

});

describe("session pane", () => {
  it("recovers the first prompt above 54 operations after a cached subscription receives a fragmented reset", async () => {
    const row = session({ state: "running" });
    const key = row.key;
    const steps = Array.from({ length: 54 }, (_, i) => ({
      ...toolItem("t" + i, i + 2), name: i % 2 ? "Read" : "Bash", seq: i + 2,
    }));
    const prompt = { ...userItem("u1", 1, "检查登录流程"), seq: 1 };
    fixture.fetchItems.mockResolvedValueOnce({ items: [prompt, ...steps.slice(0, 14)], more: false, epoch: 1 });
    authorizeLocalCache({ cursor: 1, coreId: "core", bootId: "boot", privacyEpoch: 3 }, "owner");
    queueLocalCache(localCacheScope(), `cli-tail:${key}`, { items: [userItem("old", 1, "磁盘预览")], marks: [""] });
    try {
      await mount({ devices: [device()], sessions: [row] }, key);
      await act(async () => {
        socket.open();
        socket.push({ type: "items", key, reset: true, more: true, epoch: 1, items: steps.slice(14, 34), continues: true });
      });
      expect(fixture.fetchItems).not.toHaveBeenCalled();
      expect(text()).toContain("磁盘预览");
      await act(async () => socket.push({ type: "items", key, epoch: 1, items: steps.slice(34) }));
      expect(fixture.fetchItems.mock.calls).toEqual([[key, "t14"]]);
      expect(transcript().querySelector("[data-testid=cli-user]")?.textContent).toContain("检查登录流程");
      expect(transcript().textContent).not.toMatch(/54 项操作|ls -la/);
      expect(transcript().querySelector(".cli-step, .message-progress")).toBeNull();
      await click(button("执行详情", transcript()));
      expect(container.querySelectorAll(".na-execution .cli-step")).toHaveLength(54);
      expect(button("加载更早的记录")).toBeNull();
      await act(async () => socket.push({ type: "items", key, epoch: 1, reset: true, more: true, items: steps.slice(14) }));
      expect(transcript().querySelectorAll("[data-testid=cli-user]")).toHaveLength(1);
      expect(button("加载更早的记录")).toBeNull();
      expect(fixture.fetchItems).toHaveBeenCalledTimes(1);
    } finally { clearLocalCache(); }
  });

  it("continues past six tool-only pages and stops when it finds the prompt", async () => {
    const key = "dev1:claude:s1";
    for (let i = 7; i > 0; i--) {
      fixture.fetchItems.mockResolvedValueOnce({ items: [toolItem("t" + i, i)], more: true });
    }
    fixture.fetchItems.mockResolvedValueOnce({ items: [userItem("u", 0, "这轮的提问")], more: true });
    await mount({ devices: [device()], sessions: [session({ state: "running" })] }, key);
    expect(fixture.fetchItems).toHaveBeenCalledTimes(8);
    expect(fixture.fetchItems).toHaveBeenLastCalledWith(key, "t1");
    expect(text()).toContain("这轮的提问");
    expect(button("加载更早的记录")?.disabled).toBe(false);
  });

  it("discards a delayed older page after a rewind even if the cursor id was reused", async () => {
    const key = "dev1:claude:s1";
    const items = [toolItem("t", 2)];
    let finishOldRead!: () => void;
    fixture.fetchItems
      .mockResolvedValueOnce({ items, more: true, epoch: 1 })
      .mockImplementationOnce(() => new Promise(resolve => {
        finishOldRead = () => resolve({ items: [userItem("old", 1, "已撤回的提问")], more: false, epoch: 1 });
      }))
      .mockResolvedValueOnce({ items: [userItem("new", 1, "新的提问")], more: false, epoch: 2 });
    await mount({ devices: [device()], sessions: [session({ state: "running" })] }, key);
    await act(async () => {
      socket.open();
      socket.push({ type: "items", key, items, reset: true, more: true, epoch: 2 });
    });
    await act(async () => finishOldRead());
    expect(text()).toContain("新的提问");
    expect(text()).not.toContain("已撤回的提问");
    expect(fixture.fetchItems.mock.calls).toEqual([[key], [key, "t"], [key, "t"]]);
  });

  it("retries the same older cursor while keeping the visible transcript", async () => {
    const key = "dev1:claude:s1";
    const current = [1, 2, 3].map(index => ({ kind: "user", id: "u" + index, ts: index, text: "已加载 " + index }));
    fixture.fetchItems
      .mockResolvedValueOnce({ items: current, more: true })
      .mockRejectedValueOnce(new Error("历史暂时无法读取"))
      .mockResolvedValueOnce({ items: [{ kind: "user", id: "old", ts: 0, text: "更早的一条" }], more: false });
    await mount({ devices: [device()], sessions: [session({ state: "idle" })] }, key);
    await click(button("加载更早的记录"));
    expect(text()).toContain("已加载 1");
    await click(button("重试加载更早的记录"));
    expect(fixture.fetchItems.mock.calls).toEqual([[key], [key, "u1"], [key, "u1"]]);
    expect(text()).toContain("更早的一条");
    expect(text()).toContain("已加载 1");
  });

  it.each([
    [session({ engine: "agy", liveIn: "desktop", terminal: undefined }), "not_in_terminal", "会话无法从这里发送"],
    [session({ online: false, state: "running" }), "device_offline", "电脑离线"],
  ] as const)("shows an error only after a direct send is rejected (%s)", async (row, code, reason) => {
    fixture.sendMessage.mockRejectedValueOnce(new CliApiError(reason, code, 409, reason));
    await mount({ devices: [device({ online: row.online })], sessions: [row] }, row.key);
    expect(container.querySelector("[role=tablist]")).toBeNull();
    const composer = container.querySelector("[data-testid=cli-composer]")!;
    const input = composer.querySelector("textarea")!;
    await typeText(input, "试着发送");
    expect(composer.querySelector("[role=alert], .cli-composer-note")).toBeNull();
    expect(fixture.sendMessage).not.toHaveBeenCalled();
    await click(button("发送"));
    expect(fixture.sendMessage).toHaveBeenCalledWith(row.key, "试着发送", undefined);
    expect(composer.querySelector("[role=alert]")?.textContent).toBe(reason);
    expect(input.value).toBe("试着发送");
    expect(fixture.interruptSession).not.toHaveBeenCalled();
  });

  it("continues a stopped session only on send and delivers to the returned key", async () => {
    fixture.continueSession.mockResolvedValue({ key: "dev1:claude:s9" });
    await mount({ devices: [device()], sessions: [session({ state: "stopped", terminal: undefined })] }, "dev1:claude:s1");
    expect(fixture.continueSession).not.toHaveBeenCalled();
    const input=container.querySelector("textarea")!;
    await act(async()=>{
      Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype,"value")!.set!.call(input,"继续测试");
      input.dispatchEvent(new Event("input",{bubbles:true}));
    });
    await click(container.querySelector('button[aria-label="发送"]'));
    await flush();
    expect(fixture.continueSession).toHaveBeenCalledWith("dev1:claude:s1", undefined);
    expect(fixture.sendMessage).toHaveBeenCalledWith("dev1:claude:s9","继续测试", expect.objectContaining({ delivery: "send" }));
    expect(localStorage.getItem("nexbot.cliSelected")).toBe("dev1:claude:s9");
  });

  it("continues the same session again after it stops while the pane stays open", async () => {
    const stopped = session({ engine: "codex", state: "stopped", terminal: undefined });
    fixture.continueSession.mockResolvedValue({ key: stopped.key });
    await mount({ devices: [device()], sessions: [stopped] }, stopped.key);
    await act(async () => socket.open());

    const input = container.querySelector("textarea")!;
    await typeText(input, "第一次发送");
    await click(button("发送"));
    expect(fixture.continueSession).toHaveBeenCalledTimes(1);
    await act(async () => {
      socket.push({ type: "list.delta", upserts: [session({ engine: "codex" })], removes: [] });
      socket.push({ type: "items", key: stopped.key, items: [assistantItem("reply", Date.now())] });
    });
    await act(async () => socket.push({ type: "list.delta", upserts: [stopped], removes: [] }));

    expect(container.querySelector("textarea")).toBe(input);
    await typeText(input, "休眠后发送");
    await click(button("发送"));
    expect(fixture.continueSession.mock.calls).toEqual([[stopped.key, undefined], [stopped.key, undefined]]);
    expect(fixture.sendMessage).toHaveBeenNthCalledWith(1, stopped.key, "第一次发送", expect.objectContaining({ delivery: "send" }));
    expect(fixture.sendMessage).toHaveBeenNthCalledWith(2, stopped.key, "休眠后发送", expect.objectContaining({ delivery: "send" }));
  });

  it("continues a stopped session with the model and effort picked in the composer", async () => {
    fixture.continueSession.mockResolvedValue({ key: "dev1:claude:s9" });
    const capable = device({ cliAgents: { ...device().cliAgents!, features: ["launchOptions", "attach"] } });
    await mount({ devices: [capable], sessions: [session({ state: "stopped", terminal: undefined, effort: "high" })] }, "dev1:claude:s1");
    await pickModel("Opus");
    expect(document.querySelector(".na-model-menu .model-menu-stops [aria-pressed=true]")?.textContent).toBe("高");
    await pickEffort("中");
    expect(document.querySelector(".na-model-menu .na-model-note")).toBeNull();
    expect(container.querySelector('button[aria-label="模型设置"]')?.textContent).toContain("中");
    const input = container.querySelector("textarea")!;
    await act(async () => {
      Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value")!.set!.call(input, "继续");
      input.dispatchEvent(new Event("input", { bubbles: true }));
    });
    await click(container.querySelector('button[aria-label="发送"]'));
    await flush();
    expect(fixture.continueSession).toHaveBeenCalledWith("dev1:claude:s1", { model: "opus", effort: "medium" });
    expect(JSON.parse(localStorage.getItem("nexagent.launch.dev1:claude:s9")!)).toEqual({ model: "opus", effort: "medium" });
  });

  it("binds the Claude settings and message to one send and records only acknowledged settings", async () => {
    fixture.sendMessage.mockResolvedValue({ status: "sent" });
    const capable = device({ cliAgents: { ...device().cliAgents!, features: ["claudeSettings"] } });
    await mount({ devices: [capable], sessions: [session()] }, "dev1:claude:s1");
    await pickModel("Sonnet");
    await pickEffort("高");
    const input = container.querySelector("textarea")!;
    await act(async () => {
      Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value")!.set!.call(input, "下一步");
      input.dispatchEvent(new Event("input", { bubbles: true }));
    });
    await click(container.querySelector('button[aria-label="发送"]'));
    await flush();
    expect(fixture.sendMessage).toHaveBeenCalledTimes(1);
    expect(fixture.sendMessage).toHaveBeenCalledWith("dev1:claude:s1", "下一步", expect.objectContaining({ claudeSettings: { model: "sonnet", effort: "high" } }));
    expect(JSON.parse(localStorage.getItem("nexagent.applied.dev1:claude:s1")!)).toEqual({ model: "sonnet", effort: "high" });
  });

  it("shows new weekly quota in the composer and open context panel after ten minutes without request cards", async () => {
    const start = Date.parse("2026-12-02T06:00:00Z");
    vi.useFakeTimers({ now: start, toFake: ["Date"] });
    try {
      let deliver!: (data: CliStatsQuotasResponse) => void;
      fixture.fetchStatsQuotas.mockReturnValueOnce(new Promise<CliStatsQuotasResponse>(resolve => { deliver = resolve; }));
      const row = session({ engine: "codex", context: { used: 5000, window: 100000 } });
      await mount({ devices: [device()], sessions: [row] }, row.key);
      await click(button("上下文用量"));
      expect(container.querySelector(".na-ctx-quota-box")).toBeNull();
      vi.setSystemTime(start + 10 * 60_000);
      await act(async () => deliver({ configured: true, devices: [{
        deviceId: row.deviceId, installationId: "local", osType: "windows",
        agents: [{
          harnessId: "codex", status: "ready", observedAt: new Date().toISOString(),
          windows: [{ label: "weekly", windowMinutes: 10080, usedPercent: 37, pace: "ok" }],
        }],
      }] }));
      expect(container.querySelector(".na-tel-quota")?.textContent).toContain("63%");
      expect(container.querySelector(".na-ctx-qbar-label")?.textContent).toBe("周额度");
      expect(container.querySelector(".na-ctx-qbar-val")?.textContent).toContain("剩余 63%");
    } finally { vi.useRealTimers(); }
  });

  it("shows how full the context is as a ring, with the numbers when opened", async () => {
    await mount({ devices: [device()], sessions: [session({ context: { used: 776256, window: 1000000 } })] }, "dev1:claude:s1");
    const ring = container.querySelector<HTMLButtonElement>("button[aria-label=上下文用量]")!;
    expect(ring.getAttribute("data-level")).toBe("high");
    expect(ring.getAttribute("title")).toBe("上下文 78% · 776K / 1M");
    expect(ring.querySelector(".na-context-fill")).toBeTruthy();
    await click(ring);
    expect(container.querySelector(".na-context-detail strong")?.textContent).toBe("78%");
    expect(container.querySelector(".na-context-detail small")?.textContent).toBe("已用 776K / 1M tokens");
  });

  it("keeps native compaction out of chat and queues normal messages even when the session still says idle", async () => {
    const row = session({ nativeId: "compact", context: { used: 111000, window: 100000 } });
    const computer = device({ cliAgents: { ...device().cliAgents!, features: ["compact"] } });
    const entry = queueEntry({ id: "compact", command: "compact", text: "/compact" });
    const snapshot = (entries: CliQueueEntry[]) => snapshotQueue({ sessionKey: row.key, entries });
    fixture.compactSession.mockResolvedValue(snapshot([entry]));
    await mount({ devices: [computer], sessions: [row] }, row.key);
    const draft = container.querySelector<HTMLTextAreaElement>("[data-testid=cli-composer] textarea")!;
    await typeText(draft, "接着做");
    await click(button("上下文用量"));
    expect(container.querySelector(".na-ctx-usage strong")?.textContent).toBe("111%");
    expect(container.querySelector<HTMLElement>(".na-ctx-bar span")?.style.width).toBe("100%");
    await click(button("压缩"));
    expect(fixture.compactSession).toHaveBeenCalledTimes(1);
    expect(draft.value).toBe("接着做");
    expect(text()).toContain("本轮结束后压缩");
    expect(button("撤销")).not.toBeNull();
    expect(queueRows()).toHaveLength(0);
    await click(button("上下文用量"));
    expect(button("压缩")?.disabled).toBe(true);
    await click(button("上下文用量"));
    const claimed = { ...entry, status: "claimed" as const, version: 2 };
    await act(async () => { socket.open(); socket.push({ type: "queue", queue: snapshot([claimed]) }); });
    expect(text()).toContain("正在压缩上下文…");
    fixture.sendMessage.mockResolvedValue({ queued: true, messageId: "q1" });
    fixture.fetchQueue.mockResolvedValue(snapshot([claimed, queueEntry({ text: draft.value, seq: 2 })]));
    await click(button("发送"));
    expect(fixture.sendMessage).toHaveBeenCalledWith(row.key, "接着做", expect.objectContaining({ delivery: "queue" }));
    expect(queueRows()).toHaveLength(1);
    expect(button("引导")).toBeNull();
    await act(async () => socket.push({ type: "queue", queue: snapshot([]) }));
    expect(text()).not.toContain("正在压缩上下文…");
    expect(transcript().textContent).not.toContain("/compact");
  });

  it("keeps manual compact retry available without queueing the next idle send", async () => {
    const row = session({ state: "idle" });
    const computer = device({ cliAgents: { ...device().cliAgents!, features: ["compact"] } });
    const failed = queueEntry({ id: "compact", seq: 0, command: "compact", text: "/compact", status: "failed", errorCode: "busy" });
    fixture.fetchQueue.mockResolvedValue(snapshotQueue({ sessionKey: row.key, entries: [failed], paused: false }));
    await mount({ devices: [computer], sessions: [row] }, row.key);
    expect(button("重试", container.querySelector(".na-compact-status")!)).not.toBeNull();
    await typeText(container.querySelector<HTMLTextAreaElement>("[data-testid=cli-composer] textarea")!, "继续");
    await click(button("发送"));
    expect(fixture.sendMessage).toHaveBeenCalledWith(row.key, "继续", expect.objectContaining({ delivery: "send" }));
    expect(fixture.compactSession).not.toHaveBeenCalled();
  });

  it("retries a failed compact by version and dismisses an uncertain result without resending it", async () => {
    const computer = device({ cliAgents: { ...device().cliAgents!, features: ["compact"] } });
    const failed = queueEntry({ id: "compact", command: "compact", text: "/compact focus", status: "failed", version: 3 });
    fixture.fetchQueue.mockResolvedValue(snapshotQueue({ entries: [failed], paused: true, pauseReason: "failed" }));
    fixture.compactSession.mockResolvedValue(snapshotQueue({ entries: [{ ...failed, status: "uncertain", version: 4 }] }));
    await mount({ devices: [computer], sessions: [session()] }, session().key);
    expect(button("继续队列")).toBeNull();
    await click(button("重试", container.querySelector(".na-compact-status")!));
    expect(fixture.compactSession).toHaveBeenCalledWith(session().key, { retryEntryId: failed.id, expectedVersion: 3 });
    expect(text()).toContain("压缩失败");
    fixture.fetchQueue.mockResolvedValue(snapshotQueue({ entries: [] }));
    await click(button("关闭", container.querySelector(".na-compact-status")!));
    expect(fixture.withdrawQueued).toHaveBeenCalledWith(failed.id, 4);
    expect(container.querySelector(".na-compact-status")).toBeNull();
    expect(fixture.sendMessage).not.toHaveBeenCalled();
  });

  it("says there is no usage yet before the session has answered", async () => {
    await mount({ devices: [device()], sessions: [session()] }, "dev1:claude:s1");
    const ring = container.querySelector<HTMLButtonElement>("button[aria-label=上下文用量]")!;
    expect(ring.getAttribute("data-level")).toBe("none");
    await click(ring);
    expect(container.querySelector(".na-context-detail small")?.textContent).toBe("暂无记录");
  });

  it("lists the models the CLI offers on the computer, as NexBot's menu does", async () => {
    fixture.fetchModels.mockResolvedValue({
      current: "auto/claude-opus-5-5[1m]",
      models: [
        { id: "opus", label: "Opus", efforts: ["low", "medium", "high", "xhigh", "max"] },
        { id: "auto/claude-opus-5-5[1m]", label: "Claude Opus 5.5 · routing group", description: "via gateway", efforts: ["low", "medium", "high"] },
      ],
    });
    const capable = device({ cliAgents: { ...device().cliAgents!, features: ["launchOptions", "models", "claudeSettings"] } });
    await mount({ devices: [capable], sessions: [session()] }, "dev1:claude:s1");
    expect(fixture.fetchModels).toHaveBeenCalledWith("dev1", "claude", undefined);
    await click(container.querySelector('button[aria-label="模型设置"]'));
    const rows = [...document.querySelectorAll(".na-model-menu [role=option] .model-menu-name")].map((entry) => entry.textContent);
    expect(rows).toEqual(["默认", "Opus", "Claude Opus 5.5 · routing group"]);
    // the default row names what the CLI's settings choose
    expect(document.querySelector(".na-model-menu [role=option] small")?.textContent).toBe("Claude Opus 5.5 · routing group");
    await pickModel("Claude Opus 5.5 · routing group");
    expect([...document.querySelectorAll(".na-model-menu .model-menu-stops button")].map((entry) => entry.textContent)).toEqual(["低", "中", "高", "很高", "最高"]);
    expect(document.querySelector(".na-model-menu .model-menu-stops [aria-pressed=true]")).toBeNull();
    await pickEffort("高");
    const input = container.querySelector("textarea")!;
    await act(async () => {
      Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value")!.set!.call(input, "继续");
      input.dispatchEvent(new Event("input", { bubbles: true }));
    });
    await click(container.querySelector('button[aria-label="发送"]'));
    await flush();
    expect(fixture.sendMessage).toHaveBeenCalledTimes(1);
    expect(fixture.sendMessage).toHaveBeenCalledWith("dev1:claude:s1", "继续", expect.objectContaining({ claudeSettings: { model: "auto/claude-opus-5-5[1m]", effort: "high" } }));
  });

  it("groups ZCode models by plan and API provider with a top switcher and disambiguates duplicate names", async () => {
    fixture.fetchModels.mockResolvedValue({
      current: "account:bigmodel-start-plan/GLM-5.3-Flash",
      currentEffort: "max",
      models: [
        {
          id: "account:bigmodel-individual-coding-plan/GLM-5.3",
          label: "GLM-5.3",
          description: "BigModel",
          provider: "account:bigmodel-individual-coding-plan",
          providerLabel: "BigModel",
          providerBadge: "个人",
          providerKind: "plan",
          efforts: ["low", "high", "max"],
        },
        {
          id: "account:bigmodel-start-plan/GLM-5.3-Flash",
          label: "GLM-5.3-Flash",
          description: "Start Plan",
          provider: "account:bigmodel-start-plan",
          providerLabel: "Start Plan",
          providerBadge: "免费",
          providerKind: "plan",
          efforts: ["low", "max"],
        },
        {
          id: "06d54a34-df54-4b8a-a434-e5e9504b9be6/glm-5.3",
          label: "GLM-5.3",
          description: "智谱",
          provider: "06d54a34-df54-4b8a-a434-e5e9504b9be6",
          providerLabel: "智谱",
          providerBadge: "API",
          providerKind: "api",
          efforts: ["high"],
        },
      ],
    });
    const capable = device({ cliAgents: { ...device().cliAgents!, engines: ["zcode"], features: ["launchOptions", "models"] } });
    const zcodeSession = session({
      key: "dev1:zcode:s1",
      engine: "zcode",
      nativeId: "s1",
      state: "stopped",
      terminal: undefined,
      model: undefined,
    });
    await mount({ devices: [capable], sessions: [zcodeSession] }, "dev1:zcode:s1");
    expect(fixture.fetchModels).toHaveBeenCalledWith("dev1", "zcode", undefined);
    const trigger = container.querySelector('button[aria-label="模型设置"]')!;
    expect(trigger.textContent).toContain("GLM-5.3-Flash");
    expect(trigger.textContent).toContain("最高");

    await click(trigger);
    const providerBtn = document.querySelector<HTMLButtonElement>('.na-model-menu button[aria-label="套餐与供应商"]')!;
    expect(providerBtn.textContent).toContain("Start Plan");
    expect(providerBtn.textContent).toContain("免费");
    expect([...document.querySelectorAll(".na-model-menu [role=option] .model-menu-name")].map((el) => el.textContent)).toEqual([
      "默认",
      "GLM-5.3-Flash",
    ]);

    // Switch to the API provider 智谱 and choose its GLM-5.3
    await click(providerBtn);
    const providerOptions = [...document.querySelectorAll<HTMLButtonElement>('.na-model-menu [aria-label="套餐与供应商"] [role=option]')];
    expect(providerOptions.map((el) => el.querySelector(".model-menu-name")?.textContent)).toEqual(["BigModel", "Start Plan", "智谱"]);
    await click(providerOptions[2]!);
    expect([...document.querySelectorAll(".na-model-menu [role=option] .model-menu-name")].map((el) => el.textContent)).toEqual(["GLM-5.3"]);
    await click(document.querySelector<HTMLButtonElement>(".na-model-menu [role=option]")!);
    expect(trigger.textContent).toContain("智谱 · GLM-5.3");
  });

  it("sends a message with Enter and shows Core's error text", async () => {
    await mount({ devices: [device()], sessions: [session()] }, "dev1:claude:s1");
    const box = container.querySelector("textarea") as HTMLTextAreaElement;
    const type = async (value: string) => {
      await act(async () => {
        Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value")!.set!.call(box, value);
        box.dispatchEvent(new Event("input", { bubbles: true }));
      });
    };
    await type("跑一下测试");
    await act(async () => { box.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true })); });
    await flush();
    expect(fixture.sendMessage).toHaveBeenCalledWith("dev1:claude:s1", "跑一下测试", expect.objectContaining({ delivery: "send" }));
    expect(box.value).toBe("");

    fixture.sendMessage.mockRejectedValueOnce(new CliApiError("raw", "device_offline", 502));
    await type("再来一次");
    await act(async () => { box.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true })); });
    await flush();
    expect(container.querySelector(".cli-composer-error")?.textContent).toContain("电脑离线");
    expect(box.value).toBe("再来一次");
    // drafts outlive the pane; leave none behind for the next session test
    await type("");
  });

  it("stops a running turn through the workbench contract and pauses the queue", async () => {
    await mount({ devices: [device()], sessions: [session({ state: "running" })] }, "dev1:claude:s1");
    await click(button("停止"));
    expect(fixture.stopSession).toHaveBeenCalledWith("dev1:claude:s1", expect.any(String));
  });

  it("shows one button while a turn runs: Stop with an empty box, Send once there is text", async () => {
    await mount({ devices: [device()], sessions: [session({ state: "running" })] }, "dev1:claude:s1");
    const box = container.querySelector("[data-testid=cli-composer]")!;
    const labels = () => [...box.querySelectorAll(".na-stop, button[type=submit]")].map((el) => el.getAttribute("aria-label"));
    const typeInto = async (element: HTMLTextAreaElement, value: string) => act(async () => {
      Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value")!.set!.call(element, value);
      element.dispatchEvent(new Event("input", { bubbles: true }));
    });
    expect(labels()).toEqual(["停止"]);
    await typeInto(box.querySelector("textarea")!, "顺便看一下日志");
    expect(labels()).toEqual(["发送"]);
    await typeInto(box.querySelector("textarea")!, "");
    expect(labels()).toEqual(["停止"]);
  });

  it("titles the pane with the name Core keeps, not the CLI's own title", async () => {
    await mount({
      devices: [device()],
      sessions: [session({ title: "新会话已建立" })],
      workbench: [{ id: "wb1", sessionKey: "dev1:claude:s1", cwd: "D:\\work\\alpha", kind: "fork", title: "修复登录（fork）", archived: false, version: 1 }],
    }, "dev1:claude:s1");
    await flush();
    expect(container.querySelector(".cli-pane-title strong")?.textContent).toBe("修复登录（fork）");
  });

  it("offers the design's composer controls outside the review fixture", async () => {
    await mount({ devices: [device()], sessions: [session({ state: "running", model: "claude-opus" })] }, "dev1:claude:s1");
    const box = container.querySelector("[data-testid=cli-composer]")!;
    expect(box.querySelector("textarea")?.getAttribute("placeholder")).toBe("发消息，或输入 / 选择命令和技能");
    expect(box.querySelector('button[aria-label="添加"]')).not.toBeNull();
    expect(box.querySelector('button[aria-label="上下文用量"]')).not.toBeNull();
    expect(box.querySelector('button[aria-label="模型设置"]')?.querySelector('span')?.textContent).toBe("claude-opus");
    // running with an empty box: only the stop button, no native select, no delivery switch
    expect(box.querySelector("select")).toBeNull();
    expect(box.querySelector("[role=radiogroup]")).toBeNull();
    expect(box.querySelector(".na-stop")?.getAttribute("aria-label")).toBe("停止");
    await typeText(box.querySelector("textarea")!, "再加个暂停键");
    expect(box.querySelector("[role=radiogroup]")).toBeNull();
  });

  it("queues behind a busy Claude inbox without offering an unsupported steer", async () => {
    await mount({ devices: [device()], sessions: [session({ state: "running", liveIn: "terminal", terminal: undefined, sendVia: "inbox" })] }, "dev1:claude:s1");
    await typeText(container.querySelector("textarea")!, "还在吗");
    expect(container.querySelector("[role=radiogroup]")).toBeNull();
    await click(button("发送"));
    expect(fixture.sendMessage).toHaveBeenCalledWith("dev1:claude:s1", "还在吗", expect.objectContaining({ delivery: "queue" }));
  });

  it.each([
    ["running", false, false], ["running", true, true], ["idle", true, false],
  ] as const)("gates inbox steering in the transcript: state %s, inboxSteer %s", async (state, capable, canSteer) => {
    const row = session({ state, liveIn: "desktop", terminal: undefined, sendVia: "inbox" });
    const computer = device({ cliAgents: { ...device().cliAgents!, features: capable ? ["inboxSteer"] : [] } });
    fixture.fetchQueue.mockResolvedValue(snapshotQueue());
    fixture.steerQueued.mockResolvedValue({ entry: queueEntry({ status: "sent" }) });
    await mount({ devices: [computer], sessions: [row] }, row.key);
    expect(queueRows()).toHaveLength(1);
    expect(button("更多操作", queueRows()[0])).not.toBeNull();
    const steer = button("引导", queueRows()[0]);
    expect(!!steer).toBe(canSteer);
    if (canSteer) {
      await click(steer);
      expect(fixture.steerQueued).toHaveBeenCalledWith("q1", 1, { questionId: undefined });
    }
  });

  it("edits and withdraws the failed queued entry in the tray by id/version without changing the composer draft", async () => {
    const original = queueEntry({ id: "failed", status: "failed", version: 4 });
    const claimed = queueEntry({ id: "claimed", text: "投递另一条", status: "claimed", seq: 2 });
    let snapshot = snapshotQueue({ entries: [original, claimed] });
    fixture.fetchQueue.mockImplementation(async () => snapshot);
    await mount({ devices: [device()], sessions: [session()] }, snapshot.sessionKey);
    const composerDraft = container.querySelector<HTMLTextAreaElement>("[data-testid=cli-composer] textarea")!;
    await typeText(composerDraft, "下一条草稿");
    expect(queueRows()).toHaveLength(1);
    expect(deliveredQueueRows().map(row => row.textContent)).toEqual([claimed.text]);
    await click(button("更多操作", queueTray()!));
    await click(button("编辑消息", document.body));
    const editor = queueTray()!.querySelector<HTMLTextAreaElement>('textarea[aria-label="编辑排队消息"]')!;
    expect(editor.value).toBe(original.text);
    await typeText(editor, "重新发送的内容");
    const updated = { ...original, text: "重新发送的内容", version: 5 };
    snapshot = { ...snapshot, entries: [updated, claimed] };
    await click(button("保存修改", queueTray()!));
    expect(fixture.editQueued).toHaveBeenCalledWith(original.id, 4, updated.text);
    snapshot = { ...snapshot, entries: [claimed] };
    await click(button("撤销排队", queueTray()!));
    expect(fixture.withdrawQueued).toHaveBeenCalledWith(original.id, 5);
    expect(queueRows()).toHaveLength(0);
    expect(deliveredQueueRows()).toHaveLength(1);
    expect(composerDraft.value).toBe("下一条草稿");
    expect(fixture.sendMessage).not.toHaveBeenCalled();
    await typeText(composerDraft, "");
  });

  it("offers resume in the queue tray only while a paused queue has outstanding messages", async () => {
    const stoppedQueue = snapshotQueue({ paused: true, pauseReason: "stopped" });
    fixture.fetchQueue.mockResolvedValue(stoppedQueue);
    await mount({ devices: [device()], sessions: [session()] }, stoppedQueue.sessionKey);
    await act(async () => socket.open());
    expect(queueTray()?.textContent).toContain("队列已暂停");
    expect(queueTray()?.textContent).toContain("已停止");
    expect(button("继续队列", container.querySelector("[data-testid=cli-composer]")!)).toBeNull();
    await click(button("继续队列", queueTray()!));
    expect(fixture.resumeQueue).toHaveBeenCalledWith(stoppedQueue.sessionKey);
    await act(async () => socket.push({ type: "queue", queue: { ...stoppedQueue, entries: [] } }));
    expect(text()).not.toContain("队列已暂停");
    expect(button("继续队列")).toBeNull();
  });

  it("shows a sent message at once and empties the box before Core answers", async () => {
    let answer!: (value: unknown) => void;
    fixture.sendMessage.mockImplementation(() => new Promise((resolve) => { answer = resolve; }));
    await mount({ devices: [device()], sessions: [session()] }, "dev1:claude:s1");
    const box = container.querySelector("textarea") as HTMLTextAreaElement;
    await typeText(box, "做个贪吃蛇");
    await act(async () => { box.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true })); });
    expect(box.value).toBe("");
    expect(container.querySelector("[data-testid=cli-user-echo] .cli-bubble")?.textContent).toBe("做个贪吃蛇");
    expect(container.querySelector("[data-testid=cli-working]")).not.toBeNull();
    expect(container.querySelector(".na-busy-icon")).toBeNull();
    await act(async () => { answer({ status: "sent" }); });
    await flush();
  });

  it("puts a message that failed to send back in the box", async () => {
    fixture.sendMessage.mockRejectedValue(new Error("offline"));
    await mount({ devices: [device()], sessions: [session()] }, "dev1:claude:s1");
    const box = container.querySelector("textarea") as HTMLTextAreaElement;
    await typeText(box, "做个贪吃蛇");
    await act(async () => { box.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true })); });
    await flush();
    expect(box.value).toBe("做个贪吃蛇");
    expect(container.querySelector("[data-testid=cli-user-echo]")).toBeNull();
    expect(container.querySelector("[data-testid=cli-working]")).toBeNull();
  });

  const regenerationDevice = () => device({ cliAgents: { ...device().cliAgents!, features: ["conversation", "regenerate"] } });
  it("only exposes actions on the selected prompt and permits regeneration during partial output", async () => {
    const now = Date.now();
    fixture.fetchItems.mockResolvedValue({ more: false, items: [
      userItem("u1", now - 90_000, "已经答过"), assistantItem("a1", now - 89_000),
      userItem("u2", now - 80_000, "还在回复"), assistantItem("a2", now, "部分输出"),
    ] });
    await mount({ devices: [regenerationDevice()], sessions: [session({ state: "running" })] }, "dev1:claude:s1");
    await flush();
    const users = [...container.querySelectorAll("[data-testid=cli-user]")];
    expect(container.querySelector(".na-sent-actions")).toBeNull();
    await click(users[0].querySelector(".cli-bubble")!);
    expect(users[0].querySelectorAll(".na-sent-actions button")).toHaveLength(1);
    await click(users[1].querySelector(".cli-bubble")!);
    expect(users[0].querySelector(".na-sent-actions")).toBeNull();
    expect(users[1].querySelectorAll(".na-sent-actions button")).toHaveLength(2);
    await click(container.querySelector(".cli-transcript")!);
    expect(container.querySelector(".na-sent-actions")).toBeNull();
  });

  it("only submits on confirmation and leaves the composer draft intact", async () => {
    fixture.fetchItems.mockResolvedValue({ more: false, items: [userItem("u1", Date.now(), "原来的问题")] });
    fixture.sendMessage.mockResolvedValue({ status: "sent" });
    await mount({ devices: [regenerationDevice()], sessions: [session({ state: "running" })] }, "dev1:claude:s1");
    await flush();
    const draft = container.querySelector("textarea")!;
    await typeText(draft, "下一条消息");
    const edit = async () => {
      await click(container.querySelector("[data-testid=cli-user] .cli-bubble")!);
      await click(container.querySelector('[aria-label="编辑并重新生成"]')!);
    };
    await edit();
    expect(container.querySelector<HTMLTextAreaElement>(".na-regenerate textarea")?.value).toBe("原来的问题");
    await click(container.querySelector('.na-regenerate button[type="button"]')!);
    expect(fixture.sendMessage).not.toHaveBeenCalled();
    expect(fixture.interruptSession).not.toHaveBeenCalled();
    expect(container.querySelector("[data-testid=cli-user] .cli-bubble")?.textContent).toBe("原来的问题");
    await edit();
    await typeText(container.querySelector(".na-regenerate textarea")!, "修改后的问题");
    await click(container.querySelector('.na-regenerate button[type="submit"]')!);
    expect(fixture.sendMessage).toHaveBeenCalledExactlyOnceWith("dev1:claude:s1", "修改后的问题", expect.objectContaining({ revisesMessageId: "u1", delivery: "send" }));
    expect(fixture.interruptSession).not.toHaveBeenCalled();
    expect(draft.value).toBe("下一条消息");
  });

  it("keeps the draft and reuses the request id when delivery is held", async () => {
    fixture.fetchItems.mockResolvedValue({ more: false, items: [userItem("u1", Date.now(), "原问题")] });
    fixture.sendMessage.mockResolvedValue({ status: "sent", delivery: "unconfirmed", held: true });
    await mount({ devices: [regenerationDevice()], sessions: [session({ state: "running" })] }, "dev1:claude:s1");
    await flush();
    await click(container.querySelector("[data-testid=cli-user] .cli-bubble")!);
    await click(container.querySelector('[aria-label="编辑并重新生成"]')!);
    await typeText(container.querySelector(".na-regenerate textarea")!, "保留修改");
    const confirm = () => click(container.querySelector('.na-regenerate button[type="submit"]')!);
    await confirm();
    expect(container.querySelector(".na-regenerate [role=status]")?.textContent).toContain("尚未收下");
    expect(container.querySelector<HTMLTextAreaElement>(".na-regenerate textarea")?.value).toBe("保留修改");
    expect(container.querySelector('[aria-label="复制草稿"]')).toBeTruthy();
    await confirm();
    expect(fixture.sendMessage.mock.calls[1]?.[2].requestId).toBe(fixture.sendMessage.mock.calls[0][2].requestId);
  });

  it("keeps model call errors in the conversation without opening a dialog", async () => {
    const now = Date.now();
    fixture.fetchItems.mockResolvedValue({ more: false, items: [
      { kind: "user", id: "u0", ts: now - 600_000, text: "旧的" },
      { kind: "notice", id: "old", ts: now - 590_000, level: "error", text: "API Error: 529 overloaded" },
    ] });
    await mount({ devices: [device()], sessions: [session({ state: "running" })] }, "dev1:claude:s1");
    await flush();
    expect(document.querySelector('[role="alertdialog"]')).toBeNull();
    await act(async () => { socket.open(); socket.push({ type: "items", key: "dev1:claude:s1", items: [{ kind: "notice", id: "new", ts: Date.now(), level: "error", text: "API Error: Request rejected (429) · credits are used up" }] }); });
    await flush();
    expect(container.querySelector(".cli-transcript")?.textContent).toContain("模型调用失败：模型服务的额度已用完");
    expect(document.querySelector('[role="alertdialog"]')).toBeNull();
  });

  it("says a sent message was delivered until the session answers", async () => {
    fixture.sendMessage.mockResolvedValue({ status: "sent" });
    await mount({ devices: [device()], sessions: [session()] }, "dev1:claude:s1");
    const box = container.querySelector("textarea") as HTMLTextAreaElement;
    await act(async () => {
      Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value")!.set!.call(box, "hi");
      box.dispatchEvent(new Event("input", { bubbles: true }));
    });
    await act(async () => { box.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true })); });
    await flush();
    // only the dots: no delivery wording under them
    expect(container.querySelector("[data-testid=cli-working] .na-working-dots")).not.toBeNull();
    expect(container.querySelector("[data-testid=cli-working]")?.textContent).not.toContain("已送达");
  });

  it.each(["zcode", undefined] as const)("uses the green plush working indicator for %s", async engine => {
    await act(async () => { root.render(createElement(WorkingRow, { engine, label: "正在思考", byline: false })); });
    const indicator = container.querySelector('[data-testid="cli-working"] [role="status"]');
    expect(indicator?.getAttribute("aria-label")).toBe("正在思考");
    expect(indicator?.querySelector(".plush-body > img")?.getAttribute("src")).toBe("/companions/plush/green.webp");
    expect(indicator?.querySelector(".plush-gaze img")?.getAttribute("src")).toBe("/companions/plush/green-eyes.webp");
    expect(indicator?.querySelector(".companion-badge")).toBeNull();
  });

  it.each(["session-first", "projection-first"])("keeps the same Claude animation from send through projected progress (%s)", async order => {
    const row = session(), key = row.key;
    const page = { view: "conversation", epoch: 1, more: false };
    fixture.fetchItems.mockResolvedValue({ ...page, items: [] });
    await mount({ devices: [regenerationDevice()], sessions: [row] }, key);
    await act(async () => socket.open());
    await typeText(container.querySelector("textarea")!, "查一下");
    await click(container.querySelector('button[type="submit"]'));
    const indicator = () => transcript().querySelector('.na-working-dots[data-kind="claude-ember"]');
    const original = indicator();
    expect(original).not.toBeNull();
    const turnId = "u1", startedAt = Date.now();
    const prompt = { ...userItem(turnId, startedAt, "查一下"), turnId };
    const info = { startedAt, hasDetails: false, revision: "r1" };
    const push = (state: string, ...extra: unknown[]) => act(async () => socket.push({ type: "items", key, ...page,
      items: [{ ...prompt, turnInfo: { ...info, state } }, ...extra] }));
    await push("ended"); // The transcript already contains the prompt, but discovery still says idle.
    expect(transcript().querySelector("[data-testid=cli-user-echo]")).toBeNull();
    expect(indicator()).toBe(original);
    const running = () => act(async () => socket.push({ type: "list.delta", upserts: [{ ...row, state: "running" }], removes: [] }));
    const live = () => push("running");
    for (const update of order === "session-first" ? [running, live] : [live, running]) {
      await update();
      expect(indicator()).toBe(original);
    }
    const reply = { ...assistantItem("a1", startedAt + 1, "我先看看"), turnId };
    await push("running", reply);
    expect(indicator()).toBe(original);
    await push("ended", { ...reply, replyPhase: "final" });
    expect(indicator()).toBeNull();
  });

  it.each(["ended", "aborted", "failed"])("does not restart the indicator on a late send receipt after a turn %s", async state => {
    const row = session(), key = row.key;
    const page = { view: "conversation", epoch: 1, more: false };
    fixture.fetchItems.mockResolvedValue({ ...page, items: [] });
    let finish!: () => void;
    fixture.sendMessage.mockImplementationOnce(() => new Promise(resolve => { finish = () => resolve({ status: "sent" }); }));
    await mount({ devices: [regenerationDevice()], sessions: [row] }, key);
    await act(async () => socket.open());
    await typeText(container.querySelector("textarea")!, "继续");
    await click(container.querySelector('button[type="submit"]'));
    const startedAt = Date.now();
    const push = (phase: string) => act(async () => socket.push({ type: "items", key, ...page, items: [{
      ...userItem("u1", startedAt, "继续"), turnId: "u1", turnInfo: { state: phase, startedAt, hasDetails: false, revision: "r1" },
    }] }));
    if (state === "ended") await push("running");
    await push(state);
    expect(transcript().querySelector("[data-testid=cli-working]")).toBeNull();
    await act(async () => finish());
    expect(transcript().querySelector("[data-testid=cli-working]")).toBeNull();
  });

  it.each(["final", "native-end", "aborted", "failed"])("keeps one Codex animation through early reasoning and delayed session updates until %s", async end => {
    const row = session({ engine: "codex" }), key = row.key;
    const page = { view: "conversation", epoch: 1, more: false };
    const startedAt = Date.now(), turnId = "current:started";
    const previous = { ...userItem("prior", startedAt - 20000, "上一轮"), turnId: "previous", turnInfo: {
      state: "ended", startedAt: startedAt - 20000, endedAt: startedAt - 10000, hasDetails: true, revision: "r0",
    } };
    fixture.fetchItems.mockResolvedValue({ ...page, items: [previous] });
    await mount({ devices: [regenerationDevice()], sessions: [row] }, key);
    await act(async () => socket.open());
    await typeText(container.querySelector("textarea")!, "核对一下");
    await click(container.querySelector('button[type="submit"]'));
    const indicator = () => transcript().querySelector('.na-working-dots[data-kind="codex-step"]');
    const footers = () => transcript().querySelectorAll('.na-reply-actions button[aria-label="执行详情"]');
    const original = indicator();
    expect(original).not.toBeNull();
    const continuous = () => {
      expect(indicator()).toBe(original);
      expect(original?.getAttribute("aria-label")).toBe("输出中");
      expect(footers()).toHaveLength(1); // Only the previous turn has finished.
    };
    continuous();
    const prompt = { ...userItem("u", startedAt, "核对一下"), turnId };
    const info = { state: "ended", startedAt, endedAt: startedAt + 5000, hasDetails: true, revision: "r1" };
    const push = (items: unknown[], removeIds?: string[]) => act(async () => {
      socket.push({ type: "items", key, ...page, items, ...(removeIds && { removeIds }) });
    });
    // An older executor can first send an empty placeholder, then only the prompt and details.
    await push([{ id: turnId, turnId, ts: startedAt, kind: "turn", phase: "ended", turnInfo: { ...info, hasDetails: false } }]);
    continuous();
    await push([{ ...prompt, turnInfo: info }], [turnId]);
    continuous();
    const live = { ...info, state: "running", endedAt: undefined, nativeComplete: false };
    await push([{ ...prompt, turnInfo: live }]);
    continuous();
    await act(async () => socket.push({ type: "list.delta", upserts: [{ ...row, state: "running" }], removes: [] }));
    continuous();
    await push([{ ...prompt, turnInfo: { ...info, nativeComplete: false } }]);
    continuous();
    if (end === "final") {
      await push([{ ...prompt, turnInfo: live }, { ...assistantItem("a", startedAt + 6000, "已核对"), turnId, replyPhase: "final" }]);
      expect(transcript().textContent).toContain("已核对");
    } else {
      await push([{ ...prompt, turnInfo: { ...info, state: end === "native-end" ? "ended" : end, nativeComplete: end === "native-end" } }]);
      expect(footers()).toHaveLength(2);
    }
    expect(indicator()).toBeNull();
  });

  it("keeps the previous turn's collapsed streaming prose hidden when sending flips session state to running before the new prompt lands", async () => {
    const row = session({ state: "idle" }), key = row.key;
    const now = Date.now();
    fixture.fetchItems.mockResolvedValue({
      items: [
        userItem("u1", now - 20_000, "第一轮"),
        assistantItem("a1", now - 15_000, "之前的流式中间输出"),
        toolItem("t1", now - 14_000, "ok"),
        assistantItem("a2", now - 10_000, "第一轮最终结论"),
      ],
      more: false,
    });
    await mount({ devices: [device()], sessions: [row] }, key);
    await act(async () => socket.open());
    expect(transcript().textContent).toContain("第一轮最终结论");
    expect(transcript().textContent).not.toContain("之前的流式中间输出");

    await typeText(container.querySelector("textarea")!, "第二轮问题");
    await click(container.querySelector('button[type="submit"]'));
    await act(async () => socket.push({ type: "list.delta", upserts: [{ ...row, state: "running" }], removes: [] }));
    expect(transcript().textContent).toContain("第一轮最终结论");
    expect(transcript().textContent).toContain("第二轮问题");
    expect(transcript().textContent).not.toContain("之前的流式中间输出");
  });

  it.each(["terminal", "desktop"] as const)("shows Codex working dots from send through the receipt (%s)", async (surface) => {
    const row = surface === "terminal" ? session({ engine: "codex" })
      : session({ engine: "codex", liveIn: "desktop", terminal: undefined, sendVia: "daemon" });
    let finishSend!: () => void;
    fixture.sendMessage.mockImplementationOnce(() => new Promise((resolve) => {
      finishSend = () => resolve({ status: "sent", delivery: "unconfirmed", nativeQueued: surface === "terminal" });
    }));
    await mount({ devices: [device()], sessions: [row] }, row.key);
    await act(async () => socket.open());
    await typeText(container.querySelector("textarea")!, "hello");
    const dots = () => container.querySelector('[data-testid=cli-working] [aria-label="输出中"]');
    await click(container.querySelector('button[type="submit"]'));
    expect(dots()).not.toBeNull();

    await act(async () => finishSend());
    expect(dots()).not.toBeNull();
    expect(container.querySelector("[data-testid=cli-composer-note]")).toBeNull();
    expect(text()).not.toMatch(/已加入 Codex 队列|等待 Codex 确认收件/);

    await act(async () => socket.push({ type: "items", key: row.key, items: [userItem("receipt", Date.now(), "hello")] }));
    expect(dots()).not.toBeNull();
    await act(async () => socket.push({ type: "items", key: row.key, items: [assistantItem("reply", Date.now(), "done")] }));
    expect(dots()).toBeNull();
    expect(fixture.sendMessage).toHaveBeenCalledTimes(1);
  });

  it("resumes the Codex animation after an async question until the actual final reply", async () => {
    const row = session({ engine: "codex", state: "running" }), key = row.key;
    const startedAt = Date.now(), turnId = "current:started";
    const page = { view: "conversation", epoch: 1, more: false };
    const prompt = { ...userItem("prompt", startedAt, "开始"), turnId,
      turnInfo: { state: "running", startedAt, hasDetails: true, revision: "r1", nativeComplete: false } };
    const request = questionRequest({ key, tool: "request_user_input_async" });
    const question = { ...assistantItem("call_q", startedAt + 1, request.summary), turnId, replyPhase: "artifact" };
    fixture.fetchItems.mockResolvedValue({ ...page, items: [prompt, question] });
    await mount({ devices: [regenerationDevice()], sessions: [row] }, key);
    await act(async () => socket.open());
    const indicator = () => transcript().querySelector('.na-working-dots[data-kind="codex-step"]');
    await act(async () => socket.push({ type: "requests", key, requests: [request] }));
    expect(indicator()).toBeNull();
    await act(async () => {
      socket.push({ type: "request.resolved", key, id: request.id, by: "nexbot" });
      socket.push({ type: "items", key, ...page, items: [{ ...userItem("choice", startedAt + 2, "React"), turnId }] });
    });
    expect(transcript().textContent).toContain(request.summary);
    expect(indicator()).not.toBeNull();
    await act(async () => socket.push({ type: "items", key, ...page,
      items: [{ ...assistantItem("done", startedAt + 3, "已完成"), turnId, replyPhase: "final" }] }));
    expect(indicator()).toBeNull();
  });

  it("replaces Codex output dots with an unselected startup choice and submits only on confirmation", async () => {
    const row = session({ engine: "codex" });
    fixture.sendMessage.mockResolvedValueOnce({ status: "sent", delivery: "unconfirmed", nativeQueued: true });
    await mount({ devices: [device()], sessions: [row] }, row.key);
    await act(async () => {
      socket.open();
      socket.push({ type: "attention", sessions: [], needsYou: 0, unread: 0 });
    });
    await typeText(container.querySelector("textarea")!, "hello");
    await click(container.querySelector('button[type="submit"]'));
    expect(transcript().querySelector("[data-testid=cli-working]")).not.toBeNull();
    const question = "Hooks need review\n5 hooks are new or changed.\nHooks can run outside the sandbox after you trust them.";
    const labels = ["Review hooks", "Trust all and continue", "Continue without trusting (hooks won't run)"];
    const request = questionRequest({ key: row.key, tool: "TerminalPrompt", summary: "Hooks need review",
      questions: [{ header: "Codex", question, options: labels.map(label => ({ label })), multiSelect: false, allowOther: false }],
    });
    vi.useFakeTimers({ toFake: ["Date", "setTimeout", "clearTimeout"] });
    try {
      await act(async () => socket.push({ type: "requests", key: row.key, requests: [request] }));
      expect(transcript().querySelector("[data-testid=cli-working]")).toBeNull();
      const card = container.querySelector("section.cli-pane .cli-request")!;
      expect(card.textContent).toContain("outside the sandbox");
      const inputs = card.querySelectorAll<HTMLInputElement>('input[type="radio"]');
      expect(inputs).toHaveLength(3);
      expect(card.querySelector("input:checked")).toBeNull();
      // The sheet blocks actions for the first 500 ms, independently of the selection.
      expect(button("拒绝", card)?.getAttribute("aria-disabled")).toBe("true");
      await act(async () => { await vi.advanceTimersByTimeAsync(500); });
      expect(button("拒绝", card)?.getAttribute("aria-disabled")).not.toBe("true");
      expect(button("提交", card)?.getAttribute("aria-disabled")).toBe("true");
      await click(button("提交", card));
      expect(fixture.answerRequest).not.toHaveBeenCalled();
      await click(inputs[2]!);
      expect(inputs[2]!.checked).toBe(true);
      expect(fixture.answerRequest).not.toHaveBeenCalled();
      await click(button("提交", card));
      expect(fixture.answerRequest).toHaveBeenCalledWith(request.id, "allow", { [question]: labels[2] }, undefined);
      expect(fixture.sendMessage).toHaveBeenCalledTimes(1);
    } finally { vi.useRealTimers(); }
  });

  it("names the agent once per reply and shows its work as dots in the conversation", async () => {
    fixture.fetchItems.mockResolvedValue({ more: false, items: [
      { kind: "user", id: "u1", ts: 1, text: "第一问" },
      { kind: "assistant", id: "a1", ts: 2, text: "先看看" },
      { kind: "tool", id: "t1", ts: 3, name: "Read", input: "a.ts", status: "ok" },
      { kind: "assistant", id: "a2", ts: 4, text: "看完了" },
      { kind: "user", id: "u2", ts: 5, text: "第二问" },
      { kind: "assistant", id: "a3", ts: 6, text: "继续" },
    ] });
    await mount({ devices: [device()], sessions: [session({ state: "running" })] }, "dev1:claude:s1");
    const replies = [...container.querySelectorAll("[data-testid=cli-assistant]")];
    expect(replies.map((reply) => !!reply.querySelector(".na-byline"))).toEqual([true, true]);
    expect(replies[0].textContent).toContain("看完了");
    expect(text()).not.toContain("先看看");
    expect(transcript().querySelector(".message-progress")).toBeNull();
    await click(button("执行详情", replies[0].querySelector(".na-reply-actions")!));
    const details = container.querySelector(".na-execution")!;
    expect(details.textContent).toContain("先看看");
    expect(details.querySelector(".na-byline, [aria-label='复制']")).toBeNull();
    expect(transcript().textContent).not.toContain("先看看");
    // the running turn already has a reply: the working indicator follows it without another name, with live status text beside it
    const working = container.querySelector("[data-testid=cli-transcript] [data-testid=cli-working]")!;
    expect(working.querySelector(".na-byline")).toBeNull();
    expect(working.querySelectorAll(".na-working-dots > span")).toHaveLength(3);
    expect(working.querySelector(".na-working-cmd")?.textContent).toBeTruthy();
    expect(working.textContent).not.toContain("Claude Code");
  });

  it("keeps legacy commands in the execution tab, updating open operations without another request", async () => {
    const running = { ...toolItem("t1", 2, "running"), input: "git status --short" };
    const row = session({ state: "running" });
    fixture.fetchItems.mockResolvedValue({ more: false, items: [userItem("u", 1), running] });
    await mount({ devices: [device()], sessions: [row] }, row.key);
    await act(async () => socket.open());
    expect(transcript().querySelector(".na-working-cmd")?.textContent).toBe("运行命令");
    expect(transcript().textContent).not.toContain("git status");
    await click(button("执行详情", transcript()));
    const details = container.querySelector(".na-execution")!;
    const first = details.querySelector("details")!;
    expect(first.open).toBe(false);
    expect(first.querySelector("summary")?.textContent).toContain("git status --short");
    await click(first.querySelector("summary"));
    await act(async () => socket.push({ type: "items", key: row.key, items: [
      { ...running, status: "ok", output: "完成" }, assistantItem("a1", 3, "变更已确认"), toolItem("t2", 4, "running"),
    ] }));
    expect(first.open).toBe(true);
    expect(first.textContent).toContain("完成");
    expect(details.querySelectorAll("details")).toHaveLength(2);
    // Live legacy segments now stay inline. Do not duplicate them in the activity preview.
    expect(transcript().textContent?.match(/变更已确认/g)).toHaveLength(1);
    expect(transcript().querySelector(".na-working-preview")).toBeNull();
    expect(transcript().querySelector("details")).toBeNull();
    expect(fixture.fetchTurnDetails).not.toHaveBeenCalled();
  });

  it("uses turn cursors and moves the live detail entry into the final footer without a second inline log", async () => {
    const row = session({ state: "running" });
    const key = row.key, turnId = "anchor:1";
    const info = { state: "running", revision: "rev1", startedAt: 1000, hasDetails: true, preview: "已定位登录入口", activity: "正在读取 login.ts" };
    const user = { ...userItem("u1", 1000, "检查登录"), seq: 2, turnId, turnInfo: info };
    const steer = { ...userItem("u2", 2000, "先看日志"), seq: 3, turnId };
    const page = { view: "conversation", epoch: 2, more: true };
    fixture.fetchItems.mockResolvedValueOnce({ ...page, items: [user, steer] }).mockResolvedValueOnce({ ...page, more: false,
      items: [{ ...userItem("older", 100, "更早的问题"), seq: 1, turnId: "anchor:0", turnInfo: { ...info, state: "ended", hasDetails: false } }] });
    fixture.fetchTurnDetails.mockResolvedValueOnce({ items: [{ ...toolItem("step", 4000), output: "命中错误分支" }], more: true })
      .mockResolvedValueOnce({ items: [assistantItem("before", 3000, "直接对比")], more: false });
    await mount({ devices: [device()], sessions: [row] }, key);
    await act(async () => socket.open());
    expect(fixture.fetchItems).toHaveBeenCalledTimes(1);
    expect(fixture.fetchTurnDetails).not.toHaveBeenCalled();
    expect(transcript().textContent).toMatch(/检查登录[\s\S]*先看日志[\s\S]*已定位登录入口[\s\S]*正在读取 login.ts/);
    await click(button("加载更早的记录", transcript()));
    expect(fixture.fetchItems).toHaveBeenLastCalledWith(key, turnId);
    await click(button("执行详情", transcript()));
    expect(fixture.fetchTurnDetails).toHaveBeenCalledWith(key, turnId, 2, undefined, expect.any(AbortSignal));
    const panel = container.querySelector(".na-execution")!;
    expect(panel.querySelector("time")?.textContent).toMatch(/\d\d:\d\d:\d\d/);
    await click(button("加载更早的记录", panel));
    expect(fixture.fetchTurnDetails).toHaveBeenLastCalledWith(key, turnId, 2, "step", expect.any(AbortSignal));
    expect(panel.textContent).toMatch(/直接对比[\s\S]*ls -la/);
    const input = panel.querySelector("input")!;
    await act(async () => {
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(input, "错误分支");
      input.dispatchEvent(new Event("input", { bubbles: true }));
    });
    expect(panel.textContent).not.toContain("直接对比");
    expect(panel.textContent).toContain("命中错误分支");
    await click(button("收起侧边栏"));
    expect(container.querySelector(".na-execution")).toBeNull();
    await click(button("展开侧边栏"));
    expect(fixture.fetchTurnDetails).toHaveBeenCalledTimes(2);
    await act(async () => socket.push({ type: "items", key, ...page, items: [
      { ...user, turnInfo: { ...info, state: "ended", endedAt: 13000 } },
      { ...assistantItem("a1", 12000, "已修复登录"), turnId, seq: 6, replyPhase: "final" },
    ] }));
    expect(transcript().textContent).not.toMatch(/正在读取 login.ts|已定位登录入口|错误分支/);
    expect(transcript().querySelector(".na-working")).toBeNull();
    const footer = transcript().querySelector(".na-reply-actions")!;
    expect(footer.textContent).toContain("用时 12秒");
    expect(button("复制", footer)).not.toBeNull();
    await click(button("执行详情", footer));
    expect(container.querySelectorAll(".na-chat-tab")).toHaveLength(1);
    await click(button("关闭标签：执行详情"));
    expect(container.querySelector(".na-side")).toBeNull();
  });

  it("updates a tentative reply by ID, moving it into the preview only on a later operation", async () => {
    const row = session({ state: "running" });
    const turnId = "raw:1", key = row.key;
    const info = { state: "running", startedAt: 1, hasDetails: false, revision: "r1", provisionalId: "a" };
    const page = { view: "conversation", epoch: 1, more: false };
    const user = { ...userItem("u", 1), turnId, turnInfo: info };
    const reply = { ...assistantItem("a", 2, "发现"), turnId };
    fixture.fetchItems.mockResolvedValueOnce({ ...page, items: [user, reply] });
    await mount({ devices: [device()], sessions: [row] }, key);
    const node = transcript().querySelector("[data-testid=cli-assistant]");
    expect(node?.textContent).toContain("发现");
    await act(async () => { socket.open(); socket.push({ type: "items", key, ...page, items: [{ ...reply, text: "发现一处问题" }] }); });
    expect(transcript().querySelector("[data-testid=cli-assistant]")).toBe(node);
    expect(node?.textContent).toContain("发现一处问题");
    await act(async () => socket.push({ type: "items", key, ...page, removeIds: ["a"], items: [{ ...user, turnInfo: {
      ...info, revision: "r2", provisionalId: undefined, preview: "发现一处问题", hasDetails: true,
    } }] }));
    expect(transcript().querySelector("[data-testid=cli-assistant]")).toBeNull();
    expect(transcript().querySelector(".na-working-preview")?.textContent).toBe("发现一处问题");
  });

  it("keeps the guided stream in place when Core replaces it with a short preview", async () => {
    const row = session({ state: "running" });
    const key = row.key, turnId = "t";
    const page = { view: "conversation", epoch: 1, more: false };
    const info = { state: "running", startedAt: 1, hasDetails: false, revision: "r1", provisionalId: "a" };
    const user = { ...userItem("u", 1), turnId, turnInfo: info };
    const reply = { ...assistantItem("a", 2, "第一行\n第二行\n第三行\n第四行"), turnId };
    fixture.fetchItems.mockResolvedValue({ ...page, items: [user, reply] });
    fixture.fetchQueue.mockResolvedValue(snapshotQueue());
    fixture.steerQueued.mockResolvedValue({ entry: queueEntry({ status: "sent" }) });
    await mount({ devices: [device()], sessions: [row] }, key);
    await act(async () => socket.open());
    const node = transcript().querySelector("[data-testid=cli-assistant]");
    await click(button("引导", queueRows()[0]));
    await act(async () => socket.push({ type: "items", key, ...page, removeIds: ["a"], items: [
      { ...user, turnInfo: { ...info, revision: "r2", provisionalId: undefined, hasDetails: true, preview: "第一行" } },
      { ...userItem("echo", Date.now(), "稍后"), turnId },
    ] }));
    expect(transcript().querySelector("[data-testid=cli-assistant]")).toBe(node);
    expect(node?.textContent).toContain("第四行");
    expect(transcript().querySelector(".na-working-preview")).toBeNull();
    expect(transcript().textContent?.split("稍后")).toHaveLength(2);
  });

  it("coalesces detail refreshes only while the turn is open and aborts a stale read on mobile back", async () => {
    const row = session({ state: "running" });
    const key = row.key;
    const feed = (revision: string) => ({ view: "conversation", epoch: 3, more: false, items: [{
      ...userItem("u", 1), turnId: "anchor", turnInfo: { startedAt: 1, hasDetails: true, state: "running", revision },
    }] });
    fixture.fetchItems.mockResolvedValue(feed("1"));
    let finish!: (value: unknown) => void;
    fixture.fetchTurnDetails.mockResolvedValueOnce({ items: [assistantItem("p", 2, "第一次检查")], more: false })
      .mockReturnValueOnce(new Promise(resolve => { finish = resolve; }));
    await mount({ devices: [device()], sessions: [row] }, key, { sidebarList: false });
    await act(async () => socket.open());
    await click(container.querySelector(".cli-row-main"));
    await click(button("执行详情", transcript()));
    expect(container.querySelector('.na-side[data-execution="page"]')?.textContent).toContain("第一次检查");
    expect(container.querySelector(".na-side-tabs")).toBeNull();
    vi.useFakeTimers();
    try {
      const push = (revision: string) => act(async () => socket.push({ type: "items", key, ...feed(revision) }));
      await push("2");
      await push("3");
      await act(async () => { await vi.advanceTimersByTimeAsync(350); });
      expect(fixture.fetchTurnDetails).toHaveBeenCalledTimes(2);
      const signal = fixture.fetchTurnDetails.mock.calls[1][4] as AbortSignal;
      await click(button("返回对话"));
      expect(signal.aborted).toBe(true);
      await act(async () => finish({ items: [assistantItem("bad", 3, "过期内容")], more: false }));
      await push("4");
      await act(async () => { await vi.advanceTimersByTimeAsync(1000); });
      expect(fixture.fetchTurnDetails).toHaveBeenCalledTimes(2);
      expect(text()).not.toContain("过期内容");
      expect(transcript().querySelector(".cli-bubble")).not.toBeNull();
    } finally { vi.useRealTimers(); }
  });

  it("does not claim delivery when the computer could not see the message arrive", async () => {
    fixture.sendMessage.mockResolvedValue({ status: "sent", delivery: "unconfirmed" });
    await mount({ devices: [device()], sessions: [session({ state: "idle", liveIn: "terminal", terminal: undefined, sendVia: "inbox" })] }, "dev1:claude:s1");
    const box = container.querySelector("textarea") as HTMLTextAreaElement;
    await act(async () => {
      Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value")!.set!.call(box, "能部署了吗");
      box.dispatchEvent(new Event("input", { bubbles: true }));
    });
    await act(async () => { box.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true })); });
    await flush();
    expect(container.querySelector("[data-testid=cli-working] .na-working-dots")).not.toBeNull();
    expect(container.querySelector("[data-testid=cli-composer-note]")).toBeNull();
  });

  it.each(["idle", "running"] as const)("shows local images once and keeps busy uploads out of the transcript until dispatch (%s)", async state => {
    const row = session({ state, nativeId: `images-${state}` });
    const images = ["one.png", "two.png"].map(name => new File([name], name, { type: "image/png" }));
    const paths = images.map((_, i) => `/api/cli-agents/images/12345678-0000-4000-8000-00000000000${i}`);
    const finish: Array<() => void> = [];
    fixture.uploadAttachment.mockReset().mockImplementation((_key: string, file: File) => new Promise(resolve => {
      const index = images.indexOf(file);
      finish[index] = () => {
        rememberSentPreview(localCacheScope(), paths[index], file);
        resolve({ path: paths[index] });
      };
    }));
    let acknowledge!: () => void;
    fixture.sendMessage.mockImplementationOnce(() => new Promise(resolve => { acknowledge = () => resolve({}); }));
    const local = vi.spyOn(URL, "createObjectURL").mockImplementation(file => `blob:fixture-${images.indexOf(file as File)}`);
    authorizeLocalCache({ cursor: 1, coreId: "core", bootId: "boot", privacyEpoch: 3 }, "image-owner");
    try {
      await mount({ devices: [device()], sessions: [row] }, row.key);
      const composer = container.querySelector<HTMLElement>("[data-testid=cli-composer]")!;
      const box = composer.querySelector("textarea")!;
      const paste = new Event("paste", { bubbles: true, cancelable: true });
      Object.defineProperty(paste, "clipboardData", { value: { files: images, items: [] } });
      await act(async () => { box.dispatchEvent(paste); });
      expect([...composer.querySelectorAll(".na-file-thumb")].map(img => img.getAttribute("src"))).toEqual(["blob:fixture-0", "blob:fixture-1"]);
      await typeText(box, "看这两张图");
      await click(button("发送", composer));
      const expectImages = () => {
        expect([...transcript().querySelectorAll(".message-media img")].map(img => img.getAttribute("src"))).toEqual(["blob:fixture-0", "blob:fixture-1"]);
        expect(transcript().textContent).toContain("看这两张图");
        expect(transcript().textContent).not.toMatch(/正在上传|\/api\/cli-agents\/images\//);
        expect(transcript().querySelector(".message-image-loading")).toBeNull();
      };
      const expectUploading = () => {
        if (state === "idle") return expectImages();
        expect(composer.querySelector('[type="submit"]')?.getAttribute("aria-busy")).toBe("true");
        expect(transcript().querySelector(".message-media, [data-testid=cli-user-echo]")).toBeNull();
        expect(transcript().textContent).not.toContain("看这两张图");
        expect(queueRows()).toHaveLength(0);
      };
      expectUploading();
      await act(async () => finish[1]());
      expectUploading();
      expect(fixture.sendMessage).not.toHaveBeenCalled();
      await act(async () => finish[0]());
      if (state === "running") {
        expect(queueRows()).toHaveLength(1);
        expect(queueRows()[0].querySelector(".na-queue-row-text")?.textContent).toBe("[图片×2] 看这两张图");
        expect(transcript().textContent).not.toContain("看这两张图");
      } else {
        expectImages();
      }
      expect(fixture.sendMessage).toHaveBeenCalledTimes(1);
      expect(fixture.sendMessage.mock.calls[0][1]).toBe(`看这两张图\n\n![one.png](${paths[0]})\n\n![two.png](${paths[1]})`);
      await act(async () => acknowledge());
      expect(queueRows()).toHaveLength(0);
      expectImages();
    } finally { local.mockRestore(); clearLocalCache(); }
  });

  it.each(["receipt first", "stream first"] as const)("reconciles a queued send to one tray row (%s)", async (order) => {
    // An unresolved send holds the composer lock by session, including across remounts.
    const row = session({ state: "running", nativeId: order === "receipt first" ? "receipt-first" : "stream-first" });
    const snapshot = snapshotQueue({ sessionKey: row.key });
    // A tool-only turn can carry the preview on an invisible marker. Its device
    // timestamp is ahead of the queue receipt even though the preview came first.
    fixture.fetchItems.mockResolvedValue({ view: "conversation", epoch: 1, more: false, items: [{
      kind: "turn", phase: "started", id: "t", turnId: "t", ts: 5,
      turnInfo: { state: "running", startedAt: 5, hasDetails: true, revision: "r1", preview: "正在处理" },
    }] });
    let acknowledge!: () => void;
    let resolveQueue!: (queue: CliQueue) => void;
    fixture.sendMessage.mockImplementationOnce(() => new Promise((resolve) => {
      acknowledge = () => resolve({ messageId: "q1", queued: true, status: "pending" });
    }));
    fixture.fetchQueue.mockResolvedValueOnce({ ...snapshot, entries: [] });
    fixture.fetchQueue.mockImplementationOnce(() => new Promise((resolve) => { resolveQueue = resolve; }));
    fixture.steerQueued.mockResolvedValue({ entry: queueEntry({ status: "sent" }) });
    await mount({ devices: [device()], sessions: [row] }, row.key);
    const composer = container.querySelector<HTMLElement>("[data-testid=cli-composer]")!;
    await typeText(composer.querySelector("textarea")!, "稍后");
    await click(button("发送", composer));
    expect(fixture.sendMessage).toHaveBeenCalledWith(row.key, "稍后", expect.objectContaining({ delivery: "queue" }));
    const expectSingleRow = () => {
      expect(queueRows()).toHaveLength(1);
      expect(queueRows()[0].textContent).toContain("稍后");
      expect(transcript().textContent).toContain("正在处理");
      expect(transcript().textContent).not.toContain("稍后");
      expect(composer.querySelector(".na-queue-message")).toBeNull();
      return queueRows()[0];
    };
    const expectPendingRow = () => {
      const pending = expectSingleRow();
      expect(pending.querySelector(".na-queue-row-actions")?.getAttribute("data-pending")).toBe("1");
      expect(button("更多操作", pending)?.disabled).toBe(true);
      expect(pending.querySelector("button:enabled")).toBeNull();
    };
    expectPendingRow();
    if (order === "stream first") {
      const clientMessageId = fixture.sendMessage.mock.calls[0][2].clientMessageId;
      expect(clientMessageId).toEqual(expect.any(String));
      snapshot.entries[0] = queueEntry({ clientMessageId });
      await act(async () => { socket.open(); socket.push({ type: "queue", queue: snapshot }); });
      expect(button("更多操作", expectSingleRow())?.disabled).toBe(false);
    }
    await act(async () => acknowledge());
    if (order === "receipt first") expectPendingRow();
    else expect(button("更多操作", expectSingleRow())?.disabled).toBe(false);
    await act(async () => resolveQueue(snapshot));
    const item = expectSingleRow();
    expect(transcript().querySelector("[data-testid=cli-user-echo]")).toBeNull();
    expect(button("更多操作", item)?.disabled).toBe(false);
    await click(button("引导", item));
    expect(fixture.steerQueued).toHaveBeenCalledWith("q1", 1, { questionId: undefined });
  });

  it.each(["queue", "send"] as const)("shows a message as output from the moment Core takes it, and back in the tray only if it failed (%s)", async (delivery) => {
    const reply = assistantItem("a1", 5, "上一轮的回复");
    const entry = queueEntry({ delivery, createdAt: 2, updatedAt: 2 });
    const snapshot = snapshotQueue({ entries: [entry] });
    const output = () => container.querySelector('[data-testid=cli-working] [aria-label="输出中"]');
    const push = (over: Partial<CliQueueEntry>) => act(async () => socket.push({ type: "queue", queue: { ...snapshot, entries: [{ ...entry, ...over }] } }));
    fixture.fetchItems.mockResolvedValue({ items: [reply], more: false });
    fixture.fetchQueue.mockResolvedValue(snapshot);
    await mount({ devices: [device()], sessions: [session({ state: "idle" })] }, snapshot.sessionKey);
    await act(async () => socket.open());
    expect(queueRows()).toHaveLength(1);
    expect(output()).toBeNull();
    await push({ status: "claimed", version: 2 });
    expect(queueRows()).toHaveLength(0);
    expect(deliveredQueueRows()).toHaveLength(1);
    expect(transcript().textContent).toMatch(/上一轮的回复[\s\S]*稍后/);
    expect(output()).not.toBeNull();
    await push({ status: "failed", version: 3, errorCode: "unknown" });
    expect(deliveredQueueRows()).toHaveLength(0);
    expect(output()).toBeNull();
    expect(queueRows()[0].querySelector("output")?.textContent).toBe("发送失败");
    await push({ status: "claimed", version: 5 });
    await push({ status: "sent", version: 6 });
    expect(deliveredQueueRows()).toHaveLength(1);
    expect(output()).not.toBeNull();
  });

  it("keeps a delivered queue bubble between replies until the corresponding user record takes its place", async () => {
    const first = assistantItem("a1", 1, "开始处理");
    const last = assistantItem("a2", 4, "处理完成");
    const entry = queueEntry({ createdAt: 2, updatedAt: 2 });
    const snapshot = snapshotQueue({ entries: [entry] });
    fixture.fetchItems.mockResolvedValue({ items: [first], more: false });
    fixture.fetchQueue.mockResolvedValue(snapshot);
    await mount({ devices: [device()], sessions: [session({ state: "running" })] }, snapshot.sessionKey);
    await act(async () => { socket.open(); socket.push({ type: "items", key: snapshot.sessionKey, items: [last] }); });
    const orderedText = () => transcript().textContent ?? "";
    expect(queueRows()).toHaveLength(1);
    expect(queueRows()[0].textContent).toContain(entry.text);
    await act(async () => socket.push({ type: "queue", queue: { ...snapshot, entries: [{ ...entry, status: "confirmed", version: 2 }] } }));
    await act(async () => socket.push({ type: "queue", queue: { ...snapshot, entries: [] } }));
    expect(queueRows()).toHaveLength(0);
    expect(deliveredQueueRows()).toHaveLength(1);
    expect(deliveredQueueRows()[0].textContent).toContain(entry.text);
    expect(deliveredQueueRows()[0].querySelector("button")).toBeNull();
    expect(orderedText()).toMatch(/开始处理[\s\S]*稍后[\s\S]*处理完成/);
    await act(async () => socket.push({ type: "items", key: snapshot.sessionKey, items: [first, userItem("u1", 3, entry.text), last], reset: true }));
    expect(deliveredQueueRows()).toHaveLength(0);
    expect(transcript().querySelectorAll("[data-testid=cli-user]")).toHaveLength(1);
    expect(orderedText()).toMatch(/开始处理[\s\S]*稍后[\s\S]*处理完成/);
  });

  it("keeps pending Codex prompts in the docked tray through stream updates, a preview and withdrawal", async () => {
    const row = session({ engine: "codex", state: "running" });
    const key = row.key, turnId = "t";
    const page = { view: "conversation", epoch: 1, more: false };
    const info = { state: "running", startedAt: 1, hasDetails: true, revision: "r1", provisionalId: "a" };
    const user = { ...userItem("u", 1, "检查账号"), turnId, turnInfo: info };
    const reply = { ...assistantItem("a", 2, "正在查看"), turnId };
    const first = queueEntry({ text: "先看本机", createdAt: 3 });
    const second = queueEntry({ id: "q2", seq: 2, text: "再看其他设备", createdAt: 4 });
    const queue = snapshotQueue({ sessionKey: key, entries: [first, second] });
    fixture.fetchItems.mockResolvedValue({ ...page, items: [user, reply] });
    fixture.fetchQueue.mockResolvedValue(queue);
    await mount({ devices: [device()], sessions: [row] }, key);
    await act(async () => socket.open());
    const indicator = transcript().querySelector('.na-working-dots[data-kind="codex-step"]');
    expect(indicator).not.toBeNull();
    const expectOrder = (...progress: string[]) => {
      const rows = [...transcript().querySelectorAll(".cli-msg")].map(node => node.textContent);
      const expected = ["检查账号", ...progress];
      expect(rows).toEqual(expected.map(text => expect.stringContaining(text)));
      expect(queueRows().map(node => node.textContent)).toEqual([first.text, second.text].map(text => expect.stringContaining(text)));
      expect(transcript().querySelector(".na-working-dots")).toBe(indicator);
      expect(transcript().querySelectorAll(".na-byline")).toHaveLength(1);
    };
    expectOrder("正在查看", "输出中");
    const preview = "正在查看账号列表";
    await act(async () => socket.push({ type: "items", key, ...page, items: [{ ...reply, ts: 5, text: preview }] }));
    expectOrder(preview, "输出中");
    const anchor = { ...user, turnInfo: { ...info, revision: "r2", provisionalId: undefined, preview } };
    await act(async () => socket.push({ type: "items", key, ...page, removeIds: [reply.id], items: [anchor] }));
    expect(transcript().querySelector(".na-working-preview")?.textContent).toBe(preview);
    expectOrder(preview);
    await act(async () => socket.push({ type: "queue", queue: { ...queue, entries: [second] } }));
    expect(queueRows()).toHaveLength(1);
    expect(queueRows()[0].textContent).toContain(second.text);
    await act(async () => socket.push({ type: "queue", queue: { ...queue, entries: [] } }));
    expect(queueRows()).toHaveLength(0);
    expect(transcript().querySelector(".na-working-dots")).toBe(indicator);
  });

  it("summarizes annotations in the docked queue and keeps the guide between the streamed and resumed replies", async () => {
    const row = session({ state: "running" });
    const turnId = "t", key = row.key;
    const text = "引用「原文片段」\n注释：请核对";
    const entry = queueEntry({ text, createdAt: 2 });
    const page = { view: "conversation", epoch: 1, more: false };
    const info = { state: "running", startedAt: 1, hasDetails: true, revision: "1", preview: "正在核对" };
    const first = { ...userItem("u", 1, "检查版本"), turnId, turnInfo: info };
    const later = queueEntry({ id: "q2", seq: 2, text: "稍后再查", createdAt: 3 });
    fixture.fetchItems.mockResolvedValue({ ...page, items: [first] });
    fixture.fetchQueue.mockResolvedValue(snapshotQueue({ entries: [entry, later] }));
    fixture.steerQueued.mockResolvedValue({ entry: { ...entry, status: "sent" } });
    await mount({ devices: [device()], sessions: [row] }, key);
    await act(async () => socket.open());
    const pill = () => transcript().querySelector(".na-sent-notes-pill");
    expect(queueRows()).toHaveLength(2);
    expect(queueRows()[0].textContent).toContain("1 条注释");
    expect(queueRows()[0].textContent).not.toContain("引用「");
    await click(button("引导", queueRows()[0]));
    expect(transcript().textContent).toMatch(/检查版本[\s\S]*正在核对[\s\S]*1 条注释/);
    expect(transcript().querySelector(".na-working-preview")).toBeNull();
    expect(queueRows()).toHaveLength(1);
    expect(queueRows()[0].textContent).toContain("稍后再查");
    await act(async () => socket.push({ type: "queue", queue: snapshotQueue({ entries: [] }) }));
    await act(async () => socket.push({ type: "items", key, ...page, reset: true, items: [
      { ...first, turnInfo: { ...info, revision: "2", preview: undefined, provisionalId: "b" } },
      { ...assistantItem("a", 3, "正在核对"), turnId },
      { ...userItem("echo", 4, text.replace("\n", "\r\n")), turnId },
      { ...assistantItem("b", 5, "核对结果"), turnId },
    ] }));
    expect(queueRows()).toHaveLength(0);
    expect(transcript().querySelectorAll(".na-sent-notes-pill")).toHaveLength(1);
    expect(transcript().querySelectorAll("[data-testid=cli-assistant]")).toHaveLength(2);
    expect(transcript().textContent).toMatch(/检查版本[\s\S]*正在核对[\s\S]*1 条注释[\s\S]*核对结果/);
    await click(pill());
    expect(transcript().querySelector(".na-note-quote")?.textContent).toBe("原文片段");
    expect(transcript().querySelector(".na-note-comment")?.textContent).toBe("请核对");
  });

  it.each(["pending", "failed", "uncertain", "missing", "offline"] as const)("restores queue controls after losing a steer response: %s", async status => {
    const row = session({ state: "running" });
    const original = queueEntry({ text: "先检查日志" });
    fixture.fetchQueue.mockResolvedValue(snapshotQueue({ entries: [original] }));
    fixture.steerQueued.mockRejectedValueOnce(new CliApiError("offline"));
    await mount({ devices: [device()], sessions: [row] }, row.key);
    await act(async () => socket.open());
    const latest = status === "offline" || status === "missing" || status === "pending" ? original : { ...original, status, version: 3 };
    if (status === "offline") fixture.fetchQueue.mockRejectedValueOnce(new CliApiError("offline"));
    else fixture.fetchQueue.mockResolvedValue(snapshotQueue({ entries: status === "missing" ? [] : [latest] }));
    await click(button("引导", queueRows()[0]));
    expect(transcript().textContent).not.toContain(original.text);
    expect(queueRows()).toHaveLength(status === "missing" ? 0 : 1);
    if (status === "missing") return;
    fixture.fetchQueue.mockResolvedValue(snapshotQueue({ entries: [] }));
    await click(button("撤销排队", queueRows()[0]));
    expect(fixture.withdrawQueued).toHaveBeenCalledWith(original.id, latest.version);
    expect(queueRows()).toHaveLength(0);
    expect(transcript().textContent).not.toContain(original.text);
  });

  it("renders a guide before acknowledgement and keeps one bubble through echo and split reset", async () => {
    const key = session().key;
    const reply = { kind: "assistant", id: "reply", text: "正在查", ts: 5 };
    const guide = { kind: "user", id: "guide", text: "先查日志", ts: 4 };
    const entry = { id: "entry", seq: 1, version: 2, text: guide.text, status: "pending", createdAt: 1, updatedAt: 2 };
    const queue = { workbenchId: "wb", sessionKey: key, paused: false, entries: [entry] };
    fixture.fetchItems.mockResolvedValue({ items: [reply], more: false });
    fixture.fetchQueue.mockResolvedValue(queue);
    let acknowledge!: (value: unknown) => void;
    fixture.steerQueued.mockReturnValue(new Promise(resolve => { acknowledge = resolve; }));
    await mount({ devices: [device()], sessions: [session({ state: "running" })] }, key);
    await act(async () => socket.open());
    expect(queueRows()).toHaveLength(1);
    await click(button("引导", queueRows()[0]));
    expect(fixture.steerQueued).toHaveBeenCalledWith("entry", 2, { questionId: undefined });
    expect(queueRows()).toHaveLength(0);
    expect(container.querySelector("[data-testid=cli-user] .cli-bubble")?.textContent).toBe(guide.text);
    await act(async () => acknowledge({ entry: { ...entry, status: "sent" } }));
    await act(async () => socket.push({ type: "queue", queue: { ...queue, entries: [{ ...entry, status: "sent" }] } }));
    expect(container.querySelector("[data-testid=cli-user] .cli-bubble")?.textContent).toBe(guide.text);
    await act(async () => socket.push({ type: "items", key, items: [guide] }));
    expect(queueRows()).toHaveLength(0);
    const messages = () => [...container.querySelectorAll(".cli-transcript .cli-msg:not(.na-working)")].map(node => node.getAttribute("data-testid"));
    const expected = ["cli-assistant", "cli-user"];
    expect(messages()).toEqual(expected);
    await act(async () => socket.push({ type: "items", key, items: [reply], reset: true, continues: true }));
    expect(messages()).toEqual(expected);
    await act(async () => socket.push({ type: "items", key, items: [guide] }));
    expect(messages()).toEqual(expected);
  });

  it("returns focus after saving a note and sends an annotation-only message on the next Enter", async () => {
    const row = session({ state: "running" });
    fixture.fetchItems.mockResolvedValue({ items: [userItem("u", 1), assistantItem("a", 2, "原文片段")], more: false });
    fixture.sendMessage.mockResolvedValue({ messageId: "q1", queued: true, status: "pending" });
    await mount({ devices: [device()], sessions: [row] }, row.key);
    const paragraph = transcript().querySelector('[data-testid="cli-assistant"] p')!;
    const selection = window.getSelection()!;
    await act(async () => {
      const range = document.createRange();
      range.selectNodeContents(paragraph);
      range.getBoundingClientRect = () => new DOMRect(10, 20, 30, 10);
      selection.removeAllRanges();
      selection.addRange(range);
      paragraph.dispatchEvent(new MouseEvent("mouseup", { bubbles: true }));
    });
    await click(button("添加注释", document));
    const note = document.querySelector<HTMLInputElement>('[aria-label="注释内容"]')!;
    await act(async () => {
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(note, "请核对");
      note.dispatchEvent(new Event("input", { bubbles: true }));
    });
    const enter = (options: KeyboardEventInit = {}) => act(async () => {
      document.activeElement!.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true, ...options }));
    });
    await enter({ isComposing: true });
    expect(container.querySelector(".na-notes-chip")).toBeNull();
    expect(fixture.createNote).not.toHaveBeenCalled();
    await enter();
    expect(fixture.createNote).not.toHaveBeenCalled();
    expect(container.querySelector(".na-notes-chip")).not.toBeNull();
    expect(document.activeElement).toBe(container.querySelector('[data-testid=cli-composer] textarea'));
    await enter({ repeat: true });
    await enter({ shiftKey: true });
    expect(fixture.sendMessage).not.toHaveBeenCalled();
    await enter();
    expect(fixture.sendMessage).toHaveBeenCalledTimes(1);
    expect(fixture.sendMessage).toHaveBeenCalledWith(row.key, "引用「原文片段」\n注释：请核对", expect.objectContaining({ delivery: "queue" }));
  });

  it("keeps a paste-only send collapsed before and after its native echo", async () => {
    const row = session({ state: "idle" });
    const content = "  代码\n" + "🙂".repeat(210);
    const pasteRanges = [{ start: 0, length: content.length }];
    await mount({ devices: [device()], sessions: [row] }, row.key);
    await act(async () => socket.open());
    const composer = container.querySelector<HTMLElement>("[data-testid=cli-composer]")!;
    const paste = new Event("paste", { bubbles: true, cancelable: true });
    Object.defineProperty(paste, "clipboardData", { value: { files: [], items: [], getData: () => content } });
    await act(async () => { composer.querySelector("textarea")!.dispatchEvent(paste); });
    await click(button("发送", composer));
    expect(fixture.sendMessage).toHaveBeenCalledWith(row.key, content, expect.objectContaining({ pasteRanges }));
    const pill = () => button("1 段粘贴文本", transcript());
    expect(pill()).not.toBeNull();
    expect(transcript().querySelector(".cli-bubble")).toBeNull();
    await act(async () => socket.push({ type: "items", key: row.key, reset: true, items: [
      { ...userItem("u", Date.now(), content), pasteRanges },
    ] }));
    expect(transcript().querySelectorAll(".na-sent-notes-pill")).toHaveLength(1);
    expect(transcript().textContent).not.toContain("代码");
    await click(pill());
    expect(transcript().querySelector(".na-note-comment")?.textContent).toBe(content);
    expect(button("复制", transcript())).not.toBeNull();
    await act(async () => { document.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape" })); });
    expect(transcript().querySelector(".na-sent-notes-popover")).toBeNull();
  });

  it("separates multiple pasted blocks from typed text and real annotations on history load", async () => {
    const a = "引用「不是注释」\n注释：只是原文" + "甲".repeat(220);
    const b = "乙".repeat(230);
    const body = `检查🙂\n\n${a}\n\n${b}\n\n引用「原文」\n注释：真的注释`;
    const pasteRanges = [a, b].map(part => ({ start: body.indexOf(part), length: part.length }));
    fixture.fetchItems.mockResolvedValue({ items: [{ ...userItem("u", 1, body), pasteRanges }, userItem("u2", 2, b)], more: false });
    await mount({ devices: [device()], sessions: [session()] }, session().key);
    const bubbles = transcript().querySelectorAll(".cli-bubble");
    expect([...bubbles].map(node => node.textContent)).toEqual(["检查🙂", b]);
    await click(button("2 段粘贴文本", transcript()));
    expect([...transcript().querySelectorAll(".na-note-comment")].map(node => node.textContent)).toEqual([a, b]);
    await click(button("1 条注释", transcript()));
    expect(transcript().querySelector(".na-note-comment")?.textContent).toBe("真的注释");
    expect(transcript().textContent).not.toContain("只是原文");
  });

  it("closes sent annotations on blank space but keeps the detail and trigger interactive", async () => {
    fixture.fetchItems.mockResolvedValue({ items: [userItem("u", 1, "请检查\n\n引用「原文片段」\n注释：查看版本")], more: false });
    await mount({ devices: [device()], sessions: [session()] }, session().key);
    const pill = transcript().querySelector(".na-sent-notes-pill");
    const detail = () => transcript().querySelector(".na-sent-notes-popover");
    await click(pill);
    await click(detail()!.querySelector(".na-note-quote"));
    expect(detail()?.textContent).toContain("查看版本");
    await click(transcript().querySelector(".na-sent-annotations"));
    expect(detail()).toBeNull();
    await click(pill);
    expect(detail()?.textContent).toContain("原文片段");
    await act(async () => { transcript().dispatchEvent(new Event("pointerdown", { bubbles: true })); });
    expect(detail()).toBeNull();
    await click(pill);
    await click(pill);
    expect(detail()).toBeNull();
  });

  it("renders leading recalled memory context outside the user bubble as a collapsible pre-reply strip", async () => {
    const raw = `<nexbot-memory-context>
## NexBot 自动召回记忆（nex_bot）
- [decision] 「进行中」状态应使用亮绿色。：「进行中」状态应使用亮绿色。
- [rule] 提交只做静态检查：严禁在此阶段构建。
</nexbot-memory-context>

1、设备在线标识应该是亮绿色`;
    fixture.fetchItems.mockResolvedValue({
      items: [userItem("u-mem", 1, raw), { kind: "assistant", id: "a-mem", ts: 2, text: "已收到" }],
      more: false,
    });
    await mount({ devices: [device()], sessions: [session()] }, session().key);
    const bubble = transcript().querySelector("[data-testid=cli-user] .cli-bubble");
    expect(bubble?.textContent).toBe("1、设备在线标识应该是亮绿色");
    const strip = transcript().querySelector("[data-testid=cli-recalled-memory]");
    expect(strip).not.toBeNull();
    expect(transcript().querySelector("[data-testid=cli-user]")?.contains(strip)).toBe(false);
    const toggle = strip!.querySelector(".na-memory-recall-toggle");
    expect(toggle?.textContent).toContain("已召回 2 条记忆 · nex_bot");
    expect(strip!.querySelector(".na-memory-recall-card")).toBeNull();
    await click(toggle);
    const card = strip!.querySelector(".na-memory-recall-card");
    expect(card?.textContent).toContain("决策");
    expect(card?.textContent).toContain("「进行中」状态应使用亮绿色。");
    expect(card?.textContent).toContain("严禁在此阶段构建。");
    await click(strip!.querySelector(".na-memory-recall-raw-btn"));
    expect(strip!.querySelector(".na-memory-recall-raw")?.textContent).toContain("<nexbot-memory-context>");
    await click(toggle);
    expect(strip!.querySelector(".na-memory-recall-card")).toBeNull();
  });

  it("renders the transcript the Core returned", async () => {
    fixture.fetchItems.mockResolvedValue({ items: [{ kind: "user", id: "u1", ts: 1, text: "你好" }, { kind: "assistant", id: "a1", ts: 2, text: "已经修好" }], more: false });
    await mount({ devices: [device()], sessions: [session({ terminal: undefined, liveIn: "terminal" })] }, "dev1:claude:s1");
    await flush();
    await flush();
    expect(text()).toContain("你好");
    expect(text()).toContain("已经修好");
  });

  it("opens PC fuzzy find with Ctrl+F, matches across messages, steps with Enter, and closes with Escape", async () => {
    fixture.fetchItems.mockResolvedValue({
      items: [
        { kind: "user", id: "u1", ts: 1, text: "检查 StreamObserver 与 quota_cache.json" },
        { kind: "assistant", id: "a1", ts: 2, text: "已完成配额数据手动刷新" },
        { kind: "user", id: "u2", ts: 3, text: "再确认一次 quota cache" },
      ],
      more: false,
    });
    await mount({ devices: [device()], sessions: [session()] }, "dev1:claude:s1");
    await flush();
    await flush();

    await act(async () => {
      window.dispatchEvent(new KeyboardEvent("keydown", { key: "f", ctrlKey: true, bubbles: true, cancelable: true }));
    });
    const input = container.querySelector<HTMLInputElement>('[data-testid="session-find-bar"] input')!;
    expect(input).not.toBeNull();

    await act(async () => {
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(input, "quotacache");
      input.dispatchEvent(new Event("input", { bubbles: true }));
    });
    expect(container.querySelector(".session-find-count")?.textContent).toBe("2/2");
    expect(container.querySelector('[data-find-active="1"]')?.getAttribute("data-find-id")).toBe("u2");

    await act(async () => {
      input.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", shiftKey: true, bubbles: true, cancelable: true }));
    });
    expect(container.querySelector(".session-find-count")?.textContent).toBe("1/2");
    expect(container.querySelector('[data-find-active="1"]')?.getAttribute("data-find-id")).toBe("u1");

    await act(async () => {
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(input, "配额刷新");
      input.dispatchEvent(new Event("input", { bubbles: true }));
    });
    expect(container.querySelector(".session-find-count")?.textContent).toBe("1/1");
    expect(container.querySelector('[data-find-active="1"]')?.getAttribute("data-find-id")).toBe("a1");

    await act(async () => {
      input.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true, cancelable: true }));
    });
    expect(container.querySelector('[data-testid="session-find-bar"]')).toBeNull();
  });
});

it("opens attachable sessions directly in chat without subscribing to terminal output", async () => {
  const attachable = session({ nativeId: "s2", title: "写测试" });
  await mount({ devices: [device()], sessions: [session(), attachable] }, session().key);
  await act(async () => socket.open());
  await click(container.querySelector(`[data-session-key="${attachable.key}"] .cli-row-main`));
  await flush();
  expect(container.querySelector(".cli-transcript")).not.toBeNull();
  expect(container.querySelector(".cli-composer textarea")).not.toBeNull();
  expect(container.querySelector(".cli-pane [role=tablist]")).toBeNull();
  expect(container.querySelector('.cli-view-switch [data-value="chat"]')?.getAttribute("aria-pressed")).toBe("true");
  expect(container.querySelector(".cli-term")).toBeNull();
  expect(socket.messages().some(message => message.type === "term.open")).toBe(false);
});

describe("main session terminal", () => {
  const segment = (view: "chat" | "terminal") => container.querySelector<HTMLButtonElement>(`.cli-view-switch [data-value="${view}"]`)!;
  const opens = () => socket.messages().filter(message => message.type === "term.open");
  const closes = () => socket.messages().filter(message => message.type === "term.close");
  const waitForOpen = async (count: number) => {
    await vi.waitFor(async () => {
      await flush();
      expect(opens()).toHaveLength(count);
    });
  };
  const accept = (sid: number, frame = true) => act(async () => {
    const { req, observe } = opens().at(-1);
    socket.push({ type: "term.opened", req, sid, cols: 100, rows: 30, observe });
    if (frame) socket.onmessage?.({ data: encodeTermFrame(TERM_OUTPUT, sid, new Uint8Array([65])) });
  });
  afterEach(() => {
    vi.useRealTimers();
    vi.restoreAllMocks();
  });

  it("starts a pending account handoff once and opens the replacement terminal in the main pane", async () => {
    const from = session({ title: "切换账号", state: "stopped", terminal: undefined });
    const to = session({ nativeId: "new-account" });
    const logical = { id: "wb", sessionKey: from.key, cwd: from.cwd, kind: "main", title: from.title,
      archived: false, deleted: false, version: 1, createdAt: 1, updatedAt: 1, hasPendingHandoff: true };
    let finish!: (result: { key: string }) => void;
    fixture.materializeHandoff.mockImplementation(() => new Promise(resolve => { finish = resolve; }));
    await mount({ devices: [device()], sessions: [from, to], workbench: [logical] }, from.key);
    await act(async () => socket.open());
    expect(segment("terminal").disabled).toBe(false);
    await click(segment("terminal"));
    await click(segment("terminal"));
    expect(fixture.materializeHandoff).toHaveBeenCalledTimes(1);
    expect(fixture.materializeHandoff.mock.calls[0][0]).toBe(from.key);
    expect(opens()).toHaveLength(0);
    await act(async () => { socket.push({ type: "workbench",
      sessions: [{ ...logical, sessionKey: to.key, hasPendingHandoff: false, version: 2 }] }); });
    await act(async () => { finish({ key: to.key }); });
    await waitForOpen(1);
    expect(opens()[0]).toMatchObject({ key: to.key });
    expect(container.querySelector(".cli-content .cli-term")).toBeTruthy();
    expect(container.querySelector(".na-side")).toBeNull();
  });

  it.each(["MacIntel", "Win32"])("toggles in place on %s and releases only when chat goes into the background", async platform => {
    const mac = platform === "MacIntel";
    vi.spyOn(navigator, "platform", "get").mockReturnValue(platform);
    const visibility = vi.spyOn(document, "visibilityState", "get").mockReturnValue("visible");
    const setVisibility = (value: DocumentVisibilityState) => act(async () => {
      visibility.mockReturnValue(value);
      document.dispatchEvent(new Event("visibilitychange"));
    });
    const toggle = (extra: KeyboardEventInit = {}) => act(async () => {
      const key = new KeyboardEvent("keydown", { key: "j", ctrlKey: !mac, metaKey: mac, bubbles: true, cancelable: true, ...extra });
      (container.querySelector(".cli-term") ?? window).dispatchEvent(key);
    });
    await mount({ devices: [device()], sessions: [session()] }, session().key);
    await act(async () => socket.open());
    expect(segment("terminal").title).toBe(mac ? "终端 ⌘J" : "终端 Ctrl+J");
    await toggle({ shiftKey: true });
    expect(container.querySelector(".cli-term")).toBeNull();
    const input = container.querySelector<HTMLTextAreaElement>(".cli-composer textarea")!;
    await typeText(input, "保留草稿");
    await toggle();
    await waitForOpen(1);
    expect(opens()[0]).toMatchObject({ observe: false, key: session().key });
    await accept(7);
    const terminal = container.querySelector(".cli-content .cli-term")!;
    expect(terminal.getAttribute("data-status")).toBe("controlling");
    expect(container.querySelector(".na-side")).toBeNull();
    expect(input.closest("[inert]")).not.toBeNull();
    await setVisibility("hidden");
    await setVisibility("visible");
    await toggle();
    expect(input.closest("[inert]")).toBeNull();
    expect(input.value).toBe("保留草稿");
    expect(terminal.hasAttribute("inert")).toBe(true);
    await click(segment("terminal"));
    expect(container.querySelector(".cli-term")).toBe(terminal);
    expect(opens()).toHaveLength(1);
    expect(closes()).toHaveLength(0);
    await click(segment("chat"));
    await setVisibility("hidden");
    expect(container.querySelector(".cli-term")).toBeNull();
    expect(closes()).toEqual([{ type: "term.close", sid: 7 }]);
    await setVisibility("visible");
    expect(opens()).toHaveLength(1);
  });

  it("uses the same view from Git, restores observe mode and releases on session change or leaving Agent", async () => {
    const first = session(), second = session({ nativeId: "s2", title: "写测试" });
    localStorage.setItem("nexagent.terminal.keyBar", "1");
    localStorage.setItem("nexagent.mobileTimeSort", "0");
    const media = window.matchMedia.bind(window);
    vi.spyOn(window, "matchMedia").mockImplementation(query => media(query === "(max-width: 720px)" ? "(min-width: 0px)" : query));
    await mount({ devices: [device()], sessions: [first, second] }, first.key);
    await act(async () => socket.open());
    await click(button("Git 工作区"));
    await click(button("打开远程终端"));
    await waitForOpen(1);
    await accept(8);
    expect(segment("terminal").getAttribute("aria-pressed")).toBe("true");
    expect(container.querySelector(".na-workspace-layer[data-open=true]")).toBeNull();
    expect(container.querySelector(".cli-term-keybar")).not.toBeNull();
    expect(container.querySelector(".cli-term-keybar-row > [data-term-shortcuts-trigger]")).not.toBeNull();
    await click(button("只看"));
    expect(opens().at(-1).observe).toBe(true);
    const viewport = container.querySelector<HTMLElement>(".cli-term-viewport")!;
    Object.defineProperty(viewport, "clientWidth", { value: 370 });
    const screen = document.createElement("div");
    screen.className = "xterm-screen";
    Object.defineProperty(screen, "offsetWidth", { value: 1000 });
    viewport.querySelector(".cli-term-scale")!.append(screen);
    await accept(9);
    expect(container.querySelector(".cli-term-keybar")).toBeNull();
    expect(Number(viewport.style.getPropertyValue("--term-scale"))).toBeCloseTo(9 / 14);
    expect(container.querySelector(".cli-term-scroll-hint")?.textContent).toBe("左右滑动查看完整画面");
    await click(container.querySelector(`[data-session-key="${second.key}"] .cli-row-main`));
    expect(closes()).toContainEqual({ type: "term.close", sid: 9 });
    expect(container.querySelector(".cli-term")).toBeNull();
    await click(container.querySelector(`[data-session-key="${first.key}"] .cli-row-main`));
    await waitForOpen(3);
    expect(opens().at(-1)).toMatchObject({ key: first.key, observe: true });
    await accept(10);
    await act(async () => root.render(createElement(CliAgentsWorkspace, { sidebar: null, dark: false, collapsed: false, stream, active: false })));
    expect(closes()).toContainEqual({ type: "term.close", sid: 10 });
  });

  it("returns to chat if the session loses its terminal while it is visible", async () => {
    const row = session();
    await mount({ devices: [device()], sessions: [row] }, row.key);
    await act(async () => socket.open());
    await click(segment("terminal"));
    await waitForOpen(1);
    await accept(12);
    await act(async () => socket.push({ type: "list.delta", upserts: [{ ...row, terminal: undefined, state: "stopped" }], removes: [] }));
    await flush();
    expect(container.querySelector(".cli-view-switch")).toBeNull();
    expect(container.querySelector(".cli-term")).toBeNull();
    expect(container.querySelector(".cli-chat-view")?.getAttribute("aria-hidden")).toBe("false");
  });

  it("abandons a pending open when switching sessions and closes a late acknowledgment", async () => {
    const target = session({ nativeId: "s2", title: "写测试" });
    await mount({ devices: [device()], sessions: [session(), target] }, session().key);
    await act(async () => socket.open());
    await click(segment("terminal"));
    await waitForOpen(1);
    await click(container.querySelector(`[data-session-key="${target.key}"] .cli-row-main`));
    await accept(14, false);
    expect(closes()).toEqual([{ type: "term.close", sid: 14 }]);
    expect(container.querySelector(".cli-term")).toBeNull();
  });

  it("waits for terminal bytes, times out, and retries with a new request", async () => {
    await mount({ devices: [device()], sessions: [session()] }, session().key);
    await act(async () => socket.open());
    await click(segment("terminal"));
    await waitForOpen(1);
    await accept(11);
    vi.useFakeTimers();
    await click(button("重新连接", container.querySelector(".cli-term")!));
    await accept(12, false);
    const advance = (ms: number) => act(async () => { await vi.advanceTimersByTimeAsync(ms); });
    const banner = () => container.querySelector(".cli-term-banner");
    await advance(3999);
    expect(banner()).toBeNull();
    await advance(1);
    expect(banner()?.textContent).toContain("电脑还没响应 · 已等 4 秒");
    await advance(1000);
    expect(banner()?.textContent).toContain("已等 5 秒");
    await advance(5000);
    expect(banner()?.textContent).toContain("连接超时：电脑可能离线或休眠");
    expect(container.querySelector('.cli-term-host[data-stale="1"]')).not.toBeNull();
    expect(closes()).toContainEqual({ type: "term.close", sid: 12 });
    await click(button("重试", banner()!));
    expect(opens()).toHaveLength(3);
    await accept(13);
    await advance(11000);
    expect(banner()).toBeNull();
    expect(closes()).not.toContainEqual({ type: "term.close", sid: 13 });
  });

  it.each([
    session({ online: false }),
    session({ state: "stopped" }),
    session({ terminal: undefined }),
    session({ engine: "agy", liveIn: "background", sendVia: "acp", terminal: undefined }),
  ])("hides both terminal entry points when unavailable: $key ($state)", async row => {
    await mount({ devices: [device()], sessions: [row] }, row.key);
    expect(container.querySelector(".cli-view-switch")).toBeNull();
    await click(button("Git 工作区"));
    expect(container.querySelector(".na-info-card footer")).toBeNull();
    expect(container.querySelector(".cli-term")).toBeNull();
  });
});

describe("new session", () => {
  const ALPHA = "D:\\work\\alpha";
  const listing = (path: string) => path === ""
    ? { path: "", exists: true, entries: [{ name: "D:\\", path: "D:\\" }] }
    : path === ALPHA ? { path: ALPHA, parent: "D:\\work", exists: true, git: true, entries: [{ name: "src", path: ALPHA + "\\src" }] }
    : path === "D:\\work" ? { path: "D:\\work", parent: "D:\\", exists: true, entries: [{ name: "alpha", path: ALPHA, git: true }, { name: "beta", path: "D:\\work\\beta" }] }
    : { path, parent: "D:\\work", exists: false, entries: [] };
  const capable = () => device({ cliAgents: { ...device().cliAgents!, features: ["launchOptions", "models", "dirs"] } });
  const typeInto = async (element: HTMLInputElement | HTMLTextAreaElement, value: string) => act(async () => {
    Object.getOwnPropertyDescriptor(element instanceof HTMLTextAreaElement ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype, "value")!.set!.call(element, value);
    element.dispatchEvent(new Event("input", { bubbles: true }));
  });
  const openNew = async () => {
    await click(container.querySelector(".na-new-session"));
    await flush();
    return container.querySelector("[data-testid=cli-new-session]")!;
  };
  beforeEach(() => { fixture.listDirs.mockReset(); fixture.listDirs.mockImplementation(async (_device: string, path: string) => listing(path)); });

  it.each(["selected", "recent"] as const)("starts from the project root of the %s session", async (source) => {
    const linked = session({ cwd: String.raw`D:\elsewhere\feature-tree\src`, repoRoot: ALPHA, lastActivityAt: 10 });
    const other = session({ nativeId: "other", cwd: String.raw`D:\work\beta`, lastActivityAt: source === "selected" ? 20 : 5 });
    fixture.startSession.mockResolvedValue({ key: "dev1:claude:new-project" });
    await mount({ devices: [capable()], sessions: [linked, other] }, source === "selected" ? linked.key : undefined);

    const page = await openNew();
    expect(page.querySelector('button[aria-label="工作目录"]')?.getAttribute("title")).toBe(ALPHA);
    await typeInto(page.querySelector("textarea")!, "在项目中继续");
    await click(page.querySelector('button[type="submit"]'));
    expect(fixture.startSession).toHaveBeenCalledWith("dev1", "claude", ALPHA, {});
  });

  it("keeps an unsent form's folder and message after another session is opened, and forgets them once it is sent", async () => {
    const alpha = session({ nativeId: "a", title: "甲会话", cwd: ALPHA, lastActivityAt: 10 });
    const beta = session({ nativeId: "b", title: "乙会话", cwd: "D:\\work\\beta", lastActivityAt: 20 });
    fixture.startSession.mockResolvedValue({ key: "dev1:codex:kept" });
    await mount({ devices: [capable()], sessions: [alpha, beta] }, beta.key);
    const folder = () => container.querySelector('[data-testid=cli-new-session] button[aria-label="工作目录"]')?.getAttribute("title");
    const row = (title: string) => [...container.querySelectorAll<HTMLElement>('.cli-device [data-session-key]')]
      .find((entry) => entry.querySelector('.cli-row-title')?.textContent === title)?.querySelector('.cli-row-main') ?? null;

    let page = await openNew();
    expect(folder()).toBe("D:\\work\\beta");
    await click(page.querySelector('button[aria-label="工作目录"]'));
    await flush();
    const menu = document.querySelector(".na-dir-menu")!;
    await click(menu.querySelector("button[aria-label=上一级]"));
    await flush();
    await click([...menu.querySelectorAll<HTMLButtonElement>(".na-dir-main")].find((entry) => entry.title === ALPHA)!);
    await flush();
    await click(menu.querySelector(".na-dir-confirm"));
    expect(folder()).toBe(ALPHA);
    await typeInto(page.querySelector("textarea")!, "先别发");

    await click(row("乙会话"));
    expect(container.querySelector("[data-testid=cli-new-session]")).toBeNull();
    page = await openNew();
    expect(folder()).toBe(ALPHA);
    expect(page.querySelector("textarea")!.value).toBe("先别发");

    await click(page.querySelector('button[type="submit"]'));
    expect(fixture.startSession).toHaveBeenCalledWith("dev1", expect.any(String), ALPHA, expect.anything());
    await click(row("乙会话"));
    await openNew();
    expect(folder()).toBe("D:\\work\\beta");
  });

  it.each([
    { level: "xhigh", label: "很高", manual: false, sent: "xhigh" },
    { level: "medium", label: "中", manual: false, sent: "medium" },
    { level: "xhigh", label: "很高", manual: true, sent: "high" },
  ])("displays Claude's device effort $level and starts with $sent (manual: $manual)", async ({ level, label, manual, sent }) => {
    const deviceId = `effort-${level}-${sent}`;
    fixture.fetchModels.mockResolvedValue({
      current: "claude-opus-5-6", currentEffort: level, models: [{ id: "opus", label: "Opus" }],
    });
    fixture.startSession.mockResolvedValue({ key: `${deviceId}:claude:started` });
    await mount({ devices: [{ ...capable(), id: deviceId }], sessions: [session({ deviceId, cwd: ALPHA })] });
    const page = await openNew();
    const effort = () => page.querySelector(".na-effort")?.textContent;
    expect(effort()).toBe(label);
    if (manual) {
      await pickEffort("高");
      expect(effort()).toBe("高");
    }
    await click(page.querySelector('button[type="submit"]'));
    expect(fixture.startSession).toHaveBeenCalledWith(deviceId, "claude", ALPHA, { effort: sent });
  });

  it("maps a retired Claude reviewer preference to ask instead of granting full access", async () => {
    localStorage.setItem("nexagent.new-session.permissions", JSON.stringify({ claude: "auto" }));
    const computer = device({ cliAgents: { ...device().cliAgents!, engines: ["claude"], features: ["dirs", "permissions", "permissionModes"] } });
    await mount({ devices: [computer], sessions: [session({ cwd: ALPHA })] });
    const page = await openNew();
    expect(page.querySelector('button[aria-label="权限"]')?.textContent).toBe("每次询问");
  });

  it("starts each new Antigravity form with full access and sends an explicit override once", async () => {
    localStorage.setItem("nexagent.new-session.permissions", JSON.stringify({ agy: "ask" }));
    const computer = device({ cliAgents: { ...device().cliAgents!, engines: ["agy"], features: ["dirs", "permissions", "permissionModes"] } });
    fixture.startSession.mockResolvedValueOnce({ key: "dev1:agy:restricted" }).mockResolvedValueOnce({ key: "dev1:agy:full" });
    await mount({ devices: [computer], sessions: [session({ cwd: ALPHA, engine: "agy" })] });

    const first = await openNew();
    const tabs = [...first.querySelectorAll<HTMLButtonElement>(".na-new-options .model-menu-root > button")].map((tab) => tab.getAttribute("aria-label"));
    expect(tabs).toEqual(["运行工具", "工作目录", "会话选项", "权限"]);
    await click(first.querySelector('button[aria-label="会话选项"]'));
    expect(document.querySelector('[role="radiogroup"][aria-label="权限"]')).toBeNull();
    const firstPerm = first.querySelector<HTMLButtonElement>('button[aria-label="权限"]')!;
    expect(firstPerm.textContent).toBe("完全访问");
    await click(firstPerm);
    const firstMenu = document.querySelector('[role="radiogroup"][aria-label="权限"]')!;
    expect(button("完全访问", firstMenu)?.getAttribute("aria-checked")).toBe("true");
    await click(button("自动接受编辑", firstMenu));
    expect(document.querySelector('[role="radiogroup"][aria-label="权限"]')).toBeNull();
    expect(firstPerm.textContent).toBe("自动接受编辑");
    await typeInto(first.querySelector("textarea")!, "本次使用较低权限");
    await click(first.querySelector('button[type="submit"]'));
    expect(fixture.startSession).toHaveBeenNthCalledWith(1, "dev1", "agy", ALPHA, { permissions: "edits" });

    const second = await openNew();
    const secondPerm = second.querySelector<HTMLButtonElement>('button[aria-label="权限"]')!;
    expect(secondPerm.textContent).toBe("完全访问");
    await click(secondPerm);
    const secondMenu = document.querySelector('[role="radiogroup"][aria-label="权限"]')!;
    expect(button("完全访问", secondMenu)?.getAttribute("aria-checked")).toBe("true");
    await typeInto(second.querySelector("textarea")!, "使用默认权限");
    await click(second.querySelector('button[type="submit"]'));
    expect(fixture.startSession).toHaveBeenNthCalledWith(2, "dev1", "agy", ALPHA, { permissions: "full" });
  });

  it("decouples tool selection from multi-account switching in the new-session context bar", async () => {
    const computer = device({
      cliAgents: { ...device().cliAgents!, engines: ["claude", "agy"], features: ["dirs", "accounts"] },
      accounts: [
        { id: "acc_claude", engine: "claude", name: "默认", builtIn: true, isDefault: true, sharedHome: true, continuationKey: "k1", dirLabel: "", status: "ok" },
        { id: "acc_isolde", engine: "agy", name: "Isolde", builtIn: false, isDefault: true, sharedHome: false, continuationKey: "k2", dirLabel: "", status: "ok", weekly: [{ provider: "Gemini", usedPercent: 60, observedAt: Date.now() }] },
        { id: "acc_work", engine: "agy", name: "工作号", builtIn: false, isDefault: false, sharedHome: false, continuationKey: "k3", dirLabel: "", status: "ok", weekly: [{ provider: "Gemini", usedPercent: 20, observedAt: Date.now() }] },
      ],
    });
    fixture.startSession.mockResolvedValueOnce({ key: "dev1:agy:acc" });
    await mount({ devices: [computer], sessions: [session({ cwd: ALPHA, engine: "claude" })] });

    const page = await openNew();
    // Single-account engine hides the separate account trigger.
    expect(page.querySelector('button[aria-label="账号"]')).toBeNull();

    // Selecting a multi-account engine applies immediately using its default account without a second step.
    await click(page.querySelector('button[aria-label="运行工具"]'));
    const agyRow = [...page.querySelectorAll<HTMLButtonElement>('[role="dialog"] [role="option"]')].find((row) => row.textContent?.includes("Antigravity CLI"))!;
    await click(agyRow);
    expect(page.querySelector('[role="dialog"]')).toBeNull();
    const accTrigger = page.querySelector<HTMLButtonElement>('button[aria-label="账号"]')!;
    expect(accTrigger.textContent).toContain("Isolde");

    // Clicking the account trigger opens only the account switcher for the active engine.
    await click(accTrigger);
    const accDialog = page.querySelector('[role="dialog"][aria-label="Antigravity CLI 账号"]')!;
    expect(accDialog).toBeTruthy();
    const workRow = [...accDialog.querySelectorAll<HTMLButtonElement>('[role="option"]')].find((row) => row.textContent?.includes("工作号"))!;
    await click(workRow);
    expect(page.querySelector('[role="dialog"]')).toBeNull();
    expect(accTrigger.textContent).toContain("工作号");

    await typeInto(page.querySelector("textarea")!, "使用工作号启动");
    await click(page.querySelector('button[type="submit"]'));
    expect(fixture.startSession).toHaveBeenCalledWith("dev1", "agy", ALPHA, { accountId: "acc_work" });
  });

  it("selects the computer when the first device list arrives and keeps the new-session draft", async () => {
    await mount({ devices: [], sessions: [] });
    const page = await openNew();
    expect(page.querySelector(".na-new-path")?.textContent).toBe("等待电脑连接");
    await typeInto(page.querySelector("textarea")!, "启动后继续");

    await act(async () => {
      socket.open();
      socket.push({ type: "list", devices: [capable()], sessions: [session({ cwd: ALPHA })] });
    });
    await flush();

    expect(page.querySelector(".na-new-path")).toBeNull();
    expect(page.querySelector<HTMLTextAreaElement>("textarea")!.value).toBe("启动后继续");
    expect(page.querySelector('button[aria-label="工作目录"]')?.textContent).toContain("alpha");
    expect(fixture.listDirs).toHaveBeenCalledWith("dev1", ALPHA);
  });

  it("shows runtime readiness separately from the online state in the computer picker", async () => {
    const base = capable();
    const notReady = device({
      id: "boot", name: "终端未就绪的电脑",
      cliAgents: { ...base.cliAgents!, terminal: { ...base.cliAgents!.terminal, ready: false } },
    });
    const offline = device({ id: "off", online: false, name: "已断开的电脑" });
    await mount({ devices: [base, notReady, offline], sessions: [session({ cwd: ALPHA })] });
    const page = await openNew();
    await click(page.querySelector('button[aria-label="工作目录"]'));
    const choices = [...page.querySelectorAll<HTMLButtonElement>('.na-dir-devices button[role="radio"]')];
    const online = choices.find((choice) => choice.textContent?.includes(notReady.name))!;
    const disconnected = choices.find((choice) => choice.textContent?.includes(offline.name))!;
    expect(online.disabled).toBe(false);
    expect(online.dataset.offline).toBeUndefined();
    expect(online.textContent).toBe(notReady.name);
    expect(disconnected.disabled).toBe(false);
    expect(disconnected.dataset.offline).toBe("true");
    expect(disconnected.textContent).toContain("离线");
    await click(disconnected);
    expect(page.querySelector(".na-new-path")?.textContent).toBe("电脑离线");
    await click(online);
    expect(page.querySelector(".na-new-path")?.textContent).toBe("终端组件不可用");
  });

  it("keeps a missing CLI the user picked, names it and looks for it again on the computer", async () => {
    const base = capable();
    const claudeOnly = device({ cliAgents: { ...base.cliAgents!, engines: ["claude"], features: [...base.cliAgents!.features!, "probe"] } });
    const found = device({ cliAgents: { ...claudeOnly.cliAgents!, engines: ["claude", "codex"] } });
    fixture.probeDevice.mockResolvedValue(found);
    await mount({ devices: [claudeOnly], sessions: [session({ cwd: ALPHA })] });
    const page = await openNew();
    await typeInto(page.querySelector("textarea")!, "装好后继续");
    await click(page.querySelector('button[aria-label="运行工具"]'));
    const codex = [...page.querySelectorAll<HTMLButtonElement>('[role="dialog"] [role="option"]')].find((row) => row.textContent?.includes("Codex"))!;
    expect(codex.disabled).toBe(false);
    expect(codex.textContent).toContain("未安装");
    await click(codex);
    await flush();
    expect(page.querySelector(".na-new-path")?.textContent).toBe("找不到 Codex");
    expect(page.querySelector('button[aria-label="运行工具"]')?.textContent).toContain("Codex");

    await click(page.querySelector(".na-new-probe"));
    await flush();
    expect(fixture.probeDevice).toHaveBeenCalledWith("dev1");
    // the computer's new row arrives with the device list: the CLI and the typed message are still there
    await act(async () => {
      socket.open();
      socket.push({ type: "list", devices: [found], sessions: [session({ cwd: ALPHA })] });
    });
    await flush();
    expect(page.querySelector(".na-new-path")).toBeNull();
    expect(page.querySelector(".na-new-probe")).toBeNull();
    expect(page.querySelector('button[aria-label="运行工具"]')?.textContent).toContain("Codex");
    expect(page.querySelector<HTMLTextAreaElement>("textarea")!.value).toBe("装好后继续");
  });

  it("still moves off a missing CLI on a computer that cannot look for it again", async () => {
    const claudeOnly = device({ cliAgents: { ...capable().cliAgents!, engines: ["claude"] } });
    await mount({ devices: [claudeOnly], sessions: [session({ cwd: ALPHA })] });
    const page = await openNew();
    await click(page.querySelector('button[aria-label="运行工具"]'));
    const codex = [...page.querySelectorAll<HTMLButtonElement>('[role="dialog"] [role="option"]')].find((row) => row.textContent?.includes("Codex"))!;
    expect(codex.disabled).toBe(true);
    expect(codex.textContent).toContain("不可用");
  });

  it("replaces an open picker when another trigger is activated and dismisses on an outside tap", async () => {
    await mount({ devices: [capable()], sessions: [session({ cwd: ALPHA })] });
    const page = await openNew();
    const trigger = (label: string) => page.querySelector(`button[aria-label="${label}"]`);
    const openPickers = () => [...page.querySelectorAll('[role="dialog"]')].map(panel => panel.getAttribute("aria-label"));

    await click(trigger("运行工具"));
    expect(openPickers()).toEqual(["运行工具"]);
    await click(trigger("模型设置"));
    expect(openPickers()).toEqual(["模型设置"]);
    expect(trigger("运行工具")?.getAttribute("aria-expanded")).toBe("false");
    await click(page.querySelector('[role="dialog"] [role="option"]'));
    expect(openPickers()).toEqual(["模型设置"]);
    await click(trigger("运行工具"));
    expect(openPickers()).toEqual(["运行工具"]);
    const add = trigger("添加");
    await click(add);
    expect(openPickers()).toEqual([]);
    expect(page.querySelector('[aria-label="添加到消息"]')).toBeTruthy();
    await click(trigger("运行工具"));
    expect(openPickers()).toEqual(["运行工具"]);
    expect(page.querySelector('[aria-label="添加到消息"]')).toBeNull();

    const outside = page.querySelector("textarea")!;
    outside.addEventListener("pointerdown", event => event.stopPropagation(), { once: true });
    await act(async () => { outside.dispatchEvent(new PointerEvent("pointerdown", { bubbles: true, pointerType: "touch" })); });
    expect(openPickers()).toEqual([]);
    expect(trigger("运行工具")?.getAttribute("aria-expanded")).toBe("false");
  });

  it("opens in the pane, not a dialog, and shows the session itself with its first message while it starts", async () => {
    let started!: (value: { key: string }) => void;
    fixture.startSession.mockReturnValue(new Promise((resolve) => { started = resolve; }));
    await mount({ devices: [capable()], sessions: [session({ cwd: ALPHA })] });
    const page = await openNew();
    expect(page).toBeTruthy();
    expect(container.querySelector("[role=dialog]")).toBeNull();
    // the newest folder of that computer is chosen
    expect(page.querySelector("button[aria-label=工作目录]")?.textContent).toContain("alpha");
    await typeInto(page.querySelector("textarea")!, "修一下登录页");
    await act(async () => { page.querySelector("textarea")!.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true })); });
    expect(container.querySelector("[data-testid=cli-new-session]")).toBeNull();
    expect(fixture.startSession).toHaveBeenCalledWith("dev1", "claude", ALPHA, {});
    // the session's own pane, its message box ready for a draft, already running to the person who started it
    const pane = container.querySelector("section.cli-pane")!;
    expect(pane.querySelector("[data-testid=cli-user-echo] .cli-bubble")?.textContent).toBe("修一下登录页");
    expect(pane.querySelector(".cli-pane-head .cli-chip")?.textContent).toBe("运行中");
    expect(pane.querySelector("textarea")).toBeTruthy();

    await act(async () => { started({ key: "dev1:claude:new1" }); });
    await flush();
    expect(fixture.sendMessage).toHaveBeenCalledWith("dev1:claude:new1", "修一下登录页", expect.objectContaining({ delivery: "send" }));
    socket.open();
    await act(async () => { socket.push({ type: "list.delta", upserts: [session({ nativeId: "new1", cwd: ALPHA, state: "running" })], removes: [] }); });
    await flush();
    expect(container.querySelector(".cli-pane-head .cli-chip")?.textContent).toBe("运行中");
    expect(container.querySelector("[data-testid=cli-user-echo] .cli-bubble")?.textContent).toBe("修一下登录页");
    expect(localStorage.getItem("nexbot.cliSelected")).toBe("dev1:claude:new1");
  });

  it("stays in the mobile session list when a background launch is replaced by its real session", async () => {
    const computer = capable();
    const existing = session({ cwd: ALPHA });
    const launched = session({ nativeId: "mobile-new", cwd: ALPHA, title: "手机新会话", lastActivityAt: Date.now() });
    let sent!: (value: { status: string }) => void;
    fixture.startSession.mockResolvedValue({ key: launched.key });
    fixture.sendMessage.mockImplementationOnce(() => new Promise((resolve) => { sent = resolve; }));
    await mount({ devices: [computer], sessions: [existing] }, undefined, { sidebarList: false, onSwitchMode: () => {} });
    const page = await openNew();
    await typeInto(page.querySelector("textarea")!, "请检查一下");
    await click(page.querySelector('button[type="submit"]'));
    await flush();
    expect(fixture.sendMessage).toHaveBeenCalledWith(launched.key, "请检查一下", expect.objectContaining({ delivery: "send" }));
    await click(container.querySelector("section.cli-pane .cli-back"));
    const app = container.querySelector(".cli-app")!;
    expect(app.getAttribute("data-mobile")).toBe("list");

    fixture.fetchSnapshot.mockResolvedValue({ devices: [computer], sessions: [existing, launched] });
    fixture.fetchItems.mockResolvedValue({ more: false, items: [assistantItem("first-reply", Date.now(), "检查好了")] });
    await act(async () => sent({ status: "sent" }));
    await flush();
    expect(localStorage.getItem("nexbot.cliSelected")).toBe(launched.key);
    expect(app.getAttribute("data-mobile")).toBe("list");

    await click(container.querySelector(`[data-session-key="${launched.key}"] .cli-row-main`));
    expect(app.getAttribute("data-mobile")).toBe("pane");
    expect(container.querySelector('[data-testid="cli-assistant"]')?.textContent).toContain("检查好了");
  });

  it("shows an image-only first message locally before launch and upload finish", async () => {
    let started!: (value: { key: string }) => void;
    let uploaded!: (value: { path: string }) => void;
    fixture.startSession.mockReturnValueOnce(new Promise(resolve => { started = resolve; }));
    fixture.uploadAttachment.mockReturnValueOnce(new Promise(resolve => { uploaded = resolve; }));
    await mount({ devices: [capable()], sessions: [session({ cwd: ALPHA })] });
    const page = await openNew();
    const png = new File([new Uint8Array([137, 80, 78, 71])], "local-shot.png", { type: "image/png" });
    const paste = new Event("paste", { bubbles: true, cancelable: true });
    Object.defineProperty(paste, "clipboardData", { value: { files: [png], items: [] } });
    await act(async () => { page.querySelector("textarea")!.dispatchEvent(paste); });
    await click(page.querySelector('button[type="submit"]'));
    const pane = container.querySelector("section.cli-pane")!;
    for (let i = 0; i < 10 && !pane.querySelector(".message-media img"); i++) await flush();
    expect(pane.querySelector(".message-media img")?.getAttribute("src")).toMatch(/^(?:blob:|data:image\/png;base64,)/);
    expect(pane.textContent).not.toContain(png.name);
    expect(fixture.uploadAttachment).not.toHaveBeenCalled();

    await act(async () => started({ key: "dev1:claude:new-image" }));
    expect(pane.querySelector(".message-media img")?.getAttribute("src")).toMatch(/^(?:blob:|data:image\/png;base64,)/);
    expect(fixture.sendMessage).not.toHaveBeenCalled();
    await act(async () => uploaded({ path: "/api/cli-agents/images/12345678-0000-4000-8000-000000000000" }));
    expect(fixture.sendMessage).toHaveBeenCalledWith("dev1:claude:new-image", "![local-shot.png](/api/cli-agents/images/12345678-0000-4000-8000-000000000000)", expect.objectContaining({ delivery: "send" }));
  });

  it("browses up and down, and creates a typed folder that does not exist", async () => {
    fixture.startSession.mockResolvedValue({ key: "dev1:claude:new4" });
    await mount({ devices: [capable()], sessions: [session({ cwd: ALPHA })] });
    const page = await openNew();
    await click(page.querySelector("button[aria-label=工作目录]"));
    await flush();
    const menu = () => document.querySelector(".na-dir-menu")!;
    const names = () => [...menu().querySelectorAll(".na-dir-row .na-dir-name")].map((row) => row.textContent);
    await flush();
    expect(names()).toEqual(["src"]);
    await click(menu().querySelector("button[aria-label=上一级]"));
    await flush();
    expect(names()).toEqual(["alpha", "beta"]);
    // down again, then a name that is not there becomes a new folder
    await click([...menu().querySelectorAll<HTMLButtonElement>(".na-dir-main")].find((button) => button.textContent?.includes("beta"))!);
    await flush();
    expect(fixture.listDirs).toHaveBeenLastCalledWith("dev1", "D:\\work\\beta");
    await click(menu().querySelector("button[aria-label=上一级]"));
    await flush();
    await typeInto(menu().querySelector("input")!, "gamma");
    expect(names()).toEqual(["新建文件夹 gamma"]);
    await act(async () => { menu().querySelector("input")!.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true })); });
    expect(page.querySelector("button[aria-label=工作目录]")?.textContent).toContain("gamma新建");
    await act(async () => { page.querySelector("form")!.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true })); });
    await flush();
    expect(fixture.startSession).toHaveBeenCalledWith("dev1", "claude", "D:\\work\\gamma", { createDir: true });
  });

  it("offers a worktree for a Git folder, named nexagent/<random> unless changed", async () => {
    fixture.startSession.mockResolvedValue({ key: "dev1:claude:new2" });
    await mount({ devices: [capable()], sessions: [session({ cwd: ALPHA })] });
    const page = await openNew();
    await flush();
    // the third tab opens the session options: the worktree switch, then the branch it starts on
    const tabs = [...page.querySelectorAll<HTMLButtonElement>(".na-new-options .model-menu-root > button")].map((tab) => tab.getAttribute("aria-label"));
    expect(tabs).toEqual(["运行工具", "工作目录", "会话选项"]);
    const options = page.querySelector<HTMLButtonElement>("button[aria-label=会话选项]")!;
    expect(options.textContent).toBe("");
    await click(options);
    const worktree = [...page.querySelectorAll("label")].find((label) => label.textContent === "Worktree")!.querySelector("input")!;
    expect(worktree.checked).toBe(false);
    await click(worktree);
    expect(worktree.checked).toBe(true);
    expect(options.textContent).toBe("Worktree");
    const branch = document.querySelector<HTMLInputElement>("input[aria-label=新分支名称]")!;
    expect(branch.value).toMatch(/^nexagent\/[a-z0-9]{6}$/);
    await typeInto(branch, "nexagent/login fix");
    expect(page.querySelector<HTMLButtonElement>("button[aria-label=发送]")!.disabled).toBe(true);
    await typeInto(branch, "nexagent/login-fix");
    await act(async () => { page.querySelector("form")!.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true })); });
    await flush();
    expect(fixture.startSession).toHaveBeenCalledWith("dev1", "claude", ALPHA, expect.objectContaining({ worktreeBranch: "nexagent/login-fix", requestId: expect.any(String) }));
    expect(fixture.sendMessage).not.toHaveBeenCalled();
  });

  it("lets a clean Git repo switch branches in place and carries the chosen branch as Worktree baseBranch", async () => {
    const pickBranch = async (label: string, value: string, search?: string) => {
      await click(document.querySelector<HTMLButtonElement>(`button[aria-label="${label}"]`));
      if (search) {
        await typeInto(document.querySelector<HTMLInputElement>(`input[aria-label="搜索${label}"]`)!, search);
      }
      await click(document.querySelector<HTMLButtonElement>(`[role="listbox"][aria-label="${label}"] [role="option"][data-value="${value}"]`));
    };
    const branchCapable = () => device({ cliAgents: { ...device().cliAgents!, features: ["launchOptions", "models", "dirs", "gitBranch"] } });
    fixture.fetchBranches.mockResolvedValue({ git: true, current: "main", branches: ["main", "dev", "release"] });
    fixture.startSession.mockResolvedValue({ key: "dev1:claude:new-br" });
    await mount({ devices: [branchCapable()], sessions: [session({ cwd: ALPHA })] });
    const page = await openNew();
    await flush();
    const options = page.querySelector<HTMLButtonElement>("button[aria-label=会话选项]")!;
    expect(options.textContent).toBe("main");
    await click(options);
    expect(document.querySelector("select")).toBeNull();
    const branchTrigger = document.querySelector<HTMLButtonElement>("button[aria-label=选择分支]")!;
    expect(branchTrigger.getAttribute("data-value")).toBe("main");
    await pickBranch("选择分支", "dev", "de");
    expect(options.textContent).toBe("dev");
    await act(async () => { page.querySelector("form")!.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true })); });
    await flush();
    expect(fixture.startSession).toHaveBeenLastCalledWith("dev1", "claude", ALPHA, { branch: "dev" });

    // toggling Worktree ON carries the chosen branch into 基准分支
    const page2 = await openNew();
    await flush();
    await click(page2.querySelector("button[aria-label=会话选项]"));
    await pickBranch("选择分支", "release");
    const worktree = [...document.querySelectorAll("label")].find((label) => label.textContent === "Worktree")!.querySelector("input")!;
    await click(worktree);
    expect(document.querySelector<HTMLButtonElement>("button[aria-label=基准分支]")!.getAttribute("data-value")).toBe("release");
    await typeInto(document.querySelector<HTMLInputElement>("input[aria-label=新分支名称]")!, "nexagent/from-rel");
    await act(async () => { page2.querySelector("form")!.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true })); });
    await flush();
    expect(fixture.startSession).toHaveBeenLastCalledWith("dev1", "claude", ALPHA, expect.objectContaining({
      worktreeBranch: "nexagent/from-rel",
      worktreeBaseBranch: "release",
      requestId: expect.any(String),
    }));
    expect(fixture.startSession.mock.calls.at(-1)?.[3]).not.toHaveProperty("branch");
  });

  it("keeps a named worktree under its main project from the pending row through handoff", async () => {
    const checkout = String.raw`D:\checkouts\login-fix`;
    const computer = device({ cliAgents: { ...device().cliAgents!, features: ["dirs", "gitBranch"] } });
    fixture.fetchBranches.mockImplementation(async (_device: string, cwd: string) => ({
      git: true, current: cwd === checkout ? "topic" : "main", branches: ["main", "topic"], repoRoot: ALPHA,
      worktrees: [{ path: ALPHA, branch: "main" }, { path: checkout, branch: "topic" }],
      namedWorktrees: [{ id: "wt", deviceId: "dev1", repoRoot: ALPHA, path: checkout, name: "登录修复", branch: "topic", createdAt: 1, updatedAt: 1 }],
    }));
    let started!: (value: { key: string }) => void;
    fixture.startSession.mockReturnValue(new Promise(resolve => { started = resolve; }));
    await mount({ devices: [computer], sessions: [session({ cwd: ALPHA })] });
    const page = await openNew();
    await typeInto(page.querySelector("textarea")!, "检查新登录页");
    await click(page.querySelector("button[aria-label=会话选项]"));
    await click([...page.querySelectorAll("label")].find(label => label.textContent === "Worktree")!.querySelector("input"));
    await act(async () => { page.querySelector("form")!.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true })); });
    const projects = () => [...container.querySelectorAll<HTMLElement>(".na-folder strong")].map(header => header.title);
    expect(fixture.startSession).toHaveBeenCalledWith("dev1", "claude", checkout, {});
    expect(projects()).toEqual([ALPHA]);
    expect(container.querySelector(".na-project")?.textContent).toContain("检查新登录页");

    const real = session({ nativeId: "topic", cwd: checkout, repoRoot: ALPHA, title: "登录页检查" });
    await act(async () => { started({ key: real.key }); });
    await flush();
    await act(async () => { socket.open(); socket.push({ type: "list.delta", upserts: [real], removes: [] }); });
    await flush();
    expect(projects()).toEqual([ALPHA]);
    expect(container.querySelector(".na-project")?.textContent).toContain(real.title);
  });

  it("lets the user name a new worktree (or leave blank for a random name) and lists only named worktrees in MRU order without directory picking", async () => {
    const olderWt = "/work/.nexbot-worktrees/alpha/feat-older";
    const newerWt = "/work/.nexbot-worktrees/alpha/feat-long-term";
    const toolWt = "/Users/dev/.codex/worktrees/4e67/alpha";
    fixture.fetchBranches.mockImplementation(async (_dev: string, cwd: string) => {
      if (cwd === newerWt) {
        return {
          git: true,
          current: "feat/long-term",
          dirty: true,
          branches: ["feat/long-term", "main", "dev"],
          worktrees: [{ path: ALPHA, branch: "main" }, { path: newerWt, branch: "feat/long-term" }, { path: olderWt, branch: "feat/older" }, { path: toolWt, branch: "codex/temp" }],
          repoRoot: ALPHA,
          namedWorktrees: [
            { id: "wt-old", deviceId: "dev1", repoRoot: ALPHA, path: olderWt, name: "旧工作树", branch: "feat/older", lastUsedAt: 1000, createdAt: 1000, updatedAt: 1000 },
            { id: "wt-new", deviceId: "dev1", repoRoot: ALPHA, path: newerWt, name: "长期优化工作树", branch: "feat/long-term", lastUsedAt: 3000, createdAt: 1000, updatedAt: 2000 },
          ],
        };
      }
      return {
        git: true,
        current: "main",
        dirty: false,
        branches: ["main", "feat/long-term", "dev"],
        worktrees: [{ path: ALPHA, branch: "main" }, { path: newerWt, branch: "feat/long-term" }, { path: olderWt, branch: "feat/older" }, { path: toolWt, branch: "codex/temp" }],
        repoRoot: ALPHA,
        // Intentionally pass out-of-order namedWorktrees to confirm client-side MRU sorting too
        namedWorktrees: [
          { id: "wt-old", deviceId: "dev1", repoRoot: ALPHA, path: olderWt, name: "旧工作树", branch: "feat/older", lastUsedAt: 1000, createdAt: 1000, updatedAt: 1000 },
          { id: "wt-new", deviceId: "dev1", repoRoot: ALPHA, path: newerWt, name: "长期优化工作树", branch: "feat/long-term", lastUsedAt: 3000, createdAt: 1000, updatedAt: 2000 },
        ],
      };
    });
    fixture.startSession.mockResolvedValue({ key: "dev1:claude:reuse" });
    await mount({ devices: [device({ cliAgents: { ...device().cliAgents!, features: ["dirs", "gitBranch"] } })], sessions: [session({ cwd: ALPHA })] });
    const page = await openNew();
    await flush();
    await click(page.querySelector("button[aria-label=会话选项]"));
    const worktreeToggle = [...document.querySelectorAll("label")].find((label) => label.textContent === "Worktree")!.querySelector("input")!;
    await click(worktreeToggle);
    await flush();

    // Daily list shows ONLY named worktrees ordered by most recently used first, with no directory-bind button
    const rows = [...document.querySelectorAll<HTMLButtonElement>(".na-wt-list .na-wt-main")];
    expect(rows.map((el) => el.querySelector(".na-wt-name")?.textContent)).toEqual(["长期优化工作树", "旧工作树"]);
    expect(document.querySelector(".na-wt-list")?.textContent).not.toContain("/work/.nexbot-worktrees");
    expect(document.querySelector(".na-wt-list")?.textContent).not.toContain("codex/temp");
    expect(document.querySelector(".na-wt-add-btn")).toBeNull();
    expect(page.querySelector("input[aria-label=新分支名称]")).toBeNull();
    expect(page.querySelector<HTMLButtonElement>("button[aria-label=会话选项]")!.textContent).toBe("长期优化工作树");

    // Open in-worktree branch picker: `main` is marked as occupied by 主工作树, `dev` is selectable
    await click(document.querySelector("button[aria-label=工作树内分支]"));
    const mainOption = [...document.querySelectorAll<HTMLButtonElement>(".na-branch-option")].find((el) => el.getAttribute("data-value") === "main")!;
    expect(mainOption.disabled).toBe(true);
    expect(mainOption.textContent).toContain("主工作树占用");
    // Pick `dev` inside dirty worktree -> requires dirty resolution before launch
    const devOption = [...document.querySelectorAll<HTMLButtonElement>(".na-branch-option")].find((el) => el.getAttribute("data-value") === "dev")!;
    await click(devOption);
    expect(document.querySelector(".na-option-alert")?.textContent).toContain("该工作树有未提交改动");
    await click([...document.querySelectorAll<HTMLButtonElement>(".na-option-alert-action")].find((el) => el.textContent === "带着变更切换")!);
    await act(async () => { page.querySelector("form")!.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true })); });
    await flush();
    expect(fixture.startSession).toHaveBeenLastCalledWith("dev1", "claude", newerWt, { branch: "dev", branchDirty: "keep" });

    // Switch to 新建工作树 tab and provide a custom worktree name
    const page2 = await openNew();
    await flush();
    await click(page2.querySelector("button[aria-label=会话选项]"));
    const toggle2 = [...document.querySelectorAll("label")].find((label) => label.textContent === "Worktree")!.querySelector("input")!;
    await click(toggle2);
    await click([...document.querySelectorAll<HTMLButtonElement>(".na-mode-tab")].find((el) => el.textContent?.includes("新建工作树"))!);
    const customNameInput = document.querySelector<HTMLInputElement>("input[aria-label=工作树名称]")!;
    expect(customNameInput.value).toBe("");
    expect(customNameInput.placeholder).toContain("随机");
    await typeInto(customNameInput, "支付重构工作树");
    expect(page2.querySelector<HTMLButtonElement>("button[aria-label=会话选项]")!.textContent).toBe("支付重构工作树");
    await act(async () => { page2.querySelector("form")!.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true })); });
    await flush();
    expect(fixture.startSession).toHaveBeenLastCalledWith("dev1", "claude", ALPHA, expect.objectContaining({
      worktreeBranch: expect.stringMatching(/^nexagent\//),
      worktreeName: "支付重构工作树",
      requestId: expect.any(String),
    }));
  });

  it("prefills the branch picker with main (master next, then the current branch) and switches in place", async () => {
    const branchCapable = () => device({ cliAgents: { ...device().cliAgents!, features: ["launchOptions", "models", "dirs", "gitBranch"] } });
    fixture.startSession.mockResolvedValue({ key: "dev1:claude:new-main" });
    // a checkout sitting on a feature branch: the default start moves it to main
    fixture.fetchBranches.mockResolvedValue({ git: true, current: "feature/live", branches: ["main", "feature/live"] });
    await mount({ devices: [branchCapable()], sessions: [session({ cwd: ALPHA })] });
    const page = await openNew();
    await flush();
    expect(page.querySelector<HTMLButtonElement>("button[aria-label=会话选项]")!.textContent).toBe("main");
    await act(async () => { page.querySelector("form")!.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true })); });
    await flush();
    expect(fixture.startSession).toHaveBeenLastCalledWith("dev1", "claude", ALPHA, { branch: "main" });
  });

  it("falls back the branch prefill to master and then to the checked-out branch", async () => {
    const branchCapable = () => device({ cliAgents: { ...device().cliAgents!, features: ["launchOptions", "models", "dirs", "gitBranch"] } });
    fixture.startSession.mockResolvedValue({ key: "dev1:claude:new-master" });
    // master serves as the default where main does not exist
    fixture.fetchBranches.mockResolvedValue({ git: true, current: "trunk", branches: ["master", "trunk"] });
    await mount({ devices: [branchCapable()], sessions: [session({ cwd: ALPHA })] });
    const page = await openNew();
    await flush();
    expect(page.querySelector<HTMLButtonElement>("button[aria-label=会话选项]")!.textContent).toBe("master");
    await act(async () => { page.querySelector("form")!.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true })); });
    await flush();
    expect(fixture.startSession).toHaveBeenLastCalledWith("dev1", "claude", ALPHA, { branch: "master" });

    // neither main nor master exists: the checkout stays where it is
    fixture.fetchBranches.mockResolvedValue({ git: true, current: "trunk", branches: ["trunk", "dev"] });
    const page2 = await openNew();
    await flush();
    expect(page2.querySelector<HTMLButtonElement>("button[aria-label=会话选项]")!.textContent).toBe("trunk");
    await act(async () => { page2.querySelector("form")!.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true })); });
    await flush();
    expect(fixture.startSession).toHaveBeenLastCalledWith("dev1", "claude", ALPHA, {});
  });

  it.each(["dirty", "occupied"] as const)("keeps a new session in the project directory when switching to main is blocked (%s)", async (reason) => {
    const branchCapable = () => device({ cliAgents: { ...device().cliAgents!, features: ["launchOptions", "models", "dirs", "gitBranch"] } });
    fixture.startSession.mockResolvedValue({ key: "dev1:claude:new-dm" });
    fixture.fetchBranches.mockResolvedValue({
      git: true, current: "feature/live", branches: ["main", "feature/live"],
      ...(reason === "dirty" ? { dirty: true } : { worktrees: [
        { path: ALPHA, branch: "feature/live" },
        { path: String.raw`D:\work\.nexbot-worktrees\alpha\main`, branch: "main" },
      ] }),
    });
    await mount({ devices: [branchCapable()], sessions: [session({ cwd: ALPHA })] });
    const page = await openNew();
    await flush();
    expect(page.querySelector('button[aria-label="会话选项"]')?.textContent).toBe("feature/live");
    await typeInto(page.querySelector("textarea")!, "在当前分支继续");
    await click(page.querySelector('button[type="submit"]'));
    expect(fixture.startSession).toHaveBeenLastCalledWith("dev1", "claude", ALPHA, {});
  });

  it("blocks in-place branch switch when working tree is dirty, offering discard, keep or Worktree", async () => {
    const branchCapable = () => device({ cliAgents: { ...device().cliAgents!, features: ["launchOptions", "models", "dirs", "gitBranch"] } });
    fixture.fetchBranches.mockResolvedValue({ git: true, current: "main", dirty: true, branches: ["main", "dev"] });
    fixture.startSession.mockResolvedValue({ key: "dev1:claude:new-dirty" });
    await mount({ devices: [branchCapable()], sessions: [session({ cwd: ALPHA })] });
    const page = await openNew();
    await flush();
    // staying on current branch is allowed even when dirty
    expect(page.querySelector<HTMLButtonElement>("button[aria-label=发送]")!.disabled).toBe(false);
    await click(page.querySelector("button[aria-label=会话选项]"));
    await click(document.querySelector<HTMLButtonElement>("button[aria-label=选择分支]"));
    await click(document.querySelector<HTMLButtonElement>('[role="listbox"][aria-label="选择分支"] [role="option"][data-value="dev"]'));
    expect(page.querySelector<HTMLButtonElement>("button[aria-label=发送]")!.disabled).toBe(true);
    expect(page.querySelector(".na-new-path")?.textContent).toContain("未提交改动");
    // the alert offers the three ways out: discard, keep, or a worktree
    const actions = () => [...document.querySelectorAll<HTMLButtonElement>(".na-option-alert-action")].map((button) => button.textContent);
    expect(actions()).toEqual(["丢弃变更切换", "带着变更切换", "改用 Worktree"]);
    // choosing "keep" unblocks the send and the launch carries the dirty choice
    await click([...document.querySelectorAll<HTMLButtonElement>(".na-option-alert-action")].find((button) => button.textContent === "带着变更切换")!);
    expect(page.querySelector<HTMLButtonElement>("button[aria-label=发送]")!.disabled).toBe(false);
    await act(async () => { page.querySelector("form")!.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true })); });
    await flush();
    expect(fixture.startSession).toHaveBeenLastCalledWith("dev1", "claude", ALPHA, { branch: "dev", branchDirty: "keep" });
  });

  it("keeps a failed start on the pane with a retry that reuses the worktree request", async () => {
    fixture.startSession.mockRejectedValueOnce(new CliApiError("工作树已存在", "invalid", 400, "工作树已存在")).mockResolvedValue({ key: "dev1:claude:new3" });
    await mount({ devices: [capable()], sessions: [session({ cwd: ALPHA })] });
    const page = await openNew();
    await flush();
    await click(page.querySelector("button[aria-label=会话选项]"));
    await click([...page.querySelectorAll("label")].find((label) => label.textContent === "Worktree")!.querySelector("input"));
    await act(async () => { page.querySelector("form")!.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true })); });
    await flush();
    expect(container.querySelector("section.cli-pane [role=alert]")?.textContent).toContain("工作树已存在");
    await click(button("重试"));
    await flush();
    const [first, second] = fixture.startSession.mock.calls.map((call) => call[3]);
    expect(second.requestId).toBe(first.requestId);
    expect(second.worktreeBranch).toBe(first.worktreeBranch);
  });

  it("shows startup approval cards on the launching pane and clears working dots on send failure", async () => {
    let sendResolve!: (value: { status: string }) => void;
    let sendReject!: (cause: unknown) => void;
    fixture.startSession.mockResolvedValueOnce({ key: "dev1:claude:new-trust" });
    fixture.sendMessage.mockImplementationOnce(() => new Promise((resolve, reject) => { sendResolve = resolve; sendReject = reject; }));
    await mount({ devices: [capable()], sessions: [session({ cwd: ALPHA })] });
    const page = await openNew();
    await typeInto(page.querySelector("textarea")!, "克隆这个仓库");
    await click(page.querySelector('button[type="submit"]'));
    await flush();

    // approval card keyed to launch.target surfaces directly on the launching pane
    await act(async () => {
      socket.open();
      socket.push({ type: "attention", sessions: [], needsYou: 0, unread: 0 });
      socket.push({
        type: "requests",
        key: "dev1:claude:new-trust",
        requests: [permissionRequest({ id: "r-trust", key: "dev1:claude:new-trust", tool: "Claude Code", summary: "Is this a project you created or one you trust?" })],
      });
    });
    await flush();
    expect(container.querySelector("section.cli-pane .cli-request")?.textContent).toContain("Is this a project you created or one you trust?");
    expect(container.querySelector(".cli-side .cli-waiting-tag")?.textContent).toBe("等你处理");

    // when the send fails, the working dots clear alongside the launch error banner
    void sendResolve;
    await act(async () => { sendReject(new CliApiError("会话已停止", "stopped", 409, "会话已停止")); });
    await flush();
    expect(container.querySelector("section.cli-pane [role=alert]")?.textContent).toContain("会话已停止");
    expect(container.querySelector("section.cli-pane [data-testid=cli-working]")).toBeNull();
  });

  it("keeps an unsettled user message above the new assistant reply instead of dropping it to the bottom", async () => {
    fixture.fetchItems.mockResolvedValue({
      more: false,
      items: [
        userItem("u1", 1000, "hi"),
        assistantItem("a1", 2000, "Hi! What can I help you with?"),
      ],
    });
    fixture.sendMessage.mockResolvedValue({ status: "sent" });
    await mount({ devices: [device()], sessions: [session()] }, "dev1:claude:s1");
    await act(async () => socket.open());
    const box = container.querySelector<HTMLTextAreaElement>(".cli-composer textarea")!;
    await typeText(box, "看下为什么");
    await act(async () => { box.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true })); });
    await flush();

    // simulate a new assistant reply arriving before (or without) a recorded user item
    await act(async () => {
      socket.push({
        type: "items",
        key: "dev1:claude:s1",
        items: [assistantItem("a2", Date.now(), "我这边无法直接看到这张截图")],
      });
    });
    await flush();

    const messages = [...container.querySelectorAll(".cli-transcript-list .cli-msg")];
    const order = messages.map((node) => node.textContent ?? "");
    const secondUserIdx = order.findIndex((entry) => entry.includes("看下为什么"));
    const secondReplyIdx = order.findIndex((entry) => entry.includes("我这边无法直接看到这张截图"));
    expect(secondUserIdx).toBeGreaterThan(0);
    expect(secondReplyIdx).toBeGreaterThan(secondUserIdx);
    // both replies keep their own byline instead of merging into one turn
    expect(container.querySelectorAll(".cli-transcript-list .na-byline")).toHaveLength(2);
  });

  it("accepts images, videos and files from one + menu picker and sends them to the new session", async () => {
    fixture.startSession.mockResolvedValue({ key: "dev1:claude:new5" });
    fixture.uploadAttachment.mockReset();
    fixture.uploadAttachment
      .mockResolvedValueOnce({ path: "/api/cli-agents/images/12345678-0000-4000-8000-000000000000" })
      .mockResolvedValueOnce({ path: "/api/cli-agents/images/12345678-0000-4000-8000-000000000001" })
      .mockResolvedValueOnce({ path: "/tmp/note.txt" });
    await mount({ devices: [device({ cliAgents: { ...device().cliAgents!, features: ["launchOptions", "models", "dirs", "attach"] } })], sessions: [session({ cwd: ALPHA })] });
    const page = await openNew();
    await click(page.querySelector("[data-testid=cli-composer] .na-add-trigger"));
    const entries = [...page.querySelectorAll(".na-add-menu button")];
    expect(entries.filter(entry => ["添加附件", "图片", "视频", "文件"].includes(entry.textContent ?? "")).map(entry => entry.textContent)).toEqual(["添加附件"]);
    const picker = page.querySelector<HTMLInputElement>("input[aria-label=选择附件]")!;
    const openPicker = vi.spyOn(picker, "click");
    await click(entries.find(entry => entry.textContent === "添加附件")!);
    expect(openPicker).toHaveBeenCalledOnce();
    Object.defineProperty(picker, "files", { configurable: true, value: [
      new File([new Uint8Array([137, 80])], "shot.png", { type: "image/png" }),
      new File([new Uint8Array([0, 0, 0, 16])], "demo.mp4", { type: "video/mp4" }),
      new File(["note"], "note.txt", { type: "text/plain" }),
    ] });
    await act(async () => { picker.dispatchEvent(new Event("change", { bubbles: true })); });
    // an image shows only its thumbnail: the name is its label, not text in the box
    expect(page.querySelector(".na-file-chip")?.textContent).not.toContain("shot.png");
    expect(page.querySelector(".na-file-chip .na-file-view")?.getAttribute("aria-label")).toBe("查看图片 shot.png");
    expect(page.querySelector(".na-file-chip[data-video] .na-file-view")?.getAttribute("aria-label")).toBe("预览视频 demo.mp4");
    expect(page.querySelector(".na-file-list")?.textContent).toContain("note.txt");
    await typeInto(page.querySelector("textarea")!, "看看这张图");
    await act(async () => { page.querySelector("form")!.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true })); });
    await flush();
    expect(fixture.uploadAttachment.mock.calls.map(([, file]) => file.name)).toEqual(["shot.png", "demo.mp4", "note.txt"]);
    expect(fixture.sendMessage).toHaveBeenCalledWith("dev1:claude:new5", [
      "看看这张图",
      "![shot.png](/api/cli-agents/images/12345678-0000-4000-8000-000000000000)",
      "![demo.mp4](/api/cli-agents/images/12345678-0000-4000-8000-000000000001)",
      "附件：note.txt\n/tmp/note.txt",
    ].join("\n\n"), expect.objectContaining({ delivery: "send" }));
  });

  it("names why a computer cannot start a session", async () => {
    await mount({ devices: [device({ online: false })], sessions: [] });
    const page = await openNew();
    expect(page.querySelector(".na-new-path")?.textContent).toBe("电脑离线");
    expect(page.querySelector<HTMLButtonElement>("button[aria-label=发送]")!.disabled).toBe(true);
  });
});

describe("Git workspace card", () => {
  const worktreeText = () => [...container.querySelectorAll(".na-info-row")]
    .find((el) => el.querySelector("span")?.textContent === "工作树")
    ?.querySelector("b")?.textContent;

  it("shows the session device name and online status as the first row of the Git workspace card", async () => {
    fixture.fetchGit.mockResolvedValue({ source: "none", files: [], added: 0, removed: 0 });
    await mount({ devices: [device({ name: "DarrenHoo的MacBook Air", online: true })], sessions: [session()] }, "dev1:claude:s1");
    await click(container.querySelector('button[aria-label="Git 工作区"]'));
    await flush();
    const firstRow = container.querySelector('.na-info-card[aria-label="会话概览"] .na-info-row');
    expect(firstRow?.querySelector("span")?.textContent).toBe("设备");
    expect(firstRow?.querySelector("b")?.textContent).toBe("DarrenHoo的MacBook Air");
    expect(firstRow?.querySelector(".na-info-dot")?.getAttribute("data-online")).toBe("true");
    expect(firstRow?.querySelector("small")).toBeNull();

    await act(async () => { root.unmount(); });
    root = createRoot(container);
    await mount({ devices: [device({ name: "darren-win-1", online: false })], sessions: [session({ online: false })] }, "dev1:claude:s1");
    await click(container.querySelector('button[aria-label="Git 工作区"]'));
    await flush();
    const offlineRow = container.querySelector('.na-info-card[aria-label="会话概览"] .na-info-row');
    expect(offlineRow?.querySelector("span")?.textContent).toBe("设备");
    expect(offlineRow?.querySelector("b")?.textContent).toBe("darren-win-1");
    expect(offlineRow?.querySelector(".na-info-dot")?.getAttribute("data-online")).toBe("false");
    expect(offlineRow?.querySelector("small")?.textContent).toBe("离线");
  });

  it("keeps the short SHA separate and lets the user reveal the full branch name", async () => {
    const branch = "nexagent/isolde-long-term-opt";
    fixture.fetchGit.mockResolvedValue({ source: "worktree", branch, head: "f2391da33", files: [] });
    await mount({ devices: [device()], sessions: [session()] }, session().key);
    await click(button("Git 工作区"));
    const name = container.querySelector<HTMLButtonElement>(".na-info-branch")!;
    expect(name.title).toBe(branch);
    expect(name.getAttribute("aria-expanded")).toBe("false");
    expect(name.nextElementSibling?.textContent).toBe("f2391da33");
    await click(name);
    expect(name.getAttribute("aria-expanded")).toBe("true");
    expect(name.textContent).toBe(branch);
    await click(name);
    expect(name.getAttribute("aria-expanded")).toBe("false");
  });

  it("polls Git only while visible, never overlaps reads and aborts on close", async () => {
    await mount({ devices: [device()], sessions: [session()] }, session().key);
    const visibility = vi.spyOn(document, "visibilityState", "get").mockReturnValue("visible");
    vi.useFakeTimers();
    try {
      const advance = (ms: number) => act(async () => { await vi.advanceTimersByTimeAsync(ms); });
      fixture.fetchGit.mockResolvedValueOnce({ source: "worktree", head: "aaaaaaa", files: [] })
        .mockResolvedValueOnce({ source: "worktree", head: "bbbbbbb", files: [] })
        .mockImplementation(() => new Promise(() => {}));
      await click(button("Git 工作区"));
      expect(container.querySelector(".na-info-row code")?.textContent).toBe("aaaaaaa");
      await advance(10_000);
      expect(container.querySelector(".na-info-row code")?.textContent).toBe("bbbbbbb");
      visibility.mockReturnValue("hidden");
      await act(async () => { document.dispatchEvent(new Event("visibilitychange")); });
      await advance(20_000);
      expect(fixture.fetchGit).toHaveBeenCalledTimes(2);
      visibility.mockReturnValue("visible");
      await act(async () => { document.dispatchEvent(new Event("visibilitychange")); });
      await advance(20_000);
      expect(fixture.fetchGit).toHaveBeenCalledTimes(3);
      const signal = fixture.fetchGit.mock.calls[2][1] as AbortSignal;
      await click(button("Git 工作区"));
      expect(signal.aborted).toBe(true);
      await advance(20_000);
      expect(fixture.fetchGit).toHaveBeenCalledTimes(3);
    } finally {
      visibility.mockRestore();
      vi.useRealTimers();
    }
  });

  it("distinguishes linked worktrees from the main worktree, including fallback for older executors", async () => {
    const linkedCwd = "C:\\Users\\Administrator\\.gemini\\antigravity\\worktrees\\nex_bot\\debug_issue_analysis";
    const mainCwd = "D:\\ProgrammingProjects\\nex_bot";
    fixture.fetchGit.mockResolvedValue({
      source: "worktree",
      project: mainCwd,
      worktree: linkedCwd,
      branch: "debug_issue_analysis",
      head: "5f30f134",
      files: [],
      added: 0,
      removed: 0,
    });
    await mount({ devices: [device()], sessions: [session({ cwd: linkedCwd, repoRoot: mainCwd })] }, "dev1:claude:s1");
    await click(container.querySelector('button[aria-label="Git 工作区"]'));
    await flush();
    expect(worktreeText()).toBe("debug_issue_analysis");

    // older executor returned `--show-toplevel` as `project` (equal to `worktree`), but `session.repoRoot` still knows the main repo
    fixture.fetchGit.mockResolvedValue({
      source: "worktree",
      project: linkedCwd,
      worktree: linkedCwd,
      branch: "debug_issue_analysis",
      head: "5f30f134",
      files: [],
      added: 0,
      removed: 0,
    });
    await click(container.querySelector('button[aria-label="刷新 Git 状态"]'));
    await flush();
    expect(worktreeText()).toBe("debug_issue_analysis");

    // actual main checkout still renders 主工作树
    fixture.fetchGit.mockResolvedValue({
      source: "worktree",
      project: mainCwd,
      worktree: mainCwd,
      branch: "main",
      head: "5f30f134",
      files: [],
      added: 0,
      removed: 0,
    });
    await act(async () => { root.unmount(); });
    root = createRoot(container);
    await mount({ devices: [device()], sessions: [session({ cwd: mainCwd, repoRoot: mainCwd })] }, "dev1:claude:s1");
    await click(container.querySelector('button[aria-label="Git 工作区"]'));
    await flush();
    expect(worktreeText()).toBe("主工作树");

    // bound worktree alias replaces raw folder name in the Git card
    fixture.fetchGit.mockResolvedValue({
      source: "worktree",
      project: mainCwd,
      worktree: linkedCwd,
      worktreeName: "长期优化工作树",
      branch: "feat/long-term-opt",
      head: "5f30f134",
      files: [],
      added: 0,
      removed: 0,
    });
    await click(container.querySelector('button[aria-label="刷新 Git 状态"]'));
    await flush();
    expect(worktreeText()).toBe("长期优化工作树");
  });
});

const row = (overrides: Record<string, unknown>) => ({ id: "row", sessionKey: null, deviceId: "dev1", engine: "claude", cwd: "D:\\work\\alpha", parentId: null, kind: "main", title: "", archived: false, version: 1, ...overrides });

async function chooseFork() {
  await click(container.querySelector(".na-more"));
  await click([...document.querySelectorAll(".na-menu button")].find((el) => el.textContent === "创建分支") ?? null);
  await flush();
}

describe("fork", () => {
  it("starts the child as a real context fork of the parent", async () => {
    fixture.branchSession.mockResolvedValue({ id: "row-fork", parentId: "row-main", version: 1 });
    fixture.startSession.mockResolvedValue({ key: "dev1:claude:f1" });
    await mount({ devices: [device()], sessions: [session()] });
    await chooseFork();
    expect(fixture.branchSession).toHaveBeenCalledTimes(1);
    expect(fixture.startSession).toHaveBeenCalledWith("dev1", "claude", "D:\\work\\alpha", { parentId: "row-fork", forkFrom: "dev1:claude:s1" });
    expect(fixture.deleteWorkbenchSession).not.toHaveBeenCalled();
  });

  it("settles the pending row and shows the device's refusal when the start fails", async () => {
    fixture.branchSession.mockResolvedValue({ id: "row-fork", parentId: "row-main", version: 1 });
    fixture.startSession.mockRejectedValue(new CliApiError("raw", "invalid", 400, "电脑端版本过旧，无法分支"));
    fixture.deleteWorkbenchSession.mockResolvedValue({});
    await mount({ devices: [device()], sessions: [session()] });
    await chooseFork();
    expect(fixture.deleteWorkbenchSession).toHaveBeenCalledWith({ id: "row-fork", expectedVersion: 1 });
    expect([...container.querySelectorAll("[role=alert]")].map((entry) => entry.textContent)).toContain("电脑端版本过旧，无法分支");
  });

  it("hides any fork-takeover prompt on externally opened sessions, delivers directly when reachable, and preserves draft on rejection without auto-forking", async () => {
    const desktopCodex = session({
      key: "dev1:codex:s1",
      engine: "codex",
      state: "idle",
      liveIn: "desktop",
      terminal: undefined,
    });
    const rejection = "会话正在电脑其他窗口打开，关闭后可继续";
    fixture.sendMessage
      .mockRejectedValueOnce(new CliApiError(rejection, "not_in_terminal", 409, rejection))
      .mockResolvedValueOnce({ turn: 1, started: true });
    await mount({ devices: [device()], sessions: [desktopCodex] }, desktopCodex.key);

    // No fork/takeover prompt on open or after a live refresh.
    expect(container.querySelector(".na-takeover-bar")).toBeNull();
    expect(container.textContent).not.toContain("分叉接管");
    await act(async () => {
      socket.open();
      socket.push({ type: "list.delta", upserts: [desktopCodex], removes: [] });
    });
    expect(container.querySelector(".na-takeover-bar")).toBeNull();
    expect(container.textContent).not.toContain("分叉接管");

    const input = container.querySelector<HTMLTextAreaElement>("[data-testid=cli-composer] textarea")!;
    await typeText(input, "保留原会话发送");
    await click(button("发送"));
    await flush();

    // Rejection surfaces accurate feedback, keeps draft, and never auto-forks.
    expect(fixture.sendMessage).toHaveBeenNthCalledWith(1, desktopCodex.key, "保留原会话发送", undefined);
    expect(fixture.branchSession).not.toHaveBeenCalled();
    expect(fixture.startSession).not.toHaveBeenCalled();
    expect(container.querySelector("[role=alert]")?.textContent).toBe(rejection);
    expect(input.value).toBe("保留原会话发送");

    // Once the original session accepts delivery, sending delivers straight to it without forking.
    await click(button("发送"));
    await flush();
    expect(fixture.sendMessage).toHaveBeenNthCalledWith(2, desktopCodex.key, "保留原会话发送", undefined);
    expect(fixture.branchSession).not.toHaveBeenCalled();
    expect(fixture.startSession).not.toHaveBeenCalled();
    expect(container.querySelector("[role=alert]")).toBeNull();
    expect(input.value).toBe("");
    expect(localStorage.getItem("nexbot.cliSelected")).toBe(desktopCodex.key);
  });
});

describe("side chats from Core", () => {
  it("lists the side rows of the open session as tabs, keeps them out of the tree and survives a reload", async () => {
    const rows = {
      devices: [device()],
      sessions: [session(), session({ nativeId: "side1", title: "侧边的会话" }), session({ nativeId: "other", title: "别的会话" }), session({ nativeId: "side2", title: "别处的侧聊" })],
    };
    const workbench = [
      row({ id: "main", sessionKey: "dev1:claude:s1" }),
      row({ id: "side-a", sessionKey: "dev1:claude:side1", parentId: "main", kind: "side", title: "竞态条件" }),
      row({ id: "other", sessionKey: "dev1:claude:other" }),
      row({ id: "side-b", sessionKey: "dev1:claude:side2", parentId: "other", kind: "side", title: "不属于这里" }),
    ];
    fixture.fetchSnapshot.mockResolvedValue({ ...rows, workbench });
    localStorage.setItem("nexbot.cliSelected", "dev1:claude:s1");
    const render = () => act(async () => { root.render(createElement(CliAgentsWorkspace, { sidebar: createElement("div"), dark: false, collapsed: false, onSwitchMode: () => {}, stream })); });
    await render();
    await flush();
    // never in the left tree
    const rowTitles = () => [...container.querySelectorAll(".cli-row-title")].map((entry) => entry.textContent);
    expect(rowTitles()).toContain("别的会话");
    expect(rowTitles()).not.toContain("侧边的会话");
    expect(rowTitles()).not.toContain("别处的侧聊");
    // a reload reads the same rows again: only this session's own side chat is a tab, one click away
    await act(async () => { root.unmount(); });
    root = createRoot(container);
    await render();
    await flush();
    expect(rowTitles()).not.toContain("侧边的会话");
    expect(container.querySelector(".na-side")).toBeNull();
    expect(button("侧边会话 1")).not.toBeNull();
    await click(button("侧边会话 1"));
    await flush();
    const tabs = [...container.querySelectorAll(".na-side [role=tab]")].map((entry) => entry.textContent);
    expect(tabs).toEqual(["竞态条件"]);
    expect(button("侧边会话 1")).toBeNull();
    expect(container.querySelector(".na-side .cli-pane")).not.toBeNull();
  });

  it("does not offer a side chat for a session whose computer is offline or cannot run its tool", async () => {
    await mount({ devices: [device({ online: false })], sessions: [session({ online: false })] }, "dev1:claude:s1");
    expect(container.querySelector('button[aria-label="新建侧边聊天"]')).toBeNull();
  });

  it("renders settingsView inside the main pane while keeping the slotted NexAgent sidebar interactive", async () => {
    const rows = { devices: [device()], sessions: [session({ title: "修复登录", lastActivityAt: Date.now() })] };
    fixture.fetchSnapshot.mockResolvedValue(rows);
    const onExitSettings = vi.fn();
    await act(async () => {
      root.render(createElement(CliAgentsWorkspace, {
        sidebar: (slot) => createElement("aside", { className: "test-sidebar" }, slot.list),
        sidebarList: true,
        dark: false,
        collapsed: false,
        onSwitchMode: () => {},
        settingsView: createElement("div", { "data-testid": "embedded-settings" }, "设置内容"),
        onExitSettings,
        stream,
      }));
    });
    await flush();

    expect(container.querySelector('[data-page="settings"]')).toBeTruthy();
    expect(container.querySelector('[data-testid="embedded-settings"]')?.textContent).toBe("设置内容");
    expect(container.querySelector(".cli-body")).toBeNull();
    expect(container.querySelector(".test-sidebar")?.textContent).toContain("修复登录");
    expect(container.querySelector(".test-sidebar .cli-row.is-selected")).toBeNull();

    await click(container.querySelector(".test-sidebar .cli-row-main"));
    expect(onExitSettings).toHaveBeenCalledTimes(1);

    await click(container.querySelector(".test-sidebar .na-new-session"));
    expect(onExitSettings).toHaveBeenCalledTimes(2);
  });

  it("shows the timeline entry only when canViewTimeline is enabled", async () => {
    await mount({ devices: [device()], sessions: [session()] }, "timeline");
    expect(container.querySelector(".na-timeline-entry")).toBeNull();

    await mount({ devices: [device()], sessions: [session()] }, undefined, { canViewTimeline: true });
    expect(container.querySelector(".na-timeline-entry")?.textContent).toContain("时间线");
  });

  it("shows the top pause banner when automation is paused via summary push and resumes on click", async () => {
    await mount({ devices: [device()], sessions: [session()] }, "dev1:claude:s1");
    expect(container.querySelector(".cli-pause-banner")).toBeNull();

    await act(async () => {
      socket.open();
      socket.push({ type: "summary", waiting: 0, running: 0, paused: true });
    });
    await flush();

    const banner = container.querySelector(".cli-pause-banner");
    expect(banner).not.toBeNull();
    expect(banner?.textContent).toContain("已暂停所有自动派活、协作和自动续跑，你自己发的消息不受影响。");
    const resumeBtn = button("恢复", banner!);
    expect(resumeBtn).not.toBeNull();

    await click(resumeBtn);
    await flush();
    expect(fixture.setAutomationPause).toHaveBeenCalledWith(false);
    expect(container.querySelector(".cli-pause-banner")).toBeNull();
  });
});
