// @vitest-environment happy-dom
// SessionList statuses and search with an attention snapshot present, the row
// menu's 取消派活, and peek / pin entry points (row menu + Spacebar).
import { act, createElement } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { CliSessionKey } from "../../../shared/cli-agents";
import type { AttentionSnapshot, CliAttentionView } from "./attention";
import { device, session } from "./fixtures";
import { groupSessions } from "./session-model";
import { indexTeams, type CliTeamRunView } from "./team";
import { SessionList, type SessionListProps } from "./SessionList";

const searchSessions = vi.hoisted(() => vi.fn(async (_query: string, _signal?: AbortSignal): Promise<{ key: CliSessionKey; snippet: string }[]> => []));
vi.mock("./api", async (original) => ({ ...(await original<typeof import("./api")>()), searchSessions }));

const ranks = { error: 0, needs_you: 10, decide: 11, asked: 15, done: 20, working: 30, dispatched: 31, completed: 40, failed: 40, cancelled: 40, idle: 40 } as const;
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
  options: Partial<Pick<SessionListProps, "attention" | "selectedKey" | "teams" | "pending" | "onSelect" | "onVisibleOrder" | "onPeek" | "onPin" | "canSpacePeek" | "onWorkbenchAction">> = {},
) {
  await act(async () => {
    root.render(createElement(SessionList, {
      groups: groupSessions([device()], sessions, true),
      selectedKey: options.selectedKey ?? null,
      attention: options.attention,
      teams: options.teams,
      pending: options.pending,
      onSelect: options.onSelect ?? onSelect,
      onVisibleOrder: options.onVisibleOrder,
      onPeek: options.onPeek,
      onPin: options.onPin,
      canSpacePeek: options.canSpacePeek,
      onWorkbenchAction: options.onWorkbenchAction,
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
  localStorage.setItem("nexagent.timeSort", "0");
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
  it("renders Layout D default view with Now surface, projectName groups, 4-row fold, duplicate-title overflow briefs, Other fold, and search auto-expand", async () => {
    localStorage.setItem("nexagent.timeSort", "1");
    const sWait = row("wait", "等待批准命令", {
      cwd: "/work/alpha",
      projectName: "Alpha",
      state: "waiting",
      waitingFor: "等待批准命令执行",
      brief: "准备执行上线脚本",
      briefKind: "done",
      lastActivityAt: recent - 10,
    });
    const sRun = row("run", "侧边栏布局联调", {
      cwd: "/work/demo_app",
      projectName: "DemoApp",
      state: "running",
      brief: "正在验证深浅色截图。",
      briefKind: "done",
      lastActivityAt: recent,
    });
    const sOpen = row("open", "多账号切换", {
      cwd: "/work/demo_app",
      projectName: "DemoApp",
      brief: "还差：真机验证待确认",
      briefKind: "open",
      lastActivityAt: recent - 500,
    });
    const sErr = row("err", "新建会话排查", {
      cwd: "/work/demo_app",
      projectName: "DemoApp",
      brief: "出错了 · 403",
      briefKind: "error",
      lastActivityAt: recent - 400,
    });
    const sDup1 = row("dup1", "重复标题任务", {
      cwd: "/work/demo_app",
      projectName: "DemoApp",
      brief: "第一条重复任务结论。",
      briefKind: "done",
      lastActivityAt: recent - 100,
    });
    const sDone3 = row("done3", "第三条已完成", {
      cwd: "/work/demo_app",
      projectName: "DemoApp",
      brief: "已完成第三条。",
      briefKind: "done",
      lastActivityAt: recent - 200,
    });
    const sDup2 = row("dup2", "重复标题任务", {
      cwd: "/work/demo_app",
      projectName: "DemoApp",
      brief: "第二条重复任务结论。",
      briefKind: "done",
      lastActivityAt: recent - 600,
    });
    const sOverUnique = row("over", "较早的普通任务", {
      cwd: "/work/demo_app",
      projectName: "DemoApp",
      brief: "旧任务概览不应在折叠区显示。",
      briefKind: "done",
      lastActivityAt: recent - 700,
    });
    const sAsked = row("asked", "等你回复确认方案", {
      cwd: "/tmp/scratch",
      brief: "要走方案 A 还是方案 B？",
      briefKind: "done",
      lastActivityAt: recent - 20,
    });
    const sOther = row("other", "临时目录随手问", {
      cwd: "/tmp/scratch",
      brief: "已回答完毕。",
      briefKind: "done",
      lastActivityAt: recent - 800,
    });

    await mount([sRun, sWait, sAsked, sOpen, sErr, sDup1, sDone3, sDup2, sOverUnique, sOther], {
      attention: snapshotOf(view(sWait, "needs_you"), view(sAsked, "asked", { mobilePreview: "要走方案 A 还是方案 B？" }), view(sRun, "working")),
    });

    // 1. Now section: waiting (including phase="asked") sorted before running, shows project name and brief, not repeated below.
    const nowRows = [...container.querySelectorAll<HTMLElement>(".na-d-now .cli-row")];
    expect(nowRows.map((el) => el.dataset.sessionKey)).toEqual([sWait.key, sAsked.key, sRun.key]);
    expect(nowRows[0]!.querySelector(".na-d-now-project")?.textContent).toBe("Alpha");
    expect(nowRows[1]!.querySelector(".na-d-progress")?.textContent).toContain("在问你");
    expect(nowRows[2]!.querySelector(".na-d-brief")?.textContent).toBe("正在验证深浅色截图。");

    // 2. DemoApp group: bold header + "1 件没做完", default 4 rows (priority-picked open/err/dup1/done3, then sorted newest-first!) + "另外 2 个" toggle; Alpha absent since only session is in Now.
    const groupHeads = [...container.querySelectorAll<HTMLElement>(".na-d-group:not(.na-d-other) .na-d-group-head")];
    expect(groupHeads).toHaveLength(1);
    expect(groupHeads[0]!.querySelector(".na-d-group-name")?.textContent).toBe("DemoApp");
    expect(groupHeads[0]!.querySelector(".na-d-group-open")?.textContent).toBe("1 件没做完");
    const demoRows = [...container.querySelectorAll<HTMLElement>('.na-d-group[data-project-group="DemoApp"] .cli-row')];
    expect(demoRows.map((el) => el.dataset.sessionKey)).toEqual([sDup1.key, sDone3.key, sErr.key, sOpen.key]);

    const openRow = container.querySelector<HTMLElement>(`[data-session-key="${sOpen.key}"]`)!;
    expect(openRow.querySelector('.na-d-brief[data-kind="open"] .na-d-open-dot')).toBeTruthy();
    expect(openRow.querySelector('.na-d-flow-wrap[data-flow="brief"] .na-d-flow-meta')).toBeTruthy();
    const errRow = container.querySelector<HTMLElement>(`[data-session-key="${sErr.key}"]`)!;
    expect(errRow.querySelector('.na-d-brief[data-kind="error"]')?.textContent).toBe("出错了 · 403");

    const foldBtn = container.querySelector<HTMLButtonElement>(".na-d-group:not(.na-d-other) .na-d-fold-toggle")!;
    expect(foldBtn.textContent).toContain("另外 2 个");
    expect(container.querySelector(`[data-session-key="${sDup2.key}"]`)).toBeNull();
    expect(container.querySelector(`[data-session-key="${sOverUnique.key}"]`)).toBeNull();

    // 3. Other group folded at bottom as "其他 · 1 个".
    const otherToggle = container.querySelector<HTMLButtonElement>(".na-d-other-toggle")!;
    expect(otherToggle.textContent).toContain("其他 · 1 个");
    expect(container.querySelector(`[data-session-key="${sOther.key}"]`)).toBeNull();

    // 4. Expanding DemoApp reveals overflow: duplicate-title row keeps brief ("default"), unique row is compact without brief.
    await click(foldBtn);
    expect(foldBtn.textContent).toContain("收起另外 2 个");
    const dup2El = container.querySelector<HTMLElement>(`[data-session-key="${sDup2.key}"]`)!;
    expect(dup2El.dataset.dVariant).toBe("default");
    expect(dup2El.querySelector(".na-d-brief")?.textContent).toBe("第二条重复任务结论。");
    const overEl = container.querySelector<HTMLElement>(`[data-session-key="${sOverUnique.key}"]`)!;
    expect(overEl.dataset.dVariant).toBe("compact");
    expect(overEl.querySelector(".na-d-brief")).toBeNull();

    // Collapse back and confirm localStorage persistence + auto-expand on search.
    await click(foldBtn);
    expect(container.querySelector(`[data-session-key="${sOverUnique.key}"]`)).toBeNull();
    await click(container.querySelector('[aria-label="搜索会话"]'));
    const searchInput = container.querySelector<HTMLInputElement>('input[aria-label="搜索会话"]')!;
    await act(async () => {
      const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!;
      setter.call(searchInput, "临时目录");
      searchInput.dispatchEvent(new Event("input", { bubbles: true }));
    });
    expect(container.querySelector(`[data-session-key="${sOther.key}"]`)).toBeTruthy();
  });

  it("demotes cold >7d projects into Other, shows weakened projectName when expanded, and keeps them searchable", async () => {
    localStorage.setItem("nexagent.timeSort", "1");
    const day = 24 * 3_600_000;
    const sActive = row("act", "近期会话", {
      cwd: "/work/demo_app",
      projectName: "DemoApp",
      brief: "近期工作进展。",
      briefKind: "done",
      lastActivityAt: recent - 3_600_000,
    });
    const sNoBrief = row("nobrief", "无概览长标题验证右下角让位", {
      cwd: "/work/demo_app",
      projectName: "DemoApp",
      lastActivityAt: recent - 2 * 3_600_000,
    });
    const sCold = row("cold", "旧仓库脚本整理", {
      cwd: "/work/old_repo",
      projectName: "LegacyLab",
      brief: "十天前已归档。",
      briefKind: "done",
      lastActivityAt: recent - 10 * day,
    });
    const sLoose = row("loose", "随手问一句", {
      cwd: "/tmp/scratch",
      lastActivityAt: recent - 9 * day,
    });

    await mount([sActive, sNoBrief, sCold, sLoose]);

    // Only DemoApp is a standalone group; LegacyLab (>7d, no open/error/unread/now) is folded into Other with loose.
    const groupNames = [...container.querySelectorAll<HTMLElement>(".na-d-group:not(.na-d-other) .na-d-group-name")].map((el) => el.textContent);
    expect(groupNames).toEqual(["DemoApp"]);
    const otherToggle = container.querySelector<HTMLButtonElement>(".na-d-other-toggle")!;
    expect(otherToggle.textContent).toContain("其他 · 2 个");

    // Row without brief places flow-meta directly on title flow wrap.
    const noBriefEl = container.querySelector<HTMLElement>(`[data-session-key="${sNoBrief.key}"]`)!;
    expect(noBriefEl.querySelector('.na-d-flow-wrap[data-flow="title"] .na-d-flow-meta')).toBeTruthy();

    // Expanding Other shows weakened project name on demoted LegacyLab row, and omits it on loose row.
    await click(otherToggle);
    const coldEl = container.querySelector<HTMLElement>(`[data-session-key="${sCold.key}"]`)!;
    expect(coldEl.querySelector(".na-d-now-project")?.textContent).toBe("LegacyLab");
    const looseEl = container.querySelector<HTMLElement>(`[data-session-key="${sLoose.key}"]`)!;
    expect(looseEl.querySelector(".na-d-now-project")).toBeNull();

    // Collapse Other and search by projectName "LegacyLab" -> still found and auto-expanded!
    await click(otherToggle);
    expect(container.querySelector(`[data-session-key="${sCold.key}"]`)).toBeNull();
    await click(container.querySelector('[aria-label="搜索会话"]'));
    const searchInput = container.querySelector<HTMLInputElement>('input[aria-label="搜索会话"]')!;
    await act(async () => {
      const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!;
      setter.call(searchInput, "LegacyLab");
      searchInput.dispatchEvent(new Event("input", { bubbles: true }));
    });
    expect(container.querySelector(`[data-session-key="${sCold.key}"]`)).toBeTruthy();
  });

  it("exposes Other directly when it is the only bucket, surfaces selected folded sessions without mutating expandedKeys, and keeps visibleOrder in sync", async () => {
    localStorage.setItem("nexagent.timeSort", "1");
    const renderedKeys = () =>
      [...container.querySelectorAll<HTMLElement>(".na-flat .cli-row")].map((el) => el.dataset.sessionKey as CliSessionKey);
    const orders: CliSessionKey[][] = [];
    const onVisibleOrder = (keys: CliSessionKey[]) => orders.push(keys);

    // 1. Only "其他" (no Now, no project groups): rows render directly in ordinary style without fold toggle.
    const loose1 = row("loose1", "临时对话一", { cwd: "/tmp/scratch", brief: "临时概览一。", briefKind: "done", lastActivityAt: recent - 10 });
    const loose2 = row("loose2", "临时对话二", { cwd: "/tmp/scratch", brief: "临时概览二。", briefKind: "done", lastActivityAt: recent - 20 });
    await mount([loose1, loose2], { onVisibleOrder });

    expect(container.querySelector(".na-d-other-toggle")).toBeNull();
    expect(renderedKeys()).toEqual([loose1.key, loose2.key]);
    expect(orders.at(-1)).toEqual([loose1.key, loose2.key]);
    for (const s of [loose1, loose2]) {
      const el = container.querySelector<HTMLElement>(`[data-session-key="${s.key}"]`)!;
      expect(el.dataset.dVariant).toBe("default");
      expect(el.classList.contains("is-d-muted")).toBe(false);
      expect(el.querySelector(".na-d-brief")?.textContent).toBe(s.brief);
    }

    // 2. Named project group (6 rows) + Other (2 rows): selecting a folded overflow row surfaces it before the fold toggle and decrements folded count.
    const gRows = Array.from({ length: 6 }, (_, i) =>
      row(`g${i + 1}`, `项目任务 ${i + 1}`, {
        cwd: "/work/alpha",
        projectName: "Alpha",
        brief: `项目概览 ${i + 1}。`,
        briefKind: "done",
        lastActivityAt: recent - (i + 1) * 100,
      }),
    );
    const all = [...gRows, loose1, loose2];

    await mount(all, { selectedKey: gRows[5]!.key, onVisibleOrder });
    const alphaSection = container.querySelector<HTMLElement>('.na-d-group[data-project-group="Alpha"]')!;
    const alphaToggle = alphaSection.querySelector<HTMLButtonElement>(".na-d-fold-toggle")!;
    expect(alphaToggle.textContent).toContain("另外 1 个");
    expect(container.querySelector<HTMLButtonElement>(".na-d-other-toggle")?.textContent).toContain("其他 · 2 个");
    const expectedWithSelectedOverflow = [gRows[0]!.key, gRows[1]!.key, gRows[2]!.key, gRows[3]!.key, gRows[5]!.key];
    expect(renderedKeys()).toEqual(expectedWithSelectedOverflow);
    expect(orders.at(-1)).toEqual(expectedWithSelectedOverflow);
    const promotedOverflowEl = alphaSection.querySelector<HTMLElement>(`[data-session-key="${gRows[5]!.key}"]`)!;
    expect(promotedOverflowEl.dataset.dVariant).toBe("default");
    expect(promotedOverflowEl.classList.contains("is-d-muted")).toBe(false);
    expect(promotedOverflowEl.querySelector(".na-d-brief")?.textContent).toBe("项目概览 6。");
    expect(Boolean(promotedOverflowEl.compareDocumentPosition(alphaToggle) & Node.DOCUMENT_POSITION_FOLLOWING)).toBe(true);
    expect(localStorage.getItem("nexagent.sidebarExpandedGroups")).toBeNull();

    // 3. Selecting a session inside folded Other surfaces it before the Other fold toggle and decrements Other count by 1.
    await mount(all, { selectedKey: loose2.key, onVisibleOrder });
    expect(container.querySelector<HTMLButtonElement>('.na-d-group[data-project-group="Alpha"] .na-d-fold-toggle')?.textContent).toContain("另外 2 个");
    const otherSection = container.querySelector<HTMLElement>(".na-d-other")!;
    const otherToggle = otherSection.querySelector<HTMLButtonElement>(".na-d-other-toggle")!;
    expect(otherToggle.textContent).toContain("其他 · 1 个");
    const expectedWithSelectedOther = [gRows[0]!.key, gRows[1]!.key, gRows[2]!.key, gRows[3]!.key, loose2.key];
    expect(renderedKeys()).toEqual(expectedWithSelectedOther);
    expect(orders.at(-1)).toEqual(expectedWithSelectedOther);
    const promotedOtherEl = otherSection.querySelector<HTMLElement>(`[data-session-key="${loose2.key}"]`)!;
    expect(promotedOtherEl.dataset.dVariant).toBe("default");
    expect(promotedOtherEl.classList.contains("is-d-muted")).toBe(false);
    expect(promotedOtherEl.querySelector(".na-d-brief")?.textContent).toBe("临时概览二。");
    expect(Boolean(promotedOtherEl.compareDocumentPosition(otherToggle) & Node.DOCUMENT_POSITION_FOLLOWING)).toBe(true);
    expect(localStorage.getItem("nexagent.sidebarExpandedGroups")).toBeNull();

    // 4. Switching selection away folds both previously surfaced sessions back.
    await mount(all, { selectedKey: gRows[0]!.key, onVisibleOrder });
    expect(container.querySelector<HTMLButtonElement>('.na-d-group[data-project-group="Alpha"] .na-d-fold-toggle')?.textContent).toContain("另外 2 个");
    expect(container.querySelector<HTMLButtonElement>(".na-d-other-toggle")?.textContent).toContain("其他 · 2 个");
    const expectedCollapsed = [gRows[0]!.key, gRows[1]!.key, gRows[2]!.key, gRows[3]!.key];
    expect(renderedKeys()).toEqual(expectedCollapsed);
    expect(orders.at(-1)).toEqual(expectedCollapsed);

    // 5. Selecting the sole overflow row (or sole Other row) reduces folded count to 0 and hides the fold toggle.
    await mount([...gRows.slice(0, 5), loose1], { selectedKey: gRows[4]!.key, onVisibleOrder });
    expect(container.querySelector('.na-d-group[data-project-group="Alpha"] .na-d-fold-toggle')).toBeNull();
    expect(renderedKeys()).toEqual(gRows.slice(0, 5).map((s) => s.key));
    expect(orders.at(-1)).toEqual(gRows.slice(0, 5).map((s) => s.key));

    await mount([gRows[0]!, loose1], { selectedKey: loose1.key, onVisibleOrder });
    expect(container.querySelector(".na-d-other-toggle")).toBeNull();
    expect(renderedKeys()).toEqual([gRows[0]!.key, loose1.key]);
    expect(orders.at(-1)).toEqual([gRows[0]!.key, loose1.key]);

    // 6. Selecting a child session inside a folded overflow branch surfaces the whole parent branch before the fold toggle.
    const childOfG6 = row("g6-child", "子会话", {
      cwd: "/work/alpha",
      projectName: "Alpha",
      forkOf: gRows[5]!.nativeId,
      lastActivityAt: recent - 650,
    });
    await mount([...all, childOfG6], { selectedKey: childOfG6.key, onVisibleOrder });
    expect(container.querySelector<HTMLButtonElement>('.na-d-group[data-project-group="Alpha"] .na-d-fold-toggle')?.textContent).toContain("另外 1 个");
    expect(renderedKeys()).toEqual([gRows[0]!.key, gRows[1]!.key, gRows[2]!.key, gRows[3]!.key, gRows[5]!.key]);
    expect(orders.at(-1)).toEqual([gRows[0]!.key, gRows[1]!.key, gRows[2]!.key, gRows[3]!.key, gRows[5]!.key]);

    // 7. Expanding a group or Other while one of its sessions is selected renders no duplicate rows.
    await mount(all, { selectedKey: gRows[5]!.key, onVisibleOrder });
    await click(container.querySelector('.na-d-group[data-project-group="Alpha"] .na-d-fold-toggle'));
    const expandedAlphaKeys = renderedKeys();
    expect(expandedAlphaKeys).toEqual(gRows.map((s) => s.key));
    expect(new Set(expandedAlphaKeys).size).toBe(expandedAlphaKeys.length);
    expect(orders.at(-1)).toEqual(expandedAlphaKeys);
  });

  it("renders active collaboration worker titles in Layout D Now brief with waiting first, review dedup, no orange dot, and fallback when idle", async () => {
    localStorage.setItem("nexagent.timeSort", "1");
    const lead = row("lead", "重构协作主会话", {
      cwd: "/work/proj",
      projectName: "DemoApp",
      state: "running",
      brief: "上一轮答复里的一句旧话。",
      briefKind: "open",
      lastActivityAt: recent,
    });
    const run: CliTeamRunView = {
      id: "run-live",
      leadKey: lead.key,
      title: "重构协作主会话",
      status: "active",
      limit: 5,
      createdAt: recent - 10_000,
      updatedAt: recent,
      workers: [
        {
          id: "w-1",
          runId: "run-live",
          name: "agy-1",
          engine: "agy",
          sessionKey: "dev1:agy:w1",
          cwd: "/work/proj",
          role: "实现",
          title: "停止任务后立即释放、失败时支持重试",
          permissions: "full",
          status: "running",
          createdAt: recent - 5_000,
          updatedAt: recent - 1_000,
        },
        {
          id: "w-2",
          runId: "run-live",
          name: "agy-2",
          engine: "agy",
          sessionKey: "dev1:agy:w2",
          cwd: "/work/proj",
          role: "实现",
          title: "切换工作区时只关闭对应任务会话",
          permissions: "full",
          status: "waiting",
          createdAt: recent - 8_000,
          updatedAt: recent - 500,
        },
        {
          id: "w-rev",
          runId: "run-live",
          name: "codex-1",
          engine: "codex",
          sessionKey: "dev1:codex:r1",
          cwd: "/work/proj",
          role: "审查",
          title: "审查 · 停止任务后立即释放、失败时支持重试",
          permissions: "readonly",
          status: "running",
          createdAt: recent - 2_000,
          updatedAt: recent - 200,
        },
      ],
    };

    await mount([lead], { teams: indexTeams([run]) });

    const leadRow = container.querySelector<HTMLElement>(`.na-d-now [data-session-key="${lead.key}"]`)!;
    expect(leadRow).toBeTruthy();
    const briefEl = leadRow.querySelector<HTMLElement>(".na-d-brief")!;
    expect(briefEl.dataset.kind).toBe("done");
    expect(briefEl.querySelector(".na-d-open-dot")).toBeNull();
    expect(briefEl.textContent).toBe("切换工作区时只关闭对应任务会话 · 停止任务后立即释放、失败时支持重试");
    expect(briefEl.querySelector(".na-d-brief-waiting")?.textContent).toBe("切换工作区时只关闭对应任务会话");

    // Hover card mirrors the same active worker brief in Layout D Now and omits stale brief from remaining.
    vi.useFakeTimers();
    try {
      await act(async () => {
        leadRow.dispatchEvent(new MouseEvent("mouseover", { bubbles: true }));
        await vi.advanceTimersByTimeAsync(450);
      });
      const hoverCard = document.body.querySelector<HTMLElement>(".na-hover-card")!;
      expect(hoverCard).toBeTruthy();
      expect(hoverCard.querySelector(".na-hover-brief")?.textContent).toBe("切换工作区时只关闭对应任务会话 · 停止任务后立即释放、失败时支持重试");
      expect(hoverCard.querySelector(".na-hover-waiting")?.textContent).toBe("切换工作区时只关闭对应任务会话");
      expect(hoverCard.textContent).not.toContain("上一轮答复里的一句旧话");
      expect(hoverCard.textContent).not.toContain("还差什么");
    } finally {
      vi.useRealTimers();
    }
  });

  it("gates repoRoot project fallback on legacy Core across grouping, row footer, aria-label, hover card, device switch, and search", async () => {
    localStorage.setItem("nexagent.timeSort", "1");
    const devA = device({ id: "dev-a", name: "主机甲", online: true });
    const devB = device({ id: "dev-b", name: "主机乙", online: true });

    // New Core: devA has a named project session; devB has only temp-dir sessions with repoRoot and no projectName.
    const namedOnA = row("named-a", "主机甲项目任务", {
      deviceId: devA.id,
      cwd: "/work/demo-app",
      repoRoot: "/work/demo-app",
      projectName: "DemoApp",
      brief: "项目进展正常。",
      briefKind: "done",
      lastActivityAt: recent - 1_000,
    });
    const tempNowOnB = row("tmp-now-b", "临时目录运行任务", {
      deviceId: devB.id,
      cwd: "/var/folders/aa/bb/T/run-1/work",
      repoRoot: "/var/folders/aa/bb/T/run-1/work",
      state: "running",
      brief: "正在跑临时脚本。",
      briefKind: "done",
      lastActivityAt: recent,
    });
    const tempIdleOnB = row("tmp-idle-b", "临时目录空闲任务", {
      deviceId: devB.id,
      cwd: "/private/var/folders/aa/bb/T/tmp.AbCdEf",
      repoRoot: "/private/var/folders/aa/bb/T/tmp.AbCdEf",
      brief: "临时结果已输出。",
      briefKind: "done",
      lastActivityAt: recent - 2_000,
    });

    await act(async () => {
      root.render(createElement(SessionList, {
        groups: groupSessions([devA, devB], [namedOnA, tempNowOnB, tempIdleOnB], true),
        selectedKey: null,
        onSelect,
        onNew,
        reloadSessions: async () => {},
      }));
    });

    // Only DemoApp is a project group; temp-dir repoRoot sessions must not form "work" or "tmp.AbCdEf" groups.
    const newCoreGroupNames = [...container.querySelectorAll<HTMLElement>(".na-d-group:not(.na-d-other) .na-d-group-name")].map((el) => el.textContent);
    expect(newCoreGroupNames).toEqual(["DemoApp"]);
    expect(container.querySelector<HTMLButtonElement>(".na-d-other-toggle")?.textContent).toContain("其他 · 1 个");

    // In Now, tempNowOnB shows only the device tag (no "work" project name) and aria-label / hover card omit "work".
    const nowTempEl = container.querySelector<HTMLElement>(`.na-d-now [data-session-key="${tempNowOnB.key}"]`)!;
    expect(nowTempEl.querySelector(".na-d-now-project")?.textContent).toBe("主机乙");
    expect(nowTempEl.querySelector<HTMLButtonElement>(".cli-row-main")?.getAttribute("aria-label")).not.toContain("work");

    vi.useFakeTimers();
    try {
      await act(async () => {
        nowTempEl.dispatchEvent(new MouseEvent("mouseover", { bubbles: true }));
        await vi.advanceTimersByTimeAsync(450);
      });
      const hoverCard = document.body.querySelector<HTMLElement>(".na-hover-card")!;
      expect(hoverCard).toBeTruthy();
      expect(hoverCard.querySelector(".na-hover-meta")?.textContent).not.toContain("work");
      expect(hoverCard.querySelector(".na-hover-meta")?.textContent).toContain("主机乙");
      await act(async () => {
        nowTempEl.dispatchEvent(new MouseEvent("mouseout", { bubbles: true }));
      });
    } finally {
      vi.useRealTimers();
    }

    // Switching to devB (whose own sessions have no projectName) keeps new-Core detection from the full list:
    // no "tmp.AbCdEf" group appears, and "其他" exposes directly because the Now row has no projectName.
    const devBBtn = [...container.querySelectorAll<HTMLButtonElement>(".na-device-pills button")]
      .find((btn) => btn.textContent?.includes("主机乙"))!;
    await click(devBBtn);
    expect(container.querySelectorAll(".na-d-group:not(.na-d-other)")).toHaveLength(0);
    expect(container.querySelector(".na-d-other-toggle")).toBeNull();
    const exposedTempEl = container.querySelector<HTMLElement>(`[data-session-key="${tempIdleOnB.key}"]`)!;
    expect(exposedTempEl).toBeTruthy();
    expect(exposedTempEl.querySelector(".na-d-now-project")).toBeNull();
    expect(exposedTempEl.querySelector<HTMLButtonElement>(".cli-row-main")?.getAttribute("aria-label")).not.toContain("tmp.AbCdEf");

    // Searching temp-dir sessions also preserves new-Core detection (no repoRoot fallback project footer).
    await click(container.querySelector('[aria-label="搜索会话"]'));
    const searchInput = container.querySelector<HTMLInputElement>('input[aria-label="搜索会话"]')!;
    await act(async () => {
      const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!;
      setter.call(searchInput, "临时目录");
      searchInput.dispatchEvent(new Event("input", { bubbles: true }));
    });
    expect(container.querySelectorAll(".na-d-group:not(.na-d-other)")).toHaveLength(0);
    expect(container.querySelector<HTMLElement>(`[data-session-key="${tempIdleOnB.key}"] .na-d-now-project`)).toBeNull();
    await click(container.querySelector(".phone-inline-search-cancel"));

    // Even when the only named session is archived, the full list still marks the Core as new Core.
    const archivedNamed = row("named-arch", "已归档项目任务", {
      deviceId: devA.id,
      cwd: "/work/demo-app",
      repoRoot: "/work/demo-app",
      projectName: "DemoApp",
      archived: true,
      lastActivityAt: recent - 3_000,
    });
    await act(async () => {
      root.render(createElement(SessionList, {
        groups: groupSessions([devA, devB], [archivedNamed, tempNowOnB, tempIdleOnB], true),
        selectedKey: null,
        onSelect,
        onNew,
        reloadSessions: async () => {},
      }));
    });
    expect(container.querySelectorAll(".na-d-group:not(.na-d-other)")).toHaveLength(0);
    expect(container.querySelector(".na-d-other-toggle")).toBeNull();

    // Legacy Core: no session anywhere carries projectName -> repoRoot fallback groups by repo name and renders row footer / hover card.
    const legacyNow = row("leg-now", "旧服务活跃任务", {
      deviceId: devA.id,
      cwd: "/work/legacy-repo",
      repoRoot: "/work/legacy-repo",
      state: "running",
      lastActivityAt: recent,
    });
    const legacyIdle = row("leg-idle", "旧服务常规任务", {
      deviceId: devA.id,
      cwd: "/work/legacy-repo",
      repoRoot: "/work/legacy-repo",
      lastActivityAt: recent - 1_000,
    });
    const legacyLoose = row("leg-loose", "旧服务散落任务", {
      deviceId: devA.id,
      cwd: "/tmp/scratch",
      lastActivityAt: recent - 2_000,
    });
    await act(async () => {
      root.render(createElement(SessionList, {
        groups: groupSessions([devA], [legacyNow, legacyIdle, legacyLoose], true),
        selectedKey: null,
        onSelect,
        onNew,
        reloadSessions: async () => {},
      }));
    });
    const legacyGroupNames = [...container.querySelectorAll<HTMLElement>(".na-d-group:not(.na-d-other) .na-d-group-name")].map((el) => el.textContent);
    expect(legacyGroupNames).toEqual(["legacy-repo"]);
    const legacyNowEl = container.querySelector<HTMLElement>(`.na-d-now [data-session-key="${legacyNow.key}"]`)!;
    expect(legacyNowEl.querySelector(".na-d-now-project")?.textContent).toBe("legacy-repo");
    expect(legacyNowEl.querySelector<HTMLButtonElement>(".cli-row-main")?.getAttribute("aria-label")).toContain("legacy-repo");
    expect(container.querySelector<HTMLButtonElement>(".na-d-other-toggle")?.textContent).toContain("其他 · 1 个");
    vi.useFakeTimers();
    try {
      await act(async () => {
        legacyNowEl.dispatchEvent(new MouseEvent("mouseover", { bubbles: true }));
        await vi.advanceTimersByTimeAsync(450);
      });
      const legacyCard = document.body.querySelector<HTMLElement>(".na-hover-card")!;
      expect(legacyCard.querySelector(".na-hover-meta")?.textContent).toContain("legacy-repo");
    } finally {
      vi.useRealTimers();
    }
  });

  it("shortens URLs in rendered row titles, omits native title on desktop hover rows while keeping aria-label and raw rename", async () => {
    const raw = "看下这个项目 https://github.com/acme/sample-cli 与 https://docs.example.com/guide";
    const s = row("url", raw, { lastActivityAt: recent });
    await mount([s], {
      onWorkbenchAction: {
        fork: async () => ({}),
        rename: async () => {},
        archive: async () => {},
        remove: async () => {},
      },
    });
    const el = container.querySelector<HTMLElement>(`[data-session-key="${s.key}"]`)!;
    expect(el.querySelector(".cli-row-title")?.textContent).toBe("看下这个项目 acme/sample-cli 与 docs.example.com");
    const mainBtn = el.querySelector<HTMLButtonElement>(".cli-row-main")!;
    // Desktop rows use SessionHoverCard instead of the native browser title tooltip, keeping aria-label.
    expect(mainBtn.getAttribute("title")).toBeNull();
    expect(mainBtn.getAttribute("aria-label")).toContain(raw);

    await act(async () => {
      mainBtn.dispatchEvent(new MouseEvent("dblclick", { bubbles: true }));
    });
    const input = el.querySelector<HTMLInputElement>("input[aria-label='会话名称']")!;
    expect(input.value).toBe(raw);
  });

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
    expect(container.querySelector('[aria-label="有新结果"]')).toBeTruthy();
    expect(treeTitles()).toEqual(["失败会话", "新结果", "运行中", "等回复"]);
    expect(orders.at(-1)).toEqual([failed.key, done.key, running.key, waiting.key]);
  });

  it("filters new results in place, keeps the selected result after it is seen, and restores the tree", async () => {
    const done = row("n", "测试完成", { lastActivityAt: recent - 1 });
    const asked = row("q", "确认输入", { lastActivityAt: recent - 2 });
    const decide = row("d", "架构方案", { lastActivityAt: recent - 3 });
    const rows = [done, asked, decide];
    const attention = snapshotOf(view(done, "done"), view(asked, "asked"), view(decide, "decide"));
    await mount(rows, { attention });
    expect(container.querySelector(`[data-session-key="${asked.key}"] .cli-waiting-tag[data-tone="done"]`)?.textContent).toBe("在问你");
    await click(container.querySelector('[aria-label="搜索会话"]'));
    const results = container.querySelector('[data-filter="done"]')!;
    expect(results.textContent).toBe("新结果2");
    await click(results);
    expect(treeTitles()).toEqual(["测试完成", "确认输入"]);
    expect(container.querySelector('.cli-row[draggable="true"]')).toBeNull();
    await mount(rows, { attention, selectedKey: asked.key });
    await mount(rows, { attention: snapshotOf(view(done, "done"), view(asked, "idle"), view(decide, "decide")), selectedKey: asked.key });
    expect(treeTitles()).toEqual(["测试完成", "确认输入"]);
    await click(results);
    expect(treeTitles()).toEqual(["测试完成", "确认输入", "架构方案"]);
  });

  it("excludes returned dispatches from active search and clears the filter on Escape", async () => {
    const rows = [row("d", "派活中一"), row("r", "历史任务"), row("i", "日常对话")];
    await mount(rows, { attention: snapshotOf(view(rows[0], "dispatched"), view(rows[1], "completed"), view(rows[2], "idle")) });
    await click(container.querySelector('[aria-label="搜索会话"]'));
    const filters = container.querySelectorAll(".na-attention-filters button");
    expect(filters).toHaveLength(1);
    expect(filters[0].textContent).toBe("派活中1");
    await click(filters[0]);
    expect(treeTitles()).not.toContain("历史任务");
    expect(treeTitles()).not.toContain("日常对话");
    await act(async () => { filters[0].dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true })); });
    expect(treeTitles()).toContain("日常对话");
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

describe("hidden mobile directory deferral", () => {
  it("defers row rerenders while inactive and keeps a clicked filtered result held when returning", async () => {
    localStorage.setItem("nexagent.timeSort", "1");
    const first = row("a", "第一条", { lastActivityAt: recent - 1 });
    const second = row("b", "第二条", { lastActivityAt: recent - 2 });
    const attention = snapshotOf(view(first, "done"), view(second, "idle"));
    const renderList = (sessions: ReturnType<typeof session>[], active: boolean, nextAttention = attention, selectedKey: CliSessionKey | null = null) =>
      act(async () => {
        root.render(createElement(SessionList, {
          groups: groupSessions([device()], sessions, true),
          active,
          selectedKey,
          attention: nextAttention,
          onSelect,
          onNew,
          reloadSessions: async () => {},
        }));
      });

    await renderList([first, second], true);
    await click(container.querySelector('[aria-label="搜索会话"]'));
    await click(container.querySelector('[data-filter="done"]'));
    expect([...container.querySelectorAll(".cli-row-title")].map((el) => el.textContent)).toEqual(["第一条"]);

    // Click while active (records held filter row), then hide the directory behind the session pane.
    await click(container.querySelector(".cli-row-main"));
    expect(onSelect).toHaveBeenCalledWith(first.key);
    const added = row("c", "隐藏期间新增", { lastActivityAt: recent });
    await renderList([first, second, added], false, snapshotOf(view(first, "idle"), view(second, "idle"), view(added, "done")), first.key);
    expect([...container.querySelectorAll(".cli-row-title")].map((el) => el.textContent)).toEqual(["第一条"]);

    // Returning to active flushes updates and preserves the clicked session in the active filter.
    await renderList([first, second, added], true, snapshotOf(view(first, "idle"), view(second, "idle"), view(added, "done")), first.key);
    expect([...container.querySelectorAll(".cli-row-title")].map((el) => el.textContent)).toEqual(["隐藏期间新增", "第一条"]);
  });

  it("keeps a clicked completed row held when async content search resolves while hidden", async () => {
    vi.useFakeTimers();
    try {
      localStorage.setItem("nexagent.timeSort", "1");
      let resolveSearch!: (hits: { key: CliSessionKey; snippet: string }[]) => void;
      searchSessions.mockImplementationOnce(() => new Promise((resolve) => { resolveSearch = resolve; }));
      const first = row("a", "第一条", { lastActivityAt: recent - 1 });
      const other = row("b", "第一项", { lastActivityAt: recent - 2 });
      const renderList = (active: boolean, nextAttention: AttentionSnapshot, selectedKey: CliSessionKey | null) =>
        act(async () => {
          root.render(createElement(SessionList, {
            groups: groupSessions([device()], [first, other], true),
            active,
            selectedKey,
            attention: nextAttention,
            onSelect,
            onNew,
            reloadSessions: async () => {},
          }));
        });

      await renderList(true, snapshotOf(view(first, "done"), view(other, "idle")), null);
      await click(container.querySelector('[aria-label="搜索会话"]'));
      await click(container.querySelector('[data-filter="done"]'));
      const input = container.querySelector<HTMLInputElement>('input[aria-label="搜索会话"]')!;
      await act(async () => {
        Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(input, "第一");
        input.dispatchEvent(new Event("input", { bubbles: true }));
      });
      await act(async () => { await vi.advanceTimersByTimeAsync(300); });
      expect(searchSessions).toHaveBeenCalledTimes(1);
      expect([...container.querySelectorAll(".cli-row-title")].map((el) => el.textContent)).toEqual(["第一条"]);

      // Click the title-matched row before content search resolves, then hide the directory.
      await click(container.querySelector(".cli-row-main"));
      expect(onSelect).toHaveBeenCalledWith(first.key);
      const seen = snapshotOf(view(first, "idle"), view(other, "idle"));
      await renderList(false, seen, first.key);

      // Resolving content search while hidden triggers an internal render with stale selectedKey.
      await act(async () => {
        resolveSearch([{ key: other.key, snippet: "第一项正文" }]);
        await Promise.resolve();
      });

      await renderList(true, seen, first.key);
      expect([...container.querySelectorAll(".cli-row-title")].map((el) => el.textContent)).toEqual(["第一条"]);
    } finally {
      vi.useRealTimers();
    }
  });
});
