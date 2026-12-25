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
  useAccount: () => ({ status: { sessionId: "session-1" }, logout: vi.fn() }),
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
  failClosed() { this.readyState = 2; this.onerror?.(new Event("error")); }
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
    bots: [{ id: "agent", name: "小助手", instructions: "" }],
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

const msg = (id: string, seq: number, content: string): RecordRow => ({
  id,
  seq,
  role: "assistant",
  kind: "message",
  content,
  created_at: seq * 1000,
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

async function settle(ms = 300) {
  await act(async () => {
    await vi.advanceTimersByTimeAsync(ms);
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

describe("AgentDesktop SSE reconnect and rewind", () => {
  it("keeps the topic directory in the account workspace across a Core restart", async () => {
    let sync = { coreId: "public", workspaceCoreId: "private", bootId: "first", cursor: 7, revision: 1, privacyEpoch: 1 };
    const state = makeState(sync, {
      bots: [{ id: "agent", name: "小助手", instructions: "", topic_count: 1 }],
      historySeq: 1,
    });
    const topic = { conversationId: "sub-thread", title: "交接前的话题", audience: "private", sourceContext: {}, last_activity_at: 2, message_count: 1, unread_count: 0, activeTask: null };
    fixture.api.mockImplementation(async (route: string) => {
      if (route.startsWith("state?view=workspace")) return { ...state, sync };
      if (route.startsWith("agents/topics?")) return { topics: [{ ...topic }] };
      if (route.startsWith("agents/messages?")) return { sync, messages: sync.bootId === "first" ? [msg("main", 1, "主对话")] : [], streaming: [], hasMore: false };
      if (route.startsWith("groups/list")) return { groups: [] };
      return {};
    });
    await act(async () => { root.render(createElement(AgentDesktop)); });
    await settle();
    const bubble = () => container.querySelector(".transcript-inner .topic-bubble")?.textContent;
    expect(bubble()).toContain(topic.title);
    sync = { ...sync, bootId: "second", revision: 0 };
    topic.title = "交接后的话题";
    await act(async () => { sources.at(-1)!.emit("change", sync); });
    await settle();
    expect(bubble()).toContain("交接后的话题");
    expect(container.textContent).toContain("主对话");
  });

  it("reopens a permanently closed SSE stream, ignores stale frames from the old source, and catches up missed messages without losing drafts", async () => {
    let currentState = makeState(
      { coreId: "pub", workspaceCoreId: "ws-1", bootId: "boot-1", cursor: 5, revision: 2, privacyEpoch: 1 },
      { historySeq: 1 },
    );
    let currentRows: RecordRow[] = [msg("m1", 1, "重启前已加载消息")];

    fixture.api.mockImplementation(async (route: string) => {
      if (route.startsWith("state?view=workspace")) return currentState;
      if (route.startsWith("agents/messages")) {
        return { sync: currentState.sync, messages: currentRows, streaming: [], hasMore: false };
      }
      if (route.startsWith("groups/list")) return { groups: [] };
      return {};
    });

    await act(async () => { root.render(createElement(AgentDesktop)); });
    await settle(300);
    expect(sources).toHaveLength(1);
    sources[0]!.open();
    expect(container.textContent).toContain("重启前已加载消息");

    await typeDraft("SSE 断连保留的草稿");

    // Proxy 502 permanently closes EventSource (readyState === 2).
    await act(async () => { sources[0]!.failClosed(); });
    await settle(1050);
    expect(sources.length).toBeGreaterThanOrEqual(2);
    const oldSource = sources[0]!;
    const liveSource = sources.at(-1)!;
    expect(liveSource.url).toContain("after=5");

    // A late frame delivered on the superseded EventSource must be ignored.
    await act(async () => {
      oldSource.emit("change", {
        coreId: "pub", workspaceCoreId: "ws-1", bootId: "boot-0", cursor: 1, revision: 0, privacyEpoch: 1, reset: true,
      });
    });
    expect(container.textContent).toContain("重启前已加载消息");

    // Core comes back on boot-2 with a new message.
    currentState = makeState(
      { coreId: "pub", workspaceCoreId: "ws-1", bootId: "boot-2", cursor: 6, revision: 0, privacyEpoch: 1 },
      { historySeq: 2 },
    );
    currentRows = [msg("m1", 1, "重启前已加载消息"), msg("m2", 2, "SSE 重连补齐的新消息")];
    await act(async () => {
      liveSource.open();
      liveSource.emit("change", currentState.sync);
    });
    await settle(300);

    expect(container.textContent).toContain("重启前已加载消息");
    expect(container.textContent).toContain("SSE 重连补齐的新消息");
    expect(container.textContent!.split("重启前已加载消息").length - 1).toBe(1);
    expect(composer().value).toBe("SSE 断连保留的草稿");
  });

  it("ignores stale older frames but accepts a verified server reset rewind on a new bootId", async () => {
    let currentState = makeState(
      { coreId: "pub", workspaceCoreId: "ws-1", bootId: "boot-1", cursor: 10, revision: 3, privacyEpoch: 1 },
      { historySeq: 1 },
    );
    let currentRows: RecordRow[] = [msg("m-old", 1, "回退前的旧代消息")];

    fixture.api.mockImplementation(async (route: string) => {
      if (route.startsWith("state?view=workspace")) return currentState;
      if (route.startsWith("agents/messages")) {
        return { sync: currentState.sync, messages: currentRows, streaming: [], hasMore: false };
      }
      if (route.startsWith("groups/list")) return { groups: [] };
      return {};
    });

    await act(async () => { root.render(createElement(AgentDesktop)); });
    await settle(300);
    const liveSource = sources.at(-1)!;
    liveSource.open();
    expect(container.textContent).toContain("回退前的旧代消息");

    // Stale lower-revision frame on same bootId and non-reset lower-cursor frame from an old boot are both ignored.
    await act(async () => {
      liveSource.emit("change", { ...currentState.sync, cursor: 8, revision: 1, reset: true });
      liveSource.emit("change", { ...currentState.sync, bootId: "boot-0", cursor: 4, revision: 0 });
    });
    await settle(300);
    expect(container.textContent).toContain("回退前的旧代消息");

    // Server restarts from a backup on boot-2 with cursor < 10 and explicit reset:true (ClientSync.event with revision:0).
    currentState = makeState(
      { coreId: "pub", workspaceCoreId: "ws-1", bootId: "boot-2", cursor: 3, revision: 0, privacyEpoch: 1 },
      { historySeq: 1 },
    );
    currentRows = [msg("m-restored", 1, "回退校验后的新历史")];
    await act(async () => {
      liveSource.emit("change", { ...currentState.sync, reset: true });
    });
    await settle(300);

    expect(container.textContent).not.toContain("回退前的旧代消息");
    expect(container.textContent).toContain("回退校验后的新历史");
  });

  it("never resurrects withdrawn or deleted-topic messages when historySeq is 0 and isolates different workspaceCoreId", async () => {
    let currentState = makeState(
      { coreId: "pub", workspaceCoreId: "ws-1", bootId: "boot-1", cursor: 5, revision: 1, privacyEpoch: 1 },
      {
        historySeq: 1,
        bots: [{ id: "agent", name: "小助手", instructions: "", last_message: "其他话题最后一条消息" }],
      },
    );
    let currentRows: RecordRow[] = [msg("m1", 1, "待撤回的唯一消息")];

    fixture.api.mockImplementation(async (route: string) => {
      if (route.startsWith("state?view=workspace")) return currentState;
      if (route.startsWith("agents/messages")) {
        return { sync: currentState.sync, messages: currentRows, streaming: [], hasMore: false };
      }
      if (route.startsWith("groups/list")) return { groups: [] };
      return {};
    });

    await act(async () => { root.render(createElement(AgentDesktop)); });
    await settle(300);
    const liveSource = sources.at(-1)!;
    liveSource.open();
    expect(container.textContent).toContain("待撤回的唯一消息");

    // Privacy withdrawal removes m1 and Core reports historySeq: 0 while bot.last_message is still set from another topic.
    currentState = makeState(
      {
        coreId: "pub", workspaceCoreId: "ws-1", bootId: "boot-1", cursor: 6, revision: 2, privacyEpoch: 2,
        removed: [{ epoch: 2, ids: ["m1"] }],
      },
      {
        historySeq: 0,
        bots: [{ id: "agent", name: "小助手", instructions: "", last_message: "其他话题最后一条消息" }],
      },
    );
    currentRows = [];
    await act(async () => {
      liveSource.emit("change", currentState.sync);
    });
    await settle(300);
    expect(container.textContent).not.toContain("待撤回的唯一消息");

    // Switching to another account workspace under the same public coreId (even with lower cursor) isolates cleanly.
    currentState = makeState(
      { coreId: "pub", workspaceCoreId: "ws-2", bootId: "boot-1", cursor: 1, revision: 0, privacyEpoch: 1 },
      {
        historySeq: 1,
        bots: [{ id: "agent", name: "小助手", instructions: "", last_message: "其他话题最后一条消息" }],
      },
    );
    currentRows = [msg("m-ws2", 1, "另一隔离账号的消息")];
    await act(async () => {
      liveSource.emit("change", currentState.sync);
    });
    await settle(300);
    expect(container.textContent).toContain("另一隔离账号的消息");
    expect(container.textContent).not.toContain("待撤回的唯一消息");

    // Same trusted history (same privacyEpoch) with authoritative historySeq: 0 must also clear instead of resurrecting from bot.last_message.
    currentState = makeState(
      { coreId: "pub", workspaceCoreId: "ws-2", bootId: "boot-1", cursor: 2, revision: 1, privacyEpoch: 1 },
      {
        historySeq: 0,
        bots: [{ id: "agent", name: "小助手", instructions: "", last_message: "其他话题最后一条消息" }],
      },
    );
    currentRows = [];
    await act(async () => {
      liveSource.emit("change", currentState.sync);
    });
    await settle(300);
    expect(container.textContent).not.toContain("另一隔离账号的消息");
  });
});
