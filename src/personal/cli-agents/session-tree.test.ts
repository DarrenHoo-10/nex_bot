// @vitest-environment happy-dom
// The project tree in the session list: grouping by normalized project, fork nesting,
// the earlier-history fold, search through the fold and row menu actions.
import { act, createElement } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { CliSessionKey } from "../../../shared/cli-agents";
import * as clipboard from "../../lib/copy-text";
import { device, session } from "./fixtures";
import { groupSessions, indexSessionTree } from "./session-model";
import { indexTeams, isRunLive, type CliTeamRunView, type TeamIndex } from "./team";
import type { AttentionSnapshot, CliAttentionView } from "./attention";
import { SessionList, type WorkbenchActions, type WorkbenchMeta } from "./SessionList";
import { SessionPeek } from "./SessionPeek";
import { projectTeamRunsForPane, sameAttentionView } from "./CliAgentsWorkspace";

const searchSessions = vi.hoisted(() => vi.fn(async (_query: string, _signal?: AbortSignal): Promise<{ key: CliSessionKey; snippet: string }[]> => []));
const reorderSessions = vi.hoisted(() => vi.fn(async (_orders: readonly { key: CliSessionKey; sortOrder: number | null }[]) => ({ ok: true, count: _orders.length })));
const fetchItems = vi.hoisted(() => vi.fn(async () => ({ items: [], more: false })));
vi.mock("./api", async (original) => ({ ...(await original<typeof import("./api")>()), searchSessions, reorderSessions, fetchItems }));

const DAY = 86_400_000;
const now = Date.now();
const recent = (minutes: number) => now - minutes * 60_000;
const old = (days: number) => now - days * DAY;

const forked = (forkOf: string, overrides: Parameters<typeof session>[0] = {}) => session({ ...overrides, forkOf });

let root: Root;
let container: HTMLDivElement;
const onSelect = vi.fn();
const onNew = vi.fn();
const actions: WorkbenchActions = { fork: vi.fn(), rename: vi.fn(), archive: vi.fn(), remove: vi.fn() };

type Row = ReturnType<typeof session>;
async function mount(sessions: Row[], options: {
  selectedKey?: CliSessionKey;
  workbench?: Map<CliSessionKey, WorkbenchMeta>;
  teams?: TeamIndex;
  attention?: AttentionSnapshot;
  pending?: ReadonlyMap<string, number>;
  device?: ReturnType<typeof device>;
  onHideProjectSessions?: (deviceId: string, sessions: readonly Row[], hidden: boolean) => Promise<void>;
  onVisibleOrder?: (keys: CliSessionKey[]) => void;
} = {}) {
  await act(async () => {
    root.render(createElement(SessionList, {
      groups: groupSessions([options.device ?? device()], sessions, true),
      selectedKey: options.selectedKey ?? null,
      workbench: options.workbench,
      teams: options.teams,
      attention: options.attention,
      pending: options.pending,
      onWorkbenchAction: actions,
      onSelect,
      onNew,
      onHideProjectSessions: options.onHideProjectSessions,
      onVisibleOrder: options.onVisibleOrder,
      reloadSessions: async () => {},
    }));
  });
}

const click = (element: Element | null) => act(async () => { (element as HTMLElement).click(); });
async function expandChildren(scope: ParentNode = container) {
  const toggle = scope.querySelector<HTMLButtonElement>('button.na-child-count[aria-expanded="false"]');
  expect(toggle).not.toBeNull();
  await click(toggle);
  expect(toggle?.getAttribute("aria-expanded")).toBe("true");
}
const folders = () => [...container.querySelectorAll(".na-folder strong")].map((entry) => entry.textContent);
/** titles in the project tree (the pinned 进行中 rows repeat live sessions) */
const titles = (scope: ParentNode = container) => [...scope.querySelectorAll(".cli-row-title")].filter((entry) => !entry.closest(".na-active")).map((entry) => entry.textContent);
const older = () => container.querySelector<HTMLButtonElement>(".na-older");
const project = (label: string) => [...container.querySelectorAll(".na-project")].find((entry) => entry.querySelector(".na-folder strong")?.textContent === label)!;
async function search(value: string) {
  if (!container.querySelector('input[aria-label="搜索会话"]')) await click(container.querySelector('[aria-label="搜索会话"]'));
  const input = container.querySelector<HTMLInputElement>('input[aria-label="搜索会话"]')!;
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(input, value);
    input.dispatchEvent(new Event("input", { bubbles: true }));
  });
}
async function openMenu(title: string) {
  await click(container.querySelector(`[aria-label="${title}的操作"]`));
  return [...document.body.querySelectorAll<HTMLButtonElement>('[role="menu"] button[role="menuitem"]')];
}

beforeEach(() => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  onSelect.mockReset();
  onNew.mockReset();
  searchSessions.mockReset();
  searchSessions.mockResolvedValue([]);
  localStorage.clear();
  localStorage.setItem("nexagent.timeSort", "0");
  container = document.createElement("div");
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  vi.restoreAllMocks();
  document.getSelection()?.removeAllRanges();
  container.remove();
  document.body.querySelectorAll('[role="menu"], .modal-backdrop').forEach((entry) => entry.remove());
  vi.unstubAllGlobals();
});

describe("copy session ID", () => {
  const a = session({ nativeId: "alpha", title: "甲", lastActivityAt: recent(1) });
  const b = session({ nativeId: "  native:beta/0123456789-0123456789-0123456789  ", title: "乙", lastActivityAt: recent(2) });
  const copyItem = () => [...document.body.querySelectorAll<HTMLButtonElement>('[role="menuitem"]')].find(item => item.textContent === "复制会话 ID")!;
  const communicationItem = () => [...document.body.querySelectorAll<HTMLButtonElement>('[role="menuitem"]')].find(item => item.textContent === "复制通信 ID");

  it("copies the row's logical communication ID or full session key while keeping native copy separate", async () => {
    const copy = vi.spyOn(clipboard, "copyText").mockResolvedValue("copied");
    const other = session({ nativeId: "beta", title: "乙", lastActivityAt: recent(2) });
    await mount([a, other], { selectedKey: a.key, workbench: new Map([[other.key, { title: other.title, id: "wb-beta" }]]) });
    await openMenu("乙");
    await click(communicationItem()!);
    expect(document.body.querySelector('[role="status"]')?.textContent).toBe("已复制通信 ID");
    await openMenu("乙");
    await click(copyItem());
    await openMenu("甲");
    await click(communicationItem()!);
    expect(copy.mock.calls).toEqual([["wb-beta"], [other.nativeId], [a.key]]);
    expect(onSelect).not.toHaveBeenCalled();
  });

  it("removes communication copy when a pending workbench snapshot identifies a child", async () => {
    const child = session({ nativeId: "child", title: "分支", lastActivityAt: recent(2) });
    await mount([a, child]);
    await openMenu("分支");
    expect(communicationItem()).toBeDefined();
    await mount([a, child], { workbench: new Map<CliSessionKey, WorkbenchMeta>([[child.key, { title: child.title, parentId: "wb-alpha", parent: a.key, kind: "fork" }]]) });
    expect(communicationItem()).toBeUndefined();
  });

  it("keeps native copy alone on forks, workers and unmanaged sessions, and hides side chats", async () => {
    const fork = forked(a.nativeId, { title: "分支", nativeId: "fork", lastActivityAt: recent(2) });
    const worker = session({ title: "工人", nativeId: "worker", lastActivityAt: recent(3) });
    const external = session({ title: "外部", nativeId: "external", liveIn: "desktop", lastActivityAt: recent(4) });
    const side = session({ title: "侧聊", nativeId: "side", sideOf: a.nativeId, lastActivityAt: recent(5) });
    await mount([a, fork, worker, external, side], { workbench: new Map<CliSessionKey, WorkbenchMeta>([[worker.key, { title: worker.title, parent: a.key, kind: "worker" }]]) });
    await expandChildren();
    expect(titles()).not.toContain("侧聊");
    for (const row of [fork, worker, external]) {
      await openMenu(row.title);
      expect(copyItem()).toBeDefined();
      expect(communicationItem()).toBeUndefined();
    }
  });

  it("offers a managed background session until it has a pending handoff or Bot dispatch", async () => {
    const row = session({ engine: "pi", liveIn: "background", sendVia: "rpc", title: "后台", lastActivityAt: recent(1) });
    await mount([row]);
    await openMenu(row.title);
    expect(communicationItem()).toBeDefined();
    await mount([row], { workbench: new Map([[row.key, { title: row.title, hasPendingHandoff: true }]]) });
    expect(communicationItem()).toBeUndefined();
    const dispatch = { id: "job", botId: "bot", title: "整理", status: "running" as const, reworkCount: 0, doneWhen: [] };
    const view: CliAttentionView = { key: row.key, phase: "dispatched", rank: 31, counted: false, since: now, dispatch };
    await mount([row], { attention: { byKey: new Map([[row.key, view]]), needsYou: 0, unread: 0 } });
    expect(copyItem()).toBeDefined();
    expect(communicationItem()).toBeUndefined();
  });

  it("copies the context row verbatim without selecting it or opening a dialog, then clears the notice", async () => {
    const write = vi.spyOn(navigator.clipboard, "writeText").mockResolvedValue();
    await mount([a, b], { selectedKey: a.key });
    const row = container.querySelector(`[data-session-key="${b.key}"]`)!;
    await act(async () => { row.dispatchEvent(new MouseEvent("contextmenu", { bubbles: true })); });
    vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"] });
    try {
      await click(copyItem());
      expect(write).toHaveBeenCalledExactlyOnceWith(b.nativeId);
      expect(onSelect).not.toHaveBeenCalled();
      expect(document.body.querySelector('[role="menu"], [role="dialog"]')).toBeNull();
      expect(document.activeElement).toBe(row.querySelector(".na-more"));
      expect(document.body.querySelector('[role="status"]')?.textContent).toBe("已复制会话 ID");
      await act(async () => { vi.advanceTimersByTime(clipboard.COPY_FEEDBACK_MS); });
      expect(document.body.textContent).not.toContain("已复制会话 ID");
    } finally { vi.useRealTimers(); }
  });

  it("ignores late success after switching sessions, then reports the new row's failed copy", async () => {
    let finish!: (result: clipboard.CopyResult) => void;
    const copy = vi.spyOn(clipboard, "copyText").mockReturnValueOnce(new Promise(resolve => { finish = resolve; })).mockResolvedValueOnce("failed");
    await mount([a, b], { selectedKey: a.key });
    await openMenu("甲");
    await click(copyItem());
    await mount([a, b], { selectedKey: b.key });
    await act(async () => { finish("copied"); });
    expect(document.body.textContent).not.toContain("已复制会话 ID");
    await openMenu("乙");
    await click(copyItem());
    expect(copy.mock.calls).toEqual([[a.nativeId], [b.nativeId]]);
    expect(document.body.querySelector('[role="alert"]')?.textContent).toBe("复制会话 ID 失败");
    expect(document.body.querySelector('[role="dialog"]')).toBeNull();
  });

  it("keeps another menu usable while an old clipboard write is pending or rejects", async () => {
    let fail!: () => void;
    vi.spyOn(clipboard, "copyText").mockReturnValueOnce(new Promise((_, reject) => { fail = reject; }));
    await mount([a, b]);
    await openMenu("甲");
    await click(copyItem());
    const items = await openMenu("乙");
    expect(copyItem().disabled).toBe(true);
    expect(items.find(item => item.textContent === "重命名")?.disabled).toBe(false);
    await act(async () => { fail(); });
    expect(copyItem().disabled).toBe(false);
    expect(document.body.querySelector('[role="alert"]')).toBeNull();
  });

  it("rejects a stale menu when its target is archived before the click", async () => {
    const copy = vi.spyOn(clipboard, "copyText");
    await mount([a, b], { selectedKey: a.key });
    await openMenu("乙");
    await mount([a, { ...b, archived: true }], { selectedKey: a.key });
    await click(copyItem());
    expect(copy).not.toHaveBeenCalled();
    expect(document.body.querySelector('[role="alert"]')?.textContent).toBe("会话 ID 不可用");
  });

  it.each(["", "   ", "launch-pending"])("does not write an unavailable ID %j", async nativeId => {
    const copy = vi.spyOn(clipboard, "copyText");
    await mount([session({ nativeId, title: "临时会话" })]);
    await openMenu("临时会话");
    expect(communicationItem()).toBeUndefined();
    await click(copyItem());
    expect(copy).not.toHaveBeenCalled();
    expect(document.body.querySelector('[role="alert"]')?.textContent).toBe("会话 ID 不可用");
  });
});

describe("directory text selection", () => {
  it("clears a title selection on an outside tap without blocking the tapped row", async () => {
    const first = session({ nativeId: "first", title: "第一条会话", state: "running", lastActivityAt: recent(1) });
    const next = session({ nativeId: "next", title: "下一条会话", lastActivityAt: recent(2) });
    await mount([first, next]);
    const title = container.querySelector('[title="第一条会话"] .cli-row-title')!;
    const otherRow = container.querySelector('[title="下一条会话"]')!;
    const selection = document.getSelection()!;
    selection.selectAllChildren(title);
    const rect = new DOMRect(10, 10, 40, 20);
    vi.spyOn(selection.getRangeAt(0), "getClientRects").mockReturnValue(Object.assign([rect], { item: (index: number) => index === 0 ? rect : null }));
    const tap = (target: Element, clientX: number) => target.dispatchEvent(new PointerEvent("pointerdown", {
      bubbles: true, cancelable: true, pointerType: "touch", clientX, clientY: 15,
    }));

    await act(async () => {
      tap(title, 15);
      expect(selection.toString()).toBe("第一条会话");
      expect(tap(otherRow, 60)).toBe(true);
      expect(selection.rangeCount).toBe(0);
    });
    await click(otherRow);
    expect(onSelect).toHaveBeenCalledWith(next.key);
  });

  it("does not clear text selected outside the directory", async () => {
    await mount([session({ title: "第一条会话" })]);
    const message = document.createElement("p");
    message.textContent = "会话正文";
    container.append(message);
    const selection = document.getSelection()!;
    selection.selectAllChildren(message);

    await act(async () => {
      container.querySelector(".cli-row-title")!.dispatchEvent(new PointerEvent("pointerdown", { bubbles: true }));
    });
    expect(selection.toString()).toBe("会话正文");
  });
});

describe("project grouping", () => {
  it("folds worktrees, long-path prefixes and scratch chats into one project each", async () => {
    await mount([
      session({ nativeId: "m", title: "主线", cwd: String.raw`D:\ProgrammingProjects\nex_bot`, lastActivityAt: recent(5) }),
      session({ nativeId: "w1", title: "工作树一", cwd: String.raw`D:\ProgrammingProjects\nex_bot\.claude\worktrees\gallant-gagarin-443e9a`, lastActivityAt: recent(6) }),
      session({ nativeId: "w2", title: "工作树二", cwd: String.raw`D:\ProgrammingProjects\nex_bot\.claude\worktrees\zen-kilby-6e0402`, lastActivityAt: recent(7) }),
      session({ nativeId: "s1", title: "行情", cwd: String.raw`\\?\D:\ProgrammingProjects\nex_stock`, lastActivityAt: recent(20) }),
      session({ nativeId: "s2", title: "选股", cwd: String.raw`D:\ProgrammingProjects\nex_stock`, lastActivityAt: recent(21) }),
      session({ nativeId: "c1", engine: "codex", title: "随手问一", cwd: String.raw`C:\Users\Administrator\Documents\Codex\2026-11-18\new-chat`, lastActivityAt: recent(1) }),
      session({ nativeId: "c2", engine: "codex", title: "随手问二", cwd: String.raw`C:\Users\Administrator\Documents\Codex\2026-11-18\new-chat-2`, lastActivityAt: recent(2) }),
      session({ nativeId: "c3", engine: "codex", title: "随手问三", cwd: String.raw`\\?\C:\Users\Administrator\Documents\Codex\2026-11-17\new-chat`, lastActivityAt: recent(3) }),
      session({ nativeId: "a1", engine: "agy", title: "Casual Greeting", cwd: "", lastActivityAt: recent(4) }),
      session({ nativeId: "z1", engine: "zcode", title: "添加节点", cwd: String.raw`C:\Users\Administrator\.zcode\workspace\1794703687702-7d578be1-ce0d-474e-8389-aea8934f52f1`, lastActivityAt: recent(4.5) }),
    ]);
    // real projects by latest activity, the scratch group last even though it is the newest
    expect(folders()).toEqual(["nex_bot", "nex_stock", "未关联项目"]);
    expect(titles(project("nex_bot"))).toEqual(["主线", "工作树一", "工作树二"]);
    expect(titles(project("nex_stock"))).toEqual(["行情", "选股"]);
    expect(titles(project("未关联项目"))).toEqual(["随手问一", "随手问二", "随手问三", "Casual Greeting", "添加节点"]);
    expect(project("未关联项目").querySelector(".na-folder-new")).toBeNull();
    expect(project("nex_bot").querySelector(".na-folder strong")?.getAttribute("title")).toBe(String.raw`D:\ProgrammingProjects\nex_bot`);
    expect(project("nex_stock").querySelector(".na-folder strong")?.getAttribute("title")).toBe(String.raw`D:\ProgrammingProjects\nex_stock`);
    expect(project("nex_bot").querySelector(".na-project-more")).not.toBeNull();
  });

  it("finds a project by its name or a session by its title", async () => {
    await mount([
      session({ nativeId: "a", title: "修复登录", cwd: String.raw`D:\work\alpha`, lastActivityAt: recent(1) }),
      session({ nativeId: "b", title: "写测试", cwd: String.raw`D:\work\beta`, lastActivityAt: recent(2) }),
    ]);
    await search("beta");
    expect(folders()).toEqual(["beta"]);
    await search("登录");
    expect(folders()).toEqual(["alpha"]);
  });
});

describe("fork nesting", () => {
  it("nests a fork under the session it came from, newest first within a level", async () => {
    await mount([
      session({ nativeId: "a", title: "根", lastActivityAt: recent(30) }),
      forked("a", { nativeId: "b", title: "分支旧", lastActivityAt: recent(20) }),
      forked("a", { nativeId: "c", title: "分支新", lastActivityAt: recent(10) }),
      forked("c", { nativeId: "d", title: "孙分支", lastActivityAt: recent(5) }),
    ]);
    const tops = [...project("alpha").querySelectorAll(":scope > .na-branch > .na-node")];
    expect(tops).toHaveLength(1);
    expect(titles()).toEqual(["根"]);
    await expandChildren(tops[0]);
    const children = [...tops[0].querySelectorAll(":scope > .na-branch > .na-node")];
    expect(children.map((node) => node.querySelector(".cli-row-title")?.textContent)).toEqual(["分支新", "分支旧"]);
    await expandChildren(children[0]);
    expect(titles(children[0].querySelector(":scope > .na-branch")!)).toEqual(["孙分支"]);
  });

  it("leaves a side chat out of the tree: it is reached from its parent's side tabs", async () => {
    await mount([
      session({ nativeId: "a", title: "主会话", lastActivityAt: recent(30) }),
      session({ nativeId: "q", title: "顺手一问", sideOf: "a", lastActivityAt: recent(5) }),
    ]);
    expect(titles(project("alpha"))).toEqual(["主会话"]);
  });

  it("lets the workbench parent win over forkOf and ignores a fork of an unlisted session", async () => {
    const workbench = new Map<CliSessionKey, WorkbenchMeta>([["dev1:claude:b", { title: "B", parent: "dev1:claude:c" }]]);
    await mount([
      session({ nativeId: "a", title: "甲", lastActivityAt: recent(30) }),
      forked("a", { nativeId: "b", title: "乙", lastActivityAt: recent(20) }),
      session({ nativeId: "c", title: "丙", lastActivityAt: recent(10) }),
      forked("missing", { nativeId: "d", title: "丁", lastActivityAt: recent(5) }),
    ], { workbench });
    const tops = [...project("alpha").querySelectorAll(":scope > .na-branch > .na-node")];
    expect(tops.map((node) => node.querySelector(".cli-row-title")?.textContent)).toEqual(["丙", "甲"]);
    await expandChildren(tops[0]);
    expect(titles(tops[0].querySelector(":scope > .na-branch")!)).toEqual(["B"]);
  });

  it("never promotes a fork cycle to a root", async () => {
    await mount([
      forked("b", { nativeId: "a", title: "环甲", lastActivityAt: recent(2) }),
      forked("a", { nativeId: "b", title: "环乙", lastActivityAt: recent(1) }),
    ]);
    expect(titles()).toEqual([]);
  });
});

describe("earlier history", () => {
  const history = () => [
    session({ nativeId: "n", title: "今天", lastActivityAt: recent(5) }),
    session({ nativeId: "o1", title: "旧一", state: "stopped", lastActivityAt: old(10) }),
    session({ nativeId: "o2", title: "旧二", state: "stopped", lastActivityAt: old(20) }),
    session({ nativeId: "o3", title: "旧三", state: "stopped", lastActivityAt: old(30) }),
  ];

  it("folds sessions older than a week behind a per-project toggle, collapsed by default", async () => {
    await mount(history());
    expect(titles()).toEqual(["今天"]);
    expect(older()?.textContent).toBe("更早 3");
    expect(older()?.getAttribute("aria-expanded")).toBe("false");
    await click(older());
    expect(titles()).toEqual(["今天", "旧一", "旧二", "旧三"]);
    expect(older()?.getAttribute("aria-expanded")).toBe("true");
    await click(older());
    expect(titles()).toEqual(["今天"]);
  });

  it("keeps running, waiting and selected sessions, and the parents of recent ones, out of the fold", async () => {
    await mount([
      session({ nativeId: "n", title: "今天", lastActivityAt: recent(5) }),
      session({ nativeId: "run", title: "老任务在跑", state: "running", lastActivityAt: old(40) }),
      session({ nativeId: "wait", title: "老任务等你", state: "waiting", lastActivityAt: old(41) }),
      session({ nativeId: "sel", title: "正打开的", state: "stopped", lastActivityAt: old(42) }),
      session({ nativeId: "p", title: "老父", state: "stopped", lastActivityAt: old(43) }),
      forked("p", { nativeId: "kid", title: "新子", lastActivityAt: recent(9) }),
      session({ nativeId: "x1", title: "沉底一", state: "stopped", lastActivityAt: old(44) }),
      session({ nativeId: "x2", title: "沉底二", state: "stopped", lastActivityAt: old(45) }),
    ], { selectedKey: "dev1:claude:sel" });
    await expandChildren();
    expect(titles().sort()).toEqual(["今天", "老任务在跑", "老任务等你", "正打开的", "老父", "新子"].sort());
    expect(older()?.textContent).toBe("更早 2");
  });

  it("does not hide a lone older session behind a toggle", async () => {
    await mount([session({ nativeId: "n", title: "今天", lastActivityAt: recent(5) }), session({ nativeId: "o", title: "旧一", state: "stopped", lastActivityAt: old(10) })]);
    expect(titles()).toEqual(["今天", "旧一"]);
    expect(older()).toBeNull();
  });

  it("remembers the choice per project and lets search ignore the fold", async () => {
    await mount([
      ...history(),
      session({ nativeId: "b1", title: "乙项目新", cwd: String.raw`D:\work\beta`, lastActivityAt: recent(3) }),
      session({ nativeId: "b2", title: "乙项目旧一", cwd: String.raw`D:\work\beta`, state: "stopped", lastActivityAt: old(12) }),
      session({ nativeId: "b3", title: "乙项目旧二", cwd: String.raw`D:\work\beta`, state: "stopped", lastActivityAt: old(13) }),
    ]);
    await click(project("alpha").querySelector(".na-older"));
    expect(titles(project("alpha"))).toHaveLength(4);
    expect(titles(project("beta"))).toEqual(["乙项目新"]);
    await search("旧三");
    expect(titles()).toEqual(["旧三"]);
    expect(older()).toBeNull();
    await search("乙项目旧二");
    expect(titles()).toEqual(["乙项目旧二"]);
    await search("");
    expect(titles(project("beta"))).toEqual(["乙项目新"]);
    expect(titles(project("alpha"))).toHaveLength(4);
  });

  it("does not fold the archive view and allows deleting archived sessions", async () => {
    const rows = history();
    const workbench = new Map<CliSessionKey, WorkbenchMeta>(rows.map((row) => [row.key, { title: row.title, archived: true, id: `wb-${row.nativeId}`, version: 1 }]));
    await mount(rows, { workbench });
    expect(titles()).toEqual([]);
    await click([...container.querySelectorAll("button")].find((entry) => entry.textContent?.includes("已归档")) ?? null);
    expect(titles()).toEqual(["今天", "旧一", "旧二", "旧三"]);
    expect(older()).toBeNull();
    const items = await openMenu("今天");
    expect(items.map((item) => item.textContent)).toEqual(["恢复会话", "复制会话 ID", "删除会话"]);
    const write = vi.spyOn(navigator.clipboard, "writeText").mockResolvedValue();
    await click(items[1]);
    expect(write).toHaveBeenCalledExactlyOnceWith(rows[0].nativeId);
    expect(document.body.textContent).toContain("已复制会话 ID");
  });

  it("reads natively archived sessions into 已归档 and blocks archive/delete when the device is offline", async () => {
    const active = session({ nativeId: "a", title: "活跃会话", lastActivityAt: recent(1) });
    const archivedRow = session({ nativeId: "b", title: "原生归档", archived: true, lastActivityAt: recent(2) });
    await mount([active, archivedRow], { device: device({ online: false }) });
    expect(titles()).toEqual(["活跃会话"]);
    const items = await openMenu("活跃会话");
    expect(items.find((item) => item.textContent === "归档会话")?.disabled).toBe(true);
    expect(items.find((item) => item.textContent === "删除会话")?.disabled).toBe(true);
    document.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true }));
    await click([...container.querySelectorAll("button")].find((entry) => entry.textContent?.includes("已归档")) ?? null);
    expect(titles()).toEqual(["原生归档"]);
  });

  it("blocks archive and delete when the device lacks sessionManage", async () => {
    await mount([session({ nativeId: "a", title: "活跃会话", lastActivityAt: recent(1) })], { device: device() });
    const items = await openMenu("活跃会话");
    expect(items.find((item) => item.textContent === "归档会话")?.disabled).toBe(true);
    expect(items.find((item) => item.textContent === "归档会话")?.title).toBe("电脑端版本过旧，升级后可用");
    expect(items.find((item) => item.textContent === "删除会话")?.disabled).toBe(true);
  });
});

describe("fork menu", () => {
  const caps = (forkEngines?: ("claude" | "codex")[]) => device({ cliAgents: { version: 1, engines: ["claude", "codex"], ...(forkEngines ? { forkEngines } : {}), terminal: { name: "herdr-core", version: "0.1.21", ready: true } } });

  it("offers 创建分支 only for the harnesses the executor can fork", async () => {
    await mount([
      session({ nativeId: "cl", title: "克劳德", lastActivityAt: recent(2) }),
      session({ nativeId: "cx", engine: "codex", title: "码仔", lastActivityAt: recent(1) }),
    ], { device: caps(["claude"]) });
    const forkItem = (items: HTMLButtonElement[]) => items.find((entry) => entry.textContent === "创建分支")!;
    const claude = forkItem(await openMenu("克劳德"));
    expect(claude.disabled).toBe(false);
    expect(claude.title).toBe("");
    document.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true }));
    const codex = forkItem(await openMenu("码仔"));
    expect(codex.disabled).toBe(true);
    expect(codex.title).toBe("该 Harness 暂不支持分支");
  });

  it("says the executor is too old when it reports no fork engines", async () => {
    await mount([session({ nativeId: "cl", title: "克劳德", lastActivityAt: recent(2) })], { device: caps() });
    const claude = (await openMenu("克劳德")).find((entry) => entry.textContent === "创建分支")!;
    expect(claude.disabled).toBe(true);
    expect(claude.title).toBe("电脑端版本过旧，升级后可分叉会话");
  });
});

describe("project order", () => {
  const two = () => [
    session({ nativeId: "a", title: "甲", cwd: String.raw`D:\work\alpha`, lastActivityAt: recent(1) }),
    session({ nativeId: "b", title: "乙", cwd: String.raw`D:\work\beta`, lastActivityAt: recent(2) }),
  ];

  it("keeps its order when activity changes and puts a newly added project first", async () => {
    await mount(two());
    expect(folders()).toEqual(["alpha", "beta"]);
    // beta becomes the most active: the order stays
    await mount([session({ nativeId: "a", title: "甲", cwd: String.raw`D:\work\alpha`, lastActivityAt: recent(9) }), session({ nativeId: "b", title: "乙", cwd: String.raw`D:\work\beta`, lastActivityAt: recent(1) })]);
    expect(folders()).toEqual(["alpha", "beta"]);
    await mount([...two(), session({ nativeId: "g", title: "丙", cwd: String.raw`D:\work\gamma`, lastActivityAt: recent(30) })]);
    expect(folders()).toEqual(["gamma", "alpha", "beta"]);
  });

  it("moves a project by dragging its folder row and remembers it", async () => {
    await mount(two());
    const transfer = { setData: vi.fn(), effectAllowed: "", dropEffect: "" };
    const fire = (target: Element, type: string, clientY = 0) => act(async () => {
      const event = new Event(type, { bubbles: true, cancelable: true }) as Event & { dataTransfer: unknown; clientY: number };
      Object.assign(event, { dataTransfer: transfer, clientY });
      target.dispatchEvent(event);
    });
    await fire(project("beta").querySelector(".na-folder")!, "dragstart");
    await fire(project("alpha"), "dragover", -100);
    await fire(project("alpha"), "drop", -100);
    expect(folders()).toEqual(["beta", "alpha"]);
    expect(JSON.parse(localStorage.getItem("nexagent.projectOrder")!)).toEqual({ [device().id]: ["d:/work/beta", "d:/work/alpha"] });
  });

  it("starts a new session in a project from its +", async () => {
    await mount(two());
    await click(container.querySelector('[aria-label="在 beta 中新建会话"]'));
    expect(onNew).toHaveBeenCalledWith(device().id, String.raw`D:\work\beta`);
  });
});

describe("session order", () => {
  const cwd = String.raw`D:\work\alpha`;
  const rowOf = (title: string) => [...container.querySelectorAll(".cli-row")].find((entry) => entry.querySelector(".cli-row-title")?.textContent === title)!;
  const nodeOf = (title: string) => rowOf(title).closest(".na-node")!;
  const fireDrag = (target: Element, type: string, clientY = 0) => act(async () => {
    const event = new Event(type, { bubbles: true, cancelable: true }) as Event & { dataTransfer: unknown; clientY: number };
    Object.assign(event, { dataTransfer: { setData: vi.fn(), effectAllowed: "", dropEffect: "" }, clientY });
    target.dispatchEvent(event);
  });

  it("orders by createdAt descending, stays stable when activity changes, and puts new sessions first", async () => {
    await mount([
      session({ nativeId: "a", title: "早创建", cwd, createdAt: recent(20), lastActivityAt: recent(1) }),
      session({ nativeId: "b", title: "晚创建", cwd, createdAt: recent(5), lastActivityAt: recent(5) }),
    ]);
    expect(titles(project("alpha"))).toEqual(["晚创建", "早创建"]);
    // earlier-created session becomes active again: order stays fixed
    await mount([
      session({ nativeId: "a", title: "早创建", cwd, createdAt: recent(20), lastActivityAt: now }),
      session({ nativeId: "b", title: "晚创建", cwd, createdAt: recent(5), lastActivityAt: recent(5) }),
    ]);
    expect(titles(project("alpha"))).toEqual(["晚创建", "早创建"]);
    // newly created session goes to the top
    await mount([
      session({ nativeId: "a", title: "早创建", cwd, createdAt: recent(20), lastActivityAt: now }),
      session({ nativeId: "b", title: "晚创建", cwd, createdAt: recent(5), lastActivityAt: recent(5) }),
      session({ nativeId: "c", title: "最新创建", cwd, createdAt: now, lastActivityAt: now }),
    ]);
    expect(titles(project("alpha"))).toEqual(["最新创建", "晚创建", "早创建"]);
  });

  it("reorders sibling sessions by dragging and persists sortOrder to Core without moving projects", async () => {
    reorderSessions.mockClear();
    const topCreated = recent(10);
    await mount([
      session({ nativeId: "a", title: "甲", cwd, createdAt: recent(30), lastActivityAt: recent(30) }),
      session({ nativeId: "b", title: "乙", cwd, createdAt: recent(20), lastActivityAt: recent(20) }),
      session({ nativeId: "c", title: "丙", cwd, createdAt: topCreated, lastActivityAt: topCreated }),
    ]);
    expect(titles(project("alpha"))).toEqual(["丙", "乙", "甲"]);
    await fireDrag(rowOf("甲"), "dragstart");
    await fireDrag(nodeOf("丙"), "dragover", -100);
    await fireDrag(nodeOf("丙"), "drop", -100);
    expect(titles(project("alpha"))).toEqual(["甲", "丙", "乙"]);
    expect(reorderSessions).toHaveBeenCalledWith([{ key: `${device().id}:claude:a`, sortOrder: topCreated + 1 }]);
  });
});

describe("time view", () => {
  it("keeps nested session forks through phone recent sort, folding and search", async () => {
    const media = window.matchMedia.bind(window);
    const match = vi.spyOn(window, "matchMedia").mockImplementation(query =>
      media(query === "(max-width: 720px)" ? "(min-width: 0px)" : query));
    try {
      const lead = session({ nativeId: "lead", title: "主任务", lastActivityAt: recent(20) });
      const worker = forked("lead", { nativeId: "worker", title: "实现", lastActivityAt: recent(10) });
      const review = forked("worker", { nativeId: "review", title: "检查对比度", lastActivityAt: recent(1) });
      const solo = session({ nativeId: "solo", title: "独立会话", lastActivityAt: recent(3) });
      await mount([lead, worker, review, solo]);
      const modeButtons = () => [...container.querySelectorAll<HTMLButtonElement>(".na-mode-seg button")];
      expect(modeButtons().map((b) => [b.textContent, b.getAttribute("aria-pressed")])).toEqual([["最近", "true"], ["目录", "false"]]);
      expect(titles()).toEqual(["主任务", "独立会话"]);
      await expandChildren();
      expect(titles()).toEqual(["主任务", "实现", "独立会话"]);
      await expandChildren();
      expect(titles()).toEqual(["主任务", "实现", "检查对比度", "独立会话"]);
      expect(container.querySelector('[data-level="2"] .cli-row-title')?.textContent).toBe("检查对比度");
      await click(container.querySelector(".na-child-count"));
      expect(titles()).toEqual(["主任务", "独立会话"]);
      expect(onSelect).not.toHaveBeenCalled();
      await search("对比度");
      expect(titles()).toEqual(["主任务", "实现", "检查对比度"]);
      await click(container.querySelector('[data-level="2"] .cli-row-main'));
      expect(onSelect).toHaveBeenCalledWith(review.key);
      await search("");
      expect(titles()).toEqual(["主任务", "独立会话"]);
      await click(container.querySelector(".phone-inline-search-cancel"));
      await click(modeButtons()[1]);
      expect(localStorage.getItem("nexagent.mobileTimeSort")).toBe("0");
      expect(folders().length).toBeGreaterThan(0);
      await click(modeButtons()[0]);
      expect(localStorage.getItem("nexagent.mobileTimeSort")).toBe("1");
    } finally {
      match.mockRestore();
    }
  });

  it("splits live sessions above recent ones and filters by device pills on phones", async () => {
    const media = window.matchMedia.bind(window);
    const match = vi.spyOn(window, "matchMedia").mockImplementation(query =>
      media(query === "(max-width: 720px)" ? "(min-width: 0px)" : query));
    try {
      const mac = device({ id: "mac", name: "Mac Air" });
      const win = device({ id: "win", name: "Windows" });
      const live = session({ deviceId: "mac", nativeId: "r", title: "运行中任务", cwd: "/work/nex_bot", state: "running", lastActivityAt: recent(5) });
      const idle = session({ deviceId: "win", nativeId: "i", title: "普通会话", cwd: String.raw`D:\work\nex_bot`, lastActivityAt: recent(1) });
      await act(async () => {
        root.render(createElement(SessionList, {
          groups: groupSessions([mac, win], [live, idle], true),
          selectedKey: null,
          onSelect,
          onNew,
          reloadSessions: async () => {},
        }));
      });
      expect([...container.querySelectorAll(".na-section-label")].map((el) => el.textContent)).toEqual(["进行中 · 1", "已读 · 1"]);
      expect(titles()).toEqual(["运行中任务", "普通会话"]);
      expect([...container.querySelectorAll(".na-row-sub")].map((el) => el.textContent)).toEqual(["nex_bot · Mac Air", "nex_bot · Windows"]);
      const pills = () => [...container.querySelectorAll<HTMLButtonElement>(".na-device-pills button")];
      expect(pills().map((b) => b.textContent)).toEqual(["全部2", "Mac Air1", "Windows1"]);
      await click(pills()[2]);
      expect(titles()).toEqual(["普通会话"]);
      expect(container.querySelector(".na-row-sub")?.textContent).toBe("nex_bot");
      expect(container.querySelector(".na-section-label")).toBeNull();
    } finally {
      match.mockRestore();
    }
  });

  it("groups nested legacy workbench rows across checkouts without a team snapshot", async () => {
    const lead = session({ nativeId: "lead", title: "主任务", cwd: "/app/main", lastActivityAt: now });
    const worker = session({ nativeId: "worker", title: "实现", cwd: "/app/mobile", lastActivityAt: now });
    const child = session({ nativeId: "child", title: "联调", cwd: "/app/api", lastActivityAt: now });
    const workbench = new Map<CliSessionKey, WorkbenchMeta>([
      [worker.key, { title: worker.title, kind: "worker", parent: lead.key }],
      [child.key, { title: child.title, kind: "worker", parent: worker.key }],
    ]);
    await mount([lead, worker, child], { workbench });
    expect(folders()).toEqual(["main"]);
    await expandChildren(project("main"));
    await expandChildren(project("main"));
    expect(titles(project("main"))).toEqual(["主任务", "实现", "联调"]);
  });

  it("defaults to recent hierarchy on desktop when unset, folds via right pill, opens menu via icon, and switches modes", async () => {
    localStorage.removeItem("nexagent.timeSort");
    await mount([
      session({ nativeId: "a", title: "甲", cwd: String.raw`D:\work\alpha`, lastActivityAt: recent(5) }),
      forked("a", { nativeId: "f", title: "甲的分支", cwd: String.raw`D:\work\alpha`, lastActivityAt: recent(1) }),
      session({ nativeId: "b", title: "乙", cwd: String.raw`D:\work\beta`, lastActivityAt: recent(3) }),
    ]);
    const modeButtons = () => [...container.querySelectorAll<HTMLButtonElement>(".na-mode-seg button")];
    expect(modeButtons().map((b) => [b.textContent, b.getAttribute("aria-pressed")])).toEqual([["最近", "true"], ["目录", "false"]]);
    expect(folders()).toEqual([]);
    expect(container.querySelector(".cli-device")).toBeNull();
    // The newest child lifts its parent branch to the top even before expansion.
    expect(titles()).toEqual(["甲", "乙"]);
    await expandChildren();
    expect(titles()).toEqual(["甲", "甲的分支", "乙"]);
    const rows = [...container.querySelectorAll<HTMLElement>(".na-flat .cli-row")];
    expect(rows.map((r) => r.getAttribute("data-level"))).toEqual(["0", "1", "0"]);
    expect(rows[0].querySelector(".na-row-sub")?.textContent).toBe("alpha");
    expect(rows[1].querySelector(".na-row-sub")).toBeNull();
    // Clicking the left Harness icon opens the session action menu.
    const iconTrigger = rows[0].querySelector<HTMLButtonElement>("button.na-more");
    expect(iconTrigger?.querySelector(".na-engine")).not.toBeNull();
    const items = await openMenu("甲");
    expect(items.length).toBeGreaterThan(0);
    await click(iconTrigger);
    expect(document.body.querySelector('[role="menu"]')).toBeNull();
    // Folding uses the right-side child-count pill; searching expands the matched path again.
    await click(rows[0].querySelector("button.na-child-count"));
    expect(titles()).toEqual(["甲", "乙"]);
    await search("分支");
    expect(titles()).toEqual(["甲", "甲的分支"]);
    await search("");
    expect(titles()).toEqual(["甲", "乙"]);
    await click(container.querySelector(".phone-inline-search-cancel"));
    await click(container.querySelector(".na-flat .cli-row button.na-child-count"));
    expect(titles()).toEqual(["甲", "甲的分支", "乙"]);
    await click(modeButtons()[1]);
    expect(localStorage.getItem("nexagent.timeSort")).toBe("0");
    expect(folders()).toEqual(["alpha", "beta"]);
    await click(modeButtons()[0]);
    expect(localStorage.getItem("nexagent.timeSort")).toBe("1");
    expect(titles()).toEqual(["甲", "甲的分支", "乙"]);
  });

  it("splits live branches into 进行中 and 已读 on desktop and keeps collapsed parents with waiting children live", async () => {
    localStorage.removeItem("nexagent.timeSort");
    const parent = session({ nativeId: "p", title: "父任务", cwd: String.raw`D:\work\alpha`, state: "idle", lastActivityAt: recent(10) });
    const child = forked("p", { nativeId: "c", title: "子任务等你", cwd: String.raw`D:\work\alpha`, state: "waiting", lastActivityAt: recent(2) });
    const idle = session({ nativeId: "i", title: "普通会话", cwd: String.raw`D:\work\beta`, state: "idle", lastActivityAt: recent(1) });
    await mount([parent, child, idle]);
    expect([...container.querySelectorAll(".na-section-label")].map((el) => el.textContent)).toEqual(["进行中 · 1", "已读 · 1"]);
    expect(titles()).toEqual(["父任务", "普通会话"]);
    expect(container.querySelector('.cli-row[data-parent="1"]')?.getAttribute("data-child-waiting")).toBe("1");
    await expandChildren();
    expect(titles()).toEqual(["父任务", "子任务等你", "普通会话"]);
    const parentRow = () => container.querySelector<HTMLElement>('.na-flat .cli-row[data-parent="1"]');
    expect(parentRow()?.getAttribute("data-child-waiting")).toBe("1");
    expect(parentRow()?.querySelector("button.na-child-count")?.getAttribute("aria-label")).toContain("有待处理");
    // Collapsing the parent keeps its branch in 进行中 and retains the amber child-waiting pill state.
    await click(parentRow()!.querySelector("button.na-child-count"));
    expect([...container.querySelectorAll(".na-section-label")].map((el) => el.textContent)).toEqual(["进行中 · 1", "已读 · 1"]);
    expect(titles()).toEqual(["父任务", "普通会话"]);
    expect(parentRow()?.getAttribute("data-child-waiting")).toBe("1");
    expect(parentRow()?.querySelector("button.na-child-count")?.getAttribute("aria-label")).toContain("有待处理");
  });

  it("keeps active collaboration runs (including sessionless starting workers) in 进行中 while excluding historical runs", async () => {
    localStorage.removeItem("nexagent.timeSort");
    const lead = session({ nativeId: "lead", title: "协作主任务", cwd: String.raw`D:\work\alpha`, state: "idle", createdAt: recent(10), lastActivityAt: recent(10) });
    const worker = session({ nativeId: "w1", title: "工人一", cwd: String.raw`D:\work\alpha`, state: "idle", createdAt: recent(10), lastActivityAt: recent(9) });
    const startingLead = session({ nativeId: "lead2", title: "刚派活主任务", cwd: String.raw`D:\work\beta`, state: "idle", createdAt: recent(8), lastActivityAt: recent(8) });
    const oldLead = session({ nativeId: "old", title: "历史主任务", cwd: String.raw`D:\work\gamma`, state: "idle", lastActivityAt: recent(1) });
    const oldWorker = session({ nativeId: "ow1", title: "历史工人", cwd: String.raw`D:\work\gamma`, state: "idle", lastActivityAt: recent(1) });
    const runs: CliTeamRunView[] = [
      {
        id: "run-live",
        leadKey: lead.key,
        title: "活跃协作",
        status: "active",
        limit: 5,
        createdAt: recent(10),
        updatedAt: recent(9),
        workers: [{
          id: "w-live",
          runId: "run-live",
          name: "codex-1",
          engine: "codex",
          sessionKey: worker.key,
          cwd: String.raw`D:\work\alpha`,
          role: "实现",
          title: "工人一",
          permissions: "full",
          status: "running",
          createdAt: recent(10),
          updatedAt: recent(9),
        }],
      },
      {
        id: "run-starting",
        leadKey: startingLead.key,
        title: "启动中协作",
        status: "active",
        limit: 5,
        createdAt: recent(8),
        updatedAt: recent(8),
        workers: [{
          id: "w-starting",
          runId: "run-starting",
          name: "agy-1",
          engine: "agy",
          sessionKey: null,
          cwd: String.raw`D:\work\beta`,
          role: "实现",
          title: "尚未绑定会话",
          permissions: "full",
          status: "starting",
          createdAt: recent(8),
          updatedAt: recent(8),
        }],
      },
      {
        id: "run-done",
        leadKey: oldLead.key,
        title: "已完成协作",
        status: "finished",
        limit: 5,
        createdAt: recent(20),
        updatedAt: recent(15),
        finishedAt: recent(15),
        workers: [{
          id: "w-old",
          runId: "run-done",
          name: "codex-old",
          engine: "codex",
          sessionKey: oldWorker.key,
          cwd: String.raw`D:\work\gamma`,
          role: "审查",
          title: "历史工人",
          permissions: "readonly",
          status: "waiting",
          createdAt: recent(20),
          updatedAt: recent(15),
        }],
      },
    ];
    await mount([lead, worker, startingLead, oldLead, oldWorker], { teams: indexTeams(runs) });
    expect([...container.querySelectorAll(".na-section-label")].map((el) => el.textContent)).toEqual(["进行中 · 2", "已读 · 1"]);
    expect(titles()).toEqual(["刚派活主任务", "协作主任务", "历史主任务"]);
    expect(container.querySelector(".na-team-history-runs")).toBeNull();
    await expandChildren(container.querySelector(`[data-session-key="${oldLead.key}"]`)!);
    const report = container.querySelector(".na-team-history-run");
    expect(report?.textContent).toContain("历史工人");
    expect(report?.textContent).not.toContain("等你处理");
    expect(report?.querySelector("[data-session-key]")).toBeNull();
    const activeLeadRow = container.querySelector<HTMLElement>('.na-flat .cli-row[data-parent="1"]');
    await click(activeLeadRow!.querySelector("button.na-child-count"));
    expect(titles()).toEqual(["刚派活主任务", "协作主任务", "工人一", "历史主任务"]);
    // Collapsing the active lead keeps it in 进行中.
    await click(activeLeadRow!.querySelector("button.na-child-count"));
    expect([...container.querySelectorAll(".na-section-label")].map((el) => el.textContent)).toEqual(["进行中 · 2", "已读 · 1"]);
  });

  it("fixes 进行中 root order (waiting first, then fixed order ignoring lastActivityAt) while keeping 已读 ordered by activity", async () => {
    localStorage.removeItem("nexagent.timeSort");
    const runOlder = session({ nativeId: "r-old", title: "先创建运行中", cwd: String.raw`D:\work\alpha`, state: "running", createdAt: recent(30), lastActivityAt: recent(1) });
    const runNewer = session({ nativeId: "r-new", title: "后创建运行中", cwd: String.raw`D:\work\beta`, state: "running", createdAt: recent(10), lastActivityAt: recent(5) });
    const waitOlder = session({ nativeId: "w-old", title: "等待处理", cwd: String.raw`D:\work\gamma`, state: "waiting", createdAt: recent(40), lastActivityAt: recent(20) });
    const idleNew = session({ nativeId: "i-new", title: "最近活跃空闲", cwd: String.raw`D:\work\delta`, state: "idle", createdAt: recent(60), lastActivityAt: recent(2) });
    const idleOld = session({ nativeId: "i-old", title: "较早活跃空闲", cwd: String.raw`D:\work\epsilon`, state: "idle", createdAt: recent(5), lastActivityAt: recent(15) });
    await mount([runOlder, runNewer, waitOlder, idleNew, idleOld]);
    expect([...container.querySelectorAll(".na-section-label")].map((el) => el.textContent)).toEqual(["进行中 · 3", "已读 · 2"]);
    expect(titles()).toEqual(["等待处理", "后创建运行中", "先创建运行中", "最近活跃空闲", "较早活跃空闲"]);

    // Updating lastActivityAt on running sessions must not reorder 进行中.
    await mount([
      { ...runOlder, lastActivityAt: now + 5_000 },
      { ...runNewer, lastActivityAt: recent(8) },
      waitOlder,
      idleNew,
      idleOld,
    ]);
    expect(titles()).toEqual(["等待处理", "后创建运行中", "先创建运行中", "最近活跃空闲", "较早活跃空闲"]);
  });

  it("splits non-live unread root sessions into 未读 between 进行中 and 已读 without bubbling unread children", async () => {
    localStorage.removeItem("nexagent.timeSort");
    const running = session({ nativeId: "run", title: "运行中任务", cwd: String.raw`D:\work\alpha`, state: "running", createdAt: recent(10), lastActivityAt: recent(5) });
    const unreadA = session({ nativeId: "u1", title: "未读新结果", cwd: String.raw`D:\work\beta`, state: "idle", createdAt: recent(20), lastActivityAt: recent(2) });
    const readParent = session({ nativeId: "up", title: "父会话", cwd: String.raw`D:\work\gamma`, state: "idle", createdAt: recent(30), lastActivityAt: recent(8) });
    const unreadChild = forked("up", { nativeId: "uc", title: "未读子会话", cwd: String.raw`D:\work\gamma`, state: "idle", createdAt: recent(25), lastActivityAt: recent(4) });
    const read = session({ nativeId: "read", title: "已读旧会话", cwd: String.raw`D:\work\delta`, state: "idle", createdAt: recent(5), lastActivityAt: recent(1) });
    const attention: AttentionSnapshot = {
      byKey: new Map<CliSessionKey, CliAttentionView>([
        [running.key, { key: running.key, phase: "done", rank: 20, since: recent(3), counted: false }],
        [unreadA.key, { key: unreadA.key, phase: "done", rank: 20, since: recent(2), counted: false }],
        [unreadChild.key, { key: unreadChild.key, phase: "asked", rank: 20, since: recent(4), counted: false }],
      ]),
      needsYou: 0,
      unread: 1,
    };
    await mount([running, unreadA, readParent, unreadChild, read], { attention });
    expect([...container.querySelectorAll(".na-section-label")].map((el) => el.textContent)).toEqual(["进行中 · 1", "未读 · 1", "已读 · 2"]);
    // Live session stays only in 进行中; child unread never promotes a read parent into 未读.
    expect(titles()).toEqual(["运行中任务", "未读新结果", "已读旧会话", "父会话"]);

    // When no sessions are running, 未读 and 已读 still render without a 进行中 header.
    await mount([unreadA, read], { attention });
    expect([...container.querySelectorAll(".na-section-label")].map((el) => el.textContent)).toEqual(["未读 · 1", "已读 · 1"]);
    expect(titles()).toEqual(["未读新结果", "已读旧会话"]);
  });

  it("keeps idle paused collaboration runs out of 进行中 unless visible work or pending items remain", async () => {
    localStorage.removeItem("nexagent.timeSort");
    expect(isRunLive("paused")).toBe(true);

    const pausedIdleLead = session({ nativeId: "p-idle", title: "已暂停空闲主任务", cwd: String.raw`D:\work\alpha`, state: "idle", lastActivityAt: recent(1) });
    const pausedDoneWorker = session({ nativeId: "pw-done", title: "已汇报工人", cwd: String.raw`D:\work\alpha`, state: "idle", lastActivityAt: recent(2) });
    const pausedWaitingLead = session({ nativeId: "p-wait", title: "已暂停待处理主任务", cwd: String.raw`D:\work\beta`, state: "idle", lastActivityAt: recent(5) });
    const pausedWaitingWorker = session({ nativeId: "pw-wait", title: "待处理工人", cwd: String.raw`D:\work\beta`, state: "idle", lastActivityAt: recent(4) });
    const pausedWorkingLead = session({ nativeId: "p-work", title: "已暂停仍运行主任务", cwd: String.raw`D:\work\gamma`, state: "idle", lastActivityAt: recent(6) });
    const normalIdle = session({ nativeId: "idle-other", title: "普通空闲会话", cwd: String.raw`D:\work\delta`, state: "idle", lastActivityAt: recent(3) });

    const pausedIdleRun: CliTeamRunView = {
      id: "run-paused-idle",
      leadKey: pausedIdleLead.key,
      title: "空闲暂停协作",
      status: "paused",
      limit: 5,
      createdAt: recent(20),
      updatedAt: recent(1),
      workers: [
        {
          id: "w-done",
          runId: "run-paused-idle",
          name: "codex-1",
          engine: "codex",
          sessionKey: pausedDoneWorker.key,
          cwd: String.raw`D:\work\alpha`,
          role: "实现",
          title: "已汇报工人",
          permissions: "full",
          status: "reported",
          createdAt: recent(20),
          updatedAt: recent(2),
        },
        {
          id: "w-fail-hidden",
          runId: "run-paused-idle",
          name: "agy-1",
          engine: "agy",
          sessionKey: null,
          cwd: String.raw`D:\work\alpha`,
          role: "审查",
          title: "失败工人",
          permissions: "readonly",
          status: "failed",
          createdAt: recent(20),
          updatedAt: recent(2),
        },
      ],
    };
    const pausedWaitingRun: CliTeamRunView = {
      id: "run-paused-waiting",
      leadKey: pausedWaitingLead.key,
      title: "待处理暂停协作",
      status: "paused",
      limit: 5,
      createdAt: recent(15),
      updatedAt: recent(4),
      workers: [{
        id: "w-wait",
        runId: "run-paused-waiting",
        name: "codex-2",
        engine: "codex",
        sessionKey: pausedWaitingWorker.key,
        cwd: String.raw`D:\work\beta`,
        role: "审查",
        title: "待处理工人",
        permissions: "readonly",
        status: "waiting",
        createdAt: recent(15),
        updatedAt: recent(4),
      }],
    };
    const pausedWorkingRun: CliTeamRunView = {
      id: "run-paused-working",
      leadKey: pausedWorkingLead.key,
      title: "仍运行暂停协作",
      status: "paused",
      limit: 5,
      createdAt: recent(12),
      updatedAt: recent(6),
      workers: [{
        id: "w-work",
        runId: "run-paused-working",
        name: "agy-2",
        engine: "agy",
        sessionKey: null,
        cwd: String.raw`D:\work\gamma`,
        role: "实现",
        title: "仍在运行工人",
        permissions: "full",
        status: "running",
        createdAt: recent(12),
        updatedAt: recent(6),
      }],
    };

    const teams = indexTeams([pausedIdleRun, pausedWaitingRun, pausedWorkingRun]);
    expect(teams.activeRunByLead.get(pausedIdleLead.key)?.status).toBe("paused");

    await mount(
      [pausedIdleLead, pausedDoneWorker, pausedWaitingLead, pausedWaitingWorker, pausedWorkingLead, normalIdle],
      { teams },
    );
    expect([...container.querySelectorAll(".na-section-label")].map((el) => el.textContent)).toEqual(["进行中 · 2", "已读 · 2"]);
    expect(titles()).toEqual(["已暂停待处理主任务", "已暂停仍运行主任务", "已暂停空闲主任务", "普通空闲会话"]);
    expect(container.querySelector('.na-flat .cli-row-main[title="已暂停空闲主任务"] .na-row-sub')?.textContent).toContain("协作已暂停");
    expect(container.querySelector('.na-flat .cli-row-main[title="已暂停待处理主任务"] .na-row-sub')?.textContent).toContain("1 项待处理 · 协作已暂停");

    // When no paused run has active work or pending items, no 进行中 section is shown at all.
    await mount([pausedIdleLead, pausedDoneWorker, normalIdle], { teams: indexTeams([pausedIdleRun]) });
    expect(container.querySelector(".na-section-label")).toBeNull();
    expect(titles()).toEqual(["已暂停空闲主任务", "普通空闲会话"]);
    expect(container.querySelector('.na-flat .cli-row-main[title="已暂停空闲主任务"] .na-row-sub')?.textContent).toContain("协作已暂停");

    // If the lead session itself is running while collaboration is paused, it stays in 进行中.
    await mount([{ ...pausedIdleLead, state: "running" }, pausedDoneWorker, normalIdle], { teams: indexTeams([pausedIdleRun]) });
    expect([...container.querySelectorAll(".na-section-label")].map((el) => el.textContent)).toEqual(["进行中 · 1", "已读 · 1"]);
    expect(titles()).toEqual(["已暂停空闲主任务", "普通空闲会话"]);

    // Covers activeWorkingWorkers's pending map branch: an idle lead with only a reported, unlisted worker
    // (no live lead/worker state and no listed descendant) enters 进行中 solely via pending[workerKey] > 0.
    const pausedPendingLead = session({ nativeId: "p-pending", title: "已暂停待审批主任务", cwd: String.raw`D:\work\epsilon`, state: "idle", lastActivityAt: recent(7) });
    const unlistedPendingWorkerKey: CliSessionKey = "dev1:codex:pw-pending-unlisted";
    const pausedPendingRun: CliTeamRunView = {
      id: "run-paused-pending",
      leadKey: pausedPendingLead.key,
      title: "待审批暂停协作",
      status: "paused",
      limit: 5,
      createdAt: recent(10),
      updatedAt: recent(7),
      workers: [{
        id: "w-pending",
        runId: "run-paused-pending",
        name: "codex-3",
        engine: "codex",
        sessionKey: unlistedPendingWorkerKey,
        cwd: String.raw`D:\work\epsilon`,
        role: "审查",
        title: "已汇报待审批工人",
        permissions: "readonly",
        status: "reported",
        createdAt: recent(10),
        updatedAt: recent(7),
      }],
    };
    const pendingTeams = indexTeams([pausedPendingRun]);
    await mount([pausedPendingLead, normalIdle], { teams: pendingTeams });
    expect(container.querySelector(".na-section-label")).toBeNull();
    expect(titles()).toEqual(["普通空闲会话", "已暂停待审批主任务"]);

    await mount([pausedPendingLead, normalIdle], {
      teams: pendingTeams,
      pending: new Map([[unlistedPendingWorkerKey, 1]]),
    });
    expect([...container.querySelectorAll(".na-section-label")].map((el) => el.textContent)).toEqual(["进行中 · 1", "已读 · 1"]);
    expect(titles()).toEqual(["已暂停待审批主任务", "普通空闲会话"]);
    expect(container.querySelector('.na-flat .cli-row-main[title="已暂停待审批主任务"] .na-row-sub')?.textContent).toContain("1 项待处理 · 协作已暂停");
  });

  it("reuses DOM nodes, preserves focus, and repositions an open SessionPeek when a session moves from 进行中 to 最近", async () => {
    localStorage.removeItem("nexagent.timeSort");
    const taskA = session({ nativeId: "a", title: "将完成的任务", cwd: String.raw`D:\work\alpha`, state: "running", lastActivityAt: recent(2) });
    const taskB = session({ nativeId: "b", title: "仍在跑的任务", cwd: String.raw`D:\work\beta`, state: "running", lastActivityAt: recent(3) });
    const idle = session({ nativeId: "c", title: "空闲会话", cwd: String.raw`D:\work\gamma`, state: "idle", lastActivityAt: recent(1) });
    const renderWithPeek = async (rows: Row[], peek: { session: Row; anchor: HTMLElement } | null = null) => {
      await act(async () => {
        root.render(createElement("div", null,
          createElement(SessionList, {
            groups: groupSessions([device()], rows, true),
            selectedKey: null,
            onWorkbenchAction: actions,
            onSelect,
            onNew,
            reloadSessions: async () => {},
          }),
          peek ? createElement(SessionPeek, {
            session: peek.session,
            title: peek.session.title,
            anchor: peek.anchor,
            onOpen: onSelect,
            onClose: () => {},
          }) : null,
        ));
      });
    };
    await renderWithPeek([taskA, taskB, idle]);
    const mainBtn = (title: string) => container.querySelector<HTMLButtonElement>(`.na-flat .cli-row-main[title="${title}"]`)!;
    const before = mainBtn("将完成的任务");
    const rowEl = before.closest<HTMLElement>(".cli-row")!;
    const rectSpy = vi.spyOn(rowEl, "getBoundingClientRect").mockImplementation(() => {
      const node = rowEl.closest(".na-node");
      const flatChildren = [...(container.querySelector(".na-flat")?.children ?? [])];
      const idx = node ? flatChildren.indexOf(node) : 0;
      const top = idx <= 2 ? 60 : 190;
      return { left: 12, right: 312, top, bottom: top + 56, width: 300, height: 56, x: 12, y: top, toJSON: () => ({}) } as DOMRect;
    });
    try {
      before.focus();
      expect(document.activeElement).toBe(before);
      // Open SessionPeek anchored to taskA while it is in 进行中 (top = 60).
      await renderWithPeek([taskA, taskB, idle], { session: taskA, anchor: before });
      const peekEl = () => document.body.querySelector<HTMLElement>(".na-peek")!;
      expect(peekEl().style.top).toBe("60px");
      // taskA finishes and moves into 最近 while taskB remains in 进行中 (top = 190).
      const finishedA = { ...taskA, state: "idle" as const };
      before.focus();
      await renderWithPeek([finishedA, taskB, idle], { session: finishedA, anchor: before });
      expect([...container.querySelectorAll(".na-section-label")].map((el) => el.textContent)).toEqual(["进行中 · 1", "已读 · 2"]);
      expect(mainBtn("将完成的任务")).toBe(before);
      expect(before.isConnected).toBe(true);
      expect(document.activeElement).toBe(before);
      expect(peekEl().style.top).toBe("190px");
      // taskB also finishes so section headers disappear completely; focus and DOM node stay intact.
      await renderWithPeek([finishedA, { ...taskB, state: "idle" }, idle]);
      expect(container.querySelector(".na-section-label")).toBeNull();
      expect(mainBtn("将完成的任务")).toBe(before);
      expect(before.isConnected).toBe(true);
      expect(document.activeElement).toBe(before);
    } finally {
      rectSpy.mockRestore();
    }
  });

  it("does not duplicate waiting status on a worker when pending arrives before stale done attention clears", async () => {
    localStorage.removeItem("nexagent.timeSort");
    const lead = session({ nativeId: "lead", title: "主任务", cwd: String.raw`D:\work\alpha`, state: "idle", lastActivityAt: recent(5) });
    const worker = session({ nativeId: "w", title: "子工人", cwd: String.raw`D:\work\alpha`, state: "idle", lastActivityAt: recent(2) });
    const run: CliTeamRunView = {
      id: "run-1",
      leadKey: lead.key,
      title: "协作",
      status: "active",
      limit: 5,
      createdAt: recent(5),
      updatedAt: recent(2),
      workers: [{
        id: "w1",
        runId: "run-1",
        name: "codex-1",
        engine: "codex",
        sessionKey: worker.key,
        cwd: String.raw`D:\work\alpha`,
        role: "审查",
        title: "子工人",
        permissions: "full",
        status: "running",
        createdAt: recent(5),
        updatedAt: recent(2),
      }],
    };
    const attention: AttentionSnapshot = {
      byKey: new Map([[worker.key, { key: worker.key, phase: "done", rank: 20, since: recent(3), counted: false }]]),
      needsYou: 0,
      unread: 1,
    };
    await mount([lead, worker], {
      teams: indexTeams([run]),
      attention,
      pending: new Map([[worker.key, 1]]),
    });
    await click(container.querySelector(".na-child-count"));
    const workerLine = container.querySelector('.cli-row[data-worker="1"] .na-worker-line')?.textContent ?? "";
    expect(workerLine.match(/等你处理/g)).toHaveLength(1);
  });

  it.each(["0", "1"])("toggles three finished runs from the phone row with no native children, mode %s", async mode => {
    const media = window.matchMedia.bind(window);
    vi.spyOn(window, "matchMedia").mockImplementation(query =>
      media(query === "(max-width: 720px)" ? "(min-width: 0px)" : query));
    localStorage.setItem("nexagent.mobileTimeSort", mode);
    const lead = session({ nativeId: "lead", title: "主会话", lastActivityAt: recent(1) });
    const runs: CliTeamRunView[] = [1, 2, 3].map(i => ({
      id: "run-" + i, leadKey: lead.key, title: "协作 " + i, status: "finished", limit: 5,
      createdAt: recent(i + 5), updatedAt: recent(i), finishedAt: recent(i),
      workers: [{ id: "w" + i, runId: "run-" + i, name: "codex-1", engine: "codex", sessionKey: null,
        cwd: lead.cwd, role: "实现", title: "任务 " + i, status: "reported", summary: "结果 " + i,
        permissions: "full", createdAt: recent(i + 5), updatedAt: recent(i) }],
    }));
    const empty: CliTeamRunView = { ...runs[0]!, id: "empty", title: "空记录", workers: [] };
    const onVisibleOrder = vi.fn();
    await mount([lead], { teams: indexTeams([empty, ...runs.reverse()]), onVisibleOrder });
    const toggle = container.querySelector(".cli-row .na-child-count");
    expect(container.querySelector(".cli-row .na-child-count .na-child-fork")).not.toBeNull();
    expect(toggle?.textContent).toBe("3");
    expect(toggle?.getAttribute("aria-expanded")).toBe("false");
    expect(container.querySelector(".na-team-history-runs")).toBeNull();
    expect(container.textContent).not.toContain("历史协作");
    await click(toggle);
    expect(toggle?.getAttribute("aria-expanded")).toBe("true");
    expect(container.textContent).not.toContain("历史协作");
    expect([...container.querySelectorAll(".na-team-history-run-head strong")].map(el => el.textContent))
      .toEqual(["协作 1", "协作 2", "协作 3"]);
    expect(container.querySelector("details[open].na-team-history-run")).toBeNull();
    await click(toggle);
    expect(container.querySelector(".na-team-history-runs")).toBeNull();
    expect(onVisibleOrder).toHaveBeenLastCalledWith([lead.key]);
    expect(onSelect).not.toHaveBeenCalled();
    await mount([lead], { teams: indexTeams([empty]) });
    expect(container.querySelector(".na-child-count")).toBeNull();
  });

  it("opens primary workers and past runs together from the directory count", async () => {
    const lead = session({ nativeId: "lead", title: "混合主任务", cwd: String.raw`D:\work\alpha`, lastActivityAt: recent(1) });
    const currentW = session({ nativeId: "cur", title: "当前工人", cwd: String.raw`D:\work\alpha`, lastActivityAt: recent(1) });
    const histW1 = session({ nativeId: "h1", title: "历史工人一", cwd: String.raw`D:\work\alpha`, lastActivityAt: recent(5) });
    const histW2 = session({ nativeId: "h2", title: "历史工人二", cwd: String.raw`D:\work\alpha`, lastActivityAt: recent(6) });
    const runs: CliTeamRunView[] = [
      {
        id: "run-old",
        leadKey: lead.key,
        title: "旧协作",
        status: "finished",
        limit: 5,
        createdAt: recent(10),
        updatedAt: recent(5),
        finishedAt: recent(5),
        workers: [
          { id: "wh1", runId: "run-old", name: "w-old-1", engine: "codex", sessionKey: histW1.key, cwd: String.raw`D:\work\alpha`, role: "实现", title: "历史工人一", permissions: "full", status: "reported", createdAt: recent(10), updatedAt: recent(5) },
          { id: "wh2", runId: "run-old", name: "w-old-2", engine: "codex", sessionKey: histW2.key, cwd: String.raw`D:\work\alpha`, role: "审查", title: "历史工人二", permissions: "readonly", status: "reported", createdAt: recent(10), updatedAt: recent(6) },
        ],
      },
      {
        id: "run-cur",
        leadKey: lead.key,
        title: "新协作",
        status: "active",
        limit: 5,
        createdAt: recent(2),
        updatedAt: recent(1),
        workers: [
          { id: "wc1", runId: "run-cur", name: "w-cur-1", engine: "agy", sessionKey: currentW.key, cwd: String.raw`D:\work\alpha`, role: "实现", title: "当前工人", permissions: "full", status: "running", createdAt: recent(2), updatedAt: recent(1) },
        ],
      },
    ];
    await mount([lead, currentW, histW1, histW2], { teams: indexTeams(runs) });
    const pill = container.querySelector<HTMLButtonElement>('.na-project .cli-row[data-parent="1"] button.na-child-count');
    expect(pill?.textContent).toBe("1");
    await click(pill);
    expect(container.querySelector(".na-team-history-toggle")).toBeNull();
    expect(container.textContent).not.toContain("历史协作");
    expect(container.querySelector(".na-team-history-run-count")?.textContent).toBe("2 人");
    expect(titles()).toEqual(["混合主任务", "当前工人"]);
    await click(pill);
    expect(titles()).toEqual(["混合主任务"]);
    expect(container.querySelector(".na-team-history-runs")).toBeNull();
  });

  it.each(["0", "1"])("keeps the current task and historical deliveries separate in list mode %s", async mode => {
    localStorage.setItem("nexagent.timeSort", mode);
    const lead = session({ nativeId: "lead", title: "主任务", lastActivityAt: recent(2) });
    const worker = session({ nativeId: "work", engine: "codex", title: "原生标题", lastActivityAt: recent(1) });
    const oldRun: CliTeamRunView = {
      id: "old", leadKey: lead.key, status: "finished", limit: 5, title: "旧协作", summary: "旧交付",
      createdAt: recent(12), updatedAt: recent(10), finishedAt: recent(10),
      workers: [{
        id: "member", runId: "old", name: "codex-1", engine: "codex", role: "审查", title: "旧审查任务",
        sessionKey: worker.key, cwd: worker.cwd, status: "reported", permissions: "readonly", summary: "旧审查报告",
        createdAt: recent(12), updatedAt: recent(10),
      }],
    };
    const activeRun: CliTeamRunView = {
      id: "new", leadKey: lead.key, status: "active", limit: 5, title: "本场协作",
      createdAt: recent(4), updatedAt: recent(1),
      workers: [{ ...oldRun.workers[0]!, runId: "new", role: "实现", title: "本场任务", summary: "本场进度", status: "running" }],
    };
    const onVisibleOrder = vi.fn();
    const workbench = new Map<CliSessionKey, WorkbenchMeta>([[worker.key, { title: "旧审查任务", kind: "worker" }]]);
    await mount([lead, worker], { teams: indexTeams([activeRun, oldRun]), workbench, onVisibleOrder });
    const pill = container.querySelector(".na-child-count");
    expect(pill?.textContent).toBe("1");
    await click(pill);
    expect(titles()).toEqual(["主任务", "本场任务"]);
    expect(container.querySelector(".na-worker-line")?.textContent).toContain("实现");
    expect(container.querySelector(".na-team-history-toggle")).toBeNull();
    const details = container.querySelector<HTMLDetailsElement>(".na-team-history-run")!;
    expect(details.open).toBe(false);
    await click(details.querySelector("summary"));
    expect(details.textContent).toContain("旧交付");
    expect(details.textContent).toContain("旧审查报告");
    expect(details.querySelector('.na-team-report .na-team-status[data-tone="reported"]')?.textContent).toBe("已汇报");
    expect(details.textContent).not.toContain("本场进度");
    expect(details.querySelector("button, [data-session-key]")).toBeNull();
    expect(onSelect).not.toHaveBeenCalled();
    expect(onVisibleOrder).toHaveBeenLastCalledWith([lead.key, worker.key]);
    expect(container.querySelectorAll(`[data-session-key="${worker.key}"]`)).toHaveLength(1);

    await search("旧审查任务");
    expect(titles()).toEqual(["主任务"]);
    expect(container.querySelector(".na-team-history-run")?.textContent).toContain("旧审查报告");
    await search("");

    const finished: CliTeamRunView = {
      ...activeRun, status: "finished", finishedAt: now,
      workers: [{ ...activeRun.workers[0]!, status: "reported" }],
    };
    const teams = indexTeams([oldRun, finished]);
    const attention: AttentionSnapshot = {
      byKey: new Map([[worker.key, { key: worker.key, phase: "done", rank: 20, since: now, counted: false }]]),
      needsYou: 0, unread: 0,
    };
    await mount([lead], { teams, onVisibleOrder });
    expect(container.querySelector(".na-child-count")?.textContent).toBe("2");
    expect(container.querySelector(".na-team-history-toggle")).toBeNull();
    expect([...container.querySelectorAll(".na-team-history-run-head strong")].map(el => el.textContent)).toEqual(["本场协作", "旧协作"]);
    expect(onVisibleOrder).toHaveBeenLastCalledWith([lead.key]);
    await mount([lead, worker], { teams, attention, onVisibleOrder });
    expect(titles()).toEqual(["主任务"]);
    // A selected native session stays reachable without turning its old result into a root unread.
    await mount([lead, worker], { teams, attention, selectedKey: worker.key, onVisibleOrder });
    expect(container.querySelectorAll(`[data-session-key="${worker.key}"]`)).toHaveLength(1);
    expect(container.querySelector(".na-section-label")).toBeNull();
    expect(container.querySelectorAll('.na-team-report .na-team-status[data-tone="reported"]')).toHaveLength(2);
  });

  it("keeps child session order stable inside a parent in desktop recent view when an older child becomes active", async () => {
    localStorage.setItem("nexagent.timeSort", "1");
    const lead = session({ nativeId: "lead", title: "主任务", cwd: String.raw`D:\work\alpha`, createdAt: recent(30), lastActivityAt: recent(30) });
    const first = forked("lead", { nativeId: "c1", title: "子一", cwd: String.raw`D:\work\alpha`, createdAt: recent(20), lastActivityAt: recent(20) });
    const second = forked("lead", { nativeId: "c2", title: "子二", cwd: String.raw`D:\work\alpha`, createdAt: recent(10), lastActivityAt: recent(10) });
    const other = session({ nativeId: "other", title: "其他会话", cwd: String.raw`D:\work\beta`, createdAt: recent(5), lastActivityAt: recent(5) });

    await mount([lead, first, second, other]);
    await expandChildren();
    expect(titles()).toEqual(["其他会话", "主任务", "子二", "子一"]);

    // Earlier-created child emits newer activity: whole parent branch rises, but children keep createdAt order.
    await mount([
      lead,
      { ...first, lastActivityAt: now },
      second,
      other,
    ]);
    expect(titles()).toEqual(["主任务", "子二", "子一", "其他会话"]);
  });

  it("paginates recent roots by 60, preserves full visibleOrder for keyboard stepping, and auto-expands on direct jump past page 1", async () => {
    localStorage.setItem("nexagent.timeSort", "1");
    vi.stubGlobal("IntersectionObserver", undefined);
    const rows: Row[] = [];
    for (let i = 0; i < 65; i++) {
      rows.push(session({ nativeId: `r${i}`, title: `会话 ${i}`, cwd: String.raw`D:\work\alpha`, createdAt: recent(100 - i), lastActivityAt: recent(100 - i) }));
    }
    const lastOrder: CliSessionKey[][] = [];
    await mount(rows, { onVisibleOrder: (keys) => lastOrder.push(keys) });

    // Initial page renders 60 roots, while keyboard visibleOrder retains all 65.
    expect(titles()).toHaveLength(60);
    expect(lastOrder.at(-1)).toHaveLength(65);
    expect(older()?.textContent).toContain("剩余 5");

    // Directly selecting root #64 (outside page 1, without IntersectionObserver) expands limit and mounts it.
    const oldest = rows[0]!;
    await mount(rows, { selectedKey: oldest.key, onVisibleOrder: (keys) => lastOrder.push(keys) });
    expect(titles()).toHaveLength(65);
    expect(container.querySelector(`[data-session-key="${oldest.key}"]`)).not.toBeNull();
  });

  it("does not auto-scroll or expand past page 1 for a persisted selection on phone viewports", async () => {
    const media = window.matchMedia.bind(window);
    const match = vi.spyOn(window, "matchMedia").mockImplementation(query =>
      media(query === "(max-width: 720px)" ? "(min-width: 0px)" : query));
    const scroll = vi.spyOn(Element.prototype, "scrollIntoView");
    vi.stubGlobal("IntersectionObserver", undefined);
    try {
      const rows: Row[] = [];
      for (let i = 0; i < 65; i++) {
        rows.push(session({ nativeId: `m${i}`, title: `手机会话 ${i}`, cwd: String.raw`D:\work\alpha`, createdAt: recent(100 - i), lastActivityAt: recent(100 - i) }));
      }
      const oldest = rows[0]!;
      await mount(rows, { selectedKey: oldest.key });
      expect(titles()).toHaveLength(60);
      expect(container.querySelector(`[data-session-key="${oldest.key}"]`)).toBeNull();
      expect(scroll).not.toHaveBeenCalled();

      // Switching between 最近 and 目录 or changing selection on narrow viewports still never yanks scroll.
      const modeButtons = () => [...container.querySelectorAll<HTMLButtonElement>(".na-mode-seg button")];
      await click(modeButtons()[1]);
      await click(modeButtons()[0]);
      await mount(rows, { selectedKey: rows[1]!.key });
      expect(titles()).toHaveLength(60);
      expect(scroll).not.toHaveBeenCalled();
    } finally {
      scroll.mockRestore();
      match.mockRestore();
    }
  });

  it("does not auto-scroll on initial desktop mount with a persisted selection, but scrolls when selection changes afterward", async () => {
    localStorage.setItem("nexagent.timeSort", "1");
    const scroll = vi.spyOn(Element.prototype, "scrollIntoView");
    vi.stubGlobal("IntersectionObserver", undefined);
    try {
      const rows: Row[] = [];
      for (let i = 0; i < 65; i++) {
        rows.push(session({ nativeId: `d${i}`, title: `桌面会话 ${i}`, cwd: String.raw`D:\work\alpha`, createdAt: recent(100 - i), lastActivityAt: recent(100 - i) }));
      }
      const oldest = rows[0]!;
      const secondOldest = rows[1]!;

      // Initial mount with a persisted selection must not scroll the sidebar away from the top.
      await mount(rows, { selectedKey: oldest.key });
      expect(scroll).not.toHaveBeenCalled();

      // A subsequent external selection change (e.g. keyboard stepping) scrolls the target into view once.
      await mount(rows, { selectedKey: secondOldest.key });
      expect(scroll).toHaveBeenCalledTimes(1);
      expect(scroll.mock.contexts[0]).toBe(container.querySelector(`[data-session-key="${secondOldest.key}"]`));
    } finally {
      scroll.mockRestore();
    }
  });

  it("strips volatile live team stats in pane projection while preserving alerts, permissions, and empty-worker active runs", () => {
    const baseRun: CliTeamRunView = {
      id: "run-1",
      leadKey: "d1:claude:lead",
      title: "协作",
      status: "active",
      limit: 4,
      limitHit: "并发已满",
      heldCount: 1,
      workers: [{
        id: "w1",
        runId: "run-1",
        name: "codex-1",
        engine: "codex",
        sessionKey: "d1:codex:w1",
        cwd: "/w",
        title: "审查",
        permissions: "readonly",
        status: "running",
        context: { used: 100, window: 1000 },
        stats: { elapsedMs: 1200, tokens: 500 },
        createdAt: 100,
        updatedAt: 200,
      }],
      createdAt: 100,
      updatedAt: 200,
    };
    const statsOnlyUpdate: CliTeamRunView = {
      ...baseRun,
      updatedAt: 5000,
      workers: [{ ...baseRun.workers[0]!, context: { used: 900, window: 1000 }, stats: { elapsedMs: 9900, tokens: 4500 }, updatedAt: 5000 }],
    };
    expect(JSON.stringify(projectTeamRunsForPane([baseRun]))).toBe(JSON.stringify(projectTeamRunsForPane([statsOnlyUpdate])));

    const alertChange: CliTeamRunView = { ...baseRun, heldCount: 2 };
    expect(JSON.stringify(projectTeamRunsForPane([baseRun]))).not.toBe(JSON.stringify(projectTeamRunsForPane([alertChange])));

    const emptyActiveRun: CliTeamRunView = { ...baseRun, workers: [] };
    expect(projectTeamRunsForPane([emptyActiveRun])?.[0]?.limitHit).toBe("并发已满");

    const attA: CliAttentionView = { key: "d1:claude:a", phase: "done", rank: 20, counted: false, since: 100, pendingResult: true };
    const attB: CliAttentionView = { ...attA, since: 200 };
    expect(sameAttentionView(attA, { ...attA })).toBe(true);
    expect(sameAttentionView(attA, attB)).toBe(false);
  });
});

describe("content search", () => {
  it("matches real branch names without indexing a missing branch as 未记录分支", async () => {
    await mount([
      session({ nativeId: "a", title: "已检出", gitBranch: "新分支", lastActivityAt: recent(1) }),
      session({ nativeId: "b", title: "无仓库", lastActivityAt: recent(2) }),
    ]);
    await search("分支");
    expect(titles()).toEqual(["已检出"]);
  });

  it("finds a session by what was said in it and shows the matching line", async () => {
    vi.useFakeTimers();
    try {
      const rows = [
        session({ nativeId: "a", title: "甲", cwd: String.raw`D:\work\alpha`, lastActivityAt: recent(1) }),
        session({ nativeId: "b", title: "乙", cwd: String.raw`D:\work\beta`, lastActivityAt: recent(2) }),
      ];
      searchSessions.mockResolvedValue([{ key: rows[1].key, snippet: "…把登录页改成扫码…" }]);
      await mount(rows);
      await search("扫码");
      await act(async () => { await vi.advanceTimersByTimeAsync(350); });
      expect(searchSessions).toHaveBeenCalledWith("扫码", expect.anything());
      expect(titles()).toEqual(["乙"]);
      expect(container.querySelector(".na-snippet")?.textContent).toBe("…把登录页改成扫码…");
    } finally { vi.useRealTimers(); }
  });
});

describe("project manager dialog", () => {
  async function openProjectManager() {
    const entry = container.querySelector<HTMLButtonElement>("button.na-manage-projects-link");
    expect(entry?.textContent).toBe("管理项目");
    await click(entry);
    const dialog = document.body.querySelector<HTMLElement>('[role="dialog"][aria-label="管理项目"]')!;
    expect(dialog).not.toBeNull();
    return dialog;
  }

  it("merges same-name folders like the sidebar, hides all picked sessions in one batch, and uses pointer drag instead of HTML5 draggable", async () => {
    const onHideProjectSessions = vi.fn<(deviceId: string, sessions: readonly Row[], hidden: boolean) => Promise<void>>(async () => {});
    const rows = [
      session({ nativeId: "td1", title: "一", cwd: String.raw`D:\work\TokenDance`, lastActivityAt: recent(1) }),
      session({ nativeId: "td2", title: "二", cwd: String.raw`C:\alt\TokenDance`, lastActivityAt: recent(2) }),
      session({ nativeId: "td3", title: "三", cwd: String.raw`E:\bak\tokendance`, lastActivityAt: recent(3) }),
      session({ nativeId: "mv1", title: "四", cwd: String.raw`D:\work\make_video`, lastActivityAt: recent(4) }),
      session({ nativeId: "mv2", title: "五", cwd: String.raw`C:\alt\make_video`, lastActivityAt: recent(5) }),
      session({ nativeId: "nd1", title: "六", cwd: String.raw`D:\work\nex_drama`, hidden: true, lastActivityAt: recent(6) }),
    ];
    await mount(rows, { onHideProjectSessions });

    const dialog = await openProjectManager();

    const pmRows = [...dialog.querySelectorAll<HTMLElement>(".na-pm-row")];
    expect(pmRows.map((row) => row.querySelector(".na-pm-name")?.textContent)).toEqual(["TokenDance", "make_video", "nex_drama"]);
    expect(pmRows.map((row) => row.querySelector(".na-pm-count")?.textContent)).toEqual(["3", "2", "1"]);
    // No HTML5 draggable attribute that triggers Android long-press image recognition.
    expect(pmRows.every((row) => row.getAttribute("draggable") === "false")).toBe(true);
    expect(pmRows[2].querySelector(".na-pm-flag")?.textContent).toBe("已隐藏");

    // Clicking the row toggles selection; batch hide passes every session of all selected projects in one call.
    await click(pmRows[0]);
    await click(pmRows[1]);
    const hideBtn = [...dialog.querySelectorAll<HTMLButtonElement>(".na-pm-footer button")].find((btn) => btn.textContent?.includes("隐藏"))!;
    const showBtn = [...dialog.querySelectorAll<HTMLButtonElement>(".na-pm-footer button")].find((btn) => btn.textContent?.includes("显示"))!;
    expect(hideBtn.textContent).toBe("隐藏 (2)");
    expect(hideBtn.disabled).toBe(false);
    expect(showBtn.disabled).toBe(true);

    await click(hideBtn);
    expect(onHideProjectSessions).toHaveBeenCalledTimes(1);
    const [, passedSessions, hiddenFlag] = onHideProjectSessions.mock.calls[0];
    expect(hiddenFlag).toBe(true);
    expect(passedSessions.map((entry: Row) => entry.nativeId).sort()).toEqual(["mv1", "mv2", "td1", "td2", "td3"]);
  });

  it("reorders merged and unremembered projects via pointer drag on the grip handle", async () => {
    const rows = [
      session({ nativeId: "a1", title: "甲", cwd: String.raw`D:\work\alpha`, lastActivityAt: recent(1) }),
      session({ nativeId: "b1", title: "乙", cwd: String.raw`D:\work\beta`, lastActivityAt: recent(2) }),
      session({ nativeId: "c1", title: "丙", cwd: String.raw`D:\work\gamma`, hidden: true, lastActivityAt: recent(3) }),
    ];
    await mount(rows);
    const dialog = await openProjectManager();
    const pmRows = [...dialog.querySelectorAll<HTMLElement>(".na-pm-row")];
    pmRows.forEach((row, index) => {
      row.getBoundingClientRect = () => ({ top: index * 44, bottom: index * 44 + 44, height: 44, left: 0, right: 300, width: 300, x: 0, y: index * 44, toJSON: () => ({}) });
    });

    const grip = pmRows[0].querySelector<HTMLButtonElement>(".na-pm-grip")!;
    await act(async () => {
      grip.dispatchEvent(new PointerEvent("pointerdown", { pointerId: 1, clientY: 22, button: 0, bubbles: true, cancelable: true }));
    });
    await act(async () => {
      window.dispatchEvent(new PointerEvent("pointermove", { pointerId: 1, clientY: 120, bubbles: true, cancelable: true }));
    });
    await act(async () => {
      window.dispatchEvent(new PointerEvent("pointerup", { pointerId: 1, clientY: 120, bubbles: true, cancelable: true }));
    });

    const saved = JSON.parse(localStorage.getItem("nexagent.projectOrder")!);
    expect(saved[device().id].slice(0, 3)).toEqual(["d:/work/beta", "d:/work/gamma", "d:/work/alpha"]);
  });
});

describe("cross-device directory session tree", () => {
  const dev1 = device({ id: "dev1", name: "办公室电脑" });
  const dev2 = device({ id: "dev2", name: "Mac Air" });

  async function mountMulti(
    devices: ReturnType<typeof device>[],
    sessions: Row[],
    options: {
      selectedKey?: CliSessionKey;
      pending?: Map<CliSessionKey, number>;
      teams?: TeamIndex;
      workbench?: Map<CliSessionKey, WorkbenchMeta>;
      onHideProjectSessions?: (deviceId: string, sessions: readonly Row[], hidden: boolean) => Promise<void>;
      onVisibleOrder?: (keys: CliSessionKey[]) => void;
    } = {},
  ) {
    await act(async () => {
      root.render(createElement(SessionList, {
        groups: groupSessions(devices, sessions, true),
        selectedKey: options.selectedKey ?? null,
        pending: options.pending,
        teams: options.teams,
        workbench: options.workbench,
        onWorkbenchAction: actions,
        onSelect,
        onNew,
        onHideProjectSessions: options.onHideProjectSessions,
        onVisibleOrder: options.onVisibleOrder,
        reloadSessions: async () => {},
      }));
    });
  }

  it("nests cross-device workers under a visible native lead without duplication or cross-device action leaks", async () => {
    const lead = session({
      deviceId: "dev1",
      engine: "codex",
      nativeId: "native-lead",
      title: "原生终端主会话",
      liveIn: "terminal",
      cwd: String.raw`D:\work\alpha`,
      lastActivityAt: recent(2),
    });
    const localWorker = session({
      deviceId: "dev1",
      engine: "agy",
      nativeId: "w-local",
      title: "本机实现",
      cwd: String.raw`D:\work\alpha-wt`,
      lastActivityAt: recent(1),
    });
    const remoteWorker = session({
      deviceId: "dev2",
      engine: "codex",
      nativeId: "w-remote",
      title: "远端审查",
      cwd: "/Users/me/beta",
      lastActivityAt: recent(1),
    });
    const run: CliTeamRunView = {
      id: "run-xdev",
      leadKey: lead.key,
      title: "跨设备协作",
      status: "active",
      limit: 5,
      createdAt: recent(5),
      updatedAt: recent(1),
      workers: [
        {
          id: "wl",
          runId: "run-xdev",
          name: "agy-1",
          engine: "agy",
          sessionKey: localWorker.key,
          cwd: localWorker.cwd,
          role: "实现",
          title: localWorker.title,
          permissions: "full",
          status: "running",
          createdAt: recent(4),
          updatedAt: recent(1),
        },
        {
          id: "wr",
          runId: "run-xdev",
          name: "codex-1",
          engine: "codex",
          deviceId: "dev2",
          sessionKey: remoteWorker.key,
          cwd: remoteWorker.cwd,
          role: "审查",
          title: remoteWorker.title,
          permissions: "readonly",
          status: "running",
          createdAt: recent(3),
          updatedAt: recent(1),
        },
      ],
    };
    const onHideProjectSessions = vi.fn<(deviceId: string, sessions: readonly Row[], hidden: boolean) => Promise<void>>(async () => {});
    const onVisibleOrder = vi.fn();

    await mountMulti([dev1, dev2], [lead, localWorker, remoteWorker], {
      teams: indexTeams([run]),
      onHideProjectSessions,
      onVisibleOrder,
    });

    // Only dev1's project renders; dev2 does not duplicate beta or show a bogus empty notice.
    expect(folders()).toEqual(["alpha"]);
    expect(container.querySelector(".cli-empty")).toBeNull();
    expect(onVisibleOrder).toHaveBeenLastCalledWith([lead.key]);

    // Expand lead's child branch and confirm both local & remote workers nest under lead without duplication.
    const pill = container.querySelector<HTMLButtonElement>('.na-project .cli-row[data-parent="1"] button.na-child-count');
    expect(pill?.textContent).toBe("2");
    await click(pill);

    expect(container.querySelectorAll(`[data-session-key="${remoteWorker.key}"]`)).toHaveLength(1);
    const remoteRow = container.querySelector<HTMLElement>(`[data-session-key="${remoteWorker.key}"]`)!;
    const localRow = container.querySelector<HTMLElement>(`[data-session-key="${localWorker.key}"]`)!;
    expect(remoteRow.getAttribute("data-level")).toBe("1");
    expect(remoteRow.querySelector(".na-worker-line")?.textContent).toContain("Mac Air");
    expect(localRow.querySelector(".na-worker-line")?.textContent).not.toContain("办公室电脑");
    // Cross-device sibling group must not allow HTML5 session drag/reorder.
    expect(remoteRow.getAttribute("draggable")).toBeNull();
    expect(localRow.getAttribute("draggable")).toBeNull();

    // Project "+" uses dev1 and dev1's cwd, never dev2's cwd.
    await click(container.querySelector('[aria-label="在 alpha 中新建会话"]'));
    expect(onNew).toHaveBeenCalledWith("dev1", String.raw`D:\work\alpha`);

    // Project hide passes only dev1's sessions, excluding the hosted dev2 worker.
    await click(container.querySelector('[aria-label="alpha 的项目操作"]'));
    const hideItem = [...document.body.querySelectorAll<HTMLButtonElement>('[role="menu"] button[role="menuitem"]')].find((el) => el.textContent?.includes("隐藏项目"))!;
    await click(hideItem);
    expect(onHideProjectSessions).toHaveBeenCalledTimes(1);
    const [hideDeviceId, hideRows, hiddenFlag] = onHideProjectSessions.mock.calls[0]!;
    expect(hideDeviceId).toBe("dev1");
    expect(hiddenFlag).toBe(true);
    expect(hideRows.map((entry: Row) => entry.key).sort()).toEqual([lead.key, localWorker.key].sort());
  });

  it.each(["0", "1"])("filters by the lead device and never promotes a worker, list mode %s", async mode => {
    localStorage.setItem("nexagent.timeSort", mode);
    const lead = session({
      deviceId: "dev1",
      engine: "claude",
      nativeId: "lead-1",
      title: "主控任务",
      cwd: String.raw`D:\work\alpha`,
      lastActivityAt: recent(2),
    });
    const remoteWorker = session({
      deviceId: "dev2",
      engine: "codex",
      nativeId: "w-remote",
      title: "远端工人",
      cwd: "/Users/me/beta",
      lastActivityAt: recent(1),
    });
    const makeRun = (status: CliTeamRunView["workers"][number]["status"] = "running"): CliTeamRunView => ({
      id: "run-xdev-2",
      leadKey: lead.key,
      title: "跨设备协作",
      status: "active",
      limit: 5,
      createdAt: recent(5),
      updatedAt: recent(1),
      workers: [{
        id: "wr",
        runId: "run-xdev-2",
        name: "codex-1",
        engine: "codex",
        deviceId: "dev2",
        sessionKey: remoteWorker.key,
        cwd: remoteWorker.cwd,
        role: "审查",
        title: remoteWorker.title,
        permissions: "readonly",
        status,
        createdAt: recent(3),
        updatedAt: recent(1),
      }],
    });

    const onVisibleOrder = vi.fn();
    const options = { teams: indexTeams([makeRun()]), selectedKey: remoteWorker.key,
      pending: new Map([[remoteWorker.key, 1]]), onVisibleOrder };
    await mountMulti([dev1, dev2], [lead, remoteWorker], options);
    const pills = () => [...container.querySelectorAll<HTMLButtonElement>(".na-device-pills button")];
    const mac = () => pills().find(btn => btn.textContent?.includes("Mac Air"))!;
    const win = () => pills().find(btn => btn.textContent?.includes("办公室电脑"))!;
    expect(mac().querySelector("small")?.textContent).toBe("0");
    expect(win().querySelector("small")?.textContent).toBe("1");
    await click(mac());
    expect(folders()).toEqual([]);
    expect(titles()).toEqual([]);
    expect(onVisibleOrder).toHaveBeenLastCalledWith([]);
    await search("远端工人");
    expect(titles()).toEqual([]);
    await search("");

    await click(win());
    expect(titles()).toEqual(["主控任务"]);
    await expandChildren();
    expect(titles()).toEqual(["主控任务", "远端工人"]);
    expect(onVisibleOrder).toHaveBeenLastCalledWith([lead.key, remoteWorker.key]);
    expect(container.querySelector('.cli-row[data-level="1"] .na-worker-line')?.textContent).toContain("Mac Air");
    await search("远端工人");
    expect(titles()).toEqual(["主控任务", "远端工人"]);
    await search("");
    await click(pills()[0]!);
    await mountMulti([dev1, dev2], [{ ...lead, archived: true }, remoteWorker], options);
    expect(titles()).toEqual([]);
    await mountMulti([dev2], [remoteWorker], options);
    expect(titles()).toEqual([]);
    expect(onVisibleOrder).toHaveBeenLastCalledWith([]);

    // With lead visible, archived / deleted / failed worker stays hidden and never bypasses visibility filters.
    await mountMulti([dev1, dev2], [lead, { ...remoteWorker, archived: true }], { teams: indexTeams([makeRun()]) });
    expect(container.querySelector(`[data-session-key="${remoteWorker.key}"]`)).toBeNull();
    expect(container.querySelector(".na-child-count")).toBeNull();

    const deletedMeta = new Map<CliSessionKey, WorkbenchMeta>([[remoteWorker.key, { title: remoteWorker.title, deleted: true }]]);
    await mountMulti([dev1, dev2], [lead, remoteWorker], { teams: indexTeams([makeRun()]), workbench: deletedMeta });
    expect(container.querySelector(`[data-session-key="${remoteWorker.key}"]`)).toBeNull();

    await mountMulti([dev1, dev2], [lead, remoteWorker], { teams: indexTeams([makeRun("failed")]) });
    expect(container.querySelector(`[data-session-key="${remoteWorker.key}"]`)).toBeNull();
  });

  it.each(["0", "1"])("keeps nested forks under their root across devices and folders on phone, mode %s", async mode => {
    const media = window.matchMedia.bind(window);
    vi.spyOn(window, "matchMedia").mockImplementation(query =>
      media(query === "(max-width: 720px)" ? "(min-width: 0px)" : query));
    localStorage.setItem("nexagent.mobileTimeSort", mode);
    const lead = session({ deviceId: "dev1", nativeId: "main", title: "主任务", cwd: "/a", lastActivityAt: recent(3) });
    const remote = session({ deviceId: "dev2", nativeId: "remote", title: "远程工人", cwd: "/b", lastActivityAt: recent(2) });
    const fork = forked("remote", { deviceId: "dev2", nativeId: "child", title: "子分支", cwd: "/c", lastActivityAt: recent(1) });
    const local = session({ deviceId: "dev2", nativeId: "local", title: "本机任务", cwd: "/d", lastActivityAt: recent(1) });
    const orphan = session({ deviceId: "dev2", nativeId: "orphan", title: "未绑定", lastActivityAt: recent(1) });
    const workbench = new Map<CliSessionKey, WorkbenchMeta>([
      [remote.key, { title: remote.title, kind: "worker", parent: lead.key }],
      [orphan.key, { title: orphan.title, parentId: "unresolved" }],
    ]);
    const rows = [fork, orphan, remote, local, lead];
    const index = indexSessionTree(rows, row => row.key === remote.key ? lead.key : row.key === fork.key ? remote.key : null);
    expect(index.roots.get(fork.key)).toBe(lead);
    await mountMulti([dev1, dev2], rows, { workbench });
    const chooseDevice = (name: string) => click([...container.querySelectorAll(".na-device-pills button")]
      .find(btn => btn.textContent?.includes(name))!);
    await chooseDevice("Mac Air");
    expect(titles()).toEqual(["本机任务"]);
    await chooseDevice("办公室电脑");
    expect(titles()).toEqual(["主任务"]);
    await search("子分支");
    expect(titles()).toEqual(["主任务", "远程工人", "子分支"]);
    expect(container.querySelectorAll('.cli-row[data-level="0"]')).toHaveLength(1);
    expect(container.querySelector('.cli-row[data-level="2"] .cli-row-title')?.textContent).toBe("子分支");
  });
});
