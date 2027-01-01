// @vitest-environment happy-dom
import { act, createElement } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { CliItem, CliSessionKey } from "../../../shared/cli-agents";
import { authorizeLocalCache, clearLocalCache, localCacheScope, queueLocalCache, readLocalCache } from "../local-content-cache";
import type { CliQueue, CliQueueEntry } from "./api";
import { assistantItem, device, permissionRequest, session, userItem } from "./fixtures";
import { CLOSE_UNAUTHORIZED, CliStream, RECONNECT_MIN_MS, type SocketLike } from "./stream";
import type { CliTeamRunView } from "./team";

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

import { CliAgentsWorkspace } from "./CliAgentsWorkspace";

class FakeSocket implements SocketLike {
  binaryType = "blob";
  readyState = 0;
  onopen: SocketLike["onopen"] = null;
  onmessage: SocketLike["onmessage"] = null;
  onclose: SocketLike["onclose"] = null;
  onerror: SocketLike["onerror"] = null;
  sent: string[] = [];
  closed?: number;
  send(data: string | Uint8Array) { if (typeof data === "string") this.sent.push(data); }
  close(code?: number) { this.closed = code ?? 1000; }
  open() { this.readyState = 1; this.onopen?.({}); }
  push(message: unknown) { this.onmessage?.({ data: JSON.stringify(message) }); }
  drop(code = 1006) { this.readyState = 3; this.onclose?.({ code }); }
  messages() { return this.sent.map((entry) => JSON.parse(entry)); }
}

let root: Root;
let container: HTMLDivElement;
let sockets: FakeSocket[];
let stream: CliStream;

const lastSocket = () => sockets[sockets.length - 1]!;
const text = () => container.textContent ?? "";
const paneText = () => container.querySelector<HTMLElement>(".cli-pane")?.textContent ?? "";
const sidebarText = () => container.querySelector<HTMLElement>(".cli-list")?.textContent ?? "";
// Pending approval controls stay hidden until this link's attention snapshot
// and the matching session's request list have both arrived.
function pushApproval(request: ReturnType<typeof permissionRequest>) {
  const key = request.key;
  lastSocket().push({ type: "attention", needsYou: 1, unread: 0,
    sessions: [{ key, phase: "needs_you", rank: 10, since: request.createdAt, counted: true }] });
  lastSocket().push({ type: "requests", key, requests: [request] });
}
const transcript = () => container.querySelector<HTMLElement>("[data-testid=cli-transcript]")!;
const queueTray = () => container.querySelector<HTMLElement>("[data-testid=na-queue-tray]");
const button = (label: string, scope: ParentNode = container) =>
  [...scope.querySelectorAll("button")].find((entry) => entry.textContent?.trim() === label || entry.getAttribute("aria-label") === label) ?? null;

const advance = async (ms = 0) => {
  await act(async () => {
    await vi.advanceTimersByTimeAsync(ms);
  });
};

const click = (element: Element | null) => act(async () => {
  (element as HTMLElement).click();
  await Promise.resolve();
});

const typeText = (box: HTMLTextAreaElement, value: string) => act(async () => {
  Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value")!.set!.call(box, value);
  box.dispatchEvent(new Event("input", { bubbles: true }));
});

const queueEntry = (over: Partial<CliQueueEntry> = {}): CliQueueEntry => ({
  id: "q1", seq: 1, text: "重连前排队的追问", status: "pending", version: 1, createdAt: 1, updatedAt: 1, ...over,
});

const makeQueue = (sessionKey: CliSessionKey, entries: CliQueueEntry[] = []): CliQueue => ({
  workbenchId: "wb", sessionKey, paused: false, entries,
});

const projectedUser = (id: string, ts: number, seq: number, textValue: string, turnId: string): Extract<CliItem, { kind: "user" }> => ({
  ...userItem(id, ts, textValue),
  seq,
  turnId,
  turnInfo: { state: "ended", startedAt: ts, endedAt: ts + 10, hasDetails: false, revision: `rev-${id}` },
});

const projectedReply = (id: string, ts: number, seq: number, textValue: string, turnId: string): Extract<CliItem, { kind: "assistant" }> => ({
  ...assistantItem(id, ts, textValue),
  seq,
  turnId,
  replyPhase: "final",
});

async function mountWorkspace(selected?: string, openSession?: { key: CliSessionKey; nonce: number; fromNotification: boolean }) {
  if (selected) localStorage.setItem("nexbot.cliSelected", selected);
  await act(async () => {
    root.render(createElement(CliAgentsWorkspace, {
      openSession,
      sidebar: createElement("div", { "data-testid": "sidebar" }),
      dark: false,
      collapsed: false,
      onSwitchMode: () => {},
      stream,
    }));
  });
  await advance(0);
}

beforeEach(() => {
  vi.useFakeTimers();
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  vi.stubGlobal("ResizeObserver", class { observe() {} disconnect() {} unobserve() {} });
  HTMLElement.prototype.showPopover ??= function () {};
  HTMLElement.prototype.hidePopover ??= function () {};
  localStorage.clear();
  localStorage.setItem("nexagent.timeSort", "0");
  sessionStorage.clear();
  fixture.fetchModels.mockReset().mockResolvedValue({ models: [] });
  fixture.fetchStatsOverview.mockReset().mockResolvedValue({ configured: false, period: "today", calendar: [], devices: [], availableAgents: [], availableModels: [] });
  fixture.fetchStatsQuotas.mockReset().mockResolvedValue({ configured: false, devices: [] });
  for (const key of [
    "fetchSnapshot", "fetchItems", "fetchQueue", "compactSession", "fetchGit", "fetchBranches",
    "startSession", "continueSession", "sendMessage", "uploadAttachment", "stopSession",
    "resumeQueue", "editQueued", "withdrawQueued", "steerQueued", "branchSession",
    "renameWorkbenchSession", "archiveWorkbenchSession", "deleteWorkbenchSession",
    "interruptSession", "hideSession", "fetchNotes", "createNote", "updateNote", "deleteNote",
  ] as const) {
    fixture[key].mockReset();
  }
  fixture.materializeHandoff.mockReset();
  fixture.answerRequest.mockReset().mockResolvedValue({ outcome: "ok" });
  fixture.fetchNotes.mockResolvedValue([]);
  fixture.fetchItems.mockResolvedValue({ items: [], more: false });
  fixture.fetchTurnDetails.mockReset().mockResolvedValue({ items: [], more: false });
  fixture.fetchQueue.mockResolvedValue({ workbenchId: "wb", sessionKey: "", paused: false, entries: [] });
  fixture.fetchSummarySettings.mockReset().mockResolvedValue({ available: false });
  fixture.fetchSessionSummary.mockReset().mockResolvedValue({});
  fixture.fetchGit.mockRejectedValue(new Error("no git in this test"));
  fixture.fetchBranches.mockResolvedValue({ git: false, branches: [] });
  fixture.sendMessage.mockResolvedValue({});
  fixture.stopSession.mockResolvedValue({ outcome: "ok" });
  fixture.hideSession.mockResolvedValue({});
  fixture.setAutomationPause.mockReset().mockImplementation(async (paused: boolean) => ({ paused }));
  sockets = [];
  stream = new CliStream({
    url: "ws://test/stream",
    createSocket: () => {
      const next = new FakeSocket();
      sockets.push(next);
      return next;
    },
    random: () => 0,
  });
  container = document.createElement("div");
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  stream.stop();
  container.remove();
  vi.useRealTimers();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

describe("Core restart reconnect and catch-up", () => {
  it("preserves session, loaded history, draft and reading position while catching up transcript, queue, team runs and requests without auto-approving", async () => {
    const lead = session({ nativeId: "s1", title: "主控修复会话", state: "running" });
    const worker = session({ nativeId: "w1", engine: "codex", title: "协作子会话", state: "running" });
    const oldReq = permissionRequest({ key: lead.key, id: "req-before", summary: "重启前审批" });
    const newReq = permissionRequest({ key: lead.key, id: "req-after", summary: "重启后待审批" });
    const runV1: CliTeamRunView = {
      id: "run-1",
      leadKey: lead.key,
      title: "核心重启回归协作",
      status: "active",
      limit: 5,
      createdAt: 100,
      updatedAt: 200,
      workers: [{
        id: "wk-1",
        runId: "run-1",
        name: "codex-1",
        engine: "codex",
        sessionKey: worker.key,
        cwd: "D:\\work\\alpha",
        title: "补齐回归测试",
        permissions: "full",
        status: "running",
        createdAt: 100,
        updatedAt: 200,
      }],
    };
    const runV2: CliTeamRunView = {
      ...runV1,
      updatedAt: 500,
      workers: [{ ...runV1.workers[0]!, status: "reported", summary: "协作任务已汇报", updatedAt: 500 }],
    };

    const u1 = projectedUser("u1", 10, 100, "更早的历史提问", "turn-1");
    const u2 = projectedUser("u2", 20, 200, "重启前的提问", "turn-2");
    const a2 = projectedReply("a2", 25, 250, "重启前的回复", "turn-2");
    const u3 = projectedUser("u3", 30, 300, "断线期间新增追问", "turn-3");
    const a3 = projectedReply("a3", 35, 350, "断线期间补齐的新回复", "turn-3");

    fixture.fetchSnapshot.mockResolvedValue({
      devices: [device()],
      sessions: [lead, worker],
      requests: [oldReq],
      teams: [runV1],
    });
    fixture.fetchItems
      .mockResolvedValueOnce({ epoch: 1, view: "conversation", items: [u2, a2], more: true })
      .mockResolvedValueOnce({ epoch: 1, view: "conversation", items: [u1], more: false });
    fixture.fetchQueue
      .mockResolvedValueOnce(makeQueue(lead.key, [queueEntry()]))
      .mockResolvedValueOnce(makeQueue(lead.key, []));

    await mountWorkspace(lead.key);
    await act(async () => lastSocket().open());
    expect(paneText()).not.toContain("重启前审批");
    await act(async () => pushApproval(oldReq));
    await advance(0);

    // Load an earlier page, scroll up from bottom to read history, and type an unsent draft.
    await click(button("加载更早的记录"));
    await advance(0);
    expect(paneText()).toContain("更早的历史提问");
    expect(paneText()).toContain("重启前的回复");
    expect(paneText()).toContain("重启前审批");
    expect(queueTray()?.textContent).toContain("重连前排队的追问");

    const scroller = transcript();
    Object.defineProperty(scroller, "scrollHeight", { configurable: true, value: 1000 });
    Object.defineProperty(scroller, "clientHeight", { configurable: true, value: 400 });
    scroller.scrollTop = 260;
    await act(async () => { scroller.dispatchEvent(new Event("scroll")); });

    const composer = container.querySelector<HTMLTextAreaElement>("[data-testid=cli-composer] textarea")!;
    await typeText(composer, "重连后必须保留的草稿");
    expect(paneText()).not.toContain("已汇报");

    // Simulate Core restarting briefly: WS closes with 1001 and enters reconnecting.
    const firstSocket = lastSocket();
    await act(async () => firstSocket.drop(1001));
    expect(stream.status).toBe("reconnecting");
    expect(paneText()).toContain("更早的历史提问");
    expect(paneText()).toContain("重启前的回复");
    expect(composer.value).toBe("重连后必须保留的草稿");
    expect(scroller.scrollTop).toBe(260);
    expect(fixture.answerRequest).not.toHaveBeenCalled();

    // Advance backoff so the replacement socket opens and resubscribes automatically.
    await advance(RECONNECT_MIN_MS);
    expect(sockets).toHaveLength(2);
    const secondSocket = lastSocket();
    await act(async () => secondSocket.open());
    expect(secondSocket.messages()).toEqual(expect.arrayContaining([
      { type: "sub.list" },
      expect.objectContaining({ type: "sub.session", key: lead.key, sync: 2, view: "conversation" }),
    ]));

    // Core pushes post-restart directory, missed transcript turns, updated team run, and fresh pending request.
    // Core omits `queue` because the outbox drained to empty during the outage.
    const workerAfter = { ...worker, state: "idle" as const };
    await act(async () => {
      secondSocket.push({ type: "list", devices: [device()], sessions: [lead, workerAfter] });
      secondSocket.push({ type: "items", key: lead.key, epoch: 1, view: "conversation", reset: true, more: true, items: [u2, a2, u3, a3] });
      secondSocket.push({ type: "cli.team", runs: [runV2] });
      pushApproval(newReq);
    });
    await advance(1300);

    // Older page and missed turn are both present without duplicating u2.
    expect(paneText()).toContain("更早的历史提问");
    expect(paneText()).toContain("断线期间补齐的新回复");
    expect(paneText().split("重启前的提问").length - 1).toBe(1);
    // Updated collaboration worker progress from cli.team is reflected.
    expect(paneText()).toContain("已汇报");
    // Draft, scroll position, and session selection survived intact.
    expect(composer.value).toBe("重连后必须保留的草稿");
    expect(scroller.scrollTop).toBe(260);
    // Pending approval card reconciled to the live post-restart card; never auto-approved.
    expect(paneText()).toContain("重启后待审批");
    expect(paneText()).not.toContain("重启前审批");
    expect(sidebarText()).toContain("重启后待审批");
    expect(sidebarText()).not.toContain("重启前审批");
    expect(fixture.answerRequest).not.toHaveBeenCalled();
    // Drained outbox caught up via the reconnect HTTP fallback.
    expect(fixture.fetchQueue).toHaveBeenCalledTimes(2);
    expect(queueTray()).toBeNull();
  });

  it("discards stale pre-disconnect HTTP reads and falls back to HTTP catch-up when reconnect WS stalls or errors", async () => {
    const s1 = session({ nativeId: "s1", title: "会话一", state: "running" });
    let staleSnapshotSignal: AbortSignal | undefined;
    let resolveStaleSnapshot!: (value: unknown) => void;
    let resolveStaleItems!: (value: unknown) => void;

    const u1 = projectedUser("u1", 10, 100, "首轮问题", "turn-1");
    const a1 = projectedReply("a1", 20, 200, "首轮回答", "turn-1");
    const u2 = projectedUser("u2", 25, 250, "重连期间追问", "turn-2");
    const a2 = projectedReply("a2", 30, 300, "HTTP 兜底补齐的回复", "turn-2");

    fixture.fetchSnapshot
      .mockImplementationOnce((signal?: AbortSignal) => {
        staleSnapshotSignal = signal;
        return new Promise((resolve) => { resolveStaleSnapshot = resolve; });
      })
      .mockResolvedValue({ devices: [device()], sessions: [s1], requests: [], teams: [] });
    fixture.fetchItems
      .mockImplementationOnce(() => new Promise((resolve) => { resolveStaleItems = resolve; }))
      .mockResolvedValueOnce({ epoch: 1, view: "conversation", items: [u1, a1, u2, a2], more: false });

    await mountWorkspace(s1.key);
    await act(async () => {
      lastSocket().open();
      lastSocket().push({ type: "list", devices: [device()], sessions: [s1] });
    });
    await act(async () => {
      lastSocket().push({ type: "items", key: s1.key, epoch: 1, view: "conversation", reset: true, more: false, items: [u1, a1] });
    });
    expect(text()).toContain("首轮回答");
    expect(staleSnapshotSignal?.aborted).toBe(false);

    // Core drops while initial HTTP snapshot & items are still in flight.
    await act(async () => lastSocket().drop(1001));
    expect(staleSnapshotSignal?.aborted).toBe(true);

    // Late stale HTTP responses from before disconnect must not wipe or regress state.
    await act(async () => {
      resolveStaleSnapshot({ devices: [], sessions: [], requests: [], teams: [] });
      resolveStaleItems({ epoch: 1, view: "conversation", items: [], more: false });
      await Promise.resolve();
    });
    expect(text()).toContain("会话一");
    expect(text()).toContain("首轮回答");

    // Reconnect: Core sends `list` and an error for this session instead of `items`.
    await advance(RECONNECT_MIN_MS);
    await act(async () => {
      lastSocket().open();
      lastSocket().push({ type: "list", devices: [device()], sessions: [s1] });
      lastSocket().push({ type: "error", code: "device_offline", message: s1.key });
    });
    await advance(1300);

    // TranscriptView falls back to HTTP `fetchItems` and catches up the missed reply.
    expect(fixture.fetchItems).toHaveBeenCalledTimes(2);
    expect(text()).toContain("首轮回答");
    expect(text()).toContain("HTTP 兜底补齐的回复");
  });

  it("ignores suspicious empty WS lists, recovers after transient omission, and honors real deletion and 4401 auth failure", async () => {
    const s1 = session({ nativeId: "s1", title: "保留会话", state: "idle" });
    const s2 = session({ nativeId: "s2", title: "即将删除的会话", state: "idle" });
    const req1 = permissionRequest({ key: s1.key, id: "req-keep", summary: "保留中的待审批" });
    const u1 = projectedUser("u1", 10, 100, "初始提问", "turn-1");
    const a1 = projectedReply("a1", 20, 200, "初始回复", "turn-1");
    const u2 = projectedUser("u2", 25, 250, "恢复后追问", "turn-2");
    const a2 = projectedReply("a2", 30, 300, "恢复后补齐消息", "turn-2");

    fixture.fetchSnapshot
      .mockResolvedValueOnce({ devices: [device()], sessions: [s1, s2], requests: [req1], teams: [] })
      .mockResolvedValueOnce({ devices: [device()], sessions: [s1, s2], requests: [req1], teams: [] })
      .mockResolvedValueOnce({ devices: [device()], sessions: [], requests: [], teams: [], deletedKeys: [s1.key] });
    fixture.fetchItems
      .mockResolvedValueOnce({ epoch: 1, view: "conversation", items: [u1, a1], more: false })
      .mockResolvedValueOnce({ epoch: 1, view: "conversation", items: [u1, a1, u2, a2], more: false });

    await mountWorkspace(s1.key);
    await act(async () => lastSocket().open());
    await act(async () => pushApproval(req1));
    await advance(0);
    expect(text()).toContain("保留会话");
    expect(text()).toContain("初始回复");
    expect(text()).toContain("保留中的待审批");

    // 1. Suspicious empty WS `list` push must not clear sessions, transcript, or pending cards; it triggers HTTP verification.
    await act(async () => {
      lastSocket().push({ type: "list", devices: [], sessions: [] });
    });
    await advance(0);
    expect(fixture.fetchSnapshot).toHaveBeenCalledTimes(2);
    expect(text()).toContain("保留会话");
    expect(text()).toContain("初始回复");
    expect(text()).toContain("保留中的待审批");

    // 2. Transient omission in `list` followed by `list.delta` upsert recovers TranscriptView instead of permanently bricking it.
    await act(async () => {
      lastSocket().push({ type: "list", devices: [device()], sessions: [s2] });
      lastSocket().push({ type: "list.delta", upserts: [s1], removes: [] });
      lastSocket().push({ type: "requests", key: s1.key, requests: [req1] });
    });
    await advance(1300);
    expect(text()).toContain("恢复后补齐消息");
    expect(text()).toContain("保留中的待审批");

    // 3. Explicit real deletion via `list.delta` remove clears s2 immediately.
    await act(async () => {
      lastSocket().push({ type: "list.delta", upserts: [], removes: [s2.key] });
    });
    expect(text()).not.toContain("即将删除的会话");

    // 4. Authoritative HTTP snapshot confirming deletion (`sessions: [], deletedKeys: [s1.key]`) clears s1 and its open request.
    await act(async () => {
      lastSocket().push({ type: "list", devices: [], sessions: [] });
    });
    await advance(0);
    expect(fixture.fetchSnapshot).toHaveBeenCalledTimes(3);
    expect(text()).not.toContain("保留会话");
    expect(text()).not.toContain("保留中的待审批");

    // 5. 4401 Unauthorized closes permanently without reconnecting and dispatches suspected auth failure.
    const authChecks: Event[] = [];
    const onAuthCheck = (event: Event) => authChecks.push(event);
    window.addEventListener("nex-session-check", onAuthCheck);
    const socketsBefore4401 = sockets.length;
    await act(async () => lastSocket().drop(CLOSE_UNAUTHORIZED));
    expect(stream.status).toBe("closed");
    expect(authChecks).toHaveLength(1);
    await advance(60_000);
    expect(sockets).toHaveLength(socketsBefore4401);
    window.removeEventListener("nex-session-check", onAuthCheck);
  });

  it("evicts deletedKeys disk cache on reconnect without overwriting fresher WS pushes or issuing duplicate fetches", async () => {
    authorizeLocalCache({ coreId: "core-1", bootId: "boot-1", cursor: 1, privacyEpoch: 1 }, "session-1");
    try {
      const scope = localCacheScope();
      const kept = session({ nativeId: "s1", title: "初始标题", state: "idle" });
      const deleted = session({ nativeId: "gone", title: "离线删除的会话", state: "idle" });
      const keptFresh = session({ nativeId: "s1", title: "WS 最新标题", state: "running" });
      queueLocalCache(scope, `cli-tail:${deleted.key}`, { items: [userItem("u-del", 1, "已删记录")], marks: [""] });
      expect(await readLocalCache(scope, `cli-tail:${deleted.key}`, true)).toBeDefined();

      let resolveReconnectSnapshot!: (value: unknown) => void;
      fixture.fetchSnapshot
        .mockResolvedValueOnce({ devices: [device()], sessions: [kept, deleted], requests: [], teams: [] })
        .mockImplementationOnce(() => new Promise((resolve) => { resolveReconnectSnapshot = resolve; }));

      await mountWorkspace(kept.key);
      await act(async () => lastSocket().open());
      await advance(0);
      expect(fixture.fetchSnapshot).toHaveBeenCalledTimes(1);

      // Reconnect after Core restart: WS pushes list, workbench and cli.team BEFORE the single HTTP snapshot returns.
      await act(async () => lastSocket().drop(1001));
      await advance(RECONNECT_MIN_MS);
      await act(async () => {
        lastSocket().open();
        lastSocket().push({ type: "list", devices: [device()], sessions: [keptFresh] });
        lastSocket().push({ type: "workbench", sessions: [] });
        lastSocket().push({ type: "cli.team", runs: [] });
      });
      // Only one reconnect HTTP fetchSnapshot is triggered (no duplicate fetch).
      expect(fixture.fetchSnapshot).toHaveBeenCalledTimes(2);

      // HTTP snapshot returns slightly older title for kept session, plus deletedKeys for the offline-deleted session.
      await act(async () => {
        resolveReconnectSnapshot({
          devices: [device()],
          sessions: [kept],
          requests: [],
          teams: [],
          deletedKeys: [deleted.key],
        });
        await Promise.resolve();
      });
      await advance(1500);

      expect(fixture.fetchSnapshot).toHaveBeenCalledTimes(2);
      // Newer WS directory title is preserved, while deletedKeys evicted the deleted session's disk cache.
      expect(text()).toContain("WS 最新标题");
      expect(text()).not.toContain("初始标题");
      expect(await readLocalCache(scope, `cli-tail:${deleted.key}`, true)).toBeUndefined();
    } finally {
      clearLocalCache();
    }
  });

  it("immediately refreshes the visible session on notification, once per tap, preserving the draft", async () => {
    const row = session({ nativeId: "notice", title: "通知会话" });
    const user = projectedUser("u1", 10, 100, "问题", "turn-1");
    const reply = projectedReply("a1", 20, 200, "通知对应的回复", "turn-1");
    fixture.fetchSnapshot.mockResolvedValue({ devices: [device()], sessions: [row], requests: [], teams: [] });
    fixture.fetchItems
      .mockResolvedValueOnce({ epoch: 1, view: "conversation", items: [user], more: false })
      .mockResolvedValue({ epoch: 1, view: "conversation", items: [user, reply], more: false });
    await mountWorkspace(row.key);
    await act(async () => lastSocket().open());
    await advance(0);
    const area = () => container.querySelector<HTMLTextAreaElement>(".cli-composer textarea")!;
    await typeText(area(), "保留草稿");
    const tap = { key: row.key, nonce: 1, fromNotification: true };
    await mountWorkspace(row.key, tap);
    expect(text()).toContain("通知对应的回复");
    expect(area().value).toBe("保留草稿");
    await mountWorkspace(row.key, { ...tap });
    expect(fixture.fetchItems).toHaveBeenCalledTimes(2);
    await mountWorkspace(row.key, { ...tap, nonce: 2 });
    expect(fixture.fetchItems).toHaveBeenCalledTimes(3);
    await act(async () => lastSocket().drop(CLOSE_UNAUTHORIZED));
    await mountWorkspace(row.key, { ...tap, nonce: 3 });
    expect(fixture.fetchItems).toHaveBeenCalledTimes(3);
  });

  it("cancels TranscriptView fallback timers and discards in-flight HTTP reads on 4401 unauthorized", async () => {
    const s1 = session({ nativeId: "s1", title: "鉴权测试会话", state: "running" });
    const u1 = projectedUser("u1", 10, 100, "初始问题", "turn-1");
    const a1 = projectedReply("a1", 20, 200, "初始答复", "turn-1");
    const uStale = projectedUser("u-stale", 30, 300, "过期读提问", "turn-2");
    const aStale = projectedReply("a-stale", 35, 350, "4401 后不应写回的内容", "turn-2");

    let resolveInFlightItems!: (value: unknown) => void;
    fixture.fetchSnapshot.mockResolvedValue({ devices: [device()], sessions: [s1], requests: [], teams: [] });
    fixture.fetchItems
      .mockResolvedValueOnce({ epoch: 1, view: "conversation", items: [u1, a1], more: false })
      .mockImplementationOnce(() => new Promise((resolve) => { resolveInFlightItems = resolve; }));

    await mountWorkspace(s1.key);
    await act(async () => lastSocket().open());
    await advance(0);
    expect(text()).toContain("初始答复");

    // Reconnect starts an in-flight HTTP catch-up read; 4401 arrives while it is pending.
    await act(async () => lastSocket().drop(1001));
    await advance(RECONNECT_MIN_MS);
    await act(async () => lastSocket().open());
    await advance(1250);
    expect(fixture.fetchItems).toHaveBeenCalledTimes(2);

    await act(async () => lastSocket().drop(CLOSE_UNAUTHORIZED));
    await act(async () => {
      resolveInFlightItems({ epoch: 1, view: "conversation", items: [u1, a1, uStale, aStale], more: false });
      await Promise.resolve();
    });
    await advance(5000);

    // Pre-4401 in-flight response was discarded and no further fallback fetch fired after 4401.
    expect(text()).not.toContain("4401 后不应写回的内容");
    expect(fixture.fetchItems).toHaveBeenCalledTimes(2);
  });
});
