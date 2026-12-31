// @vitest-environment happy-dom
// Regression coverage for Windows desktop client warm-up (active: false -> true),
// slotted compact rail toggling, session switching, refresh, and SessionPane hook stability
// (guards against React Error #310 / #300 from conditional hook invocation).
import { act, Suspense } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { CliSessionKey } from "../../../shared/cli-agents";
import { assistantItem, device, permissionRequest, session, userItem } from "./fixtures";
import { CliStream, type SocketLike } from "./stream";
import type { CliTeamRunView } from "./team";

const winBridge = vi.hoisted(() => {
  const openFloat = vi.fn(async (_key?: string) => {});
  const bridge = {
    mode: "client" as const,
    platform: "win32" as const,
    openFloat,
    deviceState: vi.fn(async () => ({ available: true, deviceId: "dev1" })),
  };
  if (typeof window !== "undefined") {
    (window as unknown as { nex?: typeof bridge }).nex = bridge;
  }
  return { bridge, openFloat };
});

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
vi.mock("../AgentDesktop", () => ({ RichText: ({ value }: { value: string }) => <p>{value}</p> }));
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

import { ErrorBoundary } from "../ErrorBoundary";
import { desktop } from "../api";
import { CliAgentsWorkspace, type CliSidebarSlot } from "./CliAgentsWorkspace";
import { SessionPane } from "./SessionPane";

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
}

let root: Root;
let container: HTMLDivElement;
let socket: FakeSocket;
let stream: CliStream;

const flush = () => act(async () => { await new Promise((resolve) => setTimeout(resolve, 0)); });
const click = (element: Element | null) => act(async () => { (element as HTMLElement).click(); });

function renderSidebar(slot: CliSidebarSlot) {
  return (
    <aside className="test-win-sidebar">
      <div className="test-full-list">{slot.list}</div>
      <div className="test-compact-list">{slot.compactList}</div>
    </aside>
  );
}

beforeEach(() => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  vi.stubGlobal("ResizeObserver", class { observe() {} disconnect() {} unobserve() {} });
  HTMLElement.prototype.showPopover ??= function () {};
  HTMLElement.prototype.hidePopover ??= function () {};
  localStorage.clear();
  localStorage.setItem("nexagent.timeSort", "0");
  sessionStorage.clear();
  winBridge.openFloat.mockClear();
  fixture.fetchModels.mockReset().mockResolvedValue({ models: [] });
  fixture.fetchStatsOverview.mockReset().mockResolvedValue({ configured: false, period: "today", calendar: [], devices: [], availableAgents: [], availableModels: [] });
  fixture.fetchStatsQuotas.mockReset().mockResolvedValue({ configured: false, devices: [] });
  fixture.fetchTeams.mockReset().mockResolvedValue([]);
  fixture.fetchItems.mockReset().mockResolvedValue({ items: [], more: false });
  fixture.fetchTurnDetails.mockReset().mockResolvedValue({ items: [], more: false });
  fixture.fetchQueue.mockReset().mockResolvedValue({ workbenchId: "wb", sessionKey: "", paused: false, entries: [] });
  fixture.fetchSummarySettings.mockReset().mockResolvedValue({ available: false });
  fixture.fetchSessionSummary.mockReset().mockResolvedValue({});
  fixture.fetchGit.mockReset().mockRejectedValue(new Error("no git"));
  fixture.fetchNotes.mockReset().mockResolvedValue([]);
  fixture.answerRequest.mockReset().mockResolvedValue({ outcome: "ok" });
  fixture.sendMessage.mockReset().mockResolvedValue({});
  fixture.fetchSnapshot.mockReset();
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

describe("Windows desktop CliAgentsWorkspace & SessionPane hook stability", () => {
  it("runs under the Windows client bridge and activates cleanly after inactive background warm-up without React Error #310/#300", async () => {
    expect(desktop?.platform).toBe("win32");
    expect(desktop?.mode).toBe("client");

    const s1 = session({ nativeId: "s1", title: "修复登录", lastActivityAt: 2_000 });
    const s2 = session({ nativeId: "s2", engine: "codex", title: "排查钩子", state: "running", lastActivityAt: 3_000 });
    const dev = device();
    fixture.fetchSnapshot.mockResolvedValue({ devices: [dev], sessions: [s1, s2], teams: [] });
    fixture.fetchItems.mockImplementation(async (key: CliSessionKey) => ({
      items: [userItem(`u-${key}`, 1, `问 ${key}`), assistantItem(`a-${key}`, 2, `答 ${key}`)],
      more: false,
    }));
    localStorage.setItem("nexbot.cliSelected", s1.key);

    const renderWorkspace = (active: boolean, collapsed = false) => act(async () => {
      root.render(
        <ErrorBoundary>
          <div className="nex-app-body">
            <Suspense fallback={null}>
              <CliAgentsWorkspace
                active={active}
                keepAlive
                prefetch
                sidebar={renderSidebar}
                sidebarList
                dark={false}
                collapsed={collapsed}
                stream={stream}
              />
            </Suspense>
          </div>
        </ErrorBoundary>,
      );
    });

    // 1. Desktop background warm-up mounts CliAgentsWorkspace with active=false first (AgentDesktop 1500ms timer).
    await renderWorkspace(false, false);
    await flush();
    expect(container.querySelector(".cli-app")).toBeNull();
    expect(container.textContent).not.toContain("NexBot 界面出错了");

    // Stream updates while hidden must not render or corrupt hook state.
    await act(async () => {
      socket.open();
      socket.push({ type: "list", devices: [dev], sessions: [s1, s2] });
      socket.push({ type: "list.delta", upserts: [{ ...s1, title: "后台更新后的标题" }], removes: [] });
    });
    expect(container.querySelector(".cli-app")).toBeNull();

    // 2. Switching to NexAgent flips active: false -> true (previously threw Minified React error #310 on useMemo).
    await renderWorkspace(true, false);
    await flush();
    expect(container.textContent).not.toContain("NexBot 界面出错了");
    expect(container.querySelector(".na-stage")?.getAttribute("data-shell")).toBe("1");
    expect(container.querySelector(".cli-pane-title")?.textContent).toContain("后台更新后的标题");
    expect(container.textContent).toContain(`答 ${s1.key}`);

    // Windows floating window entry is exposed in SessionPane header.
    const floatBtn = container.querySelector<HTMLButtonElement>('button[aria-label="在悬浮窗中打开"]');
    expect(floatBtn).not.toBeNull();
    await click(floatBtn);
    expect(winBridge.openFloat).toHaveBeenCalledWith(s1.key);

    // 3. Toggling collapsed narrow icon rail, switching sessions from compactList & list, and refreshing snapshot.
    await renderWorkspace(true, true);
    const railButtons = [...container.querySelectorAll<HTMLButtonElement>(".test-compact-list .rail-session-btn")];
    expect(railButtons.map((btn) => btn.getAttribute("aria-label"))).toEqual(["排查钩子", "后台更新后的标题"]);

    await click(railButtons[0]!);
    await flush();
    expect(container.textContent).not.toContain("NexBot 界面出错了");
    expect(container.querySelector(".cli-pane-title")?.textContent).toContain("排查钩子");
    expect(container.textContent).toContain(`答 ${s2.key}`);

    // Live refresh (list push + delta) while switched session is active.
    await act(async () => {
      socket.push({ type: "list", devices: [dev], sessions: [{ ...s1, title: "刷新后会话一" }, { ...s2, title: "刷新后会话二" }] });
    });
    await flush();
    expect(container.textContent).not.toContain("NexBot 界面出错了");
    expect(container.querySelector(".cli-pane-title")?.textContent).toContain("刷新后会话二");

    // 4. Switching back to expanded sidebar and toggling active: true -> false -> true (guards #300 and #310 both ways).
    await renderWorkspace(true, false);
    await click(container.querySelector(`.test-full-list [data-session-key="${s1.key}"] .cli-row-main`));
    await flush();
    expect(container.querySelector(".cli-pane-title")?.textContent).toContain("刷新后会话一");

    await renderWorkspace(false, false);
    expect(container.querySelector(".cli-app")).toBeNull();
    expect(container.textContent).not.toContain("NexBot 界面出错了");

    await renderWorkspace(true, true);
    await flush();
    expect(container.textContent).not.toContain("NexBot 界面出错了");
    expect(container.querySelector(".cli-pane-title")?.textContent).toContain("刷新后会话一");
  });

  it("handles Windows side-pane collapse/restore and active transitions without hook errors", async () => {
    const main = session({ nativeId: "main1", title: "主会话" });
    const side = session({ nativeId: "side1", title: "侧聊会话" });
    const dev = device();
    fixture.fetchSnapshot.mockResolvedValue({
      devices: [dev],
      sessions: [main, side],
      workbench: [
        { id: "wb-main", sessionKey: main.key, parentId: null, kind: "main", title: "主会话", archived: false, version: 1, createdAt: 1, updatedAt: 1 },
        { id: "wb-side", sessionKey: side.key, parentId: "wb-main", kind: "side", title: "侧边问题", archived: false, version: 1, createdAt: 2, updatedAt: 2 },
      ],
      teams: [],
    });
    localStorage.setItem("nexbot.cliSelected", main.key);

    const renderWorkspace = (active: boolean) => act(async () => {
      root.render(
        <ErrorBoundary>
          <CliAgentsWorkspace
            active={active}
            keepAlive
            sidebar={renderSidebar}
            sidebarList
            dark={false}
            collapsed={false}
            stream={stream}
          />
        </ErrorBoundary>,
      );
    });

    await renderWorkspace(false);
    await flush();
    await renderWorkspace(true);
    await flush();
    expect(container.textContent).not.toContain("NexBot 界面出错了");

    const openSideBtn = container.querySelector<HTMLButtonElement>('button[aria-label="侧边会话 1"]');
    expect(openSideBtn).not.toBeNull();
    await click(openSideBtn);
    await flush();
    expect(container.querySelector(".na-side .cli-pane")).not.toBeNull();

    // Windows chrome uses "收起侧边栏" -> remembers collapsedTabId -> exposes "展开侧边栏" in SessionPane.
    const hideSideBtn = container.querySelector<HTMLButtonElement>('button[aria-label="收起侧边栏"]');
    expect(hideSideBtn).not.toBeNull();
    await click(hideSideBtn);
    expect(container.querySelector(".na-side")).toBeNull();

    const restoreBtn = container.querySelector<HTMLButtonElement>('button[aria-label="展开侧边栏"]');
    expect(restoreBtn).not.toBeNull();
    await click(restoreBtn);
    expect(container.querySelector(".na-side .cli-pane")).not.toBeNull();

    await renderWorkspace(false);
    await renderWorkspace(true);
    expect(container.textContent).not.toContain("NexBot 界面出错了");
    expect(container.querySelector(".na-side .cli-pane")).not.toBeNull();
  });

  it("keeps SessionPane hook order invariant across prop, terminal, team, request, and key transitions", async () => {
    const dev = device();
    const s1 = session({ nativeId: "sp1", title: "会话一", state: "idle" });
    const s2 = session({ nativeId: "sp2", title: "会话二", state: "running", terminal: undefined });
    const teamRun: CliTeamRunView = {
      id: "run-1",
      leadKey: s1.key,
      title: "协作任务",
      status: "active",
      limit: 3,
      createdAt: 1_000,
      updatedAt: 2_000,
      workers: [
        {
          id: "worker-1",
          runId: "run-1",
          name: "w1",
          title: "工人一号",
          role: "实现",
          engine: "claude",
          cwd: "D:\\work\\alpha",
          permissions: "full",
          status: "running",
          sessionKey: "dev1:claude:w1",
          createdAt: 1_000,
          updatedAt: 2_000,
        },
      ],
    };
    const pendingReq = { view: permissionRequest({ key: s1.key }), closed: false };

    const renderPane = (props: Parameters<typeof SessionPane>[0]) => act(async () => {
      root.render(
        <ErrorBoundary>
          <SessionPane {...props} />
        </ErrorBoundary>,
      );
    });

    await renderPane({
      session: s1,
      device: dev,
      stream,
      onKeyChange: () => {},
      onBack: () => {},
      compact: false,
      terminal: { connected: true, dark: false, visible: true },
      teamRuns: undefined,
      requests: [],
      onAnswer: async () => {},
      onOpenFloat: () => {},
      onSideOpen: async () => {},
      onBranchReply: async () => {},
    });
    await flush();
    expect(container.textContent).not.toContain("NexBot 界面出错了");

    // Flip every conditional branch (compact, terminal, teamRuns, workerBinding, requests, startFailure, callbacks, key promotion).
    await renderPane({
      session: s2,
      device: dev,
      stream,
      onKeyChange: () => {},
      onBack: () => {},
      compact: true,
      terminal: undefined,
      teamRuns: [teamRun],
      workerBinding: { run: teamRun, worker: teamRun.workers[0]!, isActiveRun: true, inPrimaryGroup: true },
      leadTitle: "主会话",
      requests: [pendingReq],
      startFailure: { error: "启动失败", onRetry: () => {}, onDismiss: () => {} },
      onAnswer: async () => {},
    });
    await flush();
    expect(container.textContent).not.toContain("NexBot 界面出错了");
    expect(container.textContent).toContain("启动失败");

    // Flip back to full non-compact pane with live team run and terminal.
    await renderPane({
      session: s1,
      device: dev,
      stream,
      onKeyChange: () => {},
      onBack: () => {},
      compact: false,
      terminal: { connected: true, dark: true, visible: true },
      teamRuns: [teamRun],
      requests: [],
      onAnswer: async () => {},
      onOpenFloat: () => {},
    });
    await flush();
    expect(container.textContent).not.toContain("NexBot 界面出错了");
    expect(container.querySelector(".na-team-trigger")).not.toBeNull();
  });
});
