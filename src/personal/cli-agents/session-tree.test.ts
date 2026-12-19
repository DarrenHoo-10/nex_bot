// @vitest-environment happy-dom
// The project tree in the session list: grouping by normalized project, fork nesting,
// the earlier-history fold, search through the fold and which harnesses may fork.
import { act, createElement } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { CliSessionKey } from "../../../shared/cli-agents";
import { device, session } from "./fixtures";
import { groupSessions } from "./session-model";
import { SessionList, type WorkbenchActions, type WorkbenchMeta } from "./SessionList";
import { projectTeamRunsForPane, sameAttentionView } from "./CliAgentsWorkspace";
import type { CliAttentionView } from "./attention";
import type { CliTeamRunView } from "./team";

const searchSessions = vi.hoisted(() => vi.fn(async (_query: string, _signal?: AbortSignal): Promise<{ key: CliSessionKey; snippet: string }[]> => []));
const reorderSessions = vi.hoisted(() => vi.fn(async (_orders: readonly { key: CliSessionKey; sortOrder: number | null }[]) => ({ ok: true, count: _orders.length })));
vi.mock("./api", async (original) => ({ ...(await original<typeof import("./api")>()), searchSessions, reorderSessions }));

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
  device?: ReturnType<typeof device>;
  onHideProjectSessions?: (deviceId: string, sessions: readonly Row[], hidden: boolean) => Promise<void>;
  onVisibleOrder?: (keys: CliSessionKey[]) => void;
} = {}) {
  await act(async () => {
    root.render(createElement(SessionList, {
      groups: groupSessions([options.device ?? device()], sessions, true),
      selectedKey: options.selectedKey ?? null,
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

const click = (element: Element | null) => act(async () => { (element as HTMLElement).click(); });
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
  document.getSelection()?.removeAllRanges();
  container.remove();
  document.body.querySelectorAll('[role="menu"], .modal-backdrop').forEach((entry) => entry.remove());
  vi.unstubAllGlobals();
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
    const children = [...tops[0].querySelectorAll(":scope > .na-branch > .na-node")];
    expect(children.map((node) => node.querySelector(".cli-row-title")?.textContent)).toEqual(["分支新", "分支旧"]);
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
    expect(tops.map((node) => node.querySelector(".cli-row-title")?.textContent)).toEqual(["丁", "丙", "甲"]);
    expect(titles(tops[1].querySelector(":scope > .na-branch")!)).toEqual(["B"]);
  });

  it("keeps sessions reachable when forkOf forms a loop", async () => {
    await mount([
      forked("b", { nativeId: "a", title: "环甲", lastActivityAt: recent(2) }),
      forked("a", { nativeId: "b", title: "环乙", lastActivityAt: recent(1) }),
    ]);
    expect(titles().sort()).toEqual(["环乙", "环甲"].sort());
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
    expect(items.map((item) => item.textContent)).toEqual(["恢复会话", "查看会话 ID", "删除会话"]);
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
      expect([...container.querySelectorAll(".na-section-label")].map((el) => el.textContent)).toEqual(["进行中 · 1", "最近 · 1"]);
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
    expect(titles(project("main"))).toEqual(["主任务", "实现", "联调"]);
  });

  it("defaults to recent hierarchy on desktop when unset, folds branches, and switches between recent and directory", async () => {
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
    // The newest child lifts its parent branch to the top and nests under it.
    expect(titles()).toEqual(["甲", "甲的分支", "乙"]);
    const tops = [...container.querySelectorAll(".na-flat > .na-node")];
    expect(tops).toHaveLength(2);
    expect(titles(tops[0].querySelector(":scope > .na-branch")!)).toEqual(["甲的分支"]);
    expect(tops[0].querySelector(":scope > .cli-row .na-row-context")?.textContent).toBe("alpha");
    expect(tops[0].querySelector(":scope > .na-branch .na-row-context")).toBeNull();
    // Folding hides nested children; searching expands the matched path again.
    await click(tops[0].querySelector(":scope > .cli-row button.na-twist"));
    expect(titles()).toEqual(["甲", "乙"]);
    await search("分支");
    expect(titles()).toEqual(["甲", "甲的分支"]);
    await search("");
    expect(titles()).toEqual(["甲", "乙"]);
    await click(container.querySelector(".na-flat > .na-node > .cli-row button.na-twist"));
    expect(titles()).toEqual(["甲", "甲的分支", "乙"]);
    await click(modeButtons()[1]);
    expect(localStorage.getItem("nexagent.timeSort")).toBe("0");
    expect(folders()).toEqual(["alpha", "beta"]);
    await click(modeButtons()[0]);
    expect(localStorage.getItem("nexagent.timeSort")).toBe("1");
    expect(titles()).toEqual(["甲", "甲的分支", "乙"]);
  });

  it("keeps child session order stable inside a parent in desktop recent view when an older child becomes active", async () => {
    localStorage.setItem("nexagent.timeSort", "1");
    const lead = session({ nativeId: "lead", title: "主任务", cwd: String.raw`D:\work\alpha`, createdAt: recent(30), lastActivityAt: recent(30) });
    const first = forked("lead", { nativeId: "c1", title: "子一", cwd: String.raw`D:\work\alpha`, createdAt: recent(20), lastActivityAt: recent(20) });
    const second = forked("lead", { nativeId: "c2", title: "子二", cwd: String.raw`D:\work\alpha`, createdAt: recent(10), lastActivityAt: recent(10) });
    const other = session({ nativeId: "other", title: "其他会话", cwd: String.raw`D:\work\beta`, createdAt: recent(5), lastActivityAt: recent(5) });

    await mount([lead, first, second, other]);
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

    await click(container.querySelector('[aria-label="管理项目"]'));
    const dialog = document.body.querySelector<HTMLElement>('[role="dialog"][aria-label="管理项目"]')!;
    expect(dialog).not.toBeNull();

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
    await click(container.querySelector('[aria-label="管理项目"]'));
    const dialog = document.body.querySelector<HTMLElement>('[role="dialog"][aria-label="管理项目"]')!;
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
