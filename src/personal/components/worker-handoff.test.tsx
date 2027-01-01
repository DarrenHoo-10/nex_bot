// @vitest-environment happy-dom
// Covers A2A Phase 1 UI: stop reason display, WorkerHandoffDialog (double-click, 409,
// collapsible brief), BotCollaborationCard/Panel, TeamPanel, SessionList worker row,
// and full backward compatibility when older Core omits new fields.
import { act, createElement } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { BotCollaboration, BotCollaborationMember } from "../../../shared/bot-collaboration";
import type { CliSessionKey } from "../../../shared/cli-agents";
import {
  parseTeamWorker,
  type CliTeamRunView,
} from "../../../shared/cli-team";
import { CollaborationContext, type CollaborationStore } from "../bot-collaborations";
import { CliApiError } from "../cli-agents/api";
import { device, session } from "../cli-agents/fixtures";
import { groupSessions } from "../cli-agents/session-model";
import {
  formatTeamStopReason,
  indexTeams,
  parseTeamHandoffPreview,
  type CliTeamHandoffPreview,
  type CliTeamHandoffRequest,
  type CliTeamHandoffResult,
} from "../cli-agents/team";

const fetchWorkerHandoff = vi.hoisted(() => vi.fn<(runId: string, workerName: string, signal?: AbortSignal) => Promise<CliTeamHandoffPreview>>());
const handoffTeamWorker = vi.hoisted(() => vi.fn<(runId: string, workerName: string, payload: CliTeamHandoffRequest) => Promise<CliTeamHandoffResult>>());
const fetchItems = vi.hoisted(() => vi.fn(async () => ({ items: [], more: false })));

vi.mock("../cli-agents/api", async (original) => ({
  ...(await original<typeof import("../cli-agents/api")>()),
  fetchWorkerHandoff,
  handoffTeamWorker,
  fetchItems,
}));
vi.mock("../AgentDesktop", () => ({
  RichText: ({ value }: { value: string }) => createElement("p", null, value),
}));

import { BotCollaborationCard } from "./BotCollaborationCard";
import { BotCollaborationPanel } from "./BotCollaborationPanel";
import { WorkerHandoffDialog } from "./WorkerHandoffDialog";
import { SessionList } from "../cli-agents/SessionList";
import { TeamPanel } from "../cli-agents/TeamPanel";

let root: Root;
let container: HTMLDivElement;

const flush = async () => {
  await act(async () => {
    await Promise.resolve();
    await Promise.resolve();
  });
};

function stubViewport(width: number, reducedMotion = false) {
  vi.stubGlobal("innerWidth", width);
  vi.stubGlobal("matchMedia", (query: string) => ({
    matches: query === "(max-width: 720px)" ? width <= 720 : query === "(prefers-reduced-motion: reduce)" ? reducedMotion : false,
    media: query,
    addEventListener() {},
    removeEventListener() {},
    addListener() {},
    removeListener() {},
    dispatchEvent: () => false,
    onchange: null,
  } as unknown as MediaQueryList));
}

function installTabLayout() {
  const elementProto = Element.prototype;
  const htmlProto = HTMLElement.prototype;
  const originalGetRect = elementProto.getBoundingClientRect;
  const originalScrollTo = Object.getOwnPropertyDescriptor(elementProto, "scrollTo");
  const originalClientWidth = Object.getOwnPropertyDescriptor(htmlProto, "clientWidth")!;
  const originalOffsetLeft = Object.getOwnPropertyDescriptor(htmlProto, "offsetLeft")!;
  const originalOffsetWidth = Object.getOwnPropertyDescriptor(htmlProto, "offsetWidth")!;
  const rect = (left: number, width: number): DOMRect => ({
    x: left, y: 0, top: 0, right: left + width, bottom: 34, left, width, height: 34,
    toJSON: () => ({}),
  } as DOMRect);
  const scrollTo = vi.fn(function(this: Element, options: ScrollToOptions) {
    this.scrollLeft = options.left ?? 0;
  });

  Object.defineProperty(elementProto, "getBoundingClientRect", {
    configurable: true,
    value: function(this: Element) {
      const role = this.getAttribute("role");
      if (role === "tablist") return rect(14, 100);
      if (role === "tab") {
        const list = this.parentElement;
        const index = list ? [...list.children].indexOf(this) : 0;
        return rect(14 + index * 50 - (list?.scrollLeft ?? 0), 50);
      }
      return originalGetRect.call(this);
    },
  });
  Object.defineProperty(elementProto, "scrollTo", { configurable: true, writable: true, value: scrollTo });
  Object.defineProperty(htmlProto, "clientWidth", {
    configurable: true,
    get: function(this: HTMLElement) {
      return this.getAttribute("role") === "tablist" ? 100 : originalClientWidth.get?.call(this) ?? 0;
    },
  });
  Object.defineProperty(htmlProto, "offsetLeft", {
    configurable: true,
    get: function(this: HTMLElement) {
      if (this.getAttribute("role") === "tab") {
        const index = this.parentElement ? [...this.parentElement.children].indexOf(this) : 0;
        return 14 + index * 50;
      }
      return originalOffsetLeft.get?.call(this) ?? 0;
    },
  });
  Object.defineProperty(htmlProto, "offsetWidth", {
    configurable: true,
    get: function(this: HTMLElement) {
      return this.getAttribute("role") === "tab" ? 50 : originalOffsetWidth.get?.call(this) ?? 0;
    },
  });

  return {
    scrollTo,
    restore() {
      Object.defineProperty(elementProto, "getBoundingClientRect", { configurable: true, value: originalGetRect });
      if (originalScrollTo) Object.defineProperty(elementProto, "scrollTo", originalScrollTo);
      else delete (elementProto as Partial<Element>).scrollTo;
      Object.defineProperty(htmlProto, "clientWidth", originalClientWidth);
      Object.defineProperty(htmlProto, "offsetLeft", originalOffsetLeft);
      Object.defineProperty(htmlProto, "offsetWidth", originalOffsetWidth);
    },
  };
}

beforeEach(() => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  fetchWorkerHandoff.mockReset();
  handoffTeamWorker.mockReset();
  fetchItems.mockReset();
  fetchItems.mockResolvedValue({ items: [], more: false });
  container = document.createElement("div");
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.unstubAllGlobals();
});

const LEAD_KEY: CliSessionKey = "d1:claude:lead-1";
const AGY_KEY: CliSessionKey = "d1:agy:agy-1";
const CODEX_KEY: CliSessionKey = "d1:codex:codex-1";
const CLAUDE_KEY: CliSessionKey = "d1:claude:claude-2";

const makeStore = (overrides: Partial<CollaborationStore> = {}): CollaborationStore => ({
  byId: new Map(),
  placed: new Set(),
  open: vi.fn(),
  answer: vi.fn(async () => {}),
  stop: vi.fn(async () => {}),
  reload: vi.fn(),
  ...overrides,
});

const baseMember = (overrides: Partial<BotCollaborationMember> = {}): BotCollaborationMember => ({
  name: "agy-1",
  lead: false,
  engine: "agy",
  role: "实现",
  sessionKey: AGY_KEY,
  status: "running",
  activity: "正在实现限流",
  round: 1,
  ...overrides,
});

const baseCollab = (overrides: Partial<BotCollaboration> = {}): BotCollaboration => ({
  id: "collab-1",
  botId: "bot-1",
  title: "登录接口限流方案",
  status: "running",
  lead: { type: "session", sessionKey: LEAD_KEY },
  members: [
    baseMember({ name: "lead", lead: true, engine: "claude", role: "把关", sessionKey: LEAD_KEY }),
    baseMember(),
  ],
  requests: [],
  question: null,
  steps: [
    { id: "s1", member: "lead", engine: "claude", kind: "lead", state: "done", label: "拆方案", startedAt: 1000, endedAt: 2000 },
    { id: "s2", member: "agy-1", engine: "agy", kind: "work", state: "active", label: "实现中", startedAt: 2000, endedAt: null },
  ],
  changes: null,
  createdAt: 1000,
  endedAt: null,
  ...overrides,
});

const FUTURE_SAME_DAY_0312 = (() => {
  const now = new Date();
  const target = new Date(now.getFullYear(), now.getMonth(), now.getDate(), 3, 12, 0, 0);
  if (target.getTime() > now.getTime()) return { now: now.getTime(), dt: target.getTime(), expected: "额度用完 · 约 03:12 恢复" };
  target.setDate(target.getDate() + 1);
  return { now: now.getTime(), dt: target.getTime(), expected: "额度用完 · 约明天 03:12 恢复" };
})();

describe("shared A2A contract helpers", () => {
  it("formats stop reasons with optional reset time via shared contract formatter", () => {
    const baseNow = Date.UTC(2026, 0, 1, 5, 0, 0); // 13:00 Asia/Shanghai
    const sameDay = Date.UTC(2026, 0, 1, 8, 12, 0); // 16:12 Asia/Shanghai
    const tomorrow = Date.UTC(2026, 0, 1, 19, 12, 0); // 明天 03:12 Asia/Shanghai
    expect(formatTeamStopReason({ kind: "quota", text: "额度用完，约 16:12 恢复", resetsAt: sameDay }, baseNow, "Asia/Shanghai")).toBe("额度用完 · 约 16:12 恢复");
    expect(formatTeamStopReason({ kind: "quota", text: "额度用完，约 16:12 恢复", resetsAt: sameDay }, baseNow, "America/Los_Angeles")).toBe("额度用完 · 约明天 00:12 恢复");
    expect(formatTeamStopReason({ kind: "quota", text: "额度用完，约 03:12 恢复", resetsAt: tomorrow }, baseNow, "Asia/Shanghai")).toBe("额度用完 · 约明天 03:12 恢复");
    expect(formatTeamStopReason({ kind: "quota", text: "额度用完，约 12:00 恢复", resetsAt: baseNow - 1000 }, baseNow, "Asia/Shanghai")).toBe("额度用完 · 应已恢复");
    expect(formatTeamStopReason({ kind: "auth", text: "登录失效" })).toBe("登录失效");
    expect(formatTeamStopReason(undefined)).toBeNull();
  });

  it("parses stop, handedTo, takenFrom, canHandoff and handoff preview strictly", () => {
    const dt = new Date(2026, 11, 29, 3, 12, 0, 0).getTime();
    const parsed = parseTeamWorker({
      id: "w1",
      runId: "r1",
      name: "agy-1",
      engine: "agy",
      sessionKey: AGY_KEY,
      cwd: "/repo",
      title: "实现限流",
      permissions: "full",
      status: "stopped",
      stop: { kind: "quota", text: "额度用完", resetsAt: dt },
      handedTo: "codex-2",
      takenFrom: "agy-0",
      canHandoff: true,
      createdAt: 100,
      updatedAt: 200,
    });
    expect(parsed?.stop).toEqual({ kind: "quota", text: "额度用完", resetsAt: dt });
    expect(parsed?.handedTo).toBe("codex-2");
    expect(parsed?.takenFrom).toBe("agy-0");
    expect(parsed?.canHandoff).toBe(true);

    const legacy = parseTeamWorker({
      id: "w2",
      runId: "r1",
      name: "agy-2",
      engine: "agy",
      sessionKey: null,
      cwd: "/repo",
      title: "旧工人",
      permissions: "full",
      status: "failed",
      createdAt: 100,
      updatedAt: 200,
    });
    expect(legacy?.canHandoff).toBeUndefined();
    expect(legacy?.stop).toBeUndefined();

    const preview = parseTeamHandoffPreview({
      brief: "原任务全文",
      files: 3,
      suggestions: [
        { engine: "codex", accountId: "a1", accountName: "默认" },
        { engine: "bogus" },
        { engine: "claude", accountName: "GLM" },
      ],
    });
    expect(preview).toEqual({
      brief: "原任务全文",
      files: 3,
      suggestions: [
        { engine: "codex", accountId: "a1", accountName: "默认" },
        { engine: "claude", accountName: "GLM" },
      ],
    });
  });
});

describe("WorkerHandoffDialog interactions", () => {
  const samplePreview: CliTeamHandoffPreview = {
    brief: "## 原任务全文\n实现登录限流\n\n## 未提交文件清单（2 个）\n- M server/auth/rate-limit.ts",
    files: 2,
    suggestions: [
      { engine: "codex", accountId: "acc-codex", accountName: "默认" },
      { engine: "claude", accountId: "acc-glm", accountName: "GLM" },
    ],
  };

  it("defaults to recommended agent, collapses brief by default, blocks double-submit, and preserves input on 409", async () => {
    const onClose = vi.fn();
    const onSuccess = vi.fn();
    const loadPreview = vi.fn(async () => samplePreview);
    let rejectFirst!: (error: unknown) => void;
    const submitHandoff = vi.fn(
      () => new Promise<CliTeamHandoffResult>((_, reject) => { rejectFirst = reject; }),
    );

    await act(async () => {
      root.render(createElement(WorkerHandoffDialog, {
        target: {
          runId: "run-1",
          workerName: "agy-1",
          engine: "agy",
          stop: { kind: "quota", text: "额度用完" },
        },
        onClose,
        onSuccess,
        loadPreview,
        submitHandoff,
      }));
    });
    await flush();

    // Brief is collapsed by default, renders ## headings cleanly without raw markdown markers.
    const details = container.querySelector<HTMLDetailsElement>("details.handoff-brief")!;
    expect(details.open).toBe(false);
    expect(details.textContent).toContain("交接内容");
    expect(details.textContent).toContain("2 个未提交文件");
    const headings = [...details.querySelectorAll(".handoff-brief-heading")].map((el) => el.textContent);
    expect(headings).toEqual(["原任务全文", "未提交文件清单（2 个）"]);
    expect(details.querySelector(".handoff-brief-body")?.textContent).not.toContain("## ");
    expect(details.querySelector(".handoff-brief-body")?.textContent).toContain("- M server/auth/rate-limit.ts");

    // Default confirm button targets recommended first item (Codex).
    const confirmBtn = () => container.querySelector<HTMLButtonElement>("button.handoff-confirm")!;
    expect(confirmBtn().textContent).toBe("交给 Codex");

    // Switch to second agent (Claude / GLM) and enter a note.
    const radios = container.querySelectorAll<HTMLButtonElement>('[role="radio"]');
    expect(radios).toHaveLength(2);
    expect(radios[0]!.getAttribute("aria-checked")).toBe("true");
    await act(async () => { radios[1]!.click(); });
    expect(confirmBtn().textContent).toBe("交给 Claude");

    const noteInput = container.querySelector<HTMLInputElement>("input.handoff-note")!;
    await act(async () => {
      const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!;
      setter.call(noteInput, "先跑通单测");
      noteInput.dispatchEvent(new Event("input", { bubbles: true }));
    });

    // Rapid double click while in flight sends only one request.
    await act(async () => {
      confirmBtn().click();
      confirmBtn().click();
    });
    expect(submitHandoff).toHaveBeenCalledTimes(1);
    expect(submitHandoff).toHaveBeenCalledWith("run-1", "agy-1", expect.objectContaining({
      engine: "claude",
      accountId: "acc-glm",
      note: "先跑通单测",
    }));
    expect(confirmBtn().disabled).toBe(true);

    // 409 error shows Core's Chinese message, does not close, and keeps selected agent & note.
    await act(async () => {
      rejectFirst(new CliApiError("旧会话还在写入，请稍候再试", "conflict", 409, "旧会话还在写入，请稍候再试"));
      await Promise.resolve();
    });
    expect(onClose).not.toHaveBeenCalled();
    expect(container.querySelector('[role="alert"]')?.textContent).toBe("旧会话还在写入，请稍候再试");
    expect(noteInput.value).toBe("先跑通单测");
    expect(confirmBtn().textContent).toBe("交给 Claude");
    expect(confirmBtn().disabled).toBe(false);
  });
});

describe("legacy Core fallback vs new A2A UI", () => {
  it("scrolls the selected member tab inside the tab strip, including left, reduced-motion, and initial selection", async () => {
    stubViewport(1280);
    const layout = installTabLayout();
    const item = baseCollab({
      members: [
        baseMember({ name: "lead", lead: true, engine: "claude", role: "把关", sessionKey: LEAD_KEY }),
        baseMember({ name: "agy-1", sessionKey: LEAD_KEY }),
        baseMember({ name: "codex-1", engine: "codex", role: "审查", sessionKey: LEAD_KEY }),
        baseMember({ name: "codex-2", engine: "codex", role: "复核", sessionKey: LEAD_KEY }),
      ],
    });
    const tabItem = (member: string) => createElement(
      CollaborationContext.Provider,
      { value: makeStore() },
      createElement(BotCollaborationPanel, {
        item,
        member,
        select: vi.fn(),
        openSession: vi.fn(),
        close: vi.fn(),
      }),
    );

    try {
      await act(async () => root.render(tabItem("codex-2")));
      expect(layout.scrollTo).toHaveBeenLastCalledWith({ left: 100, behavior: "smooth" });

      layout.scrollTo.mockClear();
      await act(async () => root.render(tabItem("agy-1")));
      expect(layout.scrollTo).toHaveBeenLastCalledWith({ left: 50, behavior: "smooth" });

      stubViewport(1280, true);
      layout.scrollTo.mockClear();
      await act(async () => root.render(tabItem("lead")));
      expect(layout.scrollTo).toHaveBeenLastCalledWith({ left: 0, behavior: "auto" });
    } finally {
      layout.restore();
    }
  });

  it("scrolls an initially selected offscreen tab in the mobile sheet", async () => {
    stubViewport(390);
    const layout = installTabLayout();
    const item = baseCollab({
      members: [
        baseMember({ name: "lead", lead: true, engine: "claude", role: "把关", sessionKey: LEAD_KEY }),
        baseMember({ name: "agy-1", sessionKey: LEAD_KEY }),
        baseMember({ name: "codex-1", engine: "codex", role: "审查", sessionKey: LEAD_KEY }),
        baseMember({ name: "codex-2", engine: "codex", role: "复核", sessionKey: LEAD_KEY }),
      ],
    });
    try {
      await act(async () => root.render(createElement(
        CollaborationContext.Provider,
        { value: makeStore() },
        createElement(BotCollaborationPanel, {
          item,
          member: "codex-2",
          select: vi.fn(),
          openSession: vi.fn(),
          close: vi.fn(),
        }),
      )));
      await flush();
      expect(document.body.querySelector(".collab-sheet")).not.toBeNull();
      expect(layout.scrollTo).toHaveBeenLastCalledWith({ left: 100, behavior: "smooth" });
    } finally {
      layout.restore();
    }
  });

  it("keeps BotCollaborationCard and BotCollaborationPanel unchanged on legacy Core without handoff fields", async () => {
    const legacy = baseCollab();
    const store = makeStore();
    await act(async () => {
      root.render(createElement(
        CollaborationContext.Provider,
        { value: store },
        createElement(BotCollaborationCard, { item: legacy }),
      ));
    });
    expect(container.querySelector(".collab-relay")).not.toBeNull();
    expect(container.querySelector(".collab-members-under-relay")).toBeNull();
    expect(container.textContent).not.toContain("换人接手");

    await act(async () => {
      root.render(createElement(
        CollaborationContext.Provider,
        { value: store },
        createElement(BotCollaborationPanel, {
          item: legacy,
          member: "agy-1",
          select: vi.fn(),
          openSession: vi.fn(),
          close: vi.fn(),
        }),
      ));
    });
    expect(container.querySelector(".collab-panel-notice")).toBeNull();
    expect(container.querySelector('[aria-label="更多操作"]')).toBeNull();
  });

  it("shows inline stop reason, primary handoff button, dimmed handedTo row, and normal worker more menu in BotCollaborationCard", async () => {
    const dt = FUTURE_SAME_DAY_0312.dt;
    const item = baseCollab({
      members: [
        baseMember({ name: "lead", lead: true, engine: "claude", role: "把关", sessionKey: LEAD_KEY }),
        baseMember({
          name: "agy-1",
          runId: "run-1",
          status: "stopped",
          stop: { kind: "quota", text: "额度用完，约 03:12 恢复", resetsAt: dt },
          canHandoff: true,
        }),
        baseMember({
          name: "codex-1",
          runId: "run-1",
          engine: "codex",
          role: "审查",
          sessionKey: CODEX_KEY,
          status: "stopped",
          handedTo: "claude-2",
          canHandoff: false,
        }),
        baseMember({
          name: "claude-2",
          runId: "run-1",
          engine: "claude",
          role: "审查",
          sessionKey: CLAUDE_KEY,
          status: "running",
          takenFrom: "codex-1",
          canHandoff: true,
        }),
      ],
      steps: [
        { id: "s1", member: "lead", engine: "claude", kind: "lead", state: "done", label: "拆方案", startedAt: 1000, endedAt: 2000 },
        { id: "s2", member: "agy-1", engine: "agy", kind: "work", state: "stopped", label: "额度用完", startedAt: 2000, endedAt: 3000 },
        { id: "s3", member: "claude-2", engine: "claude", kind: "review", state: "active", label: "Codex → Claude 接手", startedAt: 3000, endedAt: null },
      ],
    });
    const store = makeStore();
    await act(async () => {
      root.render(createElement(
        CollaborationContext.Provider,
        { value: store },
        createElement(BotCollaborationCard, { item }),
      ));
    });

    expect(container.textContent).toContain(FUTURE_SAME_DAY_0312.expected);
    expect(container.textContent).toContain("已交给 claude-2");
    expect(container.textContent).toContain("Codex → Claude 接手");
    // Only one primary handoff button (for the stopped worker); normal worker uses the more menu.
    expect(container.querySelectorAll("button.collab-handoff-btn")).toHaveLength(1);
    expect(container.querySelector('.collab-member[data-handed="1"]')).not.toBeNull();

    const moreBtn = container.querySelector<HTMLButtonElement>("button.collab-member-more")!;
    expect(moreBtn).not.toBeNull();
    await act(async () => { moreBtn.click(); });
    expect(container.querySelector('[role="menuitem"]')?.textContent).toBe("换人接手");
  });

  it("merges retry into handoff in TeamPanel for new Core and displays stop reason on SessionList worker row", async () => {
    const dt = FUTURE_SAME_DAY_0312.dt;
    const run: CliTeamRunView = {
      id: "run-new",
      leadKey: LEAD_KEY,
      title: "新协议协作",
      status: "active",
      limit: 5,
      createdAt: 1000,
      updatedAt: 2000,
      workers: [
        {
          id: "w-stop",
          runId: "run-new",
          name: "agy-1",
          engine: "agy",
          sessionKey: AGY_KEY,
          cwd: "/repo",
          role: "实现",
          title: "实现限流",
          permissions: "full",
          status: "stopped",
          phase: "needs_decision",
          stop: { kind: "quota", text: "额度用完，约 03:12 恢复", resetsAt: dt },
          canHandoff: true,
          createdAt: 1001,
          updatedAt: 1002,
        },
        {
          id: "w-handed",
          runId: "run-new",
          name: "codex-1",
          engine: "codex",
          sessionKey: CODEX_KEY,
          cwd: "/repo",
          role: "审查",
          title: "审查限流",
          permissions: "readonly",
          status: "stopped",
          handedTo: "claude-2",
          canHandoff: false,
          createdAt: 1003,
          updatedAt: 1004,
        },
        {
          id: "w-run",
          runId: "run-new",
          name: "claude-2",
          engine: "claude",
          sessionKey: CLAUDE_KEY,
          cwd: "/repo",
          role: "审查",
          title: "审查限流（接手）",
          permissions: "readonly",
          status: "running",
          takenFrom: "codex-1",
          canHandoff: true,
          createdAt: 1005,
          updatedAt: 1006,
        },
      ],
    };

    await act(async () => {
      root.render(createElement(TeamPanel, {
        runs: [run],
        selectedKey: LEAD_KEY,
        onOpenSession: vi.fn(),
        onPause: vi.fn(async () => {}),
        onResume: vi.fn(async () => {}),
        onCancel: vi.fn(async () => {}),
        onStopWorker: vi.fn(async () => {}),
        onRetryWorker: vi.fn(async () => {}),
      }));
    });

    expect(container.textContent).toContain(FUTURE_SAME_DAY_0312.expected);
    expect(container.textContent).toContain("已交给 claude-2");
    expect(container.textContent).toContain("接手中");
    expect(container.textContent).toContain("接手自 codex-1");
    expect(container.textContent).not.toContain("换引擎重试");
    expect(container.querySelectorAll("button.na-team-handoff-btn")).toHaveLength(1);
    expect(container.querySelector('.na-team-worker-item[data-handed="1"]')).not.toBeNull();

    // Sidebar worker row shows stop reason directly instead of generic "失败".
    const leadSession = session({ deviceId: "d1", key: LEAD_KEY, nativeId: "lead-1", title: "主会话", lastActivityAt: Date.now() });
    const stoppedWorkerSession = session({ deviceId: "d1", key: AGY_KEY, engine: "agy", nativeId: "agy-1", title: "实现限流", state: "idle", lastActivityAt: Date.now() });
    localStorage.setItem("nexagent.timeSort", "0");
    await act(async () => {
      root.render(createElement(SessionList, {
        groups: groupSessions([device({ id: "d1" })], [leadSession, stoppedWorkerSession], true),
        selectedKey: null,
        teams: indexTeams([run]),
        onSelect: vi.fn(),
        onNew: vi.fn(),
        reloadSessions: async () => {},
      }));
    });
    // Expand lead's child sessions so the worker row is rendered.
    const toggleBtn = container.querySelector<HTMLButtonElement>("button.na-child-count");
    if (toggleBtn) {
      await act(async () => { toggleBtn.click(); });
    }
    const workerRow = container.querySelector(`[data-session-key="${AGY_KEY}"]`);
    expect(workerRow?.textContent).toContain(FUTURE_SAME_DAY_0312.expected);
    expect(workerRow?.textContent).not.toContain("失败");
  });

  it("shows 接手中 on right and 等 AGY 停下后开始 / 正在启动 on subline without duplication, plus 5-minute failure rollback and legacy fallback", async () => {
    // 1. Review-gated replacement in `starting` while old session is stopping must show "接手中" on right and "等 AGY 停下后开始" on subline (never duplicate "接手中").
    const startingItem = baseCollab({
      members: [
        baseMember({ name: "lead", lead: true, engine: "claude", role: "把关", sessionKey: LEAD_KEY }),
        baseMember({
          name: "agy-1",
          runId: "run-1",
          status: "stopped",
          handedTo: "codex-2",
          canHandoff: false,
        }),
        baseMember({
          name: "codex-2",
          runId: "run-1",
          engine: "codex",
          role: "实现",
          sessionKey: null,
          status: "starting",
          phase: "implementing",
          takenFrom: "agy-1",
          activity: "接手中",
          canHandoff: false,
        }),
      ],
      steps: [
        { id: "s1", member: "lead", engine: "claude", kind: "lead", state: "done", label: "拆方案", startedAt: 1000, endedAt: 2000 },
        { id: "s2", member: "agy-1", engine: "agy", kind: "work", state: "stopped", label: "已停", startedAt: 2000, endedAt: 3000 },
        { id: "s3", member: "codex-2", engine: "codex", kind: "work", state: "active", label: "AGY → Codex 接手中", startedAt: 3000, endedAt: null },
      ],
    });
    const store = makeStore();
    await act(async () => {
      root.render(createElement(
        CollaborationContext.Provider,
        { value: store },
        createElement(BotCollaborationCard, { item: startingItem }),
      ));
    });
    const codexRow = container.querySelector('[data-worker="codex-2"]')!;
    expect(codexRow.querySelector(".collab-state")?.textContent).toBe("接手中");
    expect(codexRow.querySelector(".collab-member-copy")?.textContent).toContain("等 AGY 停下后开始");
    expect(codexRow.querySelector(".collab-member-copy")?.textContent).not.toContain("接手中");
    expect(container.textContent).toContain("AGY → Codex 接手中");
    expect(container.textContent).not.toContain("实现中");

    // 1b. When old session is stopped and new session is launching, subline shows "正在启动".
    const launchingItem = baseCollab({
      ...startingItem,
      members: startingItem.members.map((m) => (m.name === "codex-2" ? { ...m, activity: "正在启动" } : m)),
    });
    await act(async () => {
      root.render(createElement(
        CollaborationContext.Provider,
        { value: store },
        createElement(BotCollaborationCard, { item: launchingItem }),
      ));
    });
    const launchingRow = container.querySelector('[data-worker="codex-2"]')!;
    expect(launchingRow.querySelector(".collab-state")?.textContent).toBe("接手中");
    expect(launchingRow.querySelector(".collab-member-copy")?.textContent).toContain("正在启动");

    // 2. 5-minute stop failure rollback: shows failure reason and restores primary "换人接手" button.
    const failedRun: CliTeamRunView = {
      id: "run-fail",
      leadKey: LEAD_KEY,
      title: "交接失败重试",
      status: "active",
      limit: 5,
      createdAt: 1000,
      updatedAt: 2000,
      workers: [
        {
          id: "w-old",
          runId: "run-fail",
          name: "agy-1",
          engine: "agy",
          sessionKey: AGY_KEY,
          cwd: "/repo",
          role: "实现",
          title: "实现限流",
          permissions: "full",
          status: "failed",
          phase: "needs_decision",
          stop: { kind: "crashed", text: "等待旧会话停止确认超时（5 分钟），交接已取消" },
          canHandoff: true,
          createdAt: 1001,
          updatedAt: 2000,
        },
        {
          id: "w-abandoned",
          runId: "run-fail",
          name: "codex-1",
          engine: "codex",
          sessionKey: null,
          cwd: "/repo",
          role: "实现",
          title: "实现限流",
          permissions: "full",
          status: "stopped",
          unused: true,
          createdAt: 1500,
          updatedAt: 2000,
        },
      ],
    };
    await act(async () => {
      root.render(createElement(TeamPanel, {
        runs: [failedRun],
        selectedKey: LEAD_KEY,
        onOpenSession: vi.fn(),
        onPause: vi.fn(async () => {}),
        onResume: vi.fn(async () => {}),
        onCancel: vi.fn(async () => {}),
        onStopWorker: vi.fn(async () => {}),
        onRetryWorker: vi.fn(async () => {}),
      }));
    });
    expect(container.textContent).toContain("等待旧会话停止确认超时（5 分钟），交接已取消");
    expect(container.querySelectorAll("button.na-team-handoff-btn")).toHaveLength(1);
    expect(container.textContent).not.toContain("codex-1");

    // 3. 400 error wording is displayed directly in WorkerHandoffDialog.
    await act(async () => {
      root.render(createElement(WorkerHandoffDialog, {
        target: { runId: "run-fail", workerName: "agy-1", engine: "agy" },
        onClose: vi.fn(),
        onSuccess: vi.fn(),
        loadPreview: vi.fn(async () => ({
          brief: "任务全文",
          files: 1,
          suggestions: [{ engine: "claude" as const, accountId: "a1", accountName: "工作账号" }],
        })),
        submitHandoff: vi.fn(async () => {
          throw new CliApiError("目标电脑未安装 claude", "invalid", 400, "目标电脑未安装 claude");
        }),
      }));
    });
    await flush();
    expect(container.textContent).toContain("工作账号");
    await act(async () => {
      container.querySelector<HTMLButtonElement>("button.handoff-confirm")!.click();
    });
    await flush();
    expect(container.querySelector('[role="alert"]')?.textContent).toBe("目标电脑未安装 claude");

    // 4. Legacy Core without A2A fields keeps original "重试" / "换引擎重试" buttons in TeamPanel.
    const legacyRun: CliTeamRunView = {
      id: "run-legacy",
      leadKey: LEAD_KEY,
      title: "旧 Core 协作",
      status: "active",
      limit: 5,
      createdAt: 1000,
      updatedAt: 2000,
      workers: [
        {
          id: "w-legacy",
          runId: "run-legacy",
          name: "agy-1",
          engine: "agy",
          sessionKey: AGY_KEY,
          cwd: "/repo",
          role: "实现",
          title: "旧失败工人",
          permissions: "full",
          status: "failed",
          summary: "执行失败",
          createdAt: 1001,
          updatedAt: 1002,
        },
      ],
    };
    await act(async () => {
      root.render(createElement(TeamPanel, {
        runs: [legacyRun],
        selectedKey: LEAD_KEY,
        onOpenSession: vi.fn(),
        onPause: vi.fn(async () => {}),
        onResume: vi.fn(async () => {}),
        onCancel: vi.fn(async () => {}),
        onStopWorker: vi.fn(async () => {}),
        onRetryWorker: vi.fn(async () => {}),
      }));
    });
    expect(container.textContent).toContain("重试");
    expect(container.textContent).toContain("换引擎重试");
    expect(container.textContent).not.toContain("换人接手");
  });
});
