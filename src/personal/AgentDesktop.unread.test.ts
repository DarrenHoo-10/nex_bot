// @vitest-environment happy-dom
import { act, createElement } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import type { RecordRow, State } from "./api";
import { clearLocalCache } from "./local-content-cache";

const fixture = vi.hoisted(() => ({
  api: vi.fn(),
  desktop: undefined as { platform?: string; minimize?: ReturnType<typeof vi.fn> } | undefined,
}));

vi.mock("./api", async (original) => ({
  ...await original<typeof import("./api")>(),
  api: fixture.api,
  get desktop() { return fixture.desktop; },
}));
vi.mock("./auth", () => ({
  useAccount: () => ({ status: { sessionId: "session-unread" }, logout: vi.fn() }),
  AccountControls: () => null,
  AccountDeletion: () => null,
}));

import { AgentDesktop } from "./AgentDesktop";

class FakeEventSource {
  onerror: ((event: Event) => void) | null = null;
  onopen: ((event: Event) => void) | null = null;
  readyState = 0;
  closed = false;
  private listeners = new Map<string, (event: Event) => void>();
  constructor(public url: string) { sources.push(this); }
  addEventListener(type: string, listener: (event: Event) => void) { this.listeners.set(type, listener); }
  open() { this.readyState = 1; this.onopen?.(new Event("open")); }
  close() { this.closed = true; this.readyState = 2; }
  emit(type: string, data: unknown) {
    this.listeners.get(type)?.(new MessageEvent(type, { data: JSON.stringify(data) }));
  }
}

class FakeResizeObserver {
  observe() {}
  unobserve() {}
  disconnect() {}
}

let root: Root;
let container: HTMLDivElement;
const sources: FakeEventSource[] = [];

function makeState(sync: State["sync"], overrides: Partial<State> = {}): State {
  return {
    sync,
    bots: [{ id: "agent", name: "小助手", instructions: "", unread_count: 0, topic_unread_count: 0, read_seq: 0 }],
    conversations: [],
    approvals: [],
    memories: [],
    delegations: [],
    devices: [],
    tasks: [],
    onlineDevices: [],
    routines: [],
    occurrences: [],
    journal: [],
    dataDir: "",
    address: "",
    lanEnabled: false,
    node: { status: "", origin: "", root: "", exec: false, connected: false, unknownCalls: [] },
    ...overrides,
  };
}

const msg = (id: string, seq: number, content: string, createdAt = seq * 1000): RecordRow => ({
  id,
  seq,
  role: "assistant",
  kind: "message",
  content,
  created_at: createdAt,
});

function composer() {
  return container.querySelector<HTMLTextAreaElement>(".composer textarea")!;
}

async function typeDraft(value: string) {
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value")!.set!.call(composer(), value);
    composer().dispatchEvent(new Event("input", { bubbles: true }));
  });
}

async function submitComposer() {
  await act(async () => {
    composer().dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true }));
  });
}

beforeAll(async () => {
  await Promise.all([
    import("./panels"),
    import("./MemoryLibrary"),
    import("./groups"),
    import("./computer-preview/ComputerPreviewViewer"),
  ]);
});

beforeEach(() => {
  vi.useFakeTimers();
  sources.length = 0;
  clearLocalCache();
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  vi.stubGlobal("EventSource", FakeEventSource);
  vi.stubGlobal("ResizeObserver", FakeResizeObserver);
  if (typeof URL.createObjectURL !== "function") URL.createObjectURL = () => "blob:preview";
  if (typeof URL.revokeObjectURL !== "function") URL.revokeObjectURL = () => {};
  localStorage.clear();
  localStorage.setItem("nexbot.selectedAgent", "agent");
  container = document.createElement("div");
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  clearLocalCache();
  fixture.desktop = undefined;
  vi.useRealTimers();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

describe("AgentDesktop unread responsiveness and sidebar preview sync", () => {
  it.each(["running", "reviewing"])("keeps Bot and group previews with a %s collaboration in chat", async status => {
    vi.spyOn(document, "hasFocus").mockReturnValue(false);
    const sync = { coreId: "pub", workspaceCoreId: "ws-1", bootId: "boot-1", cursor: 2, revision: 1, privacyEpoch: 1 };
    const state = makeState(sync, {
      historySeq: 2,
      bots: [{ id: "agent", name: "小助手", last_message: "收到消息", last_message_at: 2000, unread_count: 2 }],
      tasks: [{ id: "busy", bot_id: "agent", origin: "owner", status: "running" }],
    });
    const item = {
      id: "review", botId: "agent", title: "核对改动", status,
      lead: { type: "session", sessionKey: "dev:codex:s1" },
      members: [{ name: "lead", lead: true, engine: "codex", role: "把关", sessionKey: "dev:codex:s1",
        activity: "核对改动", round: 1, status: status === "running" ? "running" : "reported" }],
      requests: [], question: null, changes: null, createdAt: 1000, endedAt: null,
    };
    const start = { ...msg("m1", 1, "核对改动"), source_key: "cli-dispatch:start:review",
      cli_session_key: "dev:codex:s1", cli_dispatch_id: item.id, cli_dispatch_event: "start" };
    fixture.api.mockImplementation(async (route: string) => {
      if (route.startsWith("state?view=workspace")) return state;
      if (route.startsWith("agents/messages")) return { sync, messages: [start, msg("m2", 2, "收到消息")], streaming: [], hasMore: false };
      if (route.startsWith("bots/collaborations")) return { collaborations: [
        item, { ...item, id: "decision", group: { id: "team", messageId: "g1" }, status: "needs_user", question: "选哪个版本" },
      ] };
      if (route.startsWith("groups/list")) return { groups: [
        { id: "team", name: "工作群", memberIds: ["agent"], preview: "群里最新消息", unread: 3 },
      ] };
      return {};
    });
    await act(async () => { root.render(createElement(AgentDesktop)); });
    await act(async () => { await vi.advanceTimersByTimeAsync(50); });
    const contacts = container.querySelector(".contact-groups")!;
    expect(contacts.querySelector('[data-agent="agent"] .contact-item-preview')?.textContent).toContain("收到消息");
    expect(contacts.querySelector('[data-agent="agent"] .contact-unread')?.textContent).toBe("2");
    expect(contacts.querySelector('[title="工作群"] .contact-item-preview')?.textContent).toContain("群里最新消息");
    expect(contacts.querySelector('[title="工作群"] .contact-unread')?.textContent).toBe("3");
    expect(contacts.textContent).not.toMatch(/核对改动|验收中|等你定|选哪个版本/);
    const card = container.querySelector("#collaboration-review");
    expect(card?.textContent).toContain("核对改动");
    expect(card?.getAttribute("data-open")).toBe(status === "running" ? "1" : "0");
    if (status === "reviewing") {
      expect(card?.textContent).toContain("已完成");
      expect(card?.textContent).not.toMatch(/验收|停止/);
      expect(card?.querySelector(".collab-clock")).toBeNull();
    }
  });

  it("shows terminal results and permission prompts when older chats only have dispatch markers", async () => {
    const sync = { coreId: "pub", workspaceCoreId: "ws-1", bootId: "boot-1", cursor: 6, revision: 1, privacyEpoch: 1 };
    const markers = [
      ["accepted", "end"], ["reviewing", "error"], ["result", "interrupted"],
      ["completed", "end"], ["failed", "error"], ["approval", ""],
    ].map(([event, reason], i) => ({
      ...msg(`m${i}`, i + 1, "旧派活提示"), source_key: `cli-dispatch:${i}`, cli_dispatch_id: `d${i}`,
      cli_session_key: "dev:codex:s1", cli_dispatch_event: event, cli_dispatch_reason: reason,
    }));
    fixture.api.mockImplementation(async (route: string) => {
      if (route.startsWith("state?view=workspace")) return makeState(sync, { historySeq: markers.length });
      if (route.startsWith("agents/messages")) return { sync, messages: markers, streaming: [], hasMore: false };
      if (route.startsWith("bots/collaborations")) return { collaborations: [] };
      return {};
    });
    await act(async () => { root.render(createElement(AgentDesktop)); });
    await act(async () => { await vi.advanceTimersByTimeAsync(50); });
    expect([...container.querySelectorAll(".cli-dispatch-label")].map(label => label.textContent)).toEqual([
      "NexAgent 已完成", "NexAgent 失败", "NexAgent 已取消", "NexAgent 已完成", "NexAgent 失败", "NexAgent 权限待审核",
    ]);
    expect(container.querySelectorAll("button.cli-dispatch-link")).toHaveLength(markers.length);
  });

  it("optimistically clears sidebar unread badge on window focus while agents/read is still in flight", async () => {
    let focused = false;
    vi.spyOn(document, "hasFocus").mockImplementation(() => focused);
    const sync = { coreId: "pub", workspaceCoreId: "ws-1", bootId: "boot-1", cursor: 5, revision: 1, privacyEpoch: 1 };
    const currentState = makeState(sync, {
      historySeq: 5,
      bots: [{ id: "agent", name: "小助手", instructions: "", unread_count: 2, topic_unread_count: 0, read_seq: 3, last_message: "未读回复", last_message_at: 5000 }],
    });
    let resolveRead: () => void = () => {};
    fixture.api.mockImplementation(async (route: string) => {
      if (route.startsWith("state?view=workspace")) return currentState;
      if (route.startsWith("agents/messages")) return { sync, messages: [msg("m4", 4, "未读 1"), msg("m5", 5, "未读回复")], streaming: [], hasMore: false };
      if (route === "agents/read") return new Promise<Record<string, unknown>>((resolve) => { resolveRead = () => resolve({ ok: true }); });
      if (route.startsWith("groups/list")) return { groups: [] };
      return {};
    });

    await act(async () => { root.render(createElement(AgentDesktop)); });
    await act(async () => { await vi.advanceTimersByTimeAsync(50); });
    expect(container.querySelector('.contact-item[data-agent="agent"] .contact-unread')?.textContent).toBe("2");

    // Regaining focus clears the badge immediately even before agents/read resolves.
    focused = true;
    await act(async () => { window.dispatchEvent(new Event("focus")); });
    expect(fixture.api).toHaveBeenCalledWith("agents/read", { botId: "agent", seq: 5, conversationId: undefined });
    expect(container.querySelector('.contact-item[data-agent="agent"] .contact-unread')).toBeNull();
    resolveRead();
  });

  it("updates sidebar last_message immediately on send and rolls back when agents/input fails", async () => {
    vi.spyOn(document, "hasFocus").mockReturnValue(true);
    const sync = { coreId: "pub", workspaceCoreId: "ws-1", bootId: "boot-1", cursor: 2, revision: 1, privacyEpoch: 1 };
    const currentState = makeState(sync, {
      historySeq: 1,
      bots: [{ id: "agent", name: "小助手", instructions: "", last_message: "历史预览", last_message_kind: "message", last_message_at: 1000 }],
    });
    let rejectSend: (err: Error) => void = () => {};
    fixture.api.mockImplementation(async (route: string) => {
      if (route.startsWith("state?view=workspace")) return currentState;
      if (route.startsWith("agents/messages")) return { sync, messages: [msg("m1", 1, "历史预览", 1000)], streaming: [], hasMore: false };
      if (route === "agents/input") return new Promise<Record<string, unknown>>((_resolve, reject) => { rejectSend = reject; });
      if (route.startsWith("groups/list")) return { groups: [] };
      return {};
    });

    await act(async () => { root.render(createElement(AgentDesktop)); });
    await act(async () => { await vi.advanceTimersByTimeAsync(50); });
    const preview = () => container.querySelector('.contact-item[data-agent="agent"] .contact-item-preview')?.textContent ?? "";
    expect(preview()).toContain("历史预览");

    await typeDraft("马上发出的消息");
    await submitComposer();
    expect(preview()).toContain("马上发出的消息");

    await act(async () => { rejectSend(new Error("网络异常")); });
    expect(preview()).toContain("历史预览");
  });

  it("refreshes immediately on the first SSE change after idle without waiting 180ms", async () => {
    vi.spyOn(document, "hasFocus").mockReturnValue(true);
    let currentState = makeState(
      { coreId: "pub", workspaceCoreId: "ws-1", bootId: "boot-1", cursor: 1, revision: 1, privacyEpoch: 1 },
      { historySeq: 1, bots: [{ id: "agent", name: "小助手", instructions: "", last_message: "旧回复", last_message_at: 1000 }] },
    );
    let rows = [msg("m1", 1, "旧回复", 1000)];
    fixture.api.mockImplementation(async (route: string) => {
      if (route.startsWith("state?view=workspace")) return currentState;
      if (route.startsWith("agents/messages")) return { sync: currentState.sync, messages: rows, streaming: [], hasMore: false };
      if (route.startsWith("groups/list")) return { groups: [] };
      return {};
    });

    await act(async () => { root.render(createElement(AgentDesktop)); });
    await act(async () => { await vi.advanceTimersByTimeAsync(250); });
    const liveSource = sources.at(-1)!;
    liveSource.open();
    fixture.api.mockClear();

    currentState = makeState(
      { coreId: "pub", workspaceCoreId: "ws-1", bootId: "boot-1", cursor: 2, revision: 2, privacyEpoch: 1 },
      { historySeq: 2, bots: [{ id: "agent", name: "小助手", instructions: "", last_message: "即时新回复", last_message_at: 2000 }] },
    );
    rows = [msg("m1", 1, "旧回复", 1000), msg("m2", 2, "即时新回复", 2000)];

    // Emit change and flush microtasks ONLY (0ms timer advance): leading edge fires immediately.
    await act(async () => {
      liveSource.emit("change", currentState.sync);
      await Promise.resolve();
    });
    expect(fixture.api.mock.calls.some(([route]) => route.startsWith("state?view=workspace"))).toBe(true);
    expect(container.querySelector('.contact-item[data-agent="agent"] .contact-item-preview')?.textContent).toContain("即时新回复");
  });
});
